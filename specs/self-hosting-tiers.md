---
title: Self-Hosting Tiers (dev, daily driver, deployed)
status: landed
summary: Three-tier self-hosting lifecycle and anti-brick promotion invariants.
updated: 2026-12-30
---

# Self-Hosting Tiers: `dev` / `daily driver` / `deployed` (RFC)

Design proposal for a first-class open-source three-tier self-hosting lifecycle
(`dev` -> `daily driver` -> `deployed`) so any Impromptu user or agent can
customize, hack on, and improve their own Impromptu install—including carrying
personal branches atop upstream—without bricking their daily workspace or
disrupting shared deployments.

Status: **Proposal / Requires human thinking** (docs/RFC only; zero runtime code
modified yet).

Pair with [`flywheel.md`](flywheel.md),
[`concentric-trust-rings.md`](concentric-trust-rings.md),
[`app-host-contract.md`](app-host-contract.md), and
`skills/hacking-impromptu/SKILL.md`.

--------------------------------------------------------------------------------

## 1. Problem, Owner Mental Model & Anti-Brick Invariants

Impromptu is built to be hacked on and improved by its users and agents
(`imp inspect`, `ui_construct`, `SKILL.md`, `plugin.toml`, and Rust/TypeScript
workspace edits). Self-hosting fails when a single shared binary directory,
config file, and SQLite `Store` serve both experimentation and live daily work:

-   Rebuilding or swapping binaries in place overwrites a running `impromptu-ui`
    or active agent session with no verified fallback.
-   Experimental UI, plugin, or config changes share `store.db` and `traces.db`,
    polluting durable state or leaving forward schema changes that break an
    older binary on rollback.
-   Personal branches and local customizations collide with shared upstream
    deployments.

### The Three Tiers

```text
  [1] dev (personal branch / sandbox)
      isolated git worktree + personal branch + ephemeral/cloned Store + :7702+
         │
         │  verifiers (doctor/tests) + candidate smoke + ephemeral canary
         ▼
  [2] daily driver (personal LKG)
      personal branch/overlays atop upstream + verified .lkg / .lkg.prev + :7700
         ▲                                          │
         │  rebase/carry personal branch            │  (upstream CI + staging
         │  atop upstream releases                  │   canary -> atomic swap)
         │                                          ▼
  [3] deployed (shared live / upstream)
      clean upstream release + staging canary (:7701) + shared live (:7700)
```

1.  **`dev` (Personal Branch / Sandbox)**:
    -   Isolated source worktree and branch, isolated build artifacts, isolated
        loopback port, and ephemeral or read-only-cloned `Store` + `Tape`.
    -   Zero shared locks, zero shared sockets, and zero write access to
        `daily driver` or `deployed` binaries and databases.
2.  **`daily driver` (Personal LKG Install)**:
    -   The user's everyday self-hosted Impromptu running personal branches and
        Ring 3a customizations (`config.toml`, `skills/`, `packages/`, `clients/web/`).
    -   Every promotion from `dev` (or upstream rebase) passes candidate smoke
        and an isolated ephemeral canary before swapping, preserves
        SHA-256-verified `.lkg/` and `.lkg.prev/` snapshots, auto-rolls back on
        failed post-restart probes, and exposes one-command manual rollback.
3.  **`deployed` (Shared Live / Upstream)**:
    -   Clean upstream release serving shared users or teams, completely
        decoupled from individual `dev` / `daily driver` branches.
    -   Pairs with an isolated staging/demo canary (`flywheel.md` Pillar 1)
        backed by scrubbed live-store snapshots (`VACUUM INTO`) before promoting
        live binaries, while allowing downstream users to rebase personal
        branches cleanly on top of upstream commits.

### Five Non-Negotiable Anti-Brick Invariants

1.  **Never Mutate an Active Tier Without a Verified Fallback**: Preserve
    SHA-256-verified `.lkg/` and prior `.lkg.prev/` binary/asset snapshots
    before swapping; never delete `.lkg/` during rollback.
