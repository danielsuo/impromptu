---
name: developing-impromptu-ui
description: >-
  Compositional UI feature map, 5-module @imp/* ES2022 SDK guide, layered DAG,
  state ownership rules, and structural invariants for ui/, plugins/*/assets/,
  and ui/skills/. Auto-triggers whenever designing, editing, extending, or
  reviewing Impromptu UI code, styles, layouts, or widgets.
tags:
  - impromptu
  - ui
  - sdk
  - feature-map
  - components
  - motion
  - doors
---

# Developing Impromptu UI

Build Impromptu UI widgets by composing the **5-module `@imp/*` SDK** inside
decoupled first-party widget slices (`ui/widgets/<name>/` or
`plugins/<name>/assets/`) without touching `ui/tmux/` or creating cross-widget
merge bottlenecks.

> **1P `ui/widgets/` vs. 3P `/widget_frame` Embeds:**
> - **1P pane widgets (`ui/widgets/<name>/`)** are first-party ES2022 modules
>   served at `/widgets/<name>/*.js` and mounted into `ui/layouts/*.tmux` panes
>   via `registerWidget(...)`, sharing state through `@imp/store` +
>   `ui/core/{workspace,selection_bus,sse_mux}/`.
> - **3P / user sandboxed widgets (`/widget_frame`)** are untrusted or
>   agent-generated embeds isolated inside `<iframe sandbox>` with per-request
>   CSP nonces (`WIDGET_FRAME_CSP`), communicating strictly over the
>   `IMP_WIDGET` `postMessage` bridge (`ui/skills/ui-widgets/`).

> **Reuse Library Components & Primitives First:** Before writing custom markup
> or widget-local CSS, check `ui/components/README.md` and compose
> `@imp/components` (`createFeed`, `createComposer`, `createList`,
> `createItemRow`, `createTable`, `createBoard`, `createFilterBar`,
> `createTimeseriesChart`, `createStreamLog`, `createDetailKV`, `createPopup`)
> + `ui/components/construction.ts` (`reconcileConstructionTree`,
> `animateConstructionStage`). Keep shipped `ui/skills/` and
> `references/feature-map.md` synced (`verifiers/doctor.sh --strict` `#11i`).

See [`references/feature-map.md`](references/feature-map.md) for the complete
module-by-module inventory, and
[`../../docs/VISUAL_STYLE.md`](../../docs/VISUAL_STYLE.md) for the canonical
**Visual Style, Component Reference & Evaluation Rubric** ("Calm Operational
Workbench" philosophy, 5-tier OKLCH surfaces, 3-role interactive grammar,
typography/4px spacing/concentric radii, motion restraint, responsive
breakpoints, and fixed-point UI audit contract). For harness crates (`core/`,
`plugins/*`, `imp/`) and Rust/TS code standards, see
[`../developing-impromptu/SKILL.md`](../developing-impromptu/SKILL.md) and
[`../../docs/CODE_STYLE.md`](../../docs/CODE_STYLE.md).

--------------------------------------------------------------------------------

## 1. The 1-Screen UI Decision Tree ("I Want to Add/Change X -> Put It in Y")

| If you want to add or change... | Canonical Home | Compose From | NEVER Do This (Blocked / Anti-Pattern) |
|---|---|---|---|
| **Theme, color, spacing, radius, type, density, or motion tokens** | `ui/assets/tokens.css` *(see `[planned: ui/tokens/tokens.css]`)* | `--imp-*` tokens + `light`/`dark` themes | Hardcode raw `#hex` outside token defs, add `!important`, or duplicate token namespaces |
| **Reusable leaf control** (button, icon, tabs, list, table, board, filter bar, sparkline, confirm gate, proposal bar) | `ui/components/<name>.ts` (re-export in `ui/sdk/components.ts`) | `ui/assets/tokens.css`, `ui/components/registry.ts`, `ui/components/motion.ts` | Read `window.__IMP_*` globals, call `fetch('/api/...')` directly from leaf components, or import `ui/widgets/*` |
| **Gesture, transition, FLIP, swipe pager, or pull-to-refresh** | `ui/components/motion.ts` or `ui/components/pull_to_refresh.ts` (re-exported via `ui/sdk/motion.ts`) | `@imp/motion` | Hand-roll bespoke `touchstart` swipe physics, duplicate `@keyframes`, or ignore `prefers-reduced-motion` |
| **Window / split arrangement of existing panes** | `ui/layouts/<name>.tmux` (or `/api/windows` via `ui/src/api_windows.rs`) | Existing `pane.kind`s | Edit `ui/tmux/` for domain layouts or wrap panes in custom multi-pane scripts |
| **1P UI widget slice** (isolated pane widget module) | `ui/widgets/<widget>/` (or `plugins/<plugin>/assets/` for plugin widgets) | `@imp/*` (`ui/sdk/{components,motion,store,doors}.ts`) | Import another `ui/widgets/<other>/`, write `window.__IMP_*` globals, or use `: any` |
| **Runtime/shell substrate** (workspace tiling/nav, selection bus, SSE mux, Store client, doors) | `ui/core/` (`doors.ts`, `store_client.ts`, `view_spec.ts`, `workspace/`, `selection_bus/`, `sse_mux/`) | `@imp/store`, `@imp/doors`, `@imp/motion` | Branch on domain `pane.kind` in `ui/core/workspace/` or touch `window.IMP_*` / `window.TMUX_*` |
| **Two-Way undoable vs One-Way gated action** | `ui/core/doors.ts` (via `ui/sdk/doors.ts`) + `ui/components/confirm_gate.ts` | `@imp/doors` (`TwoWay`, `OneWay`, `propose`, `confirmOneWay`) | Execute destructive/One-Way actions without `ConfirmGate` or build view-local confirm modals |
| **Runtime agent UI skill** | `ui/skills/<name>/SKILL.md` (registered in `ui/src/api_skills.rs`) | Composable SDK & layout rules | Hardcode internal paths/providers or contradict `@imp/*` contracts |
| **UI Rust HTTP route / SSE / asset host** | `ui/src/` (`api*.rs`, `sse.rs`, `server.rs`, `standalone_assets.rs`, `hot_reload.rs`) | `impromptu_store` + `ui/tmux/` commands | Put domain policy into `ui/tmux/` or hardcode downstream provider names in `plugins/telemetry/src/rollups/mod.rs` |

