# Trust & Demonstrable Reliability

First-principles model, incremental autonomy journey, reliability ratchet, and
concrete roadmap items for making Impromptu **calibratably trustworthy** and
**demonstrably reliable** across agents, tools, self-hosting, and Impromptu
Widgets.

--------------------------------------------------------------------------------

## 1. The Nature of Trust (First Principles)

Trust in an autonomous agent harness is not blind confidence or a global "YOLO"
toggle — it is **calibrated reliance**: matching the user's willingness to
delegate to the system's *actual, context-specific reliability* and
*containment*.

When a human trusts a collaborator or an agent on task `X`, they are making one
practical bet:

> *"If I stop babysitting this on task `X`: (1) it will do what I expect almost
> every time, (2) when it hits something weird or ambiguous it will **stop and
> tell me** instead of bluffing, and (3) if it still screws up, the blast radius
> is small and I can **undo it cleanly**."*

This explains why agents feel untrustworthy even at `95%` raw capability:

-   An agent that gets `95%` right and **quietly invents or breaks things** on
    the remaining `5%` forces the user to audit `100%` of its output anyway.
-   An agent that gets `85%` right, **loudly flags the `15%` it could not
    verify**, and **never leaves an un-revertible mess** earns steady
    delegation.

**Core law:** Trust is **"no silent surprises + cheap recovery."**

### Four Operational Dimensions of Agent Trust

