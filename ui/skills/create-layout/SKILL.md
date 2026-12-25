---
name: create-layout
description: >-
  Create and customize Impromptu UI layouts, .layout.json specs, tiled/floating
  panes, @imp/components views, OOP plugin.toml [[ui.blocks]] + <imp-frame>
  iframes, cross-pane selection sync, preserveDom SSE guards, <=768px mobile
  tab-collapse, and multi-store views. Skip for table/chart/form/detail-pane
  contracts (ui-widgets), stateful interactions (ui-interactions),
  aesthetic/a11y briefs (web-ui-design), static CSS craft (ui-craft), or motion
  curves/springs (ui-animations).
tags:
  - ui
  - layout
  - workbench
  - pane
  - widget
  - store
---

# Creating Impromptu Layouts, Windows, Panes & Widgets

> **Building a view live for a user?** Call **`ui_construct`** FIRST
> (`stage="shell"` -> `"skeleton"` -> `"controls"` -> `"live"` with a Tier-2
> `view_spec`, or `"error"` if blocked; `ui/skills/ui-construct/SKILL.md`) so
> connected browsers open a live constructing split pane via server→UI SSE
> instead of waiting silently.

Impromptu UI composes three layers without coupling domain policy into `core/`
or `ui/`:

1.  **Declarative Layout** (`ui/core/layout.ts`, `ui/core/mount.ts`,
    `*.layout.json`): Container-width reflow (`<imp-shell>`, `<imp-split>`,
    `<imp-pane>`, `<imp-stack>`, `<imp-grid>`) plus Top-Layer overlays
    (`<imp-dialog>`, `<imp-drawer>`, `<imp-popover>`, `<imp-toast>`).
2.  **Plugin UIs (`plugins/*/ui/` & OOP `plugin.toml` `[[ui.blocks]]`)**:
    First-party `@imp/{theme,core,components}` modules and strict-CSP
    `<imp-frame>` (`/api/frame/{cap}`) iframes (`ui/core/transports/frame.ts`).
3.  **Userland & Store-Backed Views** (`~/.config/impromptu/ui/`,
    `ui_construct`): Declarative layouts and Store-backed `ViewSpec` specs.

## MECE Boundary

-   **Use `create-layout`**: `.layout.json` layouts, Workbench pane composition,
    OOP `plugin.toml` `[[ui.blocks]]` (and legacy `[[widgets]]`) &
    `[[layouts]]`, `<imp-frame>` (`/api/frame`), `@imp/components` wiring,
    `preserveDom`, and `<=768px` mobile tab-collapse.
-   **Load sibling `ui/skills/` for**:
    -   View Class/Instance design, dashboard UX, 6-path Store data modeling,
        `ViewSpec`/`UiDocument` validation, and lifecycle -> **`views`**
        (`ui/skills/views/SKILL.md`; pair with **`ui-construct`** for live
        4-stage SSE).
    -   Table rollups, SVG curves, `<select>`/trees, split detail panes, and
        `<imp-frame>` (`window.impFrame`) widget contracts -> **`ui-widgets`**
        (`ui/skills/ui-widgets/SKILL.md`).
    -   Latched PTR, `0ms` optimistic dismiss, keyboard/palette, URL state,
        scroll/focus retention -> **`ui-interactions`**.
    -   Aesthetic brief, copy, semantic HTML, ARIA/a11y, `Intl.*`, audits ->
        **`web-ui-design`**.
    -   Static spacing (`4px` grid), typography, OKLCH surfaces, radii, icons ->
        **`ui-craft`**.
    -   Frequency gates, `<300ms` caps, springs, `@starting-style`, GPU rules ->
        **`ui-animations`**.

## 1. Core Plumbing Rules

-   **Strict TypeScript only**: Author `.ts` under `ui/theme/*.ts`,
    `ui/core/*.ts`, `ui/components/*.ts`, or `plugins/*/ui/*.ts` with zero
    `: any` escapes (never plain `.js`); build via
    `./ui/scripts/build_frontend.sh`.
-   **Theme-safe tokens**: Use `ui/theme/tokens.css` variables
    (`--imp-surface-{canvas,low,base,high,highest}`, `--imp-hairline`,
    `--imp-state-{hover,selected}`, `--imp-fg`, `--imp-muted`, `--imp-accent`,
    `--imp-ok`, `--imp-warn`, `--imp-bad`)—never fixed hex light/dark colors.
-   **Declarative `chrome` & `surface`**: `<imp-pane>` and `*.layout.json`
    accept `chrome: 'pane' | 'window' | 'none'` (default `'pane'` headers;
    `'window'` shell bar; `'none'` chromeless) and
    `surface: 'canvas' | 'low' | 'base' | 'high'` with 1px `--imp-hairline`
    seams.
