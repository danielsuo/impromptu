---
name: create-layout
description: >-
  Create and customize Impromptu UI layouts, .layout.json specs, tiled/floating
  panes, @imp/components views, OOP plugin.toml [[ui.blocks]] + <imp-frame>
  iframes, cross-pane selection sync, preserveDom SSE guards, <=768px mobile
  tab-collapse, and Store-backed multi-store views. Don't use for reusable
  table/chart/form/detail-pane contracts (ui-widgets), stateful interaction
  mechanics (ui-interactions), overall aesthetic/a11y briefs (web-ui-design),
  static CSS craft (ui-craft), or motion curves/springs (ui-animations).
tags:
  - ui
  - layout
  - workbench
  - pane
  - widget
  - store
---

# Creating Impromptu Layouts, Windows, Panes & Widgets

> **Building a view live for a user right now?** Call the **`ui_construct`**
> tool (`stage="shell"` -> `"skeleton"` -> `"controls"` -> `"live"` with a
> Tier-2 `view_spec`, or `"error"` if blocked — see
> `ui/skills/ui-construct/SKILL.md`) FIRST so connected browsers immediately
> open a live constructing `ui-construct` split pane via server→UI SSE instead
> of waiting silently.

Impromptu UI composes three clean layers without coupling domain policy into
`core/` or `ui/`:

1.  **Declarative Layout (`ui/core/layout.ts`, `ui/core/mount.ts`, `*.layout.json`)**:
    Container-width reflow (`<imp-shell>`, `<imp-split>`, `<imp-pane>`,
    `<imp-stack>`, `<imp-grid>`) plus Top-Layer overlays (`<imp-dialog>`,
    `<imp-drawer>`, `<imp-popover>`, `<imp-toast>`).
2.  **Plugin UIs (`plugins/*/ui/` & OOP `plugin.toml` `[[ui.blocks]]`)**:
    First-party `@imp/{theme,core,components}` modules and strict-CSP
    `<imp-frame>` (`/api/frame/{cap}`) iframes (`ui/core/transports/frame.ts`).
3.  **Userland & Store-Backed Views (`~/.config/impromptu/ui/`, `ui_construct`)**:
    Declarative layouts and Store-backed `ViewSpec` specs.

## MECE Boundary

-   **Use `create-layout`** (this skill): `.layout.json` layouts, Workbench pane
    composition, OOP `plugin.toml` `[[ui.blocks]]` (and legacy `[[widgets]]`) &
    `[[layouts]]`, `<imp-frame>` (`/api/frame`), `@imp/components` wiring,
    `preserveDom`, and `<=768px` mobile tab-collapse.
-   **Load sibling `ui/skills/` for**:
    -   End-to-end View Class & View Instance design, dashboard UX, 6-path Store
        data modeling, `ViewSpec` / `UiDocument` scaffolding & validation, and
        add/move/edit/fork/delete lifecycle -> **`views`**
        (`ui/skills/views/SKILL.md`), paired with **`ui-construct`**
        (`ui/skills/ui-construct/SKILL.md`) for live 4-stage SSE choreography.
    -   Table rollups, SVG curves, theme-matched `<select>`/trees, split detail
        panes, and sandboxed `<imp-frame>` (`window.impFrame`) widget contracts
        -> **`ui-widgets`** (`ui/skills/ui-widgets/SKILL.md`).
    -   Latched pull-to-refresh, `0ms` optimistic dismiss, keyboard/palette, URL
        state, scroll/focus retention -> **`ui-interactions`**.
    -   Aesthetic brief, UI copy, semantic HTML, ARIA/a11y, `Intl.*`, audits ->
        **`web-ui-design`**.
    -   Static spacing (`4px` grid), typography, OKLCH surfaces, radii, icons ->
        **`ui-craft`**.
    -   Frequency gates, `<300ms` caps, springs, `@starting-style`, GPU rules ->
        **`ui-animations`**.

--------------------------------------------------------------------------------

## 1. Core Plumbing Rules