| Dimension               | Harness Meaning         | Failure Mode When        |
:                         :                         : Violated                 :
| ----------------------- | ----------------------- | ------------------------ |
| **1. Performance        | Solves scoped tasks on  | Chronic rework ->        |
: (Ability)**             : first pass (`Pass@1`)   : **Disuse**               :
:                         : without regressions or  :                          :
:                         : wasted turns.           :                          :
| **2. Process            | User can inspect *why*  | Opaque prose ("All       |
: (Legibility)**          : the agent acted,        : good!") -> **Black-box   :
:                         : *which* checks ran vs.  : dread**                  :
:                         : skipped, and live       :                          :
:                         : state.                  :                          :
| **3. Purpose (Principal | Operator policy governs | Taint bypass / shadowing |
: Alignment)**            : every turn; untrusted   : -> **Total abandonment** :
:                         : repo/web/3P inputs      :                          :
:                         : cannot hijack           :                          :
:                         : authority.              :                          :
| **4. Containment        | Worst-case blast radius | Irreversible data/daemon |
: (Reversibility)**       : is strictly bounded     : loss -> **Catastrophic   :
:                         : (`TwoWay` undo,         : loss**                   :
:                         : worktrees, snapshots).  :                          :

High **Containment (4)** unlocks delegation *before* Performance reaches
`99.9%`. Conversely, high polish without real verification creates **The
Illusion Trap** — confident UI plus silent failures that induce over-delegation
until a costly mistake destroys trust asymmetrically (trust builds linearly
across predictable wins and collapses sharply on silent errors).

--------------------------------------------------------------------------------

## 2. Scaling Trust Incrementally: Day 1 -> Week 4 & The Earned Autonomy Ladder

Users do not climb an autonomy ladder because a settings dialog asks them to.
They climb **per `(role, capability_scope, target_prefix)`** when each step
visibly cuts effort while keeping blast radius bounded:

-   **Day 1 — Shadow / Preview ("Show me what you *would* do"):** Run in a safe
    sandbox (`*scratch*`, worktree, or live `ViewSpec` preview card) and display
    the exact diff, capability scope, and checks passed. Zero risk; seconds to
    verify.
-   **Day 3 — Earned Promotion Nudge (Track-Record-Backed, Never Cold):** After
    `N` consecutive clean approvals on the same safe scope with `0` undos (e.g.,
    `5/5` cosmetic widget updates or `3` identical workspace test commands),
    offer one small, reversible step up (`"Auto-apply style edits for 7 days?"`
    or `"Allow cargo test in this workspace for 1h"`). Never ask for big leaps.
-   **Week 2 — Quiet Autonomy + 3-Second Receipts:** Within that scoped grant,
    Impromptu executes directly and leaves a calm, scannable **Proof Receipt**
    (what changed, exact verifier status, token cost, `[Diff]`, `[Undo]`)
    instead of silent mystery or 300-line log dumps.
-   **Week 4 — Moment of Truth (Catching Its Own Failure):** When a real fault
    hits (bad build, failing canary, schema mismatch), the verifier/canary
    **refuses to ship, auto-reverts, and demotes that scope** back down.
    Watching the harness catch its own mistake builds more trust than ten easy
    wins.

### Six-Rung Earned Autonomy Ladder (Per `(role, capability_scope, target_prefix)`)

| Rung        | Mode & Authority    | Impromptu Mechanism            | Graduation *(Step Up)*  | Automatic Demotion       |
:             :                     :                                :                         : *(Step Down)*            :
| ----------- | ------------------- | ------------------------------ | ----------------------- | ------------------------ |
| **0.        | `DoorClass::Read`   | `max_door = Read`,             | Default entry for       | Ungrounded claims /      |
: Observe &   : only. Diagnoses and : `clampTaintedManifest`, `imp   : untrusted `Ring 3b`     : policy-violation attempt :
: Explain**   : proposes plans with : inspect`                       : repos, `Ring 2`         : -> stay clamped at       :
:             : zero writes.        :                                : plugins, and tainted    : Rung 0.                  :
:             :                     :                                : turns                   :                          :
:             :                     :                                : (`STATE_POLICY_TAINT`). :                          :
| **1. Shadow | Simulates mutations | `Store::simulate_scratch`,     | Clean `N >= 5` dry-runs | Dry-run vs. apply        |
: / Dry-Run** : against isolated    : `/api/inspect/scratch`,        : (or explicit user       : mismatch or repeated     :
:             : `*scratch*` forks   : `dry_run`                      : promotion) with `0`     : ungrounded proposals.    :
:             : or dry-run          :                                : policy denials and      :                          :
:             : evaluators;         :                                : accurate diff           :                          :
:             : displays predicted  :                                : prediction.             :                          :
:             : diff.               :                                :                         :                          :
| **2.        | `DoorClass::TwoWay` | `plugins/workspace/`,          | `>= 90%` first-try      | Any false-green ("done"  |
: Reversible  : edits in isolated   : `TwoWay`, `<imp-proposal-bar>` : verifier pass across    : without passing check),  :
: Local       : sandbox             : Undo, `VACUUM INTO`            : `>= 10` scoped tasks,   : `>= 2` consecutive       :
: Execution** : (`GitWorktree`,     :                                : `< 5%` undo/correction  : `RepeatedUserCorrection` :
:             : draft `Store`       :                                : rate, `0` scope         : / undos, or scope        :
:             : nodes) with         :                                : violations.             : violation.               :
:             : pre-snapshots +     :                                :                         :                          :
:             : 1-click undo.       :                                :                         :                          :
| **3. Scoped | Time-boxed `OneWay` | `ResourceScopeRule`,           | Sustained clean         | **TTL expiry**,          |
: Delegated   : envelope            : `ToolGrant`, `one_way_allow`   : execution inside        : out-of-envelope attempt, :
: Policy**    : `(principal,        :                                : envelope + passing      : `LoopBreaker` trip, or   :
:             : action,             :                                : behavioral regression   : `1` post-action verifier :
:             : target_prefix,      :                                : suite across upgrades.  : failure.                 :
:             : ttl_secs)`; skips   :                                :                         :                          :
:             : modal prompts       :                                :                         :                          :
:             : inside envelope,    :                                :                         :                          :
:             : logs receipts.      :                                :                         :                          :
| **4.        | Multi-step          | `verifiers/`, `ReviewGate`,    | Rolling window with `0` | Canary probe fail,       |
: Verified    : `implement ->       : canary + `.lkg` swap           : P0/P1 escapes and green : `.lkg` rollback trigger, :
: Autonomous  : verify -> review -> : (`docs/SELF_HOSTING_TIERS.md`) : canary/LKG promotions.  : or reopened defect       :
: Loop**      : stage` loops gated  :                                :                         : (`docs/FLYWHEEL.md`).    :
:             : by deterministic    :                                :                         :                          :
:             : verifiers +         :                                :                         :                          :
:             : non-self            :                                :                         :                          :
:             : `ReviewGate`.       :                                :                         :                          :
| **5.        | Unattended          | `Cron`, `AttentionCap`,        | Explicit operator       | SLA stall, `>= 2` LKG    |
: Continuous  : `[[cron]]` /        : external circuit-breaker       : opt-in after sustained  : rollbacks, or P0/P1      :
: / Fleet     : `StoreWatcher` /    : watchdog                       : Rung 4 stability.       : spike -> **trip circuit  :
: Agency**    : flywheel loops      :                                :                         : breaker** to Rung 1/2 +  :
:             : bounded by WIP      :                                :                         : alert `Inbox`.           :
:             : caps, rate limits,  :                                :                         :                          :
:             : and external        :                                :                         :                          :
:             : watchdogs.          :                                :                         :                          :

**Hard Non-Delegable Ceiling (Tier 3, `docs/TOOL_ACCESS.md`):** Modifying
`ProtectedWrites`, `ToolPolicy`, `PluginPolicyConfig.grant_manifest`,
`[[roles]]` ceilings, credentials, or bypassing `ReviewGate` self-approval
vetoes **never** enters the autonomy ladder — these remain strictly
operator-only regardless of track record.

--------------------------------------------------------------------------------

## 3. Anti-Fatigue UX & The Two Reliability Loops

### Anti-Fatigue UX Principles

1.  **Risk-Shaped Doors (`@imp/doors`):** Never prompt for `Read` or cheap
    `TwoWay` edits (prompting on everything trains rubber-stamping). Reserve
    `<imp-confirm-gate>` for genuinely irreversible `OneWay` boundaries, and use
    inline `Tap again` double-tap confirmation inside compact widgets where a
    modal is too heavy.
2.  **Batch & Graduate Friction Into Grants:** After `K` identical approvals on
    `(action, target_prefix)`, offer *"Allow `<scope>` for 1h"* (`ToolGrant`).
3.  **Shadow-to-Live Proof Nudges:** Propose promotions only with a concrete
    recent record (*"14/14 clean shadow runs over 7 days, 0 rollbacks"*).
4.  **Receipts Over Prose:** Replace *"All tests pass!"* with a compact
    `ProofReceipt` badge expandable to exact commands, exit codes, touched
    paths, `Store` seq, `undo_ref`, and explicitly listed `skipped_checks`.
5.  **Honest Abstention:** Visually distinguish `verified` vs. `unverified` /
    `BLOCKED` (`IMP_REQUIRE_CDP=1` fail-closed discipline). Never fake green.

### Two Coupled Loops for Demonstrable Reliability

*(For the full 5-lever engineering stack, prioritized implementation actions,
and hard scoreboard targets, see [`RELIABILITY.md`](RELIABILITY.md).)*

**Half A — Engineering Actual Reliability (Shrinking the Probabilistic
Surface):**

1.  **Move invariants from prompts into grammars & code:** Closed `ViewSpec`
    IR + `surface_verify.rs`, deterministic `ToolPolicy` + taint clamping, and
    `verifiers/doctor.sh` invariants convert 90% guesses into 100% guarantees.
2.  **Catch defects before the user sees them:** Sub-second local ladder
    (`doctor.sh --strict` -> `compile.sh` -> `test.sh` -> `mutants.sh`) +
    isolated canary probes + `.lkg`/`.lkg.prev` auto-rollback.
3.  **One-way failure-to-eval-to-guardrail ratchet:** Every `↩` Undo,
    `RepeatedUserCorrection`, or `ReviewGate` rejection becomes a permanent
    held-out regression case in `eval/` — and when a failure pattern recurs
    twice, a deterministic `doctor.sh` check.

**Half B — Proving Reliability to the User (Six Falsifiable Scorecard
Metrics):** Sliced by `(model, role, capability_scope, task_kind)` so users see
*where* an agent is dependable vs. brittle:

1.  **First-Try Verifier Pass Rate (`Pass@1`):** `%` of deliverables passing
    `verifiers/` on initial handoff without human rework.
2.  **Silent-Failure / False-Green Escape Rate:** `%` of runs marked complete
    that later fail an independent check, trigger a rollback, or reopen within
    window `T` (target -> `0%`).
3.  **User Intervention & Undo Rate:** Rate of `TwoWay` undos,
    `RepeatedUserCorrection` events (`plugins/tape/src/friction.rs`), and
    `ReviewGate` rejections per 100 tasks.
4.  **Verifier Catch Rate:** `%` of defects intercepted by `doctor`/`test`/
    `mutants`/`ToolPolicy` *before* reaching the user.
5.  **Abstention & Uncertainty Calibration:** Precision of `BLOCKED` /
    `unverified` escalations and correlation between stated confidence and
    `Pass@1`.
6.  **Mean Time to Safe Recovery (MTTR):** Elapsed time from fault or canary
    failure to `.lkg` rollback, `TwoWay` undo, or clean isolation.

--------------------------------------------------------------------------------

## 4. Concrete Case Study: Impromptu Widgets Trust Loop

Impromptu Widgets tie this entire loop together across four concrete UX states
(full component/layout/runtime details live in [`WIDGETS.md`](WIDGETS.md)):

-   **State 1 — Create in Sandbox (Zero Blast Radius):** User prompts a widget
    or picks a starter template -> compiles strict `ViewSpec` JSON verified by
    `ui/src/surface_verify.rs` -> chat renders live interactive preview +
    plain-English capability badge
    (`Reads: 1 source · Writes: None · Refresh: Store/SSE (0 tokens)`) +
    `[Allow & Pin]`.
-   **State 2 — Daily Use (Glanceable Doors + Store-Canonical Undo):** `TwoWay`
    taps apply immediately, persist canonically in `Store`, and show inline `↩`
    Undo; side-effecting `OneWay-lite` actions use an inline
    `Tap again to confirm` pill; external `OneWay` sends open a full
    `<imp-confirm-gate>` preview sheet. Subtle 3-second footer receipt
    (`Updated 2m ago · Store sync (0 tokens) · ✓ verified`) expands to source,
    checks, and `[Undo]`.
-   **State 3 — Iterating & Scaling Trust:** Cosmetic/layout edits passing
    `surface_verify` update silently with `Updated · [Undo]`; adding a new
    connector, site, or LLM/cron refresh surfaces an explicit
    `Update · Review permission` badge. After clean repeated usage, Impromptu
    can offer a bounded scheduled refresh (`budget: <= 5k tokens/day`) and
    automatically reap that `cron` job if the widget is deleted.
-   **State 4 — Catch Loudly & Self-Repair:** On schema, render, or source
    errors, never show a blank box or fake-fresh stale value — display
    last-known-good state + crisp error banner + 1-tap `[Fix with Impromptu]`
    (seeding a repair turn with `surface_verify` / `widget.error` JSON) +
    `[Revert]`, logging a structured friction signal into widget evals.

--------------------------------------------------------------------------------

## 5. Trust & Security Roadmap (`Requires human thinking`)

*Human-gated — do not start automatically without owner direction.*

### `[P0]` Architectural Foundation for Trust (User Intent, Correctness, and Taste)

-   Today's architecture delivers small primitives with effortless composition
    (`core/`, `host/`, `plugins/*`) and durable, replayable, fail-closed
    execution (`Store`, `Tape`, `imp inspect`, capability grants, `verifiers/`),
    yet we do not yet have a distinct architectural answer for how Impromptu
    becomes *demonstrably* better than other harnesses at three core trust
    properties:
    -   *User intent ("does what you meant")*: Moving past literal instruction
        following and repeated user correction into structural intent
        resolution, disambiguation, and preference grounding across turns.
    -   *Correctness ("proves it worked")*: Going further than post-hoc tests
        and verifiers toward first-class behavioral/outcome proof boundaries,
        invariants, and falsification before claiming completion.
    -   *Good taste*: Making design judgment (restraint, subtraction, clear
        boundaries, cohesive UI/API craft) an evaluable architectural property
        rather than hopeful prompting.
-   Decide: (1) which primitives or `host/`/`plugins/*` contracts capture
    intent, proof obligations, and taste without bloating `core/`, (2) how
    `eval/` benchmarks quantify measurable gains on all three axes against
    baseline harnesses, and (3) what runtime feedback loops turn user
    corrections and review rejections into durable structural improvements.

### `[P0]` Concentric Trust Rings (`core` -> `1P` -> `3P` -> `user`), Single Composition Root & Ring 2/3b Isolation

*(see `docs/CONCENTRIC_TRUST_RINGS.md`)*

-   Organize Impromptu into four strict inward-only trust rings — **Ring 0**
    (`core/`, `host/`, `ui/tmux/`), **Ring 1** (OSS `plugins/*` + downstream 1P
    bundles), **Ring 2** (external 3P `plugin.toml` / `plugins/mcp/`), and
    **Ring 3** (`UserOperator` under `~/.config/impromptu/` vs. read-clamped
    `UserWorkspace` repo extensions) — and pull all four rings together in
    **one** `HostAssembly` / `BundleCatalog` composition root shared across
    `imp/`, downstream agent binaries, `impromptu-ui`, and `imp inspect`:
    -   Eliminate the six split discovery/wiring paths
        (`imp/src/default_config.rs`, downstream duplicate plugin lists,
        `AgentServices::init`, `ui/` `standalone_assets.rs` / `impromptu-ui`,
        `plugins/skills/`, and `host/src/plugin/inline.rs`) and secondary
        `ExecPlugins` instances.
    -   Enforce explicit `TrustRing` provenance at the Ring 0 boundary, inward
        precedence with fail-closed anti-shadowing of Ring 1 names, Ring 3a vs.
        Ring 3b (`trust.json`) separation, and zero hardcoded user-home paths
        inside Ring 0/1 crates.
    -   Decide: (1) hybrid vs. full OOP unbundling for `imp/` & `ui/` (paired
        with *Remaining OOP compile-time plugin unbundling* in
        [`ARCHITECTURE.md`](ARCHITECTURE.md)), (2) one declarative `bundle.toml`
        vs. typed `BuiltinBundle` parity checks, (3) strict anti-shadowing vs.
        `replace = true` opt-in, and (4) `doctor.sh` + two-tier Code Health
        watcher rules enforcing the single composition root and inward-only ring
        DAG.

### `[P0]` Self-Hosted Tiers & Canary/LKG Rollback Isolation

*(see `docs/SELF_HOSTING_TIERS.md`)*

-   Close self-hosting collision & upgrade risks before asking users to trust
    continuous self-modification:
    -   Enforce `TierProfile` (`Dev | Daily | Deployed`) sparse overlays with
        fail-closed startup collision checks across `store.path`,
        `<store>.sock`, and `ui.port`.
    -   Ship `imp tier {status, dev, promote, rollback, snapshot}` with
        SHA-256-verified `.lkg`/`.lkg.prev` manifests, ephemeral canary
        verification, `VACUUM INTO` pre-migration backups, and `N-1` Store/Tape
        schema compatibility so rollbacks never strand data.

### `[P0]` Self-tested exec `prefix_rule` policy, pre-load static plugin capability audits & unforgeable sink-mediation permits

*(Sources: OpenAI Codex `execpolicy` `prefix_rule(match, not_match)` /
`host_executable`; Claude Code static plugin capability validation; Rust swarm
harness unforgeable sink-mediation permits)*

-   Shell policy rules lack inline load-time positive/negative self-tests and
    pinned executable paths, plugin and MCP discovery lacks pre-load static
    capability audits before spawning repo-declared code, and sensitive
    filesystem/shell/network sinks lack unforgeable mediation permits verified
    by test-stripping self-audit lints.
-   Decide how to enforce `prefix_rule` self-tests, pinned `host_executable`
    resolution, static capability checks, and sink permits cleanly across
    `host/`, `plugins/shell/`, and `plugins/fs/` with zero `core/` changes
    *(interactive `"prompt-user"` locks and repo `trust.json` confirmation
    prompts are tracked in [`WIDGETS.md`](WIDGETS.md))*.

### `[P0]` Scoped `ToolGrant` + `@imp/doors` Inline `Tap again` / `↩` Undo & Non-Bypassable Checkpoints

*(see `docs/TOOL_ACCESS.md` §4 & §9)*

-   Persist time-boxed `(principal, action, target_prefix, expires_at)`
    `ToolGrant` rows in a policy-owned `store_table!` (keeping
    `plugins/store/src/` strictly domain-free), wire `request_tool_access`
    asynchronously through `Inbox`, and add 1-click *"Allow `<scope>` for 1h"*
    inside `<imp-confirm-gate>` after repeated identical approvals.
-   Pair `@imp/doors` (`ui/core/doors.ts`) `TwoWay` instant optimistic apply +
    `↩` Undo and `OneWay` modal `<imp-confirm-gate>` with a compact inline
    `Tap again` confirm variant for glanceable widgets, while keeping
    non-bypassable `"prompt-user"` checkpoints un-overridable by session grants
    or sub-agents.

### `[P0]` Standardized `ProofReceipt` Payload on Task & Action Outcomes

*(Sources: `plugins/tape/`, `plugins/swarm/`, `ui/components/`)*

-   Define a typed `ProofReceipt` struct (`checks_run`, `checks_skipped`,
    `exit_codes`, `door_class`, `touched_paths`, `undo_ref`, `tape_seq_range`)
    attached to `Task`, `EvalRecord`, and `Store` / widget outcome payloads
    (zero `core/` changes or new crates), rendered via existing `<imp-badge>` +
    expandable `<imp-detail-kv>` so green means proven and skipped checks are
    explicitly visible.

### `[P1]` Symmetric `TrustReadinessSignal` & Auto-Demotion in `plugins/tape/src/friction.rs`

-   Extend `plugins/tape/src/friction.rs` (`diagnose_friction` already detects
    `RepeatedUserCorrection`, `ToolErrorLoop`, `RetryLoop`) with symmetric
    positive and demotion signals:
    -   **Promotion readiness:** `N` consecutive clean `*scratch*` / worktree
        runs on `(role, target_glob)` with `0` undos -> emit an
        `AttentionCap`-deduped `idea` node proposing a concrete Rung step-up.
    -   **Automatic demotion:** Spike in `RepeatedUserCorrection`, `TwoWay`
        undo, or post-action verifier failure -> expire active `ToolGrant` TTL
        immediately, step the scope down, and log the cause.

### `[P1]` Reliability & Calibration Scorecards in Observatory & `eval/`

*(Sources: `ui/src/api_observatory.rs`, `plugins/tape/src/trace_db.rs`,
`eval/src/`)*

-   Extend Observatory alongside quota/burn/latency to compute `(Pass@1,
    False-Green Escapes, Undo/Correction Rate, Verifier Catch Rate, Abstention
    Precision, MTTR)` sliced by `(model, role, capability_scope, task_kind)`
    from `TraceDb`, `EvalRecord`, and `Store` events — making per-scope
    empirical track records directly inspectable.

### `[P1]` Async LLM Approval Reviewer vs. Synchronous `ToolAuthorizer`

*(Source: OpenAI Codex `Guardian` `ActorReviewer`, isolated original-evidence
board & `install_shadow` shadow evaluation)*

-   `ToolAuthorizer` evaluates `DoorClass` (`Read` / `TwoWay` / `OneWay`)
    synchronously, whereas `Guardian` pauses an approval-gated `TwoWay` tool
    call to run an isolated reviewer sub-agent against original user evidence
    before escalating to a human. Decide whether to keep `ToolAuthorizer`
    strictly synchronous and deterministic in `host/` and route async
    reviewer/human pauses through `InputHandler` (`get_input`), or make
    `ToolAuthorizer` async.

### `[P1]` Blind Fresh-Context Verification Chains & Hard Exit-Code Judges

*(Sources: Rust swarm harness; Mastra durable goals and eval verdicts; Claude
Code `ultrareview`)*

-   Run fresh-context `explorer -> implementer -> challenger -> critic -> judge`
    chains where sandboxed reviewers reproduce findings before reporting,
    rejections resume the warm `implementer` via fork affinity, subagent
    archetypes strictly narrow parent toolsets, and completion is gated by a
    deterministic non-LLM exit-code `judge` or a judge armed only with read-only
    verification tools scoring ternary `1` (satisfied) / `0.5` (awaiting user
    input, pausing without failing) / `0` (continue with feedback).
