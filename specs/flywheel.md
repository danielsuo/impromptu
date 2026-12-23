---
title: Automatic Maintenance Flywheel
status: landed
summary: Continuous self-maintenance, demo isolation, audits, and triage loop.
updated: 2026-12-22
---

# Automatic Maintenance Flywheel (Architecture & Operational Playbook)

Design specification and operational playbook for Impromptu's continuous
self-maintenance flywheel — isolated demo server lifecycle, periodic online-safe
live-store snapshotting, programmatic and agentic UI/code-health audits grounded
in canonical style docs, closed-loop `[audit-key:...]` triage and hysteresis,
`flywheel` carding discipline, and portable sink / Trust Ring routing.

Status: **Active Operational Protocol (Sections 3–6) + Open Design Decisions
(Section 8)**. Pair with [`code-style.md`](code-style.md),
[`visual-style.md`](visual-style.md),
[`concentric-trust-rings.md`](concentric-trust-rings.md),
[`self-hosting-tiers.md`](self-hosting-tiers.md), and
`plugins/flywheel/skills/flywheel/SKILL.md`.

--------------------------------------------------------------------------------

## 1. Problem & Design Goals

Continuous maintenance fails in practice when checks run in an ad-hoc loop
against tiny synthetic fixtures, encode ad-hoc prompt rules that drift from
canonical docs, or re-file noisy findings every cycle. An effective **Automatic
Maintenance Flywheel** satisfies five invariants:

1.  **Realistic Isolation**: Audit a clean, isolated demo server built from main
    HEAD and backed by a scrubbed snapshot of realistic live-store scale (not a
    20-row toy seed or the live primary workspace).
2.  **Two-Tier Coverage (Fast + Holistic)**: Pair fast, frequent deterministic
    checks (individual crate hygiene, DOM/CDP/network/API truth, `<= 100ms` UI
    transitions, `<= 16.7ms` frame pacing) with periodic holistic sweeps
    (cross-crate coupling/duplication/messiness and multimodal screenshot/video
    audits).
3.  **Single Canonical Source of Truth**: Every automated check and agentic
    auditor evaluates directly against the repository's canonical Visual Style
    and Code Style specifications (`plugins/flywheel/skills/flywheel/`,
    `plugins/flywheel/skills/flywheel/references/ui-architecture.md`,
    `skills/review/`, `specs/concentric-trust-rings.md`, `verifiers/doctor.sh`)
    rather than divergent inline prompts.
4.  **Fixed-Point Stability (Zero Unprovoked Churn)**: Once aligned, consecutive
    sweeps over an unchanged codebase and stable store must converge to **zero**
    new findings or duplicate tickets. New findings fire **only** when a commit,
    snapshot shift, or config change disturbs the fixed point.
5.  **Strict Concentric Ring & Store Separation**: Maintenance runners live
    outside `core/` and `plugins/store/`, hold zero ambient write privileges
    over Ring 0–1 code, and treat rendered UI text and Ring 3b workspace files
    as untrusted inputs.

--------------------------------------------------------------------------------

## 2. Target Architecture: The Five Pillars

### Pillar 1 — Isolated Demo Server Lifecycle

The demo instance runs as a strictly isolated sibling service (separate port,
state directory, config, and binary staging root) synced automatically from a
clean checkout at HEAD:

-   **Clean Build & Atomic Staging**: Sync clean workspace to latest HEAD,
    compile frontend bundles (`ui/scripts/build_frontend.sh`) before release
    binary builds, stage updated binaries and plugin bundles with
    rollback-on-failure, and commit the synced-revision marker **only** after
    `/readyz` returns `ok` with a fresh `boot_id`.
-   **Lock Serialization**: Serialize service restarts and binary swaps against
    active browser audits via a shared lock file so audits never race
    half-swapped assets or emit spurious `502`/disconnect errors.