2.  **Disjoint Runtime Boundaries per Tier**: Every tier owns separate binary
    roots, `IMP_STATE_DIR`, `store.path`, `traces.db`, `telemetry.jsonl`,
    `<store>.sock`/`.pid`/`.lock`, `.ui.json` discovery descriptors, and HTTP
    ports (`clients/web/src/bin/impromptu_ui.rs`, `state/store/src/daemon.rs`).
3.  **Health-Gated Promotion Before Live Swap**: Candidate executables must pass
    header/CLI smoke (`--help`, `--build-info`), isolated ephemeral canary
    probes (`/healthz`, `/readyz`, `/api/state`, `/api/models`, `/`), optional
    staging canary probes, and fail-closed active-turn checks before swap.
4.  **Backward-Compatible Store Windows (`N-1`)**: Forward schema migrations
    take an automatic `VACUUM INTO` pre-migration snapshot and keep schema
    changes additive for at least one release/LKG cycle so rolling back to
    `.lkg` or `.lkg.prev` never fails to boot.
5.  **Clean Personal Branch Layering**: Personal extensions prefer Ring 2/3a
    seams (`SKILL.md`, `[[tools]]`, `ViewSpec`, `<imp-frame>` / `/api/frame`,
    out-of-process `plugin.toml`) first and carry Rust/UI patches on personal
    branches atop
    clean upstream releases rather than mutating shared `deployed` trees.

--------------------------------------------------------------------------------

## 2. Tier Isolation Matrix

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Dimension | `dev` (Personal Sandbox) | `daily driver` (Personal LKG) | `deployed` (Shared Live) |
|---|---|---|---|
| **Source / VCS** | Git worktree on feature branch (`imp-dev/<topic>`) | Personal integration branch rebased atop upstream tags/HEAD | Clean upstream release tag or verified main HEAD |
| **Binaries & Assets** | Worktree `target/` or `$XDG_STATE_HOME/impromptu/tiers/dev/bin/` | `$XDG_STATE_HOME/impromptu/tiers/daily/bin/` + `.lkg/` + `.lkg.prev/` (or `~/.cargo/bin`) | Shared release `bin/` + `.lkg/` + `.lkg.prev/` + staged frontend assets |
| **Config & Overlays** | Base `config.toml` + `tiers/dev.toml` overlay + worktree Ring 3b (`trust.json`) | `$XDG_CONFIG_HOME/impromptu/config.toml` + `tiers/daily.toml` + Ring 3a `skills/`/`packages/`/`clients/web/` | Distribution Ring 1 `BundleCatalog` + service config (zero personal Ring 3a leaks) |
| **`Store`, `Tape` & Telemetry** | Ephemeral temp DB, `:memory:`, or `VACUUM INTO` scrubbed clone of `daily` | Durable personal `store.db` + `traces.db` + `telemetry.jsonl` + pre-promote snapshots | Durable shared `store.db` + `traces.db`; staging canary uses scrubbed `VACUUM INTO` snapshot |
| **Sockets & Locks** | Isolated `<dev-store>.sock`/`.pid`/`.lock` + `.ui.json` (never live paths) | Isolated `<daily-store>.sock`/`.pid`/`.lock` + `head_sync.lock` | Isolated `<prod-store>.sock`/`.pid`/`.lock` + release sync lock |
| **Ports & Supervision** | Dynamic/sandbox port (e.g. `:7702+` or ephemeral `:0`), foreground/hot-reload | Personal daemon/unit (e.g. `:7700`) with `wait-ready --rollback-on-fail` | Staging canary (`:7701`) + shared live (`:7700`) with `ExecStartPost` rollback |
| **Iteration & Promotion** | `--hot-reload` / `[dev].rebuild_cmd` + `doctor.sh --strict` + tests | `imp upgrade` / `imp tier promote dev daily` (canary-gated swap) | Upstream CI + staging canary + busy-agent defer + atomic promote |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 3. Promotion, Canary & Two-Level Rollback Lifecycle

### Promotion Pipeline (`UpdateDetector -> Updater -> Autoreloader`)