--------------------------------------------------------------------------------

## 2. The 5-Module `@imp/*` SDK (`ui/sdk/`)

First-party ESM features and sandboxed custom widgets share one typed surface
declared in `ui/sdk/widget_sdk.d.ts` (`WidgetMount`, `WidgetEnv`,
`WidgetMountHandle`):

- **`@imp/tokens.css`** (`ui/assets/tokens.css`): Theme tokens (`light`/`dark`),
  spacing, typography, elevation, and `--select-chev`.
- **`@imp/components`** (`ui/sdk/components.ts` -> `ui/components/*`): Pure
  `imp-*` custom elements and factories (`Icon`, `Button`, `Card`, `Banner`,
  `Menu`, `Popup`, `Composer` + `composer_rich` + `EmojiPicker`, `Badge` +
  `StatusDot`, `ItemRow`, `Toolbar`, `Field`, `Tabs` + `Chip`, `Section`,
  `KpiStrip`, `StateCard`, `Skeleton`, `StreamLog`, `DetailKV`, `Toast`, `Fab`,
  `List`, `Feed`, `Table`, `Board`, `Sparkline`, `TimeseriesChart`, `FilterBar`,
  `ProposalBar`, `ConfirmGate`; see `ui/components/index.ts` and
  `ui/components/README.md`).
- **`@imp/motion`** (`ui/sdk/motion.ts` -> `ui/components/motion.ts`,
  `ui/components/pull_to_refresh.ts`, `ui/components/construction.ts`):
  `animateIconAction`, `attachSlidingIndicator`, `attachSwipePager`,
  `animateFlip`, `animateEnter`, `attachPullToRefresh`,
  `reconcileConstructionTree`, `animateConstructionStage`, and
  `animateConstructionFlip`.
- **`@imp/store`** (`ui/sdk/store.ts` -> `ui/core/store_client.ts`): `read`,
  `commit`, `subscribe`, `getState`, `setState`, and `onTheme` (transparent over
  HTTP/SSE or iframe `IMP_WIDGET` bridge).
- **`@imp/doors`** (`ui/sdk/doors.ts` -> `ui/core/doors.ts`): `TwoWay`,
  `OneWay`, `propose`, `confirmOneWay`, `can`, and `clampTaintedManifest`.

--------------------------------------------------------------------------------

## 3. Layering & Decoupling Rules

```text
Layer 0: ui/tmux/          Frozen spatial layout kernel (0 Store/domain deps)
Layer 1: ui/assets/tokens.css  Single CSS token cascade
Layer 2: ui/components/    Pure UI & motion atoms (0 window.__IMP_*, 0 widget imports)
Layer 3: ui/core/ & ui/sdk/    Runtime/shell substrate (workspace, selection_bus, sse_mux, store_client, doors, view_spec) & @imp/* barrel exports
Layer 4: ui/widgets/<name>/ & plugins/*/assets/    Disjoint 1P pane widgets (0 cross-widget imports; distinct from 3P /widget_frame embeds)
Layer 5: ui/layouts/, ui/skills/, ui/src/          Layouts, runtime skills, Rust HTTP/SSE host
```

*[Planned P2B-P4 migrations: `ViewSpec` declarative renderer, generic shell
and presets layers, and retiring legacy `ui/assets/` IIFE globals — do not add
new legacy IIFE globals or `window.__IMP_*` reads while migrating.]*

### State Ownership Table

