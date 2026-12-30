---
title: Contributing Workflow
status: draft
summary: Local dev-server stack testing and flywheel PR or CL submission.
updated: 2026-12-30
---

# Contributing Workflow

Initial design draft for how someone contributes to Impromptu end to end: (1)
bootstrapping and testing a change in their own isolated environment (a personal
dev server layered via `[[stack]]`, with a local user, auth, and sample state),
and (2) graduating that change through `flywheel` to verify, stage, review, and
submit a pull request (PR) or changelist (CL).

Status: **Early draft / Requires human thinking.** This spec is intentionally
kept in `status: draft` (see [`README.md`](README.md)) and needs further design
thinking and owner sign-off before execution. It distinguishes existing seams
from **proposed** workflows; no runtime code, CLI flags, config keys, or
top-level `CONTRIBUTING.md` ship with this draft (no root `CONTRIBUTING.md`
exists in the repository yet).

Pair with [`self-hosting-tiers.md`](self-hosting-tiers.md),
[`flywheel.md`](flywheel.md), [`flywheel-publish.md`](flywheel-publish.md),
[`code-style.md`](code-style.md), [`user-docs.md`](user-docs.md),
[`swarm-and-pm.md`](swarm-and-pm.md), `skills/hacking-impromptu/SKILL.md`, and
`packages/flywheel/skills/flywheel/SKILL.md`.

## 1. Goal & End-to-End Shape

Give every contributor — an open-source newcomer, a self-hoster promoting a
personal customization, a downstream-overlay teammate, or a human working with
an agent — one clear path from safe local experimentation to a reviewed,
receipt-backed upstream change without polluting a live instance, leaking
personal state, or hardcoding a single VCS.

```text
  Phase 1: Personal isolated dev environment
  ┌──────────────────────────────────────────────────────────────────────┐
  │ [[stack]] (base -> [org] -> user)  or  isolated source checkout      │
  │ + personal dev server (127.0.0.1, :7702+ or :0, separate state/auth) │
  │ + local human:<id> principal, tenancy/RBAC, dev-only auth & fixtures │
  │ + inner-loop inspect, plugin checks, and scoped local verifiers      │
  └──────────────────────────────────┬───────────────────────────────────┘
                                     │  ready to share upstream
                                     ▼
  Phase 2: Graduate through flywheel (clean & vendor-neutral)
  ┌──────────────────────────────────────────────────────────────────────┐
  │ clean workspace at HEAD (strip personal config/state, split layers)  │
  │ -> diff-scoped verifiers + dev/ephemeral stage & visual receipts     │
  │ -> draft upload & review (PR, offline patch, or CL via adapter)      │
  │ -> land (LandingGate), promote separately, clean up & retire overlay │
  └──────────────────────────────────────────────────────────────────────┘
```

### Related Contracts (Single Source of Truth)

This spec owns only the end-to-end contributor journey and its open gaps. It
defers detailed invariants and schemas to sibling specs:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Concern | Canonical home |
|---|---|
| `dev` / `daily driver` / `deployed` isolation, LKG snapshots, and rollback | [`self-hosting-tiers.md`](self-hosting-tiers.md) |
| Live `user`-stack prototype slots, `PatchBundle`, and `[flywheel.publish]` *(proposed)* | [`flywheel-publish.md`](flywheel-publish.md) |
| Isolated demo/canary server, scrubbed `VACUUM INTO` snapshots, and audit loop | [`flywheel.md`](flywheel.md) |
| Fast-landing loop, `[flywheel]` config, and operational review rules | `packages/flywheel/skills/flywheel/SKILL.md` |
| Rust/TS standards, trust-ring boundaries, verifiers, and `P0`–`P3` rubric | [`code-style.md`](code-style.md), [`visual-style.md`](visual-style.md), [`concentric-trust-rings.md`](concentric-trust-rings.md) |
| Multi-human `human:<id>` identity, ACLs, and collaboration model | [`swarm-and-pm.md`](swarm-and-pm.md) |
| Shipped-only human docs and progressive-disclosure surfaces | [`user-docs.md`](user-docs.md) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

## 2. Phase 1 — Testing in Your Own Isolated Environment

### 2.1 Layered `[[stack]]` & Adding a `user` Overlay