The OSS pipeline in `packages/services/src/auto_update.rs`
(`UpdateDetector -> Updater -> Autoreloader` via `AutoUpdateRunner`) already
defines the core three-stage abstraction. Extending it with the `.lkg/` +
`.lkg.prev/` manifest and multi-gate canary model proven in downstream deploy
tooling gives every OSS tier identical protection:

```text
  1. Pre-Flight & Build (tier = dev / candidate)
     ├─ Validate paired arguments (e.g. assets source + destination) early
     ├─ Run local verifiers (`doctor.sh --strict`, unit/UI tests, `plugin check --live`)
     └─ Check candidate executable headers + isolated `--help` / `--build-info` smoke

  2. Ephemeral + Staging Canary Gates (before live mutation)
     ├─ Boot candidate against an isolated `--no-auth` ephemeral store & port
     ├─ Probe `/healthz`, `/readyz` (`store_ok = true`), `/api/state`, `/api/models`, `/`
     └─ If a staging/demo canary unit is active, verify its `/readyz` & UI probes

  3. Mid-Turn Busy Check & Pre-Swap Preservation
     ├─ Query live `/api/state` with bearer auth (fail CLOSED on `401`/`403`;
     │  treat transport-down as idle only when UI is stopped)
     ├─ Defer promotion if any agent is mid-turn (unless `--force`)
     └─ Preserve live binaries + assets into `.lkg/` if `.lkg/manifest.json` is
        missing/unverified (never clobbering an already-verified `.lkg`)

  4. Atomic Swap, Rolling Restart & Verification
     ├─ Atomically swap staged binaries + staged asset directories (`*.prev` backup)
     ├─ Trigger rolling restart / systemd restart / `exec` and wait for fresh
     │  `boot_id` on `/readyz` + `/api/state` + `/api/models` + `/`
     ├─ ON PASS: rotate differing verified `.lkg/` -> `.lkg.prev/` and commit
     │  the new SHA-256-verified `.lkg/manifest.json`
     └─ ON FAIL: `auto_rollback` restores `.lkg/` (falling back to `*.prev` if
        `.lkg/` fails SHA-256 verification), restarts, and verifies health
```

### Two-Level Rollback Contract

A single backup (`*.prev`) breaks down in two real scenarios: (1) a candidate
passes boot probes but exhibits a runtime or agent-turn bug minutes later, and
(2) a user runs rollback twice. Maintaining **two** SHA-256-verified snapshots
solves both:

1.  **Automatic Boot/Probe Rollback (`.lkg/` -> live)**:
    -   Triggered immediately if post-swap probes fail or via supervisor
        `ExecStartPost` (`wait-ready --rollback-on-fail`).
    -   Restores `.lkg/` (which still holds `v1`, since `v2` is not committed to
        `.lkg/` until probes pass) or falls back to `*.prev` if `.lkg/` is
        corrupt or missing.
2.  **Manual One-Command Rollback (`imp upgrade --rollback` / `.lkg.prev/`)**:
    -   Even after `v2` passes initial boot probes and commits to `.lkg/` (while
        rotating `v1` into `.lkg.prev/`), running manual rollback detects that
        live binary SHA-256 hashes match `.lkg/` and restores `.lkg.prev/`
        (`v1`), then promotes `.lkg.prev/` -> `.lkg/` when restoring the full
        set.
    -   Running rollback a second time is idempotent and stays safely pinned on
        `v1`.

--------------------------------------------------------------------------------

## 4. Branching, Config Overlays & Store Compatibility

### A. Carrying Personal Branches Cleanly Atop Upstream

Users improve Impromptu at two distinct layers:

-   **Zero-fork extensions (preferred first)**: Ring 2/3a declarative skills
    (`SKILL.md`), `[[tools]]`, `ViewSpec` / `<imp-frame>` UI panes, custom
    `.tmux` windows, and external `plugin.toml` binaries under
    `$XDG_CONFIG_HOME/impromptu/` (`skills/hacking-impromptu/SKILL.md`). These
    survive upstream `deployed` upgrades automatically with zero merge
    conflicts.
