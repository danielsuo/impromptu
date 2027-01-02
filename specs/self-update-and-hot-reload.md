---
title: Unified UI, Package, and All-Process Hot Reload & Self-Update
status: active
summary: Unified update detection, opt-in prompts with defer-to-Settings, single-command supervision, zero-config bootstrap, isolated LKG self-rebuild, and durable-turn pause/stop/restart/rehydrate across UI, packages, and server processes.
updated: 2026-12-30
---

# Unified UI, Package, and All-Process Hot Reload & Self-Update

Implementation-ready engineering specification for unified update detection,
opt-in user prompting with persistent defer-to-Settings actionability,
single-command local supervision (`imp` / `imp up`), zero-config first-run
bootstrap, isolated self-rebuild/artifact staging, and crash-safe
**Pause -> Stop -> Atomic Swap -> Restart -> Rehydrate -> Rollback** across
Impromptu's decoupled triad (`imp state`, `imp ui`,
`imp agent`) and out-of-process package children.

**Status:** Active (`imp up` triad supervision, clean `(re)start`,
`imp/src/supervise/`, LKG slots, and `imp upgrade` are landed; anchored to
`packages/services/src/auto_update*.rs`,
`packages/workbench/ui/{shell,versions,provider_onboarding}.ts`,
`packages/turn/src/durable_journal.rs`,
`agent/src/{command_loop,queued_inputs}.rs`,
`imp/src/{supervise,host_commands,ui_static,store_server}.rs`,
`imp/src/cli/{mod,lifecycle,setup,upgrade}.rs`, and `clients/mobile/src/ui_bundle.ts`;
references below to pre-cutover `clients/web/src/{hot_reload,upgrade,api_ops,server}.rs`
are historical). Remaining unshipped items are marked `[planned]`.

**Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` follow RFC 2119.
Terminology follows the current `HEAD` layout (`core/`, `imp/`, `clients/web/`,
`skills/`, `packages/`) and 10-command CLI (`imp {up,down,status,upgrade}`,
`imp {state,ui,agent}`, `imp {pair,secret,pkg}`).

Pair with [`service-topology.md`](./service-topology.md),
[`multiplayer-and-durable-turns.md`](./multiplayer-and-durable-turns.md),
[`self-hosting-tiers.md`](./self-hosting-tiers.md),
[`multi-user.md`](./multi-user.md), [`mobile-native.md`](./mobile-native.md),
[`offline.md`](./offline.md), [`plugin-setup.md`](./plugin-setup.md),
[`tailscale.md`](./tailscale.md), and [`visual-style.md`](./visual-style.md).

--------------------------------------------------------------------------------

## 1. Executive Summary & Architectural Gaps at `HEAD`

Today Impromptu already possesses strong building blocks for updates and hot
reload, yet four structural gaps prevent a seamless end-to-end user experience:

1.  **UI updates and server/package updates are disconnected:**
    `createHotReloadController` (`packages/workbench/ui/shell.ts`) prompts with
    a
    floating `"Update available"` toast on `ui_build_id` / Service Worker
    changes, while server updates live silently inside `Settings -> Versions &
    Updates` (`packages/workbench/ui/versions.ts`) behind `GET /api/version`
    without a unified opt-in prompt, invasiveness label, or server apply button.
2.  **Legacy monolithic `clients/web/src/upgrade.rs` vs. decoupled Option B triad:**
    `clients/web/src/api_ops.rs` (`POST /api/upgrade`, `POST /api/restart`,
    `POST /api/update/check`) assumes a single-process `impromptu-ui` binary
    that owns `AgentServices` and host filesystem access. Under Option B
    (`imp/src/ui_static.rs`), `imp ui` is a stateless static bundle host, while
    `imp/src/host_commands.rs` routes `upgrade.status` / `upgrade.plan` /
    `upgrade.apply` through `imp agent` (`DoorClass::OneWay` with verified
    human `approval_ref`). Notice also a live `HEAD` mismatch:
    `packages/workbench/ui/versions.ts:458` dispatches `op: 'upgrade.check'`
    whereas `imp/src/host_commands.rs:76` registers `upgrade.status`.
3.  **Busy-agent deferral instead of pause -> checkpoint -> rehydrate:**
    `AutoUpdateRunner` (`packages/services/src/auto_update.rs`) checks
    `probe_busy_live_agents` (`auto_update_ops.rs`) and merely aborts/defers
    whenever any agent is active, rather than draining new starts, parking
    in-flight turns onto `goal-1481`'s `turn_checkpoint:<turn_id>` journal,
    atomically swapping a multi-process slot, and resuming every process on new
    binaries.
4.  **Manual multi-process startup and hand-written `config.toml` friction:**
    Running `imp state --http`, `imp ui`, and `imp agent` separately -- or
    writing `config.toml` before first launch -- creates needless onboarding
    friction on a personal machine.

### Core Goals

1.  **Zero-Config First Run & Single-Command Supervision (`imp` / `imp up`):**
    One command initializes default state, detects local provider credentials,
    launches and supervises `state -> ui -> agent` (+ package children), and
    guides first-run setup in three quick Web UI steps.
2.  **Three-Tier Unified Update Classification & Detection:** Detect updates in
    both **source-checkout mode** (`git`/local tree) and **release-artifact
    mode** (`GitHub Release` + signed OTA UI bundle + `imp pkg install`),
    classified into **Tier 1 (Seamless UI Reload)**, **Tier 2 (Package Slot
    Reload)**, and **Tier 3 (Invasive Server / Triad Restart)**.
3.  **One Opt-In UX + Persistent Defer-to-Settings:** Surface UI, Package, and
    Server updates through the same non-blocking notification UX, clearly
    warning that server updates pause and restart processes, and preserve every
    deferred update in **`Settings -> Updates`** until applied.
4.  **Isolated Staging + Crash-Safe Pause/Swap/Rehydrate/Rollback:** Build or
    fetch candidates into `slots/staging-<run_id>/` with zero impact on live
    traffic; on `Owner` opt-in, drain -> checkpoint active turns -> stop
    `packages -> agent -> ui -> state` -> atomically flip `slots/current`
    (keeping `slots/lkg` + `slots/lkg.prev`) -> restart `state -> ui -> agent`
    -> rehydrate turns/SSE -> auto-roll back to `slots/lkg` on `/readyz` or
    early-soak failure.

### Non-Goals & Guardrails

-   **`imp state` remains strictly passive (`INV-TOPO-01`):**
    `imp state` MUST NOT spawn processes, invoke `cargo build`, or supervise
    workers. Process orchestration lives strictly in `imp` / `imp up`
    (`imp/src/supervise.rs`), `systemd`/`launchd`, and `imp agent`'s
    host-command boundary (`upgrade.*`).
-   **`imp ui` never holds Store/DB credentials or build authority:** Static
    `imp ui` serves assets and optional blind `/stores/<id>/*` pass-through
    only (`service-topology.md`).
-   **Never mutate running binaries in place:** Live executables MUST NEVER be
    overwritten while running; staging occurs in an isolated slot directory and
    activates strictly via atomic symlink flip (`rename(2)`).
-   **No blocking native browser modals or raw `<dialog>`/`<select>`:** All UI
    prompts and `OneWay` confirmations MUST reuse `@imp/components` (`ImpToast`,
    `<imp-confirm-gate>`, `<imp-badge>`, `<imp-button>`, `<imp-callout>` per
    [`visual-style.md`](./visual-style.md)).
-   **No non-Owner server restarts:** `Member`, `Guest`, and remote `agent:*`
    principals MUST NEVER trigger Tier 2/Tier 3 server/package updates.

--------------------------------------------------------------------------------

## 2. Single-Command Supervision & Zero-Config First-Run Bootstrap

### 2.1 Built-In Triad Supervisor (`imp up` + `imp up --service`)

Users MUST NOT have to start three terminal windows or wire ports/tokens by
hand to run Impromptu locally:

-   **Single-command hardcoded quick-start (`imp up`, clean `(re)start`):**
    Running `imp up` executes a **deliberately simple, hardcoded
    quick-start supervisor** (`imp/src/supervise.rs`, strictly external to
    `imp state`) with **zero fleet-config DSL**, cleanly restarting an
    already-running instance. It always launches the exact three-process
    personal stack (`state`, **one live `lead` agent speaking
    `packages/swarm`**, and `ui`):
    1.  **Idempotent bootstrap:** Ensures `$XDG_CONFIG_HOME/impromptu/` and
        `$XDG_STATE_HOME/impromptu/{slots,run,backups}/` exist without
        overwriting any existing `config.toml` or `store.db` (auto-configured
        on first run; `imp/src/cli/setup.rs`, or `imp up --setup`).
    2.  **Slot resolution:** Resolves `$XDG_STATE_HOME/impromptu/slots/current`
        (if initialized via self-update/installer) or the running executable
        path as the active binary root.
    3.  **Zero-friction port & IPC token wiring:** Binds `imp ui` to
        `127.0.0.1:7700` (configurable via `--port` or `[ui].port`), binds
        `imp state --http` on `127.0.0.1:0` (or configured `[store].http`),
        auto-generates ephemeral/persisted `0600` Bearer credentials under
        `$XDG_RUNTIME_DIR/impromptu/` (or `$XDG_STATE_HOME/impromptu/run/`), and
        opens a local supervisor control socket
        (`$XDG_STATE_HOME/impromptu/run/supervise.sock`, `0600` +
        `SO_PEERCRED`/`LOCAL_PEERCRED` same-UID verification) passed to the
        `lead` agent via `IMP_UPGRADE_SUPERVISOR_SOCK` (never secrets in
        `argv`).
    4.  **Dependency-ordered spawn & health gate:** Starts
        `imp state --http` -> waits for `GET /readyz == 200` -> starts
        `imp ui --proxy-store ...` -> waits for `GET /readyz == 200` -> starts
        **one `imp agent` (`lead` speaking `packages/swarm`)** and opens the
        Web UI URL (or prints the loopback/Tailscale URL). Additional worker
        agents or custom fleets stay outside `imp up` (spawned dynamically by
        `packages/swarm` / `packages/imp` or explicit process invocations).
    5.  **Unified CLI surface (`Lifecycle:`):** Exposes
        `imp upgrade [--check | --rollback | --status | --version <TAG> |
        --force | --dry-run]` (`imp/src/cli/upgrade.rs`),
        `imp up [--setup | --service | --tailscale | --pair]`,
        `imp down [--uninstall-service|--tailscale-off]`, and
        `imp status [--check|--strict]` rather than parallel top-level setup or
        service verbs.
-   **Always-on OS service (`imp up --service`):** Generates a user
    `systemd --user` unit (`impromptu.service`) or macOS `launchd` plist
    (`dev.impromptu.server`) whose `ExecStart` / `ProgramArguments` invokes the
    same supervisor entrypoint (`<slots>/current/bin/imp up --supervised`) so
    background daemon and foreground CLI share one upgrade/restart state
    machine.

### 2.2 Zero-Config Bootstrap & 3-Step Guided Web UI Onboarding

First-run startup MUST succeed with **zero hand-authored `config.toml`**:

1.  **Zero-config defaults (`imp/src/default_config.rs`):** When no
    `config.toml` exists, Impromptu boots directly with:
    -   SQLite `Store` at `$XDG_STATE_HOME/impromptu/store.db` seeded with
        default schemas, RBAC policies, and `packages/swarm` (`store_seed.rs`).
    -   Loopback-only `127.0.0.1:7700`, `[ui].hot_reload = true`,
        `[upgrade].enabled = true` (`auto_apply = false`, source-checkout
        detector if inside a git repo else GitHub Release detector), and an
        auto-minted local `Owner` session cookie/token for loopback browser
        boot.
2.  **Minimal 3-Step Guided Web UI Onboarding (`[planned]` extension to
    `packages/workbench/ui/provider_onboarding.ts`):** On first visit when zero
    model providers are configured, the Web UI opens a compact 3-step onboarding
    sheet (all steps skippable once one provider is ready):
    -   **Step 1 — Model Provider (Auto-Detect or 1-Key Paste):** Queries
        `GET /api/plugins/setup` (`provider_onboarding.ts`) to automatically
        surface any detected env vars (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`,
        `GEMINI_API_KEY`) or logged-in local CLIs (`claude`, `codex`,
        `gemini`), or accepts a single pasted API key stored directly in the OS
        keychain / `0600` AEAD vault (`imp/src/cli/secret.rs`) and verified
        live.
    -   **Step 2 — Workspace Ready:** Confirms local Store + default `swarm`
        package are active (no exposed TOML knobs).
    -   **Step 3 — Mobile & Remote Access (Optional):** Auto-detects whether
        `tailscale` is installed and logged in (`setup_tailscale.rs`); offers
        1-click private HTTPS Tailscale Serve enablement + live QR code (`imp
        pair`) or `"Skip - Start Chatting"`.

### 2.3 Optional `packages/imp` Agent-Callable Package (`[planned]`)

Rather than baking process-spawning privileges into every agent by default,
`imp` MAY also ship an **optional** `packages/imp` package exposing typed
`[[slots.tools]]` governed by the active `Protocol`, `DoorClass`, and
`policy:rbac`:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tool (`packages/imp`) | `DoorClass` | Capability & Scope |
|---|---|---|
| `imp.status` / `imp.ps`, `imp.update_check`, `imp.pkg_list` | `read` | Inspect active triad/preview processes, `UpdateCatalogSnapshot`, and installed packages (`0` host mutation). |
| `imp.start_state`, `imp.start_ui`, `imp.start_agent`, `imp.stop` | `two_way` | Start/stop **isolated preview/sandbox** `state`/`ui`/`agent` processes strictly on non-primary ephemeral ports & isolated data dirs (tracked by `owner_principal` + bounded TTL so previews can NEVER bind or clobber the primary live triad!). |
| `imp.update_stage` | `two_way` | Build/stage candidate update slots (`Owner` or trusted local protocol only so shared-store guests/members cannot trigger unapproved CPU/disk-heavy rebuilds). |
| `imp.restart`, `imp.update_apply`, `imp.pkg_install`, `imp.pkg_uninstall` | `one_way` | Mutate or restart the **primary live triad** or install/remove packages; strictly gated to `Owner` (`human:<owner>`) + `<imp-confirm-gate>` (`approval_ref` + `params_sha256`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Because `packages/imp` is an ordinary optional package, protocols decide
which agents may spin up isolated `state`/`ui`/`agent` instances (e.g., testing
a candidate build or sub-swarm sandbox), and shared or locked-down hosts can
disable or omit `packages/imp` completely without impacting core `imp` runtime
safety.

--------------------------------------------------------------------------------

## 3. Three-Tier Update Taxonomy & Dual-Mode Detection

### 3.1 Three Invasiveness Tiers

Every detected update is classified into exactly one primary invasiveness tier
(if a batch includes multiple components, the UI presents the **highest**
invasiveness tier required or allows applying lower-tier updates independently):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tier | Component Scope | User Disruption | Mechanism | Auth Required |
|---|---|---|---|---|
| **Tier 1: Seamless UI Reload** | CSS-only (`cssOnly`), Web UI JS/HTML/SW (`ui_build_id`), or iOS Zone B signed OTA bundle (`ui-bundle-manifest.json`) | **None / Minimal:** CSS swaps in-place (`0 ms`); JS/HTML reloads tab while preserving route, scroll, and unsent composer drafts; zero agent pause. | `createHotReloadController` (`shell.ts`), SW precache swap, `clients/mobile/src/ui_bundle.ts` | Any signed-in UI client (asset reload is client-local) |
| **Tier 2: Package Slot Reload** | `imp.view@1` (`*.view.json`), `skills/` (`SKILL.md`), or out-of-process `package` child (`tool`, `protocol`, `agent` slot) | **Scoped:** Live views/skills patch via Store CAS (`0` restart); subprocess child drains in-flight calls and restarts **only** that child PID; `imp state` & `imp ui` stay up. | `PluginReloadHandle` (`core/src/plugin/reload.rs`), `imp pkg install` | `Owner` (`DoorClass::OneWay` when `policy_overlay` or binaries change) |
| **Tier 3: Invasive Server / Triad Restart** | `imp` binary (`imp state`, `imp ui`, `imp agent`), compiled-in core/packages, or Store schema migration | **Invasive (Brief Pause):** Builds/stages candidate slot -> pauses new turns -> checkpoints active turns -> stops triad -> swaps `current` symlink -> restarts & rehydrates all processes. | `UpdateCatalog` + `upgrade.apply` (`DoorClass::OneWay`) + `SuperviseRunner` + `StoreTurnJournal` | Strictly `Owner` (`human:<owner>`) + verified `approval_ref` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 3.2 Dual-Mode Update Detection (`SourceCheckout` vs. `ReleaseArtifact`)

`UpdateDetector` (`packages/services/src/auto_update.rs`) runs on a unified
cadence (startup + foreground resume throttled to `>= 60 s` + periodic
background poll `poll_secs`, default `1800 s`, plus local FS watch when
`[ui].hot_reload = true` in source mode):

1.  **Source-Checkout Mode (`mode = "source"`):** Activated automatically when
    Impromptu runs from a source checkout (or `[upgrade.detector] kind = "git"`
    / `"dir_watch"`):
    -   **UI detection (`UiWatchScope` in `clients/web/src/hot_reload.rs`):** Watches
        `clients/web/`, `packages/*/ui/`, and `config.toml`; auto-runs
        `clients/web/scripts/build_frontend.sh` on `.ts`/`.tsx` changes and computes
        `UiBuildFingerprint { ui_build_id, css_build_id, non_css_build_id }`.
    -   **Server detection (`GitRepoDetector` + local tree diff `[planned]`):**
        Compares running `BuildInfo { git_sha, dirty_tree_sha256, build_id }`
        (embedded at compile time via `build.rs` / `set_build_version`) against
        both local workspace `HEAD`/working tree (`cargo` inputs: `core/`,
        `imp/`, `packages/*/src/`, `Cargo.{toml,lock}`) and tracked upstream
        `origin/<branch>` (`git ls-remote`). Distinguishes:
        -   `source_kind: "local_dirty"` (uncommitted Rust edits -> `"Local
            changes ready to rebuild"`),
        -   `source_kind: "local_ahead"` (committed local `HEAD != running
            git_sha` -> `"Rebuild local commit <short>"`),
        -   `source_kind: "remote_behind"` (`origin/<branch> != HEAD` -> `"Sync
            & rebuild <short> (<n> commits)"`).
2.  **Release-Artifact Mode (`mode = "release"`):** Default for binary installs
    via `install.sh` or TestFlight/PWA clients:
    -   **Server binary (`GitHubReleaseDetector`):** Fetches GitHub Releases
        (`ETag` / `If-None-Match` cached) + signed `release-manifest.json`
        (`schema_version = 1`, `server_version`, `min_compatible_schema`,
        per-target `{ url, sha256, bytes }`, `ui_bundle_version`, `key_id`,
        `signature` Ed25519). Compares `parse_canonical_semver` against
        `build_version()`.
    -   **OTA UI Bundle (`ui-bundle-manifest.json`):** Reuses
        `clients/mobile/src/ui_bundle.ts` (`validateUiBundleManifest` +
        `min_app_version` + Ed25519 signature + per-file SHA-256) so
        Web/Desktop/iOS Zone B all share one signed UI bundle contract.
    -   **Packages (`imp pkg check --lock` / `imp pkg install`):** Checks
        installed
        `packages.lock.toml` entries against their configured Git/registry
        sources and surfaces available updates through `PluginVersionRegistry`.

### 3.3 Unified `UpdateCatalogSnapshot` Wire Contract

Reconciling `GET /api/version` (`clients/web/src/asset_pack.rs`), `upgrade.status`
(`imp/src/host_commands.rs` — fixing `versions.ts:458`'s `upgrade.check`
mismatch by aliasing `upgrade.check` -> `upgrade.status` until callers migrate),
and SSE events (`update_available`, `frontend_reload`, `upgrade_log`,
`upgrade_done`, `upgrade_failed`):

```json
{
  "schema_version": 1,
  "checked_at_ms": 1798386720000,
  "mode": "source",
  "read_only": false,
  "highest_tier": "server_restart",
  "active_run": null,
  "ui": {
    "status": "update_available",
    "loaded_build_id": "a1b2c3d4e5f60708",
    "available_build_id": "9988776655443322",
    "css_only": false,
    "staged": true,
    "can_apply": true
  },
  "server": {
    "configured": true,
    "status": "update_available",
    "current_version": "0.4.2",
    "current_rev": "abc1234",
    "available_version": "0.4.3",
    "available_rev": "def5678",
    "source_kind": "remote_behind",
    "channel": "git",
    "summary": "def5678 feat(turn): checkpoint flush on drain",
    "release_url": "https://github.com/danielsuo/impromptu/releases/tag/v0.4.3",
    "invasiveness": "invasive_server_restart",
    "active_turns": 1,
    "can_check": true,
    "can_apply": true,
    "disabled_reason": null
  },
  "packages": [
    {
      "name": "swarm",
      "enabled": true,
      "version": "1.2.0",
      "available_version": "1.3.0",
      "status": "update_available",
      "reload_tier": "package_slot",
      "summary": "Faster thread summary projection"
    }
  ]
}
```

In Option B pure-Store deployments, `imp agent` publishes the sanitized
`UpdateCatalogSnapshot` into a singleton `system_update_status` Store node
(readable by `Owner`/`Member`; actionable mutations `DoorClass::OneWay` gated
to `Owner` only) AND `imp ui` continues supporting `GET /api/version` for
standalone/legacy callers.

--------------------------------------------------------------------------------

## 4. Unified Opt-In Prompt & Defer-to-Settings UX

### 4.1 Reusing the UI Update Notification Mechanism

Both UI updates and Server/Package updates MUST flow through **one** unified
client controller (`createHotReloadController` extended into
`createUnifiedUpdateController` `[planned]` in
`packages/workbench/ui/shell.ts`):

-   **CSS-only (`Tier 1`, `cssOnly == true`):** Swaps `<link>` stylesheets
    silently in place (`0` toast, `0` reload) unless a higher-tier update is
    also pending.
-   **Non-CSS UI Update (`Tier 1`):**
    -   Toast title: `"UI update available"`
    -   Subtitle: `"{cur} -> {next} (instant refresh, chats stay live)"`
    -   Primary action: `"Refresh UI"` -> flushes drafts -> reloads shell/SW.
    -   Secondary/dismiss: `"Later"` (or swipe/close).
-   **Package Update (`Tier 2`):**
    -   Toast title: `"Package update available ({pkg})"`
    -   Subtitle: `"{cur} -> {next} (reloads {pkg} plugin slot)"`
    -   Primary action: `"Update Package"` (`Owner` only; non-owners see
        `"View in Settings"`).
-   **Server / Triad Update (`Tier 3`, alone or combined with UI):**
    -   Toast title: `"Server update available"`
    -   Subtitle:
        `"{cur} -> {next} (invasive: pauses active turns, restarts server)"`
    -   Badge/tone: `warn` / distinct restart indicator (`--imp-accent-warn`)
        clearly differentiating it from a seamless UI refresh.
    -   Primary action (`Owner` only): `"Review & Update"` -> opens
        `<imp-confirm-gate>` (`OneWay` modal) displaying:
        1.  Version / commit summary (`current -> target`, changelog or commit
            list, `release_url` link if HTTPS).
        2.  Live impact summary: current active turns count (e.g., `"1 active
            agent turn will be safely paused, checkpointed, and resumed after
            restart"`).
        3.  Action label: **`Rebuild & Restart Server`** (source mode) or
            **`Update & Restart Server`** (release mode).
    -   Non-Owner clients (`Member`/`Guest`/read-only device): do **not** show a
        destructive apply button; toast is suppressed or displays read-only
        notice `"Server update staged by owner"` when an update is in progress.

### 4.2 Defer-to-Settings Persistence & `Settings -> Updates`

Dismissing or clicking `"Later"` on **any** update toast MUST obey two strict
rules:

1.  **Sticky per-revision dismissal + active topbar indicator:**
    -   Client persists `dismissedUpdateRevision`
        (`"{ui_id}|{server_rev}|{pkg_hash}"`) via `ctx.state.local('session',
        ...)` (Workbench's typed session storage helper, plus optional per-user
        Store preference so multiple tabs do not re-toast the exact same
        revision).
    -   The **topbar update indicator dot/pill** remains subtly visible with a
        badge count (`totalUpdates`); clicking it opens **`Settings ->
        Updates`** (`#settings?section=versions` / `updates`).
    -   Only a **newer** `ui_build_id` or `server.available_rev` clears the
        dismissal and prompts again.
2.  **Persistent Actionability in `Settings -> Updates`
    (`packages/workbench/ui/versions.ts`):**
    Even when dismissed, **both** pending UI and pending Server/Package updates
    remain persistently visible and one-click actionable inside `Settings ->
    Updates`:
    -   **Header:** `"Last checked: <relative time>"` + **`Check for updates`**
        button (`POST /api/update/check` or `upgrade.status { probe: true }`).
    -   **Server / Runtime Row:**
        -   Shows `serverVersion` (`rev`), `availableVersion` (`rev`), channel
            pill (`Git Source` / `GitHub Release`), commit/changelog summary,
            and `"Restarts server"` invasiveness tag.
        -   When `Owner` & `server.can_apply`: renders explicit
            **`Rebuild & Restart`** (or **`Update & Restart`**) button gated by
            `<imp-confirm-gate>`.
        -   When an update is running: replaces button with live phase stepper
            (`Building/Staging -> Draining -> Restarting -> Rehydrating`) +
            collapsible redacted live log tail (`upgrade_log` stream).
        -   When a prior attempt failed or rolled back: shows inline error
            callout (`tone="danger"`) with redacted failure reason and
            **`Retry`** / **`View Logs`**.
    -   **UI Client Row:**
        -   Shows loaded `ui_build_id` -> candidate `ui_build_id` (plus SW /
            iOS OTA warm badge) and explicit **`Update UI`** / **`Reload UI`**
            button whenever UI drift exists — even if a Server update is also
            deferred!
    -   **Packages Section:**
        -   Lists enabled packages with reload tier (`Live View`,
            `Slot Restart`, `Core Rebuild`), version diff, release notes link,
            and per-package **`Update`** button (`Owner` only).

--------------------------------------------------------------------------------

## 5. Server Self-Rebuild & Isolated Atomic LKG Staging

### 5.1 Slot Directory Layout

All self-managed installations store immutable binary + UI asset slots under
`$XDG_STATE_HOME/impromptu/slots/` (same filesystem so `rename(2)` is atomic):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Path under `$XDG_STATE_HOME/impromptu/` | Purpose | Mutability |
|---|---|---|
| `slots/current` | Symlink to active verified slot (`slots/<slot_id>/`) | Atomic `rename(2)` on swap/rollback |
| `slots/lkg` | Symlink to last-known-good verified slot | Rotated atomically on promotion; never deleted on rollback |
| `slots/lkg.prev` | Symlink to `N-2` fallback slot | Rotated atomically on promotion |
| `slots/<slot_id>/bin/imp` | `0755` self-contained `imp` binary for that slot | Immutable once verified |
| `slots/<slot_id>/ui/` | Built static frontend assets + manifest | Immutable once verified |
| `slots/<slot_id>/slot-manifest.json` | Per-file SHA-256s, `git_sha`, `version`, `schema_version` | Immutable once verified |
| `slots/staging-<run_id>/` | Isolated build/fetch scratch slot (never mounted live) | Deleted on failure or orphaned boot |
| `run/supervise.sock` | `0600` supervisor IPC socket | Active runtime only |
| `run/head_sync.lock` | Advisory `flock` serializing concurrent builds/swaps | Active update only |
| `run/update_journal.json` | Durable swap/rollback WAL across supervisor restarts | `fsync`ed across swap & cleared post-soak |
| `backups/store-pre-migrate-<slot_id>.db` | `VACUUM INTO` snapshot taken before `N-1 -> N` migrations | Read-only rollback archive |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 5.2 Non-Disruptive Build & Signed Release Fetch

Before interrupting any live process or active turn:

1.  **Acquire exclusivity:** Acquire Store lease `lease:system:self_update`
    (`ttl_ms = 900_000`, renewed every `30_000 ms`) **and** advisory
    `HeadSyncLock` (`flock`). Concurrent update triggers fail fast with
    `409 Conflict` (`E_UPDATE_IN_PROGRESS`).
2.  **Pin exact candidate:** Bind `approval_ref` and `params_sha256` to
    `{ target_rev, mode, expected_version }` (`imp/src/host_commands.rs:1239`)
    so a fast-moving upstream branch cannot swap in unreviewed code mid-flight.
3.  **Stage in isolation (`slots/staging-<run_id>/`):**
    -   **Source-checkout mode:** Optionally sync clean fast-forward git ref
        (if `source_kind == "remote_behind"` and working tree is clean; fail
        closed if dirty unless operator chose `"Rebuild local working tree"`),
        run `clients/web/scripts/build_frontend.sh` and `cargo build --release --bin imp`
        using an isolated target dir or staging copy, and stream redacted
        stdout/stderr lines (`upgrade_log` events via Store trace / SSE). Live
        `imp state`, `imp ui`, and `imp agent` continue serving at full speed
        during compilation.
    -   **Release-artifact mode:** Fetch `release-manifest.json` + platform
        tarball over strict HTTPS (`validate_release_url`, zero private/loopback
        SSRF), verify **Ed25519 signature** (`key_id` pinned to distribution
        public key) and **SHA-256** of archive + every extracted file, reject
        any symlink or path-traversal entry (`..`, `/`, `\`, `%`), and write
        `slot-manifest.json`.
4.  **Pre-swap Candidate Verification Gate (Fail-Closed):**
    -   Verify `EXEC_MAGIC` header and `0755` permissions on `staging/bin/imp`.
    -   Execute `staging/bin/imp --build-info --json` and assert:
        -   `server_version` / `git_sha` matches pinned `target_rev` (in
            release/remote mode),
        -   `min_supported_store_schema <= current_store_schema` and
            `current_store_schema <= binary_store_schema`.
    -   Run ephemeral loopback canary (`staging/bin/imp state --http
        127.0.0.1:0` against a `VACUUM INTO` / temp copy of `store.db` ->
        `GET /healthz`, `GET /readyz`, schema read check -> clean stop).
5.  **Zero-downtime failure handling:** If **any** build, download, signature,
    or canary check fails, delete `slots/staging-<run_id>/`, release
    `lease:system:self_update`, emit `upgrade_failed` with redacted logs, and
    leave the live triad **100% untouched**.

--------------------------------------------------------------------------------

## 6. Pause -> Stop -> Swap -> Restart -> Rehydrate & Rollback

### 6.1 End-to-End State Machine

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Staging: Owner approves upgrade.apply
    Staging --> Idle: Build or canary fails (live untouched)
    Staging --> Draining: Candidate slot verified
    Draining --> Stopping: Turns parked + SSE flushed
    Stopping --> Swapping: Triad stopped (pkg->agent->ui->state)
    Swapping --> Restarting: Atomic current->new + update_journal.json
    Restarting --> Rehydrating: state/ui/agent /readyz 200
    Restarting --> RollingBack: Process crash or /readyz timeout
    Rehydrating --> Idle: Parked turns resumed + soak passed
    Rehydrating --> RollingBack: Crash during 60s soak
    RollingBack --> Idle: Atomic current->lkg + restart + Inbox alert
```

### 6.2 Sequence Across Triad & Clients

```mermaid
sequenceDiagram
    participant Owner as Owner Browser / iOS
    participant UI as imp ui (Static Host)
    participant State as imp state (Store HTTP/SSE)
    participant Agent as imp agent (+ Subprocess Pkgs)
    participant Sup as imp up / OS Supervisor

    Owner->>State: Approve upgrade.apply (OneWay + approval_ref)
    State-->>Agent: SSE command (lease:system:self_update)
    Agent->>Sup: Build & verify slots/staging-run_id (live traffic continues)
    Sup-->>Owner: Stream upgrade_log via State/SSE
    Sup->>State: Put system:maintenance {mode: draining}
    Sup->>Agent: SIGTERM / pause drain (drain_timeout = 15s)
    Agent->>State: Park turns (TurnPhase::Parked, clean_shutdown=true), release leases
    State-->>Owner: SSE server_restarting {retry_after_ms: 2000}
    Sup->>Agent: Stop subprocess packages & imp agent
    Sup->>UI: Stop imp ui
    Sup->>State: Stop imp state (SQLite WAL truncate)
    Sup->>Sup: Write update_journal.json; atomic flip current->new (keep lkg)
    Sup->>State: Start new imp state; gate /readyz == 200
    Sup->>UI: Start new imp ui; gate /readyz == 200
    Sup->>Agent: Start new imp agent + subprocess packages
    Agent->>State: Clear maintenance; resume Parked turns + drain turn_signal
    Owner->>State: SSE auto-reconnect (Last-Event-ID) -> hello (new build_id)
    Owner->>UI: Seamless UI reload if ui_build_id changed
```

### 6.3 Exact Transition Rules

1.  **`Draining` (Pause New Work & Checkpoint In-Flight Turns):**
    -   Supervisor commits `system:maintenance` (`mode: "draining"`, `run_id`,
        `target_slot`, `started_at_ms`) to Store.
    -   `imp agent` stops claiming new `agent_command`s or `message` wakes.
        New interactive turn-start attempts receive `503 Service Unavailable`
        with `Retry-After: 5` and `X-Imp-Maintenance: draining` (read endpoints
        and checkpoint writes remain open).
    -   Every active `imp agent` turn enters cooperative drain (`drain_timeout`,
        default `15 s`, configurable `5..=60 s`) using `goal-1481`'s
        `StoreTurnJournal` (`packages/turn/src/durable_journal.rs`):
        -   **`DoorClass::Read` / `ToolReplaySafety::Safe` tools:** Cancel via
            `CancellationToken` or allow quick completion within drain budget;
            persist checkpoint phase.
        -   **`DoorClass::OneWay` / `ToolReplaySafety::Unsafe` tools:** Wait up
            to `unsafe_tool_grace_secs` (default `10 s`) for external completion
            + `tool_completed` + `op_dedupe` commit so clean results are never
            lost. If still running at deadline, cancel and leave `tool_intent`
            open so recovery triggers `E_EXECUTION_UNKNOWN` (never
            double-executes!).
        -   **Park turn:** Commit `TurnCheckpointState` with
            `phase: TurnPhase::Parked`, `status:parked`,
            `park_reason: "self_update_drain"`, `clean_shutdown: true`,
            preserving `provider_cache_uuid` and `step` cursor, and release
            `lease:turn:<turn_id>` in place (`expires_at_ms = 0`,
            `holder_boot_id = ""`). **`crash_restarts` MUST remain
            unchanged (`INV-MP-08`).**
        -   **Preserve queued human messages (`queued_inputs.rs`):** Pending
            `queued_input` nodes stay `status:queued` (unlike user `Stop`,
            maintenance drain NEVER discards or converts queued messages) so
            they dispatch in exact causal order once restarted.
        -   **Partial assistant output:** Any in-flight token stream flushes its
            last `trace_delta` sequence + checkpoint reference.
    -   **Client notification:** Emit SSE `server_restarting` (`{ reason:
        "self_update", target_rev, retry_after_ms: 2000 }`), wait `250 ms` for
        socket flush, and display a calm non-blocking `"Updating server -
        reconnecting..."` status pill while preserving all unsent browser/mobile
        composer drafts locally.
2.  **`Stopping` (Reverse Dependency Order):**
    -   Stop out-of-process package children (`shutdown` RPC -> `SIGTERM` ->
        `SIGKILL`) ->
        `imp agent` -> `imp ui` -> `imp state --http` (after SQLite
        `PRAGMA wal_checkpoint(TRUNCATE)` / graceful pool close).
3.  **`Swapping` (Pre-Migration Backup, Atomic Flip & Persistent WAL):**
    -   Take pre-migration SQLite backup (`VACUUM INTO
        backups/store-pre-migrate-<slot_id>.db`) **before** flipping
        `slots/current` whenever `binary_store_schema > current_store_schema`
        (so a disk-full backup failure aborts cleanly pre-swap).
    -   Write `$XDG_STATE_HOME/impromptu/run/update_journal.json` (`run_id`,
        `prev_slot`, `lkg_prev_slot`, `target_slot`, `phase: "swapping"`,
        `started_at_ms`) and `fsync`.
    -   If `current` points to a healthy verified slot `S_old != S_new`:
        atomically move `lkg.prev -> lkg`, `lkg -> S_old` via `symlink` +
        `rename(2)`.
    -   Atomically flip `current -> slots/staging-<run_id>` (renamed to
        `slots/<slot_id>` before activation) via `rename(2)` + directory
        `fsync`. Update `update_journal.json` to `phase: "restarting"`.
4.  **`Restarting` (Dependency Order + `/readyz` Gate):**
    -   Start `imp state --http` -> `wait_for_readyz` (`30 s` timeout,
        `exclude_boot_id` set to pre-restart `boot_id`).
    -   Start `imp ui` -> `wait_for_readyz` (`15 s` timeout).
    -   Start `imp agent` (+ out-of-process packages) -> confirm `actor`
        heartbeat and
        `boot_id` registration in Store within `15 s`.
5.  **`Rehydrating` (Full Process & Turn Recovery):**
    -   Clear `system:maintenance` (`mode: "live"`).
    -   `imp agent` queries `turn_checkpoint` nodes with `status:parked` and
        `park_reason == "self_update_drain"`, acquires `lease:turn:<turn_id>`,
        transitions `TurnPhase::Resuming`, drains any buffered `turn_signal`
        nodes (`sig:<turn_id>:*`) that arrived while paused, and resumes the
        turn loop from its exact checkpointed step + `provider_cache_uuid`.
    -   `imp agent` drains queued `queued_input` and `agent_command`
        (`status:queued`) nodes in ascending `seq` order.
    -   Web/mobile clients reconnect SSE via `Last-Event-ID` / `since_seq`,
        receive `hello` with the new `server_version` + `ui_build_id`, clear the
        `"Reconnecting..."` pill, and trigger a silent CSS swap or seamless UI
        reload if `ui_build_id` changed.
    -   Clear `update_journal.json` (`phase: "complete"`) once the `60 s`
        post-restart health soak completes cleanly, release
        `lease:system:self_update`, and optionally `exec`
        `slots/current/bin/imp up --adopt` (or trigger OS-supervisor restart)
        so `SuperviseRunner` itself also runs on the verified new binary
        without risking rollback state.
6.  **`RollingBack` (Automatic & Manual LKG Recovery):**
    -   Triggered automatically if any triad process crashes during `Restarting`
        or `Rehydrating` (`60 s` soak), if `/readyz` times out, or if
        `update_journal.json` on supervisor boot indicates an incomplete
        `swapping`/`restarting` crash.
    -   Stops any started candidate processes (`agent -> ui -> state`),
        atomically flips `slots/current -> slots/lkg`, writes a `.failed`
        quarantine marker inside the failed slot (so auto-check does not
        immediately retry the broken build), restores pre-migration DB backup
        only if an incompatible migration failed mid-boot, restarts
        `state -> ui -> agent` on `slots/lkg`, rehydrates parked turns (`N-1`
        schema compatibility), and commits an `InboxNode`
        (`attention:update_rolled_back`) + `UpdateCatalogSnapshot` failure
        summary visible in `Settings -> Updates`.
    -   Manual recovery remains available via `imp upgrade --rollback`.

--------------------------------------------------------------------------------

## 7. Security, Multi-User RBAC & Failure-Mode Invariants

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Invariant | Enforced By |
|---|---|---|
| `INV-UPD-01` | **Owner-only invasive updates:** `Tier 2` package mutations (`policy_overlay`/binary swap) and `Tier 3` server rebuild/restart (`upgrade.apply`) MUST require `Principal::Human` with `Owner` role in `store_members`, `DoorClass::OneWay`, and a live `approval_ref` bound by `params_sha256` to `target_rev`. `Member`, `Guest`, and `agent:*` principals MUST be rejected (`403` / `E_APPROVAL_REQUIRED`). | `policy:rbac`, `imp/src/host_commands.rs`, `clients/web/src/api_ops.rs` |
| `INV-UPD-02` | **Non-destructive staging:** Failed source builds, failed artifact downloads, invalid Ed25519 signatures, or failed candidate smoke probes MUST leave `slots/current` and all running triad processes completely untouched. | `SuperviseRunner`, `Staging` gate |
| `INV-UPD-03` | **Dual-level LKG preservation:** `slots/lkg` and `slots/lkg.prev` MUST be verified slots retained across every swap and MUST NEVER be deleted during a rollback. | `slots/` atomic flip + `rollback_binaries` |
| `INV-UPD-04` | **Crash-safe turn pause (`goal-1481`):** Maintenance drain MUST park in-flight turns with `clean_shutdown: true` (`crash_restarts` unchanged), wait/fence `OneWay`/`Unsafe` tools via `tool_intent`/`op_dedupe`, and NEVER lose `status:queued` human inputs. | `StoreTurnJournal`, `queued_inputs.rs` |
| `INV-UPD-05` | **Single-flight update exclusivity:** At most one Tier 3 update MAY execute at a time, enforced by Store lease `lease:system:self_update` + local `HeadSyncLock` (`flock`), returning `409 Conflict` to concurrent callers. | `Store` `Lease`, `auto_update_ops.rs` |
| `INV-UPD-06` | **Remote & transport safety:** Release artifact downloads and update checks MUST enforce strict `https://` (loopback `http://` in tests only), verify Ed25519 signatures + SHA-256 digests, reject path traversal/symlinks, and honor `[upgrade].allow_remote = false` by default. | `validate_release_url`, `ui_bundle.ts`, `upgrade.rs` |
| `INV-UPD-07` | **Zero-secret logs & errors:** Build logs, `UpdateCatalogSnapshot`, and `InboxNode` rollback alerts MUST scrub secrets, URL userinfo, and private host paths via `redact_secrets` / `sanitize_version_text`. | `auto_update.rs` |
| `INV-UPD-08` | **Single unified notification & defer-to-Settings:** UI, Package, and Server updates MUST surface through one coalesced prompt mechanism with explicit server-restart invasiveness copy, and every dismissed update MUST stay actionable in `Settings -> Updates` until applied or superseded. | `shell.ts`, `versions.ts` |
| `INV-UPD-09` | **Backward-compatible `N-1` Store window:** Store migrations MUST take a `VACUUM INTO` snapshot before altering schema and remain readable by `slots/lkg` (`N-1`) so automatic rollback boots cleanly without data loss. | `state/store/`, `self-hosting-tiers.md` |
| `INV-UPD-10` | **Passive `imp state` boundary (`INV-TOPO-01`):** `imp state` MUST NOT spawn processes or run builds; `imp` / `imp up` supervises the triad externally via `supervise.sock` or OS units. | `imp/src/store_server.rs`, `SuperviseRunner` |
| `INV-UPD-11` | **Isolated `packages/imp` preview bounds:** `packages/imp` `two_way` `start_*`/`stop` tools MUST enforce isolated ports + temp data dirs + owner/TTL tracking (never touching primary triad paths/ports); primary `restart`/`update_apply`/`pkg_*` MUST stay `one_way` + `Owner`-only, and disabling `packages/imp` removes all process tools cleanly. | `packages/imp`, `policy:rbac`, `SuperviseRunner` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 8. Failure-Mode Matrix & Verification Oracles (`T-UPD-01` .. `T-UPD-10`)

Every invariant above pairs 1:1 with an automated deterministic test oracle:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Oracle ID | Invariant | Automated Test Scenario & Pass Condition |
|---|---|---|
| `T-UPD-01` | `INV-UPD-01` | Submit `upgrade.apply` as `Member`, `Guest`, `agent:worker`, and `Owner` without `approval_ref` or with mismatched `target_rev` `params_sha256` -> assert `403`/`E_APPROVAL_REQUIRED` and `0` build processes spawned. |
| `T-UPD-02` | `INV-UPD-02` | Inject a failing `cargo build` or corrupted artifact SHA-256 -> assert `upgrade_failed` event, `slots/staging-*` removed, live `imp state`/`imp ui`/`imp agent` PIDs and `boot_id` unchanged, and `0` dropped SSE/HTTP requests. |
| `T-UPD-03` | `INV-UPD-03` | Run two consecutive promotions `v1 -> v2 -> v3`, then trigger rollback -> assert `slots/lkg` (`v2`) and `slots/lkg.prev` (`v1`) remain intact, `slots/current` restores `v2`, and `imp upgrade --rollback` stays idempotent. |
| `T-UPD-04` | `INV-UPD-04` | Start an active turn executing a `Safe` tool and a `OneWay` tool plus a queued follow-up `queued_input`, trigger `upgrade.apply` -> assert turn parks with `clean_shutdown: true`, `crash_restarts == 0`, `OneWay` tool executes at most once (`op_dedupe` / `E_EXECUTION_UNKNOWN`), and turn + queued input resume cleanly after triad restart. |
| `T-UPD-05` | `INV-UPD-05` | Dispatch two simultaneous `upgrade.apply` commands -> assert exactly one acquires `lease:system:self_update` and `HeadSyncLock`, and the second returns `409 Conflict` (`E_UPDATE_IN_PROGRESS`). |
| `T-UPD-06` | `INV-UPD-06` | Serve release manifest with tampered Ed25519 signature, `http://` non-loopback URL, or `../` tar entry -> assert `Staging` rejects fail-closed before touching `slots/current`; verify `[upgrade].allow_remote = false` blocks remote triggers. |
| `T-UPD-07` | `INV-UPD-07` | Inject bearer token / API key pattern into build stderr and git commit summary -> assert `upgrade_log`, `UpdateCatalogSnapshot`, and `InboxNode` contain `<redacted>` with zero secret bytes leaked. |
| `T-UPD-08` | `INV-UPD-08` | CDP E2E: simulate CSS-only edit (silent swap, `0` toast), JS-only edit (`"UI update available"` toast), and server update (`"Server update available"` + invasiveness notice) -> dismiss toast -> assert topbar dot persists, reload suppresses re-toast for same rev, `Settings -> Updates` displays actionable `Update UI` + `Rebuild & Restart Server` buttons, and newer rev re-prompts once. |
| `T-UPD-09` | `INV-UPD-09` | Stage a candidate binary that exits `1` or fails `/readyz` within `30 s` after an additive `N-1 -> N` Store migration -> assert supervisor automatically rolls back `slots/current -> slots/lkg`, quarantines bad slot (`.failed`), boots LKG to `/readyz == 200`, rehydrates parked turns, and emits `attention:update_rolled_back`. |
| `T-UPD-10` | `INV-UPD-10` | Launch bare `imp up` in empty `$HOME`/`$XDG_*` with `ANTHROPIC_API_KEY` set -> assert `imp state --http`, `imp ui`, and `imp agent` start in order (`0` `config.toml` required), onboarding detects env key in Step 1, and full update cycle completes without `imp state` spawning any child PID. |
| `T-UPD-11` | `INV-UPD-11` | With `packages/imp` enabled, call `imp.start_state` targeting primary store path/port -> assert rejected fail-closed; call `imp.start_state` + `imp.start_ui` on isolated dir -> assert spawned on ephemeral port with TTL reap; disable `packages/imp` -> assert zero `imp.*` tools remain exposed. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 9. Incremental Implementation Plan (`U1`–`U6`)

Each slice owns disjoint files aligned with the 5-directory layout (`core/`,
`imp/`, `clients/web/`, `skills/`, `packages/`):

1.  **`U1` — Single-Command Triad Supervisor & Zero-Config Bootstrap
    (`imp/src/supervise.rs`, `imp/src/default_config.rs`,
    `imp/src/cli/mod.rs`):**
    Implement `imp` / `imp up` (`SuperviseRunner`), `supervise.sock` IPC,
    `slots/{current,lkg,lkg.prev,staging-*}` layout, `update_journal.json` crash
    WAL, and `imp up --service` unit pointing at `imp up --supervised`.
2.  **`U2` — Unified Update Catalog & Source/Release Detectors
    (`packages/services/src/auto_update*.rs`,
    `imp/src/host_commands.rs`):** Add `BuildInfo` (`git_sha`, `dirty_sha256`,
    `schema_version`), `source` vs `release` unified `UpdateCatalogSnapshot`,
    Ed25519 release-manifest verification, `upgrade.check` alias, and
    `system_update_status` Store node sync.
3.  **`U3` — Isolated Self-Rebuild, Canary Gate & Atomic Swap/Rollback
    (`imp/src/supervise.rs`, `imp/src/cli/upgrade.rs`, `packages/services/`):**
    Wire `lease:system:self_update`, isolated `cargo` / frontend build +
    redacted log streaming, ephemeral canary probe, atomic symlink flip,
    `/readyz` + `60 s` soak gate, `.failed` quarantine, and automatic LKG
    rollback + `attention:update_rolled_back` `InboxNode`.
4.  **`U4` — Durable Turn Maintenance Drain & Rehydration Hook
    (`packages/turn/src/durable_journal.rs`,
    `agent/src/{command_loop,queued_inputs}.rs`):**
    Add `system:maintenance` (`draining`) awareness, `drain_timeout` /
    `unsafe_tool_grace_secs` cooperative pause (`park_reason =
    "self_update_drain"`, `clean_shutdown: true`), preservation of
    `status:queued` human inputs, and startup rehydration scan.
5.  **`U5` — Unified Opt-In Prompt, `Settings -> Updates`, & 3-Step Onboarding
    (`packages/workbench/ui/{shell,versions,provider_onboarding}.ts`):** Unify
    `createHotReloadController` + server/package update prompts with
    invasiveness copy, sticky per-revision dismissal, persistent `Settings ->
    Updates` (`Update UI`, `Rebuild & Restart Server`, `Update Package`, live
    progress/log drawer), `"Updating server - reconnecting..."` pill, and
    3-step onboarding sheet.
6.  **`U6` — Optional `packages/imp` Tools & End-to-End Triad Update Suite
    (`packages/imp/`, `imp/tests/`, `packages/workbench/ui/tests/`):**
    Implement optional `packages/imp` (`[[slots.tools]]` across
    `read`/`two_way`/`one_way` with isolated sandbox tracking & TTL reap) and
    `T-UPD-01` .. `T-UPD-11` covering real multi-process triad spawn, mid-turn
    pause/resume, failed build isolation, `/readyz` failure auto-rollback, and
    browser CDP prompt/defer UX.
