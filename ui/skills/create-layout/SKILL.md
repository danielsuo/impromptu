---
name: create-layout
description: >-
  Create and customize Impromptu UI layouts, .tmux windows, tiled/floating
  panes, TypeScript W[kind] widgets, OOP plugin.toml [[widgets]] + /widget_frame
  iframes, IMP_COMPONENTS composition, cross-pane pane.select sync,
  preserveDom SSE guards, <=768px mobile tab-collapse, and Store-backed
  multi-store windows. Don't use for reusable table/chart/form/detail-pane
  contracts (ui-widgets), stateful interaction mechanics (ui-interactions),
  overall aesthetic/a11y briefs (web-ui-design), static CSS craft (ui-craft), or
  motion curves/springs (ui-animations).
tags:
  - ui
  - layout
  - window
  - pane
  - widget
  - tmux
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
`core/` or `ui/tmux/`:

1.  **Structural Layout (`ui/tmux/` & `.tmux` scripts)**:
    `Session -> Window -> SplitNode -> Pane` plus floating mounts (`window-bar`,
    `toast`, `omni`, `popup`).
2.  **Widgets (`window.TMUX_WIDGETS[kind]` & OOP `plugin.toml` `[[widgets]]`)**:
    First-party TypeScript modules (`I().registerWidget`) and out-of-process
    plugin modules or strict-CSP `/widget_frame` iframes (`window.IMP_WIDGET`).
3.  **Store-Backed Windows (`/api/windows`, `/api/stores`)**: Declarative
    `window` nodes in `Store` (`panes[]`, `floating[]`, `stores[]`, `layout`,
    `script`) shared and activated across mounted `[[stores]]`.

## MECE Boundary

-   **Use `create-layout`** (this skill): `.tmux` layouts, `W[kind]` /
    `registerWidget` plumbing, OOP `plugin.toml` `[[widgets]]` & `[[layouts]]`,
    `/widget_frame`, `IMP_COMPONENTS` (`I().ui()`) wiring, `pane.select` +
    `COMPANION_PREFS` sync, `preserveDom`, `<=768px` mobile tab-collapse, and
    Store `/api/windows`.
-   **Load sibling `ui/skills/` for**:
    -   Table rollups, SVG curves, theme-matched `<select>`/trees, split detail
        panes -> **`ui-widgets`** (`ui/skills/ui-widgets/SKILL.md`).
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
    `ui/assets/*.ts`, `ui/components/*.ts`, or `plugins/*/assets/*.ts` with zero
    `any` escapes; compile via `./ui/scripts/build_frontend.sh`. Never author
    plain `.js` frontend files.
-   **Theme-safe tokens**: Style with `assets/tokens.css` variables
    (`--imp-surface-{canvas,low,base,high,highest}`, `--imp-hairline`,
    `--imp-state-{hover,selected}`, `--bg`, `--surface`, `--soft`, `--bd`,
    `--fg`, `--muted`, `--accent`, `--ok`, `--warn`, `--err`)—never fixed hex
    light/dark colors.
-   **Declarative `chrome` & `surface`**: Pane specs and `/api/windows` accept
    `chrome: 'pane' | 'window' | 'none'` (default `'pane'` per-pane headers;
    `'window'` window-bar pane menu; `'none'` chromeless planes like
    `channels.tmux` with hotkeys/palette/`Layouts` menu) and
    `surface: 'canvas' | 'low' | 'base' | 'high'` with 1px `--imp-hairline`
    seams.
-   **`preserveDom` SSE guard**: Any pane with inputs, filters, `<select>`s,
    scroll state, or expanded trees must opt into DOM preservation:

    ```ts
    I().registerWidget({
      kind: 'my-view',
      title: 'My View',
      splitMenu: true,
      preserveDom: true,
      render: (body, pane, ctx) => {
        body.dataset.preserveDom = pane.kind || 'my-view';
        // Patch keyed children or guard signatures instead of body.innerHTML = ''
      },
    });
    ```