-   **Personal source branches (`dev` -> `daily driver`)**: When modifying
    `packages/*`, `clients/web/`, or `imp/`, users develop on feature branches in
    an isolated git worktree (`dev`), merge into a personal integration branch
    (`daily`), and rebase `daily` onto upstream tags/commits
    (`git rebase --onto upstream/main`). Shared `deployed` builds remain
    strictly pinned to upstream `main` or release tags.

### B. Config, Skills & Plugin Overlays (Extending `concentric-trust-rings.md`)

`specs/concentric-trust-rings.md` defines a single `HostAssembly::resolve` root
across Ring 0–3. Adding a `TierProfile` (`Dev | Daily | Deployed`) keeps Ring 0
and Ring 1 free of tier hacks while enforcing strict isolation:

-   **Layered Config Resolution (`Ring 3a`)**:
    -   Base operator config: `$XDG_CONFIG_HOME/impromptu/config.toml`
    -   Optional sparse tier overlay:
        `$XDG_CONFIG_HOME/impromptu/tiers/<tier>.toml` (e.g. `dev.toml` sets
        `ui.port`, `dev.enabled = true`, `dev.rebuild_cmd`, and disables
        `[upgrade].auto_apply` so upstream sync never overwrites a `dev` sandbox
        mid-hack).
    -   CLI/env override precedence: `--config` / `--state` / `--ui-port` /
        `IMP_TIER` > `tiers/<tier>.toml` > `config.toml` > tier-scoped defaults.
-   **Tier-Scoped State & Fail-Closed Collision Guard**:
    -   Default `IMP_STATE_DIR` and `store.path` derive from the active tier
        (`$XDG_STATE_HOME/impromptu/tiers/<tier>/store.db`) unless explicitly
        pinned (keeping legacy `~/.local/state/impromptu/store.db` seamlessly
        mapped for `daily` upgrades).
    -   Before `dev` starts a `Store` daemon or HTTP UI server, resolve
        canonical `store.path`, `<store>.sock`, `<store>.ui.json`, and
        `ui.port`. Fail closed if any of those match a live lock/PID/port owned
        by `daily` or `deployed`.
-   **Worktree Trust (`Ring 3b`)**:
    -   In `dev`, loading skills/plugins/UI assets from the active worktree
        requires explicit `trust.json` operator trust for executable
        hooks/tools/`mode = "module"` widgets; untrusted repos clamp to
        `DoorClass::Read`.
    -   In `daily driver`, `HostAssembly` resolves personal `Ring 3a` skills,
        plugins, and layouts cleanly on top of the `daily` `Ring 1`
        `BundleCatalog`.

### C. Store State, Snapshotting & Schema Migration Safety

-   **No Cross-Tier Shared Writes**:
    -   `dev` never opens the `daily` or `deployed` `store.db` read-write. When
        realistic scale is needed (matching `flywheel.md` Pillar 2), a `dev`
        bootstrap command opens `daily`'s `store.db` strictly
        `SQLITE_OPEN_READ_ONLY`, materializes a consistent copy via SQLite
        `VACUUM INTO` into `tiers/dev/store.db`, and scrubs auth tokens/secrets.
    -   `traces.db` (`core/src/config.rs::traces_db_path_for_store`) and
        plugin-owned SQLite DBs/blob dirs automatically follow the active tier's
        `store.path` parent directory so trace and blob writes stay isolated.
-   **`N-1` Additive Schema Compatibility Window**:
    -   Record `schema_version` inside `store_meta` (alongside `after_cursor` in
        `state/store/src/sqlite.rs`), and apply the same per-DB
        `schema_version` tracking to plugin-owned sibling SQLite DBs
        (`traces.db`, telemetry, and catalog DBs under `store.path`'s parent
        directory).
    -   **Pre-migration snapshot**: Before executing any schema version bump on
        `daily` or `deployed`, run `VACUUM INTO` to write `<db>.pre-v<N>.bak`
        for `store.db` and affected sibling DBs (keeping bounded retention).
    -   **Additive-only window**: Changes shipped across adjacent releases
        (`N-1` -> `N`) add new tables or
        `ALTER TABLE ... ADD COLUMN ... DEFAULT ...` and tolerate unknown
        columns/metadata rather than dropping or renaming columns in the same
        cycle. Dropping deprecated schema objects waits for `N+1` after `N` is
        established in `.lkg.prev/`. Consequently, an `.lkg` or `.lkg.prev`
        binary rollback boots cleanly against every live tier DB without
        corrupting state.

