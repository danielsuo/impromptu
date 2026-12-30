# Impromptu UI Architecture Reference (`@imp/{theme,core,components}`)

Build Impromptu UI surfaces by composing the **3-folder
`@imp/{theme,core,components}`** v2 stack inside decoupled plugin UI slices
(`packages/<name>/ui/`) or userland `~/.config/impromptu/ui/` without creating
cross-plugin dependencies.

> **1P `packages/*/ui/` vs. 3P `<imp-frame>` Embeds:** - **1P plugin UIs
> (`packages/<name>/ui/`)** are ES2022 modules served via
> `/plugin-assets/<plugin>/<sha16>/ui/*` and composed onto
> `packages/workbench/ui/` (`registerWorkbenchPlugin`) using `@imp/theme`,
> `@imp/core`, and `@imp/components`. - **3P / user sandboxed widgets
> (`<imp-frame>`, `POST /api/frame` -> single-use `GET /api/frame/{cap}`,
> `clients/web/src/frame.rs`)** are untrusted or agent-generated embeds isolated inside
> `<iframe sandbox="allow-scripts">` with `blob:`-free per-request CSP nonces
> (`build_frame_csp`), cap-scoped CORS assets, and frozen `window.impFrame`,
> communicating strictly over a dedicated `MessageChannel` transport
> (`clients/web/core/transports/frame.ts`,
> `clients/web/skills/design-ui/references/components/inputs-actions-and-atoms.md`).

> **Reuse Library Components & Primitives First:** Before writing custom markup
> or plugin-local CSS, check `clients/web/components/README.md` and `clients/web/SPEC.md` and
> compose `@imp/components` (`<imp-shell>`, `<imp-split>`, `<imp-pane>`,
> `<imp-stack>`, `<imp-grid>`, `<imp-scroll>`, `<imp-feed>`, `<imp-message>`,
> `<imp-composer>`, `<imp-omnibox>`, `<imp-list>`, `<imp-row>`, `<imp-table>`,
> `<imp-board>`, `<imp-plot>`, `<imp-sparkline>`, `<imp-kpi>`, `<imp-dialog>`,
> `<imp-drawer>`, `<imp-popup>`, `<imp-confirm-gate>`). Keep shipped
> `clients/web/skills/` and `ui-feature-map.md` synced (`tools/verify/doctor.sh --strict`
> `#11i`).

See [`ui-feature-map.md`](ui-feature-map.md) for the complete module-by-module
inventory, [`../../../../../clients/web/SPEC.md`](../../../../../clients/web/SPEC.md) for the
normative v2 architecture specification, and
[`../../../../../specs/visual-style.md`](../../../../../specs/visual-style.md)
for the canonical **Visual Style, Component Reference & Evaluation Rubric**
("Calm Operational Workbench" philosophy, 5-tier OKLCH surfaces, 3-role
interactive grammar, typography/4px spacing/concentric radii, motion restraint,
responsive breakpoints, and fixed-point UI audit contract). For harness crates
(`core/`, `packages/*`, `imp/`) and Rust/TS code standards, see
[`../SKILL.md`](../SKILL.md) and
[`../../../../../specs/code-style.md`](../../../../../specs/code-style.md).

--------------------------------------------------------------------------------

## 1. The 1-Screen UI Decision Tree ("I Want to Add/Change X -> Put It in Y")