-   **Self-Reexec Safety**: When the sync runner updates its own binary,
    atomically stage the new binary and re-exec pinned to the target revision so
    the new staging logic completes the rollout cleanly.

### Pillar 2 — Periodic Online-Safe Live-Store Snapshotting

Auditing a tiny synthetic store masks O(N) DOM reflows, large `/api/state`
payloads, and real SQLite query latencies. Periodically refreshing the demo
store from a live production store requires strict safety boundaries:

-   **Zero Contention on Live Store**: Open the primary store strictly read-only
    (`SQLITE_OPEN_READ_ONLY`, never touching live `.sock`, `.pid`, `.token`, or
    `.lock` files) and materialize a consistent point-in-time copy via SQLite
    `VACUUM INTO` into a staging path.
-   **Scrubbing & Demo Overlay Preservation**: Inside the staging DB (never in
    live DB), strip sensitive auth tokens, credentials, and private config
    secrets; preserve realistic node/edge/event/telemetry/trace scale; and
    re-apply demo-specific fixture overlays (e.g. demo feedback hooks or audit
    seed markers) before atomically swapping the demo DB and restarting the demo
    server cleanly.
-   **Store Boundary Discipline**: Snapshot/scrub tooling stays outside
    `plugins/store/` (treating `Store` purely as a domain-free SQLite/file
    substrate); plugin-owned tables (telemetry, traces, blobs) follow the same
    read-only snapshot + scrub contract.

### Pillar 3 — Two-Tier Programmatic + Agentic Audits