--------------------------------------------------------------------------------

## 5. Alignment with Existing RFCs & Downstream Deploy Tooling

-   **`specs/flywheel.md`**:
    -   Pillar 1 (isolated demo server) and Pillar 2 (`SQLITE_OPEN_READ_ONLY` +
        `VACUUM INTO` scrubbed store snapshots) map directly onto the `deployed`
        staging canary and `dev` store-cloning workflow.
    -   The same `[dev]` / canary lock serialization prevents
        `[dev].rebuild_cmd` or `imp upgrade` from racing active audits or
        mid-turn agents.
-   **`specs/concentric-trust-rings.md`**:
    -   `TierProfile` plugs cleanly into `HostAssembly::resolve` at the Ring 0 /
        Ring 3a boundary without adding tier conditionals to `core/` or
        capability plugins.
    -   Ring 1 crates stay 100% free of hardcoded user home directories; tier
        roots flow strictly inward via `AssemblyPlan` / `HostContext`.
-   **OSS Generalization of Downstream Deploy Guards**:
    -   The verified `.lkg/` + `.lkg.prev/` manifest, pre-swap executable/smoke
        validation, ephemeral canary HTTP probe, fail-closed auth-aware busy
        check, and `wait-ready --rollback-on-fail` lifecycle belong in OSS
        `packages/services/src/auto_update*.rs` and `imp upgrade`, so downstream
        distribution tools become thin adapters supplying only build commands
        and service-manager restart hooks.

--------------------------------------------------------------------------------

## 6. Tradeoffs & Open Design Decisions for Owner

1.  **Tier Workspace & CLI Ergonomics (`imp tier` vs. Manual Profiles)**:
    -   *Option A (Managed `imp tier`, recommended)*: Add a thin tier subcommand
        (`imp tier {status, dev, promote, rollback, snapshot}`) in `imp/` +
        `packages/services/` that manages `tiers/<tier>` roots, git worktrees,
        `VACUUM INTO` scrubbed `dev` clones, and `.lkg`/`.lkg.prev` promotion.
    -   *Option B (Env + Manual Flags Only)*: Rely solely on `--config`,
        `--state`, `--ui-port`, and `IMP_STATE_DIR` with documented shell
        recipes (zero CLI scaffolding, higher risk of user port/store mistakes).
2.  **Where `.lkg`/`.lkg.prev` & Canary Gating Lives**:
    -   *Option A (OSS-First in `packages/services/auto_update`, recommended)*:
        Generalize SHA-256 `.lkg`/`.lkg.prev` manifests, candidate smoke,
        ephemeral canary probing, and two-level rollback inside OSS
        `impromptu_services::auto_update` and `imp upgrade`, shrinking
        downstream deployers to thin `UpdateDetector` / `Updater` /
        `Autoreloader` adapters.
    -   *Option B (Downstream Only)*: Keep `.lkg` and canary logic out of OSS
        `imp upgrade` (`PrecompiledBinary` stays `*.prev`-only), leaving OSS
        users without built-in anti-brick protection.
3.  **Tier Config Layering (`tiers/<tier>.toml` Overlay vs. Standalone Files)**:
    -   *Option A (Sparse Overlay, recommended)*: Merge `tiers/<tier>.toml` on
        top of `$XDG_CONFIG_HOME/impromptu/config.toml` at load time so model
        keys, roles, and personal skills stay shared while ports, state paths,
        and `[dev]`/`[upgrade]` settings vary safely per tier.
    -   *Option B (Standalone Config per Tier)*: Separate `config.toml` per tier
        (maximum isolation, but forces users to duplicate provider keys and
        skill/tool lists across tiers).