If you want to add or change...                                                                         | Canonical Home                                                                                                                                                                              | Compose From                                                                                                         | NEVER Do This (Blocked / Anti-Pattern)
------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------- | --------------------------------------
**Theme, color, spacing, radius, type, density, or motion tokens**                                      | `clients/web/theme/` (`tokens.css`, `scales.css`, `themes/*.css`, `theme.ts`)                                                                                                                        | `--imp-*` tokens + `light`/`dark` themes                                                                             | Hardcode raw `#hex` outside token defs, add `!important`, or duplicate token namespaces
**Reusable leaf control** (button, icon, tabs, list, table, board, filter bar, sparkline, confirm gate) | `clients/web/components/<name>.ts` + `<name>.css`                                                                                                                                                    | `@imp/theme`, `@imp/core`                                                                                            | Read `window.__IMP_*` globals, call `fetch('/api/...')` directly from leaf components, or import `packages/*`
**Motion, springs, gestures, focus, keybindings, or Store sync**                                        | `clients/web/core/` (`motion.ts`, `gesture.ts`, `focus.ts`, `key.ts`, `state.ts`, `doors.ts`, `dispatch.ts`, `transports/`)                                                                          | `@imp/theme`                                                                                                         | Hand-roll bespoke `touchstart` swipe physics, duplicate `@keyframes`, or ignore `prefers-reduced-motion`
**Workbench shell, layouts, or chrome slots**                                                           | `packages/workbench/ui/` (`shell.ts`, `pages.ts`, `frame_host.ts`, `topbar.ts`, `bottombar.ts`, `omnibox.ts`, `feedback.ts`, `settings.ts`, `layouts/default.layout.json` — `settings` only) | `@imp/theme`, `@imp/core`, `@imp/components`                                                                         | Import sibling `packages/*/ui/`, hardcode sibling views/widgets or `requires_plugin` (blocked by G8 & `workbench-page-isolation`), or put domain views in `clients/web/`
**Plugin-owned UI page / surface** (1P or OOP/asset)                                                    | `packages/<plugin>/plugin.toml` (`[[ui.pages]]` + `[[ui.blocks]]`) & `packages/<plugin>/ui/` (scaffold packages via `imp pkg init`, `skills/create-package/SKILL.md`)                         | `@imp/theme`, `@imp/core`, `@imp/components` (Ring 1 `mode = "module"`); `window.impFrame` (Ring 2 `mode = "frame"`) | Import another `packages/<other>/ui/`, edit `packages/workbench/` to register a page, write `window.__IMP_*` globals, or use `: any`
**Two-Way undoable vs One-Way gated action**                                                            | `clients/web/core/doors.ts` + `clients/web/components/confirm_gate.ts`                                                                                                                                        | `DoorClass`, `sealConfirmHandler`, `clampTaintedManifest`                                                            | Execute destructive/One-Way actions without `<imp-confirm-gate>`
**Agent UI skills**                                                                                     | `clients/web/skills/construct-view/SKILL.md` (bundled in `clients/web/src/bundled_skills.rs`), `clients/web/skills/design-ui/SKILL.md` (disk-only)                                                                         | Composable `@imp/*`, View & layout rules                                                                             | Hardcode internal paths/providers or contradict `@imp/*` contracts
**UI Rust HTTP route / SSE / asset host**                                                               | `clients/web/src/` (`api*.rs`, `sse.rs`, `server.rs`, `asset_pack.rs`, `frame.rs`, `standalone_assets.rs`, `hot_reload.rs`)                                                                          | `impromptu_core` + `impromptu_store` + `impromptu_services` + `impromptu_turn`                                       | Put plugin policy into `clients/web/src/` or hardcode downstream provider names

--------------------------------------------------------------------------------

## 2. The 3-Folder `@imp/*` Stack (`clients/web/theme/`, `clients/web/core/`, `clients/web/components/`)

First-party plugin UIs and sandboxed custom frames share the importmap declared
in `clients/web/src/asset_pack.rs`:

-   **`@imp/theme`** (`clients/web/theme/index.ts`, `clients/web/theme/tokens.css`,
    `clients/web/theme/scales.css`, `clients/web/theme/themes/{default,warm-paper,terminal}.css`):
    44 public `--imp-*` tokens, OKLCH scales, user-owned accessibility
    preferences, and runtime theme registry.
-   **`@imp/core`** (`clients/web/core/`): Headless reactive signals (`reactive.ts`),
    3-lane scheduler (`queue.ts`), eager seq state + DAG pending outbox
    (`state.ts`, `idb.ts`), command dispatch (`dispatch.ts`), doors
    (`doors.ts`), focus stack (`focus.ts`), prefix-trie keybindings (`key.ts`),
    gesture/press (`gesture.ts`, `press.ts`), motion/springs (`motion.ts`),
    anchored floating (`floating.ts`), virtualizer (`virtual.ts`), layout engine
    (`layout.ts`, `mount.ts`), widget registry (`widgets.ts`), `transports/`
    (`store.ts`, `sse_worker.ts`, `frame.ts`, `memory.ts`), and `webmcp/`
    (`registry.ts`, `browser.ts`, `server.ts`).