-   **Reuse Library Components & Primitives First (`IMP_COMPONENTS` /
    `I().ui()`)**: Before writing custom HTML, bespoke card wrappers, or inline
    styles, compose `@imp/components` & `@imp/motion` primitives (`createFeed`,
    `createComposer`, `createList`, `createItemRow`, `createTable`,
    `createBoard`, `createFilterBar`, `createTimeseriesChart`,
    `createStreamLog`, `createDetailKV`, `createKpiStrip`, `createStateCard`,
    `createCard`, `createBanner`, `createMenu`, `createPopup`, `createButton`,
    `createBadge`, `createField`, `createTabs`, `createDrawerHost`
    (`ui/components/drawer.ts`), shared formatting helpers
    (`ui/components/format.ts`), `resolveQuotaRegime`
    (`ui/components/quota_norm.ts`), `IMP_MOTION`,
    `reconcileConstructionTree` / `animateConstructionStage` in
    `ui/components/construction.ts`). See `ui/skills/ui-widgets/SKILL.md` and
    `ui/components/README.md` for the full `@imp/components` contract list.

--------------------------------------------------------------------------------

## 2. Built-In Tiled Widgets (`W[kind]`) vs. OOP Plugin `[[widgets]]`

### Built-In Tiled Widget (`ui/assets/*.ts`)

1.  Register via `I().registerWidget({ kind, title, preserveDom, render })` (or
    `window.TMUX_WIDGETS[kind]` fallback):

    ```ts
    (() => {
      const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
      const I = (): ImpApi => window.IMP!;
      const C = (): Partial<ImpComponentApi> => I().ui?.() || {};
      const render = (body: HTMLElement, pane: TmuxPane, _ctx: TmuxWidgetContext) => {
        body.dataset.preserveDom = pane.kind;
        const st = I().state();
        body.replaceChildren(
          C().createStateCard?.({
            state: 'info',
            title: 'Nodes',
            message: `${(st.nodes || []).length} in Store`,
          }) || I().el('div', {}, `Nodes: ${(st.nodes || []).length}`),
        );
      };
      if (typeof I()?.registerWidget === 'function') {
        I().registerWidget({ kind: 'my-view', title: 'My View', splitMenu: true, preserveDom: true, render });
      } else {
        W['my-view'] = render;
      }
    })();
    ```

2.  Add new `ui/assets/*.ts`, `ui/core/`, `ui/widgets/`, or `ui/components/*.ts`
    modules to `ui/src/tmux_ui/assets.rs` (`combined_widgets_js`,
    `COMPONENT_MODULES`, `CORE_SUBMODULES`, `WIDGET_MODULES`) and list the
    kind in `window.TMUX_SPLIT_KINDS` (`ui/widgets/bar/floating.ts`).

### Out-of-Process Plugin Widgets (`plugin.toml` + `/widget_frame`)

Use `plugin.toml` for zero-core-edit extensions (`[plugins].paths` /
`[plugins].roots`, or `[panes].paths` / `[windows].paths`):

```toml
name = "my-plugin"
version = "0.1.0"
cmd = ["./bin/my-plugin"]
handshake = true

[[widgets]]
kind = "ops-board"
title = "Ops Board"
mode = "iframe" # "module" (.js) or "iframe" (strict-CSP /widget_frame)
entry = "assets/ops_board.html"
tables = ["agents", "board_items"] # Allowlist; fail-closed 403 otherwise

[[layouts]]
name = "ops"
entry = "layouts/ops.tmux"
```

-   **`mode = "iframe"` (`/widget_frame`)**: Enforces `default-src 'none'`,
    `connect-src 'none'`, injects `tokens.css`, syncs `widget.theme`
    `postMessage`, and exposes `window.IMP_WIDGET`: `onUpdate(fn)`,
    `table(name)`, `store(op, payload)`, `action(cmd, payload)`,
    `emit(kind, payload)`.
-   **`mode = "module"`**: Loads `<kind>.js` into `window.TMUX_WIDGETS` with
    `IMP` + `IMP_COMPONENTS`.

--------------------------------------------------------------------------------

## 3. Cross-Pane Sync & Responsive `<=768px` Mobile Collapse