Impromptu resolves ordered `[[stack]]` layers bottom-to-top (such as `base` ->
optional `org` -> `user`) via `resolve_stack` in `core/src/stack.rs`. Upper
layers add missing units, shadow matching plugin units as a whole (recorded in
`StackProvenance`), and merge config leaves via `merge_config_leaf_keys`.

-   **Pick the lightest seam for the edit:**
    -   *No-compile changes* (skills, themes, layouts, panes/widgets, UI
        overlays, and out-of-process `plugin.toml` bundles): add or override
        them inside a `user` `[[stack]]` layer without modifying the upstream
        checkout. See `skills/hacking-impromptu/SKILL.md` for seam selection and
        [`flywheel-publish.md`](flywheel-publish.md) §2 for **proposed**
        per-experiment prototype slots.
    -   *In-process Rust or compiled workspace changes:* work inside an isolated
        source checkout (for example via `packages/workspace/`), keeping the
        `user` layer strictly for local dev config rather than mixing edits into
        a shared checkout.
-   **Toggle and inspect layers:** Select active layers explicitly with
    `--stack <LABELS>` (for example `--stack base` vs. `--stack base,user`,
    `imp/src/cli/mod.rs`) to compare stock behavior against your overlay. Run
    `imp inspect stack` and `imp inspect config` (`imp/src/cli/inspect.rs`) to
    verify winning layers, shadow provenance, `cmd_overridden`, and effective
    config before debugging.
-   **Respect pinned policies:** Lower-layer `kind = "policy"` groups
    (`PinnedPolicyGroup`) stay enforced across whole-unit shadowing
    (`validate_pinned_policies_unmodified`, `enforce_stack_mutation_policy` in
    `core/src/stack.rs`). A contributor's `user` layer must not silently weaken
    pinned policies or run unapproved upper-layer executable `cmd` overrides
    without operator approval.

### 2.2 Running a Personal Dev Server & Isolation Boundaries

Run a personal dev server in the `dev` tier so broken builds, schema
experiments, and test traffic never touch a `daily driver` or shared `deployed`
instance:

-   **Launch flags (shipped):** Start `imp ui` (or pass `--ui` and `--ui-port`
    alongside an agent run) bound to loopback (`--bind 127.0.0.1`) on a
    dedicated sandbox port (such as `:7702+` or ephemeral `:0`, leaving `:7700`
    and `:7701` alone), with explicit `--config`, `--state`, and `--stack`
    (`imp/src/cli/mod.rs`, `imp/src/widgets.rs`). Hot reload is enabled by
    default (`--hot-reload` / `--no-hot-reload`).
-   **Disjoint runtime state:** Follow the isolation boundaries in
    [`self-hosting-tiers.md`](self-hosting-tiers.md) §1–2 — separate binary
    roots, `IMP_STATE_DIR`, `store.path`, sibling `traces.db`, telemetry, blobs,
    `<store>.sock`/`.pid`/`.lock`, `.ui.json`, and HTTP ports. Never open a live
    or `daily driver` `store.db` read-write from a dev server. (Managed
    `imp tier` commands and `tiers/<tier>.toml` overlays remain **proposed** in
    [`self-hosting-tiers.md`](self-hosting-tiers.md); today isolation relies on
    explicit flags, environment variables, and a separate dev config file.)
-   **Sample config & state seeding:** Keep dev `config.toml`, local overlays,
    and scratch databases outside the upstream repository tree (so untracked
    state never slips into a diff). Seed the dev `Store` using one of three
    options depending on the change:
    1.  A fresh temporary SQLite `store.db` or `:memory:` for clean-room tests.
    2.  A minimal, reproducible synthetic fixture *(proposed — see §4)* for UI,
        task, and multi-user walkthroughs.
    3.  A read-only `SQLITE_OPEN_READ_ONLY` + `VACUUM INTO` scrubbed clone when
        realistic data scale matters (see [`flywheel.md`](flywheel.md) Pillar 2
        and [`self-hosting-tiers.md`](self-hosting-tiers.md) §4C).

### 2.3 Adding & Configuring a Local User, Principal, and Auth

Adding a `user` `[[stack]]` layer (§2.1) is separate from adding a human user
identity and credentials inside the dev server. There is no single guided
`add-user` bootstrap command yet; today contributors wire the existing seams
directly:

-   **Principal & tenancy:** Without explicit tenancy config, the UI falls back
    to `single_user` with `human:owner` (`clients/web/src/api.rs`). Under
    `[plugins.rbac]` (`RbacConfig` and `TenancyMode` in
    `packages/services/src/rbac.rs`), a dev config can set:

    -   `single_user` with `owner = "human:<id>"` for solo local testing, or
    -   `multi_user` with `owners` and `members` mapped to `PrincipalRole`
        (`guest`, `agent`, `member`, `admin`, `owner`), alongside
        `channel_acls`, to test non-owner attribution, permissions, and
        `InstructionProvenance` (`Directive`, `Request`, `UntrustedData`).

    CLI invocations can also specify `--principal <ID>` (`imp/src/cli/mod.rs`).
    The broader multi-human user model remains open in
    [`swarm-and-pm.md`](swarm-and-pm.md).
-   **UI auth & `auth_dir` separation:** `imp ui` is loopback-first
    (`127.0.0.1`). When exercising authenticated flows or binding non-loopback
    with `--allow-remote`, configure either:

    -   a dev-only bearer token via `IMP_UI_TOKEN` / `IMP_UI_AUTH_TOKEN` or
        `[ui].auth_token` in a `0600` dev config (`imp/src/widgets.rs`) — never
        reuse a live token and never pass secrets in subprocess `argv`
        ([`code-style.md`](code-style.md) §3); or
    -   per-device pairing via `[ui].device_auth = true` with a dedicated `0700`
        `[ui].auth_dir` holding `devices.db` and `instance_id`
        (`clients/web/src/auth.rs`, `clients/web/src/device_auth.rs`).
        `validate_auth_dir_outside_stores` requires `[ui].auth_dir` to sit
        strictly outside every mounted `store.db` parent directory tree so
        `Store` sibling/file operations cannot reach auth state.

    Reserve `--no-auth` strictly for isolated, trusted-network smoke checks.
-   **Provider & external-service isolation:** Supply dev-scoped model and tool
    credentials via environment variables or `0600` files, and keep personal dev
    servers disconnected from live shared boards, webhooks, and external issue
    trackers unless deliberately testing against a sandbox target.

### 2.4 Local Inner-Loop Verification

Iterate fast against the personal dev server before preparing an upstream
change:

-   Start with side-effect-free inspection (`imp inspect stack`,
    `imp inspect config`, `imp inspect plugins`, and scratch dry-runs in
    `skills/hacking-impromptu/SKILL.md`), plus `imp pkg check --live` for
    external `plugin.toml` bundles.
-   Run checks scaled to the edit (full stage definitions live in
    [`code-style.md`](code-style.md) §5.4): `./clients/web/scripts/build_frontend.sh` or
    `impromptu-flywheel ui-fast` (isolated `127.0.0.1:0` UI build, checks, and
    CDP
    capture for pure-UI diffs; `packages/flywheel/README.md`),
    `./tools/verify/doctor.sh --strict`, scoped `./tools/verify/compile.sh` and
    `./tools/verify/test.sh`, and `./tools/verify/pre_push_audit.sh --fast`.
-   Treat personal-stack passes as exploratory only. Because a `user` layer can
    hide dependencies on local config, sibling overrides, or a personal `Store`,
    upstream submission always re-verifies in a clean workspace (§3).

## 3. Phase 2 — Graduating Changes Through `flywheel` (PRs & CLs)

Once a change works locally, contributors graduate it through `flywheel` using
one of two complementary paths:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Path | Status | Best for | Primary contract |
|---|---|---|---|
| **Workspace / task-driven** | Shipped seams | Planned fixes, Rust/backend edits, multi-file UI work, and agent-assisted tasks | `[flywheel.{workspace,verify,landing,promotion,cleanup}]` (`packages/flywheel/src/config.rs`) + `packages/flywheel/skills/flywheel/SKILL.md` |
| **Overlay-first ("Send Patch")** | Proposed | Promoting a live `user`-stack tweak or prototype slot directly with minimal ceremony | `[flywheel.publish]` + `PatchBundle` ([`flywheel-publish.md`](flywheel-publish.md)) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Both paths follow the same five-step graduation lifecycle:

1.  **Slice & isolate into a clean workspace:** Scope one cohesive concern per
    PR or CL, and split changes that cross open-source (`oss`) and downstream
    (`org`) layers into separate patches. Materialize a clean checkout synced to
    upstream `HEAD` via `packages/workspace/` (`WorkspaceBackend`:
    `GitWorktree`,
    `TempDir`, or a downstream backend via `Workspace::with_backend`) or
    `[flywheel.workspace].create_cmd`. Carry over only the intended change —
    never personal `config.toml`, dev auth/tokens, `Store` databases, or
    unrelated `user` overrides. Keep protected roots (`core/`, `imp/`) untouched
    without explicit owner sign-off (`IMPROMPTU_OWNER_APPROVED_CORE=1`), and
    keep all open-source trees strictly OSS-pure (`AGENTS.md`,
    [`code-style.md`](code-style.md) §2.2).
2.  **Verify & stage cleanly:** Run diff-scoped checks against the clean
    workspace (never the full personal stack) via `[flywheel.verify]`
    (`fast_cmd`, `test_cmd`) and `tools/verify/` (`doctor.sh --strict`, scaled
    `compile.sh` / `test.sh`, and `pre_push_audit.sh --fast` or `--skip-tests`;
    see [`code-style.md`](code-style.md) §5.4 and
    [`flywheel-publish.md`](flywheel-publish.md) §4). For UI or server changes,
    stage to a dev/staging target (`[flywheel.promotion].stage_dev_cmd` /
    `dev_url`) or an isolated ephemeral loopback server (`127.0.0.1:0`, e.g.,
    `impromptu-flywheel ui-fast`) and capture visual receipts (screenshots, plus
    video
    only when motion/interaction changes) against a clean fixture or scrubbed
    snapshot so private `Store` data never leaks into review artifacts. Skip dev
    staging for pure docs, test-only, and offline-CLI changes.
3.  **Publish via pluggable VCS adapters (PR or CL):** `packages/flywheel/`
    stays
    vendor-neutral. Downstream `[[stack]]` layers customize concrete commands by
    leaf-merging `[flywheel.landing]` (`upload_draft_cmd`, `submit_cmd`,
    `verify_submitted_cmd`) — and, once implemented, `[flywheel.publish]`
    (`send_cmd`, `status_cmd`) — via `merge_config_leaf_keys`. See
    [`flywheel-publish.md`](flywheel-publish.md) §5 for the full adapter matrix;
    in short:

    -   *OSS Git / GitHub:* push a branch from a `GitWorktree` and open/update a
        PR with diff summary and verification receipts.
    -   *OSS offline / no remote:* export a `git format-patch` series or patch
        bundle with receipts for manual sharing.
    -   *Downstream changelist (CL) overlay:* upload a draft CL snapshot, run
        remote presubmit/CI checks, mail to reviewers with structured receipts,
        and submit only after approval.

    Sending a change outbound is a `OneWay` boundary: it always requires normal
    pre-submit review, never adds review-bypass flags, and never silently
    auto-submits.
4.  **Review & iterate:** Self-audit the full diff (using
    `impromptu-flywheel diff-stat` where helpful) against
    [`code-style.md`](code-style.md) §6 (and
    [`visual-style.md`](visual-style.md) for UI), attach verbatim `exit 0`
    receipts, and run risk-tiered review (default `1/1` single-pass approval in
    `packages/flywheel/skills/flywheel/SKILL.md`, blocking only on `P0`/`P1`
    defects without re-running identical passing suites). After any edit,
    re-sync (`workspace_sync`), re-run affected checks/staging, and update the
    same PR or CL snapshot.
5.  **Land, promote, and clean up:** For tracked code tasks, `LandingGate`
    (`packages/flywheel/src/landing_gate.rs`) fails closed on `status:done`
    until
    `pending_cl` has a verified `submitted_cl` (and `dev_verified` when
    `require_dev_gate` and `promotion.dev_url` are set), while allowing
    `hold_pending`, exempt resolutions, and non-code tasks. Promoting a landed
    change to a shared live instance stays separate and health-gated
    ([`self-hosting-tiers.md`](self-hosting-tiers.md) §3,
    [`flywheel.md`](flywheel.md) §6). After landing, reclaim finished ephemeral
    workers, verified-clean workspaces, and scratch directories via
    `WorkspaceCleaner` (`flywheel_cleanup`, honoring `preserve_dirty`) and
    `workspace_gc`, and remove or archive any merged `user`-stack override once
    the synced base revision contains it so a stale shadow never masks future
    upstream updates.

## 4. Open Questions (`Requires human thinking`)