-   **`@imp/components`** (`clients/web/components/`): 50+ Light-DOM `<imp-*>` custom
    elements and paired `@layer components` + `@scope (imp-*)` CSS sheets.

--------------------------------------------------------------------------------

## 3. Layering & Decoupling Rules

```text
Layer 1: clients/web/theme/                 44 --imp-* CSS tokens, OKLCH scales, base styles & @imp/theme
Layer 2: clients/web/core/                  Headless TS runtime, transports/, webmcp/ (@imp/core; 0 CSS, 0 <imp-*>)
Layer 3: clients/web/components/            Pure Light-DOM <imp-*> components (@imp/components; 0 plugin imports, 0 fetch)
Layer 4: packages/*/ui/             Disjoint plugin UIs ([[ui.pages]] + [[ui.blocks]]; 0 cross-plugin imports)
Layer 5: clients/web/static/, clients/web/skills/, clients/web/src/   PWA icons/manifest, runtime UI skills, Rust HTTP/SSE/CSP server
```

### State Ownership Table

-   **URL / route**: Shareable view (`?view=...`), active filters, selected
    thread/agent/model ID.
-   **`Store` (`@imp/core/host/store`)**: Durable shared nodes, edges,
    tasks, messages, and plugin tables.
-   **`config.toml`**: Runtime/plugin/model infrastructure configuration
    (`GET/PATCH /api/settings`).
-   **Closure / local component state**: Ephemeral pointer/drag/focus/draft
    state only.

### Canonical List-Detail Side-Pane Pattern

On larger screens, collection views with deep-linkable item detail (Chat
`thread`, Tasks `task`, Agents `agent`) declare `[[ui.pages]]`
`layout = "split"` and reuse Workbench's shell-owned `<imp-split>`
(`.imp-wb-page-split`, `data-page-role="primary" | "detail"`) instead of
replacing the list full-page or embedding a bespoke nested split: `0 px` when
closed, docked resizable split at `>= 1120 px` (`--imp-surface-2` list /
`--imp-surface-1` detail, persisted `persist_key` ratio, single `1 px` divider),
trailing overlay drawer (`min(380px, 85%)`) at `768..1119 px`, and full-width
stacked detail at `< 768 px` (see `specs/visual-style.md` §6 and
`specs/workbench.md` §1.4).

### Path-Encoded Execution Zones (`*_hot.rs` & `*_render.ts`)

Lift runtime-latency constraints directly into filenames (one canonical suffix
per zone, zero dual aliases) so agents see the boundary before opening a file
and `tools/verify/doctor.sh` (`tools/verify/_path_guards.py`) enforces it
fail-closed
(ignoring comments, string literals, and strictly test-only `#[cfg(test)]`
items; downstream verifiers reuse the same helper):

-   **`*_hot.rs` (latency-critical Rust handlers & projections)** — e.g.
    `packages/flywheel/src/triage_hot.rs`. Serve cached/SWR `Arc` snapshots or
    strictly bounded queries (`limit: Some(...)`). Forbidden: subprocess
    spawning (`std::process`, `tokio::process`, `Command::new`, `process_wrap`,
    `impromptu_core::child`, `nix` fork/exec/spawn), blocking `std::fs` /
    `walkdir` / `ignore::Walk*` / `load_config_json` / path stat probes,
    blocking `std::net` (except pure IP/socket address types) /
    `std::os::unix::net` / `reqwest::blocking`, `thread::sleep`/`park*`,
    `block_in_place`/`block_on`, unbounded `NodeQuery`/`StoreRead::Nodes`/
    `NodeTagEntries`/`TableQuery`/`Edges { src: None, dst: None }`, from-seq-0
    `events_since(0, ...)` / `EventsSince { since_seq: 0, .. }`, event-paging
    loops, and full-tag scan helpers. Put config reads, pagination, and
    incremental `EventsSince` backfills in a sibling background indexer (e.g.
    under `packages/flywheel/src/`).