-   **Cross-pane `pane.select` synchronization**: Primary/detail panes publish
    selection via `ctx.emit('pane.select', { window: ctx.win.id, pane: pane.id,
    node_id, agent_id, model_id, tag_filter })`. Detail panes listen for
    selection changes and re-render only their scoped data; if no companion pane
    is open in the active window, fall back cleanly to an `<imp-popup>` detail
    modal (see `ui-widgets/references/detail-panes.md`).
-   **Companion ordering (`COMPANION_PREFS`)**: Register pane pairings in
    `ui/core/workspace/layout.ts` for predictable mobile/split companions.
-   **Desktop multi-pane -> `<=768px` mobile tab-collapse**:
    -   Multi-pane windows collapse into `.pane-switcher` underline tabs (`38px`
        desktop, `44px` mobile) with edge-fade masks and a `⋯` action menu.
    -   Single-pane windows (`has-single-pane-win`) and
        `.phone-pane-slot.is-single` hide redundant `.pane-hdr` chrome.
    -   `.is-phone-stack` uses touch-draggable `.phone-stack-gutter` seams;
        `channels`/`channel-feed`/`thread` use `isSlackMobileNav` single-view
        drill-down with Back navigation.
    -   Avoid fixed viewport heights/widths; use `min-width: 0` and `height: 100%`.

--------------------------------------------------------------------------------

## 4. Creating & Saving Window Layouts

-   **Static `.tmux` layout**: Edit `ui/layouts/default.tmux` or a plugin's
    `layouts/*.tmux` (`new-window -n "Name" -k kind -T "Title" -S '{...}'`,
    `split-window -t pN -h|-v -r 0.5 -k kind -T "Title"`, `select-layout`,
    `select-window`, `display-floating`).
-   **Dynamic Store Window**: `POST /api/windows` with `{ title, panes: [{ kind,
    title, spec?, store_id? }], floating?, stores?, layout?, activate? }` and
    activate with `POST /api/windows/activate` (`{ id }`).
-   **Multi-store views**: Set `store_id` per pane spec, query
    `/api/windows?stores=all`, or call `I().setStoresFilter('all')` to aggregate
    `/api/state?stores=all`.

--------------------------------------------------------------------------------

## 5. Shipped Layouts, Presets & Registered Widgets Inventory

Reuse existing layouts, presets, and widgets (`doctor.sh --strict` `#11i`):

-   **Layouts (`ui/layouts/*.tmux`)**: `agents.tmux`, `channels.tmux`,
    `components.tmux`, `default.tmux`, `models.tmux`, `settings.tmux`,
    `usage.tmux`.
-   **`ViewSpec` Presets (`ui/presets/*.view.json`)**:
    `activity_pulse.view.json`, `store_explorer.view.json`,
    `tasks_board.view.json`.
-   **Widget Kinds (`registerWidget`)**:
    -   *Chrome, Navigation & Overlays*: `window-bar`, `window-tabs`,
        `layout-picker`, `store-picker`, `nav-trail`, `header-actions`,
        `plugin-controls`, `pet-pill`, `omni-btn`, `chat-btn`, `quota-btn`,
        `theme-toggle`, `refresh`, `info-btn`, `settings-btn`,
        `mobile-feedback`, `update-pill`,
        `tmux-cmd`, `toast`, `popup`, `omni`, `aux-pane`, `aux-toggle`,
        `input-prompt`, `inbox-toggle`, `friction-insights`, `friction-toggle`,
        `getting-started`, `thread-branches`, `feedback`, `feedback-triage`,
        `feedback-fab`, `settings`, `component-gallery`.
    -   *Impromptu, Store, Tape & Skills*: `nodes`, `node-detail`,
        `conversation`, `edges`, `events`, `tags`, `health`, `roadmap`,
        `skills`, `trajectory`, `pet`.
    -   *Agents & Projects*: `agents`, `agent-manager`, `agent-detail`,
        `projects`, `project-detail`.
    -   *Models & Usage*: `models`, `model-agents`, `usage-quota`.
    -   *Channels*: `channels`, `channel-feed`, `thread`.
    -   *Generic / Sandboxed*: `html-widget`, `sandbox-widget`, `view`,
        `view-spec`.

## Verification

```bash
./ui/scripts/build_frontend.sh
./ui/scripts/build_frontend.sh --check
./verifiers/doctor.sh --strict
```