-   **`preserveDom` SSE guard**: Panes with inputs, filters, `<select>`s, scroll
    state, or expanded trees must preserve DOM across Store updates via
    `@imp/core` signals and keyed attributes (`data-preserve-dom`), never wiping
    `innerHTML`.
-   **Reuse `@imp/components` & `@imp/core` first**: Before writing custom HTML,
    card wrappers, or inline styles, compose shipped `ui/components/` primitives
    and `ui/core/motion.ts` (`spring`, `presence`, `glide`). See
    `specs/visual-style.md` §7 (canonical Pattern -> Shared Primitive map),
    `ui/dist/llms.txt`, `ui/dist/custom-elements.json`,
    `ui/skills/ui-widgets/SKILL.md`, and `ui/components/README.md`.
-   **Mandatory 2-line UI Generalization Check** (before editing any UI):
    1.  *Sibling scan*: Grep all `plugins/*/ui/` for every other view sharing
        the element or interaction.
    2.  *Abstraction call*: Reuse/extend the owning primitive in
        `specs/visual-style.md` §7, extract into `ui/components/` or `ui/core/`
        on the rule of two (`>= 2` views; no speculative 1-caller wrappers or
        `plugins/<a>/ui` -> `plugins/<b>/ui` imports), or stay local with a
        1-line domain-unique rationale. Split large migrations into
        shared-primitive-first plus a queued sibling-adoption slice; graduate
        `2x`-repeated UI feedback into a shared primitive + verifier check.

## 2. Plugin UIs (`plugins/*/ui/`) vs. OOP Plugin `[[ui.blocks]]`

### First-Party Plugin UI (`plugins/<name>/ui/`)

1.  Register via `registerWorkbenchPlugin` (see `plugins/workbench/ui/shell.ts`,
    `plugins/models/ui/index.ts`, `plugins/swarm/ui/index.ts`), composing
    `@imp/theme`, `@imp/core`, and `@imp/components` (`ui/components/`).
2.  Keep plugin UIs isolated (`plugins/<a>/ui/` never imports
    `plugins/<b>/ui/`).
3.  **CRUD creation buttons (`#pane-topbar`)**: Publish primary create actions
    via `imp-workbench-view-actions` with `role: 'create'` (icon-only `plus`,
    `ariaLabel`/`title` `'New <entity>'`, default `hasPopup: 'dialog'`, optional
    `onPointerDown` prefetch, offline `disabled` when non-outbox) so they
    default immediately inline-start of refresh (left in LTR, right in RTL;
    user-movable via `workbench.actions.{move_create,reset}`, context menu,
    long-press, or `Alt+ArrowLeft`/`Alt+ArrowRight`). Hide redundant in-page
    header `New <x>` / refresh buttons inside `workbench.shell` (no icon+text
    header CTA), and keep standalone headers ordered `[plus, refresh]`
    icon-only (`specs/workbench.md`).
4.  **Reusable auxiliary views (`[[ui.pages.aux_views]]`)**: Declare up to `4`
    typed sub-views per page (`contexts` subset of `hover | glance | inline`,
    each claimed once; `max_rows` `1..=5`; `size_slot` `sm | md`) backed by a
    verified `imp.view@1`/`imp.doc@1` `spec_ref` (`ui/` or `assets/`, outside
    `dist/`) or, for compiled Ring 1 `mode = "module"` pages only, an owned
    `[[ui.blocks]]` `block` enriched via `pageHooks` (`auxData`, `getAuxData`,
    or `renderAuxView` calling `ctx.update`). Workbench's lazy `mountAuxView`
    (`plugins/workbench/ui/aux_views.ts`) renders them uniformly on
    `[data-imp-aux="hover|glance|inline"]` (`<= 20rem`, `0 B` cold boot,
    `preserveDom`, `'—'` honesty, non-recursive, suppressed on coarse mobile
    touch hover, read-only clamped with `Capability::Widgets` on Ring 2/3).

### Out-of-Process Plugin Blocks (`plugin.toml` + `<imp-frame>`)

Use `plugin.toml` for zero-core-edit extensions (`[plugins].paths` /
`[plugins].roots`, or `[panes].paths` / `[windows].paths`), granting
`allow = ["widgets"]` explicitly under `[plugins.<name>]`:

```toml
name = "my-plugin"
version = "0.1.0"
cmd = ["./bin/my-plugin"]
handshake = true

[[ui.blocks]]
kind = "my_plugin.ops-board"
title = "Ops Board"

[ui.blocks.capabilities]
capabilities = ["ui.read", "state.read:agents", "state.read:board_items"]
reads = ["agents", "board_items"]

[[ui.blocks.representations]]
paradigm = "imp.frame@1"
min_version = 1
max_version = 1
display_modes = ["pane", "drawer", "float", "fullscreen"]
offline = "online_only"
entry = "ui/dist/ops_board.js"
```

-   **`imp.frame@1` (`<imp-frame>`, `POST /api/frame` -> single-use
    `GET /api/frame/{cap}`)**: Enforces `blob:`-free `default-src 'none'`,
    `connect-src 'none'`, `sandbox allow-scripts`, and per-request CSP nonces
    (`ui/src/frame.rs`), links versioned `theme.css` (`ui/theme/tokens.css`
    tokens), serves cap-scoped CORS assets under
    `/plugin-assets/<plugin>/<sha16>/<cap>/` (and
    `/user-assets/<sha16>/<cap>/`), and syncs theme/state via frozen
    `window.impFrame` over a private `MessageChannel`
    (`ui/core/transports/frame.ts`). Legacy `[[widgets]]` entries (still checked
    by `imp ui check`, with explicit `tables = [...]` failing closed with `403`
    otherwise) are adapted read-only as sandboxed `imp.frame@1` (or `imp.view@1`
    for `mode = "spec"`) blocks.
-   **`imp.module@1` (first-party only)**: Loads ES2022 modules in the main
    frame over `/plugin-assets/<plugin>/<sha16>/ui/*` strictly when
    server-stamped `trust === "first-party"`.

## 3. Cross-Pane Sync & Responsive `<=768px` Collapse

-   **Cross-pane sync**: Coordinate shared selection/state via `@imp/core`
    reactive signals (`ui/core/state.ts`, `ui/core/reactive.ts`) and typed
    plugin buses (`plugins/swarm/ui/bus.ts`).
-   **Layout reflow** (`ui/core/layout.ts`,
    `plugins/workbench/ui/layouts/default.layout.json`): Container-width reflow
    across `wide` / `medium` / `compact` tiers without DOM reparenting,
    `<= 768px` bottombar safe-area strip (`plugins/workbench/ui/bottombar.ts`),
    and collapsible `0 px`-at-idle thread pane
    (`plugins/workbench/ui/shell.ts`).
-   **No fixed viewport sizes**: Use `min-width: 0` and `height: 100%`.
-   **Component-first pane slide-in/out** (`ui/skills/ui-animations/SKILL.md`
    §2): Route split detail panes, collapsible rails/outlines, drawers (overlay
    and `pin="docked"`), sheets, and drill-ins through `<imp-pane>` (`slidePane`
    / `pane.slide`, `data-slide-side`), `<imp-split>`, `<imp-drawer>`,
    `<imp-sheet>`, or `<imp-nav-stack>` — `140-180ms` enter / `100-130ms` exit
    (`zeta = 1.0`, `translate3d` + `opacity` only, never `> 250ms`, no bespoke
    instant `hidden` toggles or `width`/grid transitions). Desktop/tablet slides
    inline `start`/`end`; mobile uses horizontal push/pop for hierarchical
    detail (preserving edge swipe-back) and vertical `<imp-sheet>` (preserving
    detent drag + keyboard/safe-area clamping). Keep cold mount/deep-links
    (`withHydrating`), already-open item swaps, splitter drags, tier resizes,
    and lateral primary tab/view switches at `0ms`; mark exiting panes `inert`
    + non-hit-testable immediately, guard CSS hides with
    `:not([data-slide-state='exiting'])`, flip `start`/`end` in `dir="rtl"`, and
    settle in `0ms` under `prefers-reduced-motion: reduce`,
    `[data-motion="none"]`, and `--imp-motion-scale: 0`.

## 4. Declarative Layouts & Verification

-   **Workbench layout (`plugins/workbench/ui/layouts/default.layout.json`)**:
    Standard `ui/core/mount.ts` JSON tree (`imp-shell`, `topbar`, 4-view `views`
    deck, collapsible `thread`, `bottombar`).
-   **Component & layout inventory (`verifiers/doctor.sh --strict`)**: Keep
    `plugins/flywheel/skills/flywheel/references/ui-feature-map.md`,
    `ui/dist/llms.txt`, and `ui/dist/custom-elements.json` synced via
    `./ui/scripts/build_frontend.sh`.

```bash
./ui/scripts/build_frontend.sh
./ui/scripts/build_frontend.sh --check
./verifiers/doctor.sh --strict
```