-   **`*_render.ts` (pure synchronous TS DOM render modules)** — e.g.
    `packages/flywheel/ui/flywheel_render.ts`. Accept state and perform
    dirty-gated, bounded, incrementally keyed DOM patches (`preserveDom`).
    Forbidden: network I/O (`fetch`, `XMLHttpRequest`, `EventSource`,
    `WebSocket`, `sendBeacon`, `getDefaultImpClient`,
    `@imp/core/{client,idb,transports}` imports), storage/channel I/O
    (`localStorage`, `sessionStorage`, `indexedDB`, `BroadcastChannel`,
    `document.cookie`, `caches`, `navigator.storage`), raw HTML wipes
    (`innerHTML`, `outerHTML`, `insertAdjacentHTML`, `document.write`),
    timers/frame scheduling (`setInterval`, `setTimeout`, `setImmediate`,
    `requestAnimationFrame`, `requestIdleCallback`), `Worker`/`SharedWorker`,
    `eval`/`new Function`, and forced synchronous layout reads
    (`getBoundingClientRect`, `getComputedStyle`, `offset*`, `client*`,
    `scroll*`, `innerText`), including template `${...}` and bracket access.
    Keep fetching, SSE throttling, `rAF` coalescing, and routing in the
    controller entrypoint (`index.ts`). Reuse this split directly when promoting
    Flywheel into the `Tasks -> Pipeline` tab.

--------------------------------------------------------------------------------

## 4. Pre-Code Subtraction & Composition Checklist

Before writing new UI code, verify:

1.  Does `clients/web/components/` or `clients/web/core/` already provide the primitive?
2.  Are all TypeScript files strict (`0` `: any`, `0` hand-authored `.js`) and
    compiled via `./clients/web/scripts/build_frontend.sh`?
3.  Is every mutating user action classified (`'read' | 'two-way' | 'one-way'`)
    with `<imp-confirm-gate>` for `'one-way'` via `clients/web/core/doors.ts`?
4.  Does `packages/<name>/ui/` avoid importing any sibling `packages/<other>/ui/`?
5.  Are all files 100% OSS-pure with zero external npm/CDN fetches
    (local/vendored `tsc` only)?

### Verification Commands & Mandatory Headless Chrome CDP Rules

1.  **Every UI feature change** MUST run & pass real headless Chrome CDP tests
    with `IMP_REQUIRE_CDP=1` (`./tools/verify/test.sh --ui` or targeting the
    owning
    `clients/web/tests/*_test.rs` via `./tools/verify/test.sh`). Mocked or silently
    skipped
    browser passes fail closed (`tools/verify/doctor.sh --strict` `#10h`).
2.  **Every major UI refactor** (touching `clients/web/theme/`, `clients/web/core/`,
    `clients/web/components/`, `clients/web/static/`, core `clients/web/src/` routing/shell, or `>= 4` UI
    files) MUST run & pass `./tools/verify/test.sh --full-ui` plus the
    TypeScript
    component/plugin CDP suites (`clients/web/tests/*.test.ts`,
    `packages/*/ui/tests/*.test.ts`).

```bash
./tools/verify/verify_ui_fast.sh         # fast <45s inner loop: parallel tsc + TS unit tests + UI-only doctor (0 Rust compile)
./tools/verify/verify_ui_fast.sh --cdp   # fast inner loop + headless Chrome CDP smoke against warm IMP_BIN
./clients/web/scripts/build_frontend.sh --check
./tools/verify/doctor.sh --strict
./tools/verify/test.sh --ui         # feature-scoped fail-closed Chrome CDP (IMP_REQUIRE_CDP=1)
./tools/verify/test.sh --full-ui    # mandatory after major UI/core/component refactors
./tools/verify/pre_push_audit.sh --skip-tests
```

### Mandatory Dev → Main UI Promotion Gate (Ephemeral Pre-Review + Post-Submit Canary)

Whenever developing Impromptu UI itself, NEVER flip changes directly onto the
live `main` server/UI, restart `main` mid-task, or restart the shared
post-submit `dev` canary during pre-review work:

1.  **Verify on an isolated ephemeral `--port 0` UI first**: Run
    `./clients/web/scripts/build_frontend.sh`, launch an isolated per-worker ephemeral
    `--bind 127.0.0.1 --port 0` UI server in a fresh temp config/store directory
    (reaped on exit, leaving both `main` and the shared post-submit `dev` canary
    untouched), and confirm `/readyz` + `/healthz` return healthy.