- **URL / route**: Shareable view, active window, selected channel/agent/model filter.
- **`ui/tmux/` + `ui/src/api_windows.rs`**: Window/split tree topology and pane specs.
- **`Store` (`@imp/store`)**: Durable shared records, tasks, preferences, and user-facing messages.
- **`config.toml`**: Runtime/plugin/model infrastructure configuration.
- **Closure / local component state**: Ephemeral pointer/drag/focus/draft state only.

--------------------------------------------------------------------------------

## 4. Pre-Code Subtraction & Composition Checklist

Before writing new UI code, verify:
1. Can an existing `ui/layouts/*.tmux` arrangement solve it with **0 TS**?
2. Does `@imp/components` or `@imp/motion` already provide the primitive?
3. Are all TypeScript files strict (`0` `: any`, `0` hand-authored `.js`) and compiled via `./ui/scripts/build_frontend.sh`?
4. Is every mutating user action classified as `TwoWay` (undoable) or `OneWay` (`ConfirmGate` via `@imp/doors`)?
5. Does `ui/widgets/<name>/` avoid importing any sibling `ui/widgets/<other>/`?
6. Are all files 100% OSS-pure with zero external npm/CDN fetches
   (local/vendored `tsc` only)?

### Verification Commands & Mandatory Headless Chrome CDP Rules

1. **Every UI feature change** MUST run & pass real headless Chrome CDP tests
   with `IMP_REQUIRE_CDP=1` (`./verifiers/test.sh --ui` or targeting the
   owning `ui/tests/*_test.rs` via `./verifiers/test.sh`). Mocked or silently
   skipped browser passes fail closed (`verifiers/doctor.sh --strict` `#10h`).
2. **Every major UI refactor** (touching `ui/core/`, `ui/sdk/`,
   `ui/components/`, `ui/layouts/`, `ui/tmux/`, `ui/assets/`, core `ui/src/`
   routing/shell, or `>= 4` UI files) MUST run & pass the full-UI headless
   Chrome CDP suite (`./verifiers/test.sh --full-ui`) covering all surfaces
   (`Projects`, `Impromptu`, `Project Work`, `Board`, `Channels`, `Agents`,
   `Models`, `Usage`, `Settings`, `Plugin Graph`, `Command Palette`,
   `Feedback`, `Construction Mode`) via `ui/tests/full_ui_cdp_sweep_test.rs`
   plus all `impromptu_ui` CDP test targets.

```bash
./ui/scripts/build_frontend.sh --check
./verifiers/doctor.sh --strict
./verifiers/test.sh --ui         # feature-scoped fail-closed Chrome CDP (IMP_REQUIRE_CDP=1)
./verifiers/test.sh --full-ui    # mandatory after major UI/SDK/component/layout refactors
./verifiers/pre_push_audit.sh --skip-tests
```

--------------------------------------------------------------------------------

## 5. Visual Style & Consistent UI Evaluation Rubric

Every UI author, reviewer, and automated screenshot/DOM auditor must judge
surfaces consistently against
[`../../docs/VISUAL_STYLE.md`](../../docs/VISUAL_STYLE.md):

1.  **Four Evaluation Categories**:
    -   **`layout`**: Zero horizontal overflow (`<= 1px`), `CLS <= 0.02`, zero
        control or floating-pill overlaps, zero wrapped compact toolbar/tab
        rows, zero clipped placeholders or vertical clips, label clips `<= 4px`
        (or full-text `title`), contrast `>= 2.8:1` (`>= 4.5:1` target), mobile
        touch targets `>= 30×30px` (`--imp-touch-min: 44px`), visible text
        `>= 10px`, and zero broken SVGs/charts/images.
    -   **`messy_ui`**: Zero raw Markdown (`**`, `###`, `| col |`), raw HTML
        tags/entities, `undefined`/`NaN`/`[object Object]`, bare internal ID
        prefixes in user chrome, or idle desktop `"Pull to refresh"` leaks;
        wide rows (`>= 100px`) keep `:active` scale `>= 0.985` (buttons
        `>= 0.96`) and `rAF` frame delta `<= 50ms`.
    -   **`unpopulated`**: Zero `TODO`/`TBD`/`coming soon` placeholders, stuck
        loading skeletons/spinners, blank KPIs/open drawers, or `"0 reqs ·
        0 tok"` / all-offline seeded rosters when backing data exists; honest
        `— (shared pool)` / `— (no telemetry)` cells instead of fake `0`s.
    -   **`errors`**: Zero console/JS runtime errors, HTTP `>= 400` responses,
        visible error banners, or disconnected `window.__IMP_SSE_MUX` streams.
2.  **Fixed-Point Consistency Rule**:
    -   Anchor every finding to exact visible text/selector, viewport
        (`desktop`, `desktop_1280`, `tablet`, `mobile`, `mobile_ime`), and theme
        (`light` / `dark`), and deduplicate by `(category, surface, viewport)`.
    -   Never flag valid `<imp-state-card state="empty">` states, honest `—`
        fallbacks, or tooltip-backed single-line ellipsis (`title`). Once a
        surface satisfies `docs/VISUAL_STYLE.md`, repeat audits over unchanged
        state converge to zero findings.