1.  **One-command dev bootstrap vs. explicit flags:** Should contributors get a
    single bootstrap command (for example folded into the proposed
    `imp tier dev` or exposed as a `flywheel` plugin command so protected `imp/`
    stays untouched) that scaffolds a dev config, `user` `[[stack]]` layer,
    isolated `IMP_STATE_DIR` / `store.db`, disjoint `[ui].auth_dir`, and free
    loopback port — or rely on documented flags plus a starter config template?
2.  **"Adding a user" UX & onboarding scope:** What should the canonical flow be
    for (a) bootstrapping a contributor's own `human:<id>` principal and
    dev-only auth on a fresh local server, (b) seeding a second non-owner
    `human:<id>` (`multi_user` `TenancyMode` + `PrincipalRole`) to test RBAC and
    approvals locally, and (c) onboarding a new human contributor onto a shared
    team or staging instance (in sync with
    [`swarm-and-pm.md`](swarm-and-pm.md))?
3.  **Sample fixtures & no-key testing:** Should the repository ship a small,
    versioned synthetic fixture `Store` and sample dev `config.toml` so
    contributors can test UI, task, and multi-user flows without cloning a live
    `Store`? How should contributors without live model-provider credentials
    exercise agent-loop changes locally?
4.  **External contributors & receipt trust:** How should contributors without
    upstream write access or shared staging access use `flywheel` (fork-based
    PRs, `hold_pending` drafts, or `PatchBundle` export)? Should
    contributor-generated receipts stay advisory until upstream CI or a
    maintainer-owned staging run re-verifies them (matching
    [`flywheel-publish.md`](flywheel-publish.md) §6)?
5.  **Ephemeral vs. shared staging server:** With multiple concurrent
    contributors, should pre-review staging default strictly to isolated
    ephemeral loopback servers (`127.0.0.1:0`, as in
    [`flywheel.md`](flywheel.md) §6 and `impromptu-flywheel ui-fast`) or to a
    shared
    lease-guarded staging server with ephemeral fallback (as in
    `packages/flywheel/skills/flywheel/SKILL.md`), and how should those two docs
    be aligned?
6.  **Unifying `[flywheel.landing]` and `[flywheel.publish]` (and change IDs):**
    Should task-driven landing and overlay-first publishing converge on one
    adapter contract or stay separate? Should `LandingGate`'s `pending_cl` /
    `submitted_cl` fields continue to hold PR numbers/commit SHAs or migrate to
    VCS-neutral change-ID names, and should OSS PR publishing live in an
    external CLI hook (e.g., `gh`) or alongside `packages/github/` (currently
    GitHub Issues only)?
7.  **Plain-VCS escape hatch & protected-root proposals:** Should `flywheel` be
    the recommended fast path while still accepting plain Git PRs or manual CLs
    that clear the same `tools/verify/` and review gates? Should changes
    touching
    protected roots (`core/`, `imp/`) require a `specs/` draft before coding?
8.  **Graduation to a root `CONTRIBUTING.md`:** Once these decisions settle,
    should we add a concise, shipped-behavior-only root `CONTRIBUTING.md` (per
    [`user-docs.md`](user-docs.md) §1) with prerequisites, copy-pasteable
    commands, and any license/CLA/DCO policy, while downstream `org` `[[stack]]`
    layers keep their own companion guide for CL tooling and environment setup?

## 5. Non-Goals

-   Shipping runtime code, new CLI subcommands, config keys, fixture generators,
    or a top-level `CONTRIBUTING.md` in this draft.
-   Modifying `core/` or `imp/`, or placing vendor-specific VCS, CI, auth, or
    code-review logic inside OSS `specs/` or `packages/flywheel/`.
-   Duplicating the tier isolation/rollback matrix
    ([`self-hosting-tiers.md`](self-hosting-tiers.md)), the `PatchBundle` or
    `[flywheel.publish]` schema ([`flywheel-publish.md`](flywheel-publish.md)),
    the continuous maintenance audit loop ([`flywheel.md`](flywheel.md)), or the
    coding and visual review rubrics ([`code-style.md`](code-style.md),
    [`visual-style.md`](visual-style.md)).
-   Settling the full multi-human product and ACL model
    ([`swarm-and-pm.md`](swarm-and-pm.md)), authoring legal licensing/CLA text,
    or bypassing pre-submit review, `PinnedPolicyGroup`, or protected-root
    gates.