Maintenance covers both **Runtime UI/Product Quality** and **Static/Structural
Code Health** in two complementary tiers:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Domain | Tier A: Frequent / Deterministic | Tier B: Periodic / Holistic + Agentic |
|---|---|---|
| **Runtime UI & Store** *(after demo sync / snapshot)* | **DOM, CDP, Network & API Truth**: Cold load, `api_truth_consistency`, console/HTTP `>= 400`, SSE health, CLS (`<= 0.02`), idle mutation churn, contrast floor, clipped labels/placeholders, overlapping controls, wrapped toolbars, raw leaks, stuck spinners, plus **every UI transition** measured against `<= 100ms` human-perception response (RAIL) and `<= 16.7ms` (60fps) frame pacing (excluding harness settle sleeps). | **Multimodal Visual & Walkthrough Audit**: Inspect captured desktop (`dark`/`light`, `1440x900` & `1280x800`), tablet, mobile, drawer/modal screenshots, and walkthrough screen captures for layout, messy UI, unpopulated surfaces, and visible error states. Enforce strict filename grounding, security boundaries against UI prompt injection, and deterministic-first suppression. |
| **Code Health** *(two-tier cadence)* | **Per-Component Sweeps** *(frequent, rotating across `core/`, `imp/`, each `plugins/*`, `ui/widgets/*`, and downstream adapters)*: Intra-crate duplication, oversized/tangled modules, `#[allow(dead_code)]` / `#[allow(clippy::...)]`, `TODO` / placeholder debt, `doctor.sh --strict` boundary caps, `@imp/*` DAG & widget isolation. | **Whole-System Sweeps** *(periodic, lower frequency)*: Cross-crate coupling, Concentric Trust Ring inward-only DAG (`specs/concentric-trust-rings.md`), single composition root parity, `plugins/store/` domain-freedom, capability-vs-policy separation, workspace-wide code duplication, and OSS purity (`verifiers/pre_push_audit.sh`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Pillar 4 — Canonical Style & Evaluation Skill Grounding

Both programmatic checks and agentic prompts must stay anchored to **one** set
of canonical definitions:

-   **Visual Style & Reference**: Authoritative design philosophy, token rules,
    `@imp/*` component composition patterns, responsive/motion budgets, and
    evaluation criteria
    (`plugins/flywheel/skills/flywheel/references/ui-architecture.md` + style
    docs).
-   **Code Style & Reference**: Authoritative kernel primitives, concentric
    trust rings, domain-free `Store`, hygiene/typing/subtraction rules, and
    behavioral test standards (`plugins/flywheel/skills/flywheel/`,
    `skills/review/`, `skills/references/principles/`,
    `specs/concentric-trust-rings.md`).
-   **Wiring**: Vision audit system prompts, deterministic `checks.json`
    thresholds, and Code Health watcher checks consume or verify parity with
    these canonical specs — zero duplicated, drifting rubrics inside helper
    scripts.

### Pillar 5 — Fixed-Point Convergence & Anti-Churn Invariants

Automatic maintenance must converge to a quiet **fixed point** unless an actual
change disturbs the system:

1.  **Disturbance-Triggered Re-Evaluation**: Record
    `(code_revision, store_snapshot_hash, style_spec_hash, check_registry_hash)`
    per run; when none of those inputs moved since the last clean run, skip
    redundant heavy sweeps (or run lightweight health probes only).
2.  **Canonical Deduplication & Severity Normalization**: Key findings by stable
    `(check_id, category, surface, viewport)` or
    `(rule_id, crate, symbol_or_file)` signatures, normalize severity jitter on
    recurring agentic findings, and check an open-issue / feedback ledger before
    filing so open problems never spawn repeat tickets.
3.  **Deterministic-First Suppression & Transient Carry-Forward**: When a
    deterministic rule already covers `(category, surface, viewport)`, suppress
    overlapping agentic vision duplicates; when an LLM/network batch transiently
    fails, carry forward prior findings for those surfaces instead of falsely
    marking them resolved and re-paging on recovery.
4.  **Noise-Resistant Timing Gates**: Separate measurement of main-thread sync +
    first-paint `rAF` / settled transition work from harness poll/sleep waits,
    and require reproducible multi-sample (`p50`/`p95`) or consecutive-run
    confirmation on jitter-sensitive timing thresholds (`<= 100ms`).

--------------------------------------------------------------------------------

## 3. Operational Triage Protocol: Promote vs. Deduplicate vs. Defer

Every flywheel cycle (UI/CDP, transition perf, vision, Code Health, and open
`/api/feedback` triage) must classify each finding into exactly one of four
outcomes before creating or mutating work items:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Outcome | Qualification Criteria | Required Action |
|---|---|---|
| **Promote (Active or Sequenced)** | Uncarded, reproduced `P0`/`P1` defect (`core`/`imp`/`plugins`/`ui` architecture or hygiene breach, broken/unpopulated UI or `API truth` mismatch, CLS `> 0.02`, RAIL `> 100ms` / frame pacing `> 16.7ms`, actionable user `/api/feedback`), **plus** verified cross-crate duplication, protected root cap drift or tangled responsibilities impeding parallel work, and `P2` visual layout / `messy_ui` polish findings (`code-style.md` / `visual-style.md`). | Batch by `(domain, normalized_component)` (`<= 15` items/card), assign `[audit-key:<fp>]`, enforce WIP/rate caps, and dispatch or sequence `blocked` behind overlapping active file locks. Card dupes, responsibility tangles, and layout fixes as bounded, single-concern per-crate/per-surface slices (preserving OSS vs. downstream boundaries and net simplification — never mixed-concern bulk churn). |
| **Deduplicate / Attach (No New Card)** | Canonical `[audit-key:<fp>]` (or legacy `[perf-key:...]`) already exists on an open card, matches an open card title fallback, duplicates the same root defect across viewports/themes, or mirrors an auditor-origin `/api/feedback` item already tracked on an active card. | Do **not** file a second card. Attach/preserve proof on the existing card, link feedback IDs, and track per-fingerprint partial clearance until all keys resolve. |
| **Calibrate Detector / Carry Forward** | Deterministic false positive from a miscalibrated check (e.g., mobile touch-target layout triggering toolbar-wrap warnings), ungrounded vision output missing valid file/surface anchors, or transient LLM/network failure during a batch. | Fix the check/rubric or suppress deterministic overlap first rather than churning compliant UI/code; carry forward prior state on transient failures without resetting or auto-closing open items. |
| **Defer / Suppress** | Stale pre-fix findings already superseded on HEAD (awaiting `>= 2` clean runs to auto-close), or findings already covered by an active in-flight card for the same surface/crate. | Let superseded items clear via hysteresis and keep in-flight work serialized without duplicate tickets or speculative churn. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Batching, Ordering & Budget Caps

-   **Component Batching**: Group promoted findings by `(domain, component)`
    (`perf:ui/transitions`, `ui/<component>`, `ch/<component>`,
    `fb/<component>`) capped at `15` fingerprints per card so a regression wave
    produces focused component cards instead of one card per viewport/theme.
-   **Priority Ordering**: Sort candidate batches deterministically by `P0`
    first, then active regressions (`is_regression`), then user-reported
    feedback, then descending fingerprint count, then `batch_key`.
-   **WIP & Rate Caps**: Enforce both an open auto-card WIP ceiling (default `8`
    open `[audit-key:...]` cards per channel) and a per-run creation cap
    (default `4` new cards per run). Excess batches wait for the next cycle
    after active cards land.

--------------------------------------------------------------------------------

## 4. `flywheel` Carding & Architectural Hygiene Gate

Promoting a finding into an actionable work card is never a raw symptom dump.
Every promoted card (whether created by a native sink or triaged by `@lead` from
`[card-request]`) must enforce `plugins/flywheel/skills/flywheel/SKILL.md`,
[`code-style.md`](code-style.md), and [`visual-style.md`](visual-style.md):

1.  **Single-Concern Disjoint File Slices**:
    -   Scope each card to one cohesive subsystem or component slice with
        explicit file targets and zero mixing of unrelated concerns.
    -   Serialize overlapping scopes: if an active card already holds a file
        lock on `ui/` or a target plugin crate, create the new card as `blocked`
        behind that active card rather than spawning merge conflicts.
2.  **Kernel, Store & Trust-Ring Integrity (`imp = core + plugins`)**:
    -   Keep protected roots (`core/`, `imp/`) untouched unless the card
        explicitly carries owner approval for a kernel change.
    -   Keep `plugins/store/` strictly domain-free (generic `Node`, `Edge`,
        `StoreEvent`, `StoreFileAction`, sibling DB handles, and typed
        `TableSchema`); keep blob storage, domain schemas, and telemetry in
        their owning plugins (`code-style.md` §2).
    -   Keep `plugins/*` free of sibling plugin imports, separate Capability
        from Policy (`core::Plugin` + plain `core::Func`), and never invent
        `Guard`, `Trigger`, `Rule`, or `RulePack` subsystems.
3.  **Naming, Subtraction & Code Hygiene**:
    -   Enforce bare domain noun `Plugin` names (zero `*Plugin`, `*Tools`, or
        `NativePlugin` wrappers).
    -   Ban `#[allow(dead_code)]`, `#[allow(clippy::...)]`, `todo!()`,
        `Mock*`/`MOCK_` test doubles in `src/`, and silent
        `.unwrap_or_default()` on config or file parses.
    -   Apply `subtract-before-you-add`: delete replaced legacy paths, shims,
        and redundant prose in the same change.
4.  **Edge-Case-First Specs, Behavioral Proof & OSS Purity**:
    -   Non-trivial cards must specify concrete `Must-Handle Edge Cases`,
        `Non-Goals`, and behavioral regression tests that fail without the fix
        (Two-Edit Test).
    -   Keep all OSS crates, docs, skills, scripts, and verifiers 100% free of
        internal hostnames, proprietary tool/service names, monorepo paths, and
        secrets; place environment-specific adapters outside OSS.
    -   Every card must clear `./verifiers/doctor.sh --strict`, scaled
        `./verifiers/compile.sh` + `./verifiers/test.sh` (with `--ui` /
        `--full-ui` fail-closed Chrome CDP for UI diffs), and
        `./verifiers/pre_push_audit.sh --skip-tests` before review/submission.

--------------------------------------------------------------------------------

## 5. Closed-Loop Fingerprinting, Hysteresis & Feedback Reconciliation

### Canonical Fingerprint Taxonomy & Backwards Compatibility

Every tracked finding carries a stable `[audit-key:<fingerprint>]` marker inside
the card title/description (and optional legacy `[perf-key:...]` tag):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Domain | Canonical Fingerprint (`[audit-key:...]`) | Normalization & Suppression Notes |
|---|---|---|
| **Transition Perf** | `perf:<transition_id>` / `frame-pacing:<transition_id>` | Normalizes legacy `[perf-key:<tid>[:<viewport>:<theme>]]` and `transition-latency-budget\|<tid>\|...` to `perf:<tid>`; suppresses duplicate `surface-switch-latency` on the same `(surface, viewport, theme)`. |
| **Deterministic UI** | `ui:<check_id>\|<surface>\|<viewport>` | Collapses dark/light theme variations onto `(check_id, surface, viewport)` and groups under `ui/<normalized_component>`. |
| **Agentic Vision** | `vision:<category>\|<surface>\|<viewport>` | Spaces in `category` normalize to `_`; suppressed when an enabled deterministic UI check covers the same defect class. |
| **Code Health** | `ch:<check_id>\|<surface>` | Scoped per component (`ch/<component>`) or `ch/whole-system` for `whole-system` / `code-health-system-*` rules. |
| **User Feedback** | `user-feedback:<id>` | Open/triaged `/api/feedback` reports. Auditor-origin items re-map to their embedded `[audit-key:...]` / `(check_id, surface)` fingerprint rather than creating `user-feedback:*` duplicates. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Slice-Aware `>= 2`-Clean-Run Hysteresis

Closing items on a single clean pass causes flap-reopen noise; closing items
when a check was skipped causes silent regressions. The feedback loop enforces
slice-aware hysteresis in persistent loop state:

1.  **Reset on Sighting**: Whenever a fingerprint is active in the current run,
    set `consecutive_clean_runs = 0` and record the active timestamp/revision.
2.  **Executed-Slice Gate**: Increment `consecutive_clean_runs` **only** when
    the fingerprint is absent **and** its owning check slice actually executed
    and succeeded in that run:
    -   `perf:*` / `frame-pacing:*` require `perf = true` and the specific check
        ID enabled.
    -   `vision:*` requires `vision = true` and excludes any
        `(surface, viewport)` listed in `failed_vision_surfaces`.
    -   `ch:*` requires either `code_health_whole_system = true` (for
        whole-system rules) or the matching component in
        `code_health_components`.
    -   `ui:*` requires `ui_deterministic = true`, the check ID enabled, and
        `live_api_probed = true` for `api-truth-consistency` probes targeting
        `api_models:live*`.
    -   `user-feedback:*` requires `feedback_api = true`.
3.  **Threshold**: Require `consecutive_clean_runs >= 2` (`required_clean_runs`)
    before any fingerprint qualifies as cleared.

### Partial Resolution & Fail-Closed `/api/feedback` Reconciliation

-   **Partial Clearance**: If a multi-fingerprint card clears some keys (`>= 2`
    clean executed runs) while others remain open, update the card's
    `### Auto-Verification Progress` section with cleared vs. remaining keys and
    keep the card open.
-   **Fail-Closed Feedback Probe & Order of Operations**: Before planning any
    closure, query active `/api/feedback` (`status=open,triaged`); if the query
    fails, abort the loop without closing cards or resolving items. Once **all**
    fingerprints on a card reach `>= 2` clean executed runs:
    1.  Resolve all linked `/api/feedback` items (`status = "resolved"` with
        verification `triage_note` citing run ID, revision, and keys). If any
        feedback status update fails, abort closing that card.
    2.  Close the card (`done`) with `### Auto-Verification Receipt` recording
        run ID, revision, timestamp, and cleared keys.
-   **Auditor-Origin vs. User-Origin Feedback**: Standalone auditor-origin
    `/api/feedback` items auto-resolve once their underlying fingerprint clears
    `>= 2` consecutive executed runs; user-reported feedback items close only
    after their bound card clears or an operator explicitly resolves them.

--------------------------------------------------------------------------------

## 6. Sink Routing, `@lead` Gating, Native Dispatch & Tier Guardrails

The flywheel separates audit logic from board transport behind a portable
`MaintenanceSink` interface so the exact same deduplication, hysteresis, and
carding rules work across both external coordinators and native Impromptu:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Mode | Card Mutation & Triage Authority | Dispatch & Anti-Collision Mechanism |
|---|---|---|
| **External Board / Coordinator Sink** *(auditor lacks direct `task_create` / `task_update`)* | Auditor persists local hysteresis/cooldown state (`card_request_cooldown_secs = 3600` per dedupe key + revision) and emits structured `[card-request]` and `[close-request]` digests notifying `@lead`. | `@lead` acts as the single gating/triage loop: applies Section 3's triage table, enforces Section 4's `flywheel` slicing, sequences overlapping file locks (`blocked`), and transitions closed cards once `[close-request]` clears. |
| **Native Impromptu Store/UI Sink** *(`POST /api/node`, `POST /api/read`, `/api/feedback`, `POST /api/blobs`, `POST /api/artifacts`)* | Maintenance runner creates, updates, and closes `task` nodes directly in `Store` (`can_create_tasks = true`) with zero external board dependencies. | `plugins/swarm/` (`TaskDag` / `NodeWatch`, `PathLocks`, `ActorBridge`, `WakeRouter`, `ReviewGate`, `PoolCaps`) watches `Store` `task` nodes and dispatches worker/reviewer agents directly once dependencies and path locks clear. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Self-Hosting Tier Guardrails (`dev` -> `daily driver` -> `deployed`)

Flywheel automation must never corrupt or restart the user's active development
workbench. Pair continuous maintenance with the three-tier isolation contract in
[`self-hosting-tiers.md`](self-hosting-tiers.md):

-   **Parallel Ephemeral Pre-Review Workers (`--bind 127.0.0.1 --port 0`)**:
    Pre-review workers verify changes and capture screenshots/video against
    isolated per-worker ephemeral UI instances (fresh temporary config, SQLite
    store, and log directory, unconditionally killed and reaped on exit) rather
    than restarting or queueing on shared `:7701`. Ephemeral runs never write
    `dev_verified.json` or acquire `.dev_deploy.lock`.
-   **Isolated Staging Target (`deployed` canary `:7701`)**: Shared `:7701` (and
    its `dev_verified.json` receipt) is strictly reserved for post-submit
    canary/promote (`TaskDispatcher`), `demo_sync` / `demo_audit`, and explicit
    operator `--deploy-dev`, serialized by a mandatory target-scoped
    `<dev_install_dir>/.dev_deploy.lock` `flock` independent of per-agent
    `XDG_STATE_HOME` and custom `--lock-file`. `demo_sync` and `demo_audit`
    build and run strictly against the isolated `deployed` canary port/state
    dir, seeded via `SQLITE_OPEN_READ_ONLY` + `VACUUM INTO` scrubbed snapshots
    of `store.db` and sibling plugin DBs — never touching `dev` (`:7702+`) or
    `daily driver` personal LKG installs (`:7700`).
-   **LKG & Health-Gated Upgrades**: Binary/asset syncs validate `--help` /
    `--build-info` and `/readyz` before swapping, preserve SHA-256-verified
    `.lkg/` and `.lkg.prev/` snapshots, and auto-roll back on failed probes so
    Impromptu always remains bootable to fix Impromptu.

### External Supervisor / Sidecar Watchdog

When self-hosting the maintenance flywheel natively inside Impromptu (native
`Store` sink + `plugins/swarm/` `task`-node dispatcher), an independent
**external supervisor / sidecar watchdog** stays outside the Impromptu process
tree as a failsafe against self-inflicted stalls or regressions:

-   **Observed Signals**: Continuously monitor (1) native `:7700` `task`-node
    progress and SLA deadlines (ignoring transient `< 90s` promotion restarts),
    (2) `:7701` `/api/feedback` and audit-trend regressions (including premature
    closures that immediately reopen), and (3) `.lkg/` / `.lkg.prev/` rollback
    events and `/readyz` health logs (`self-hosting-tiers.md`).
-   **Circuit-Breaker & Remediation Handoff**: If native auto-dispatch stalls
    past SLA, trips repeated LKG rollbacks, prematurely closes a still-failing
    item, or spikes `P0`/`P1` regressions, the watchdog pauses Impromptu's
    auto-dispatch loop, files a deduplicated watchdog card + escalation to
    `@lead` on the external supervisor board, and hands off remediation to
    external workers to fix both the underlying defect and the flywheel before
    re-enabling native dispatch.

--------------------------------------------------------------------------------

## 7. Concentric Trust Rings Placement

Under `specs/concentric-trust-rings.md`, maintenance actors do **not** belong in
`Ring 0` (`core/`, `imp/`) or `Ring 1` capability plugins:

-   **Execution Ring**: Maintenance runners operate at **Ring 3a (Operator
    Ops)** or as external out-of-process tools reading Ring 0–3 workspaces
    read-only and consuming scrubbed store snapshots.
-   **Untrusted Input Boundary**: Rendered UI screenshots/DOM text and `Ring 3b`
    workspace files are strictly **untrusted data** to agentic auditors — vision
    and code-health prompts must isolate untrusted payloads and output strictly
    schema-validated, grounded findings (`screenshot` / `file_path` verified to
    exist in inputs).
-   **Privilege Ceiling**: Filing issues or opening reviewable diagnostics is
    `TwoWay` (deduplicated & reversible); mutating code, merging changes, or
    touching live primary state requires explicit human / `OneWay` gates unless
    strictly scoped.

--------------------------------------------------------------------------------

## 8. Open Design Decisions for Owner

1.  **OSS vs. Downstream Adapter Split**: Keep shared audit schemas,
    `verifiers/doctor.sh`, and `verifiers/pre_push_audit.sh` in OSS while
    keeping autonomous demo-sync runners, systemd timers, and multimodal/board
    filing tools in an external ops crate — or expose a generic OSS
    `impromptu-audit` CLI with pluggable notifier/vision backends?
2.  **Trust-Ring Placement & Auto-Remediation Scope**: Should the maintenance
    flywheel remain strictly **read-and-file** (opening deduplicated feedback /
    tasks for human or agent triage), or allow automatic `TwoWay` remediation
    drafts for safe deterministic classes (e.g. formatting, stale-file cleanup,
    snapshot `VACUUM`)?
3.  **Fixed-Point Timing Calibration (`<= 100ms` RAIL)**: Confirm exact
    transition acceptance policy under headless screencast load (e.g., strict
    `<= 100ms` on main-thread JS + `rAF` paint work with `p95` across `N` runs,
    versus end-to-end CDP click-to-settle excluding fixed harness sleeps).
4.  **Live-Store Snapshot Cadence & Scrubbing Contract**: Set refresh cadence
    (e.g., hourly vs. daily) and the explicit allowlist/denylist of scrubbed
    tables/fields (auth tokens, credentials, private keys, or raw prompt logs
    vs. structural row counts, traces, and telemetry metrics).
5.  **Two-Tier Code Health Cadence & Thresholds**: Confirm rotation cadence for
    frequent per-component checks vs. periodic whole-system sweeps, and which
    coupling/duplication/size thresholds file blocking vs. advisory findings.