4.  **Store Migration & Rollback Safety Window**:
    -   *Option A (`N-1` Additive Window + Pre-Migration `VACUUM INTO`,
        recommended)*: Enforce additive-only schema evolution across adjacent
        versions plus automatic `store.db.pre-v<N>.bak` snapshots before schema
        bumps; enables zero-brick `.lkg`/`.lkg.prev` rollbacks without manual DB
        restores.
    -   *Option B (Forward-Only + Manual Restore)*: Allow destructive schema
        migrations immediately and require restoring `store.db` alongside binary
        rollback (loses writes accumulated after promotion).
5.  **UI `[dev]` Rebuild & Tier Visibility (`clients/web/`)**:
    -   *Option A (Tier Pill + Guarded `[dev]`, recommended)*: Surface an
        unambiguous `DEV` / `DAILY` / `DEPLOYED` tier badge in the UI header and
        Command Palette (`specs/blocks.md` Product Bar), and gate
        `[dev].rebuild_cmd` so 1-click rebuilds target `dev` (or a staged
        candidate) rather than overwriting a live `deployed` install in place.
    -   *Option B (Config-Only `[dev]`)*: Keep `[dev].rebuild_cmd` generic with
        no UI tier indicator or guardrails.

--------------------------------------------------------------------------------

## 7. Concrete Follow-Up Implementation Slices (Post-Sign-Off)

Each slice is scoped to disjoint crate boundaries and can execute independently
after owner sign-off:

1.  **Slice 1 — OSS `.lkg` / `.lkg.prev` & Ephemeral Canary
    (`packages/services/`, `imp/src/cli/upgrade.rs`)**:
    -   Promote SHA-256-verified `.lkg/` + `.lkg.prev/` manifest management,
        pre-swap candidate validation (`--help`/`--build-info`), ephemeral
        canary probes (`/healthz`, `/readyz`, `/api/state`, `/api/models`, `/`),
        fail-closed auth-aware busy checks, and `wait-ready --rollback-on-fail`
        into `impromptu_services::auto_update` and `imp upgrade`.
    -   Shrink downstream deploy wrappers to thin adapters calling the shared
        OSS pipeline.
2.  **Slice 2 — `TierProfile` Overlay & Collision Guard (`core/src/config.rs`,
    `imp/src/wiring.rs`, `state/store/`)**:
    -   Add `TierProfile` (`Dev | Daily | Deployed`), `tiers/<tier>.toml` sparse
        overlay loading, and fail-closed startup validation rejecting
        overlapping `store.path`, `<store>.sock`, or `ui.port` across active
        tiers.
    -   Add a reusable `SQLITE_OPEN_READ_ONLY` + `VACUUM INTO` snapshot/scrub
        helper (shared with `flywheel.md` Pillar 2).
3.  **Slice 3 — Store Schema Versioning & Pre-Migration Snapshots
    (`state/store/`, `packages/tape/`)**:
    -   Add `schema_version` tracking in `store_meta` (and `traces.db`), take
        automatic pre-migration `VACUUM INTO` backups before version bumps, and
        add a regression test verifying an `N-1` binary boots cleanly against an
        `N` schema.
4.  **Slice 4 — `imp tier` CLI & UI Tier Badge (`imp/src/cli/`, `clients/web/`)**:
    -   Implement `imp tier {status, dev, promote, rollback, snapshot}`
        (worktree branch helper + `dev` sandbox launcher + canary-gated
        `dev -> daily` promotion) and render the active tier pill (`DEV` /
        `DAILY` / `DEPLOYED`) + `[dev]` target guard in `impromptu-ui`.
5.  **Slice 5 — Verifier Invariants & User Docs (`tools/verify/doctor.sh`,
    `skills/hacking-impromptu/SKILL.md`, `specs/README.md`)**:
    -   Add structural checks verifying tier defaults never leak hardcoded home
        paths or collide with live store paths, and document the `dev` ->
        `daily driver` -> `deployed` workflow in `skills/hacking-impromptu/`.