-   **Strict TypeScript only**: Author frontend sources in `.ts` under
    `ui/theme/*.ts`, `ui/core/*.ts`, `ui/components/*.ts`, or `plugins/*/ui/*.ts`
    with zero `: any` escapes; compile via `./ui/scripts/build_frontend.sh`.
    Never author plain `.js` frontend files.
-   **Theme-safe tokens**: Style with `ui/theme/tokens.css` variables
    (`--imp-surface-{canvas,low,base,high,highest}`, `--imp-hairline`,
    `--imp-state-{hover,selected}`, `--imp-fg`, `--imp-muted`, `--imp-accent`,
    `--imp-ok`, `--imp-warn`, `--imp-bad`)—never fixed hex light/dark colors.
-   **Declarative `chrome` & `surface`**: Workbench `<imp-pane>` and
    `*.layout.json` specs accept `chrome: 'pane' | 'window' | 'none'` (default
    `'pane'` per-pane headers; `'window'` shell bar; `'none'` chromeless
    planes) and `surface: 'canvas' | 'low' | 'base' | 'high'` with 1px
    `--imp-hairline` seams.
-   **`preserveDom` SSE guard**: Any pane with inputs, filters, `<select>`s,
    scroll state, or expanded trees must preserve DOM across Store updates via
    `@imp/core` signals and keyed element attributes (`data-preserve-dom`)
    instead of wiping `innerHTML`.

-   **Reuse Library Components & Primitives First (`@imp/components` & `@imp/core`)**:
    Before writing custom HTML, bespoke card wrappers, or inline styles, compose
    `ui/components/` (`<imp-shell>`, `<imp-split>`, `<imp-pane>`, `<imp-stack>`,
    `<imp-grid>`, `<imp-scroll>`, `<imp-feed>`, `<imp-message>`, `<imp-composer>`,
    `<imp-omnibox>`, `<imp-list>`, `<imp-row>`, `<imp-table>`, `<imp-plot>`,
    `<imp-sparkline>`, `<imp-kpi>`, `<imp-field>`, `<imp-form>`, `<imp-select>`,
    `<imp-tabs>`, `<imp-menu>`, `<imp-popover>`, `<imp-dialog>`, `<imp-drawer>`,
    `<imp-toast>`, `<imp-badge>`, `<imp-chip>`, `<imp-state-card>`,
    `<imp-confirm-gate>`) and `ui/core/motion.ts` (`spring`, `presence`, `glide`).
    See `ui/skills/ui-widgets/SKILL.md` and `ui/components/README.md` for the full
    `@imp/components` contract list.

--------------------------------------------------------------------------------

## 2. Plugin UIs (`plugins/*/ui/`) vs. OOP Plugin `[[ui.blocks]]`

### First-Party Plugin UI (`plugins/<name>/ui/`)

1.  Register via `registerWorkbenchPlugin` (see `plugins/workbench/ui/shell.ts`,
    `plugins/models/ui/index.ts`, `plugins/swarm/ui/index.ts`), composing
    `@imp/theme`, `@imp/core`, and `@imp/components` (`ui/components/`).
2.  Keep plugin UIs isolated (`plugins/<a>/ui/` never imports `plugins/<b>/ui/`).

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

--------------------------------------------------------------------------------

## 3. Cross-Pane Sync & Responsive `<=768px` Collapse

-   **Cross-pane synchronization**: Coordinate shared selection/state via `@imp/core`
    reactive signals (`ui/core/state.ts`, `ui/core/reactive.ts`) and typed
    plugin buses (`plugins/swarm/ui/bus.ts`).
-   **Layout reflow (`ui/core/layout.ts`, `plugins/workbench/ui/layouts/default.layout.json`)**:
    Container-width reflow across `wide` / `medium` / `compact` tiers without DOM
    reparenting, `<= 768px` bottombar safe-area strip (`plugins/workbench/ui/bottombar.ts`),
    and collapsible `0 px`-at-idle thread pane (`plugins/workbench/ui/shell.ts`).
-   **Avoid fixed viewport heights/widths**: Use `min-width: 0` and `height: 100%`.

--------------------------------------------------------------------------------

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