2.  **Pass automated UI & static gates**: Pass
    `./tools/verify/doctor.sh --strict`,
    `./tools/verify/pre_push_audit.sh --skip-tests`, and
    `./tools/verify/test.sh --ui`
    (or `--full-ui` for shared core/component/chrome changes, with
    `IMP_REQUIRE_CDP=1`).
3.  **Capture & multimodally inspect screenshots (and motion-only video)**:
    Against the isolated ephemeral `--port 0` UI (via the stack's single
    prebuilt capture command), capture and visually inspect once:
    -   **Rendered screenshots** on **mobile + desktop** viewports in the active
        theme(s), audited against §5 and
        [`../../../../../specs/visual-style.md`](../../../../../specs/visual-style.md).
    -   **A screen-capture video walkthrough** **ONLY** when animation,
        transition, gesture, or streaming UI behavior changed (not on static
        layout, copy, or asset bugfixes), verifying zero FOUC/flicker, zero
        clipping, zero broken transitions, and zero console/HTTP errors. Attach
        the screenshots (and video/frames when captured) alongside verbatim
        `exit 0` test receipts on the task thread so the `reviewer`
        independently audits them before calling
        `task_review(verdict="approve")`. If ephemeral `dev` health, tests,
        screenshots, or required motion video fail, `main` remains untouched and
        `reviewer` returns `task_review(verdict="changes")`.
4.  **Post-submit shared `dev` canary & atomic flip to `main`**: Only after
    `reviewer` approval and verified submit, stage and verify on the shared
    `dev` canary (serialized under `<dev_install_dir>/.dev_deploy.lock`) to
    record `dev_verified`, then atomically promote to `main` with a `.prev`
    rollback copy and verify post-flip `main` `/readyz` health.

--------------------------------------------------------------------------------

## 5. Visual Style & Consistent UI Evaluation Rubric

Every UI author, reviewer, and automated screenshot/DOM auditor must judge
surfaces consistently against
[`../../../../../specs/visual-style.md`](../../../../../specs/visual-style.md):

1.  **Four Evaluation Categories**:
    -   **`layout`**: Zero horizontal overflow (`<= 1px`), `CLS <= 0.02`, zero
        control or floating-pill overlaps, zero wrapped compact toolbar/tab
        rows, zero clipped placeholders or vertical clips, label clips `<= 4px`
        (or full-text `title`), contrast `>= 2.8:1` (`>= 4.5:1` target), mobile
        touch targets `>= 30×30px` (`--imp-touch-min: 44px`), visible text
        `>= 10px`, and zero broken SVGs/charts/images.
    -   **`messy_ui`**: Zero raw Markdown (`**`, `###`, `| col |`), raw HTML
        tags/entities, `undefined`/`NaN`/`[object Object]`, bare internal ID
        prefixes in user chrome, or idle desktop `"Pull to refresh"` leaks; wide
        rows (`>= 100px`) keep `:active` scale `>= 0.985` (buttons `>= 0.96`)
        and `rAF` frame delta `<= 50ms`.
    -   **`unpopulated`**: Zero `TODO`/`TBD`/`coming soon` placeholders, stuck
        loading skeletons/spinners, blank KPIs/open drawers, or
        `"0 reqs · 0 tok"` / all-offline seeded rosters when backing data
        exists; honest "-- (shared pool)" / "-- (no telemetry)" cells instead of
        fake `0`s.
    -   **`errors`**: Zero console/JS runtime errors, HTTP `>= 400` responses,
        visible error banners, or disconnected SSE streams.
2.  **Fixed-Point Consistency Rule**:
    -   Anchor every finding to exact visible text/selector, viewport
        (`desktop`, `desktop_1280`, `tablet`, `mobile`, `mobile_ime`), and theme
        (`light` / `dark`), and deduplicate by `(category, surface, viewport)`.
    -   Never flag valid `<imp-state-card state="empty">` states, honest em-dash
        fallbacks, or tooltip-backed single-line ellipsis (`title`). Once a
        surface satisfies `specs/visual-style.md`, repeat audits over unchanged
        state converge to zero findings.
