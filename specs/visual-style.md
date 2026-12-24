---
title: Visual Style, Component Reference & Evaluation Rubric
status: landed
summary: Calm operational workbench tokens, component rules, and UI rubric.
updated: 2026-12-24
---

# Impromptu Visual Style, Component Reference & Evaluation Rubric

Authoritative visual design philosophy, token and component specification,
behavioral interaction floor, and evaluation rubric for Impromptu web surfaces
(`ui/`, `plugins/*/assets/`, `ViewSpec` presets, and sandboxed `<imp-frame>`
embeds). Both human authors and automated visual/UI auditors must evaluate
against this single reference so aesthetic direction, component usage, and
defect severity converge to a deterministic fixed point.

For compositional plumbing (`@imp/*` SDK, `.tmux` layouts, `ui/core/`), pair
with `plugins/flywheel/skills/flywheel/references/ui-architecture.md` and
`ui/skills/web-ui-design/SKILL.md`. For Rust and TypeScript code standards, see
[`code-style.md`](code-style.md).

--------------------------------------------------------------------------------

## 1. Visual Philosophy ("Calm Operational Workbench")

Impromptu is a high-density operational workbench for multi-agent coordination,
live event streams, model/quota telemetry, and composable panes — **not** an
editorial landing page or generic SaaS card gallery. Every visual decision must
honor five foundational axioms:

1.  **Clarity Through Tonal Restraint (60 / 30 / 10)**:
    -   Let quiet neutral surfaces carry structure (`~60%` canvas, `~30%`
        layered surface tiers, `~10%` semantic/accent emphasis).
    -   Spend visual boldness in **one** focal point per pane (active tab,
        primary CTA, active selection, or focal status). Keep chrome quiet so
        content, diffs, traces, and charts lead.
2.  **Structure via Elevation & Hairlines, Never Heavy Borders**:
    -   Separate planes with subtle OKLCH lightness steps (`>= 0.032` L delta
        per tier) and translucent `--imp-hairline` / `--imp-hairline-strong`
        seams rather than high-contrast boxes or heavy drop shadows.
    -   Use real CSS borders for tables, structural splitters, and focus rings;
        use layered translucent `--shadow-border` / `--shadow-float` rings for
        elevated cards, popovers, and modals.
3.  **Composition Over Invention**:
    -   Never author bespoke CSS cards, message rows, filter toolbars, tables,
        popups, or charts when `@imp/components` (`ui/components/`) or Tier-2
        `ViewSpec` (`ui/core/view_spec.ts`) already provides the primitive.
    -   All visual styling flows from the single token cascade in
        `ui/assets/tokens.css`
        (`@layer kernel, tokens, base, components, widgets, overrides`). Zero
        raw `#hex` colors outside token definitions, zero `!important` overrides
        in widgets, and zero parallel styling systems.
4.  **Data & State Honesty Over Cosmetic Continuity**:
    -   Never mask uninstrumented, shared-pool, or empty telemetry as `0`, never
        extrapolate finer time windows by dividing coarser ones, and never leave
        stale loading skeletons or placeholder text (`TODO`, `TBD`,
        `Coming soon`) in populated or seeded operational surfaces.
    -   Distinguish intentional empty states (`<imp-state-card>` with a clear
        explanation and next action) from broken unpopulated panels.
5.  **Motion That Earns Its Frame Budget**:
    -   Animation must clarify spatial origin, state transitions, or user
        feedback. Keyboard-triggered daily actions (`Mod+K`, autocomplete) must
        remain `0ms`. Interactive transitions stay `<= 220ms`, compositor-only
        (`transform`, `opacity`, documented `clip-path`), and honor
        `prefers-reduced-motion: reduce`.

--------------------------------------------------------------------------------

## 2. Color, Surface Tiers & Contrast System (`ui/assets/tokens.css`)

All colors are defined in perceptually uniform OKLCH using `light-dark(...)` and
`color-mix(in oklab, ...)` so light and dark themes remain harmonious without
duplicating widget rules.

### 2.1 Five-Tier Surface Ladder & Semantic Aliases

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Token (Canonical + Alias) | Role | Light / Dark L-Step Discipline | Usage Rule |
|---|---|---|---|
| `--imp-surface-canvas` (`--bg`, `--surface-1`) | App backdrop, gutters, chrome void | `0.935` light / `0.145` dark | Workspace stage background; never used for elevated cards. |
| `--imp-surface-low` (`--imp-surface-container-low`) | App header, pane headers, list rows, cards | `0.966` light / `0.188` dark | Subtle structural chrome & quiet resting rows/cards. |
| `--imp-surface-base` (`--surface`, `--surface-2`) | Active pane surface, base cards, option popups | `#ffffff` light / `0.228` dark | Primary reading plane for feeds, forms, tables, and details. |
| `--imp-surface-high` (`--soft`, `--surface-3`) | Header controls, `<select>`, inputs, tonal buttons | `0.932` light / `0.275` dark | Interactive controls and grouped sub-panels inside base panes. |
| `--imp-surface-highest` (`--imp-surface-container-highest`) | Active window tabs, emphasized raised controls | `0.892` light / `0.325` dark | Highest non-floating surface step (`ΔL >= 0.032` per tier). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.2 Foreground, Accent & Semantic Status Tokens

-   **Foregrounds**: `--fg` (primary text/values), `--muted` (secondary labels,
    timestamps, metadata), `--accent` + `--accent-fg` (primary CTA & active
    indicators).
-   **Semantic Statuses**: `--ok` / `--working` (green: healthy, active,
    running), `--warn` / `--waiting` (amber: stale, blocked, in review,
    reconnecting), `--bad` / `--err` (red: offline, error, destructive),
    `--info` (blue-cyan: neutral informational banner).
-   **Tonal Containers**: Every semantic color has a paired container & ink
    token (`--imp-{accent,ok,warn,bad,info}-container` and
    `--imp-on-{accent,ok,warn,bad,info}-container`) plus `--imp-scrim` for modal
    backdrops (`blur(4px)`). Always pair status color with an icon, status dot
    (`<imp-dot>`), or explicit text label — never color alone.
-   **Charts**: Use `--imp-chart-1` through `--imp-chart-8`
    (`--imp-chart-1: var(--accent)`, `--imp-chart-2: var(--working)`,
    `--imp-chart-3: var(--waiting)`), `--chart-threshold`,
    `--chart-overload-band`, `--chart-breach-warn`, and `--chart-breach-bad`.

### 2.3 Theme Parity & Contrast Floors

1.  **Theme switching**: Set `color-scheme: light dark` on `:root` and explicit
    `color-scheme: light` / `dark` on `html[data-theme="light"|"dark"]`, `body`,
    `dialog`, `.imp-modal`, `select`, and `select::picker(select)` so native
    scrollbars and `<select>` dropdown popups never render dark-on-dark or
    light-on-light.
2.  **WCAG AA target & hard audit floor**:
    -   Design target: `>= 4.5:1` contrast for all body copy, badges, inputs,
        and placeholders (`color-mix(in oklch, var(--fg) 66%, var(--surface))`
        with `opacity: 1`); `>= 3.0:1` for large headings, icons, pane collapse
        controls (resting opacity `>= 0.88`), and `:focus-visible` rings.
    -   Automated DOM audit hard gate (`min_contrast_ratio`): **fail (`P1`)**
        any visible label, heading, or button whose computed
        foreground/background contrast falls below **`2.8:1`**.
3.  **Focus visibility**: Global `:focus-visible` renders `outline: 2px solid
    var(--accent); outline-offset: 2px; box-shadow: 0 0 0 3px
    var(--imp-ring-active)` across links, buttons, inputs, selects, tabs,
    menuitems, options, and `.imp-row-trigger`. Never write `outline: none`
    without an unmistakable token-backed replacement (only inner borderless
    inputs inside a `:focus-within`-ringed container like `.imp-filter-search`
    may suppress the inner outline).

--------------------------------------------------------------------------------

## 3. Three-Role Interactive Grammar & Control Hierarchy

`ui/assets/tokens.css` enforces an unlayered 3-role interactive grammar so users
immediately distinguish primary actions, navigation, and filters across every
widget:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Role | Visual Treatment | Canonical Selectors / Components | Anti-Pattern to Reject |
|---|---|---|---|
| **1. Primary CTA** | Solid `--accent` fill, `--accent-fg` text, `font-weight: 600`; disabled at `opacity: 0.45` | `.w-btn-primary`, `.imp-btn.is-primary`, `.imp-btn-filled`, `.imp-composer-btn:not(.is-empty)`, `.imp-fab` | Multiple competing solid `--accent` buttons in one toolbar, or custom blue hex buttons. |
| **2. Navigation Tab** | Elevated surface (`--imp-surface-base` light / `--imp-surface-highest` dark) + `2px` `--accent` bottom underline (animated via `attachSlidingIndicator`) | `.w-win-tab.active`, `.imp-tabs:not(.is-pills) .imp-tab.is-active`, `.pane-pill.active` | Using pill fill + bottom border simultaneously, or wrapping tab bars onto two rows. |
| **3. Filter / Segmented Chip** | `--imp-accent-container` fill, `1px` translucent `--accent` border (`44%`), `--imp-on-accent-container` text, `font-weight: 600` | `.imp-btn-tonal[aria-pressed="true"]`, `.imp-tabs.is-pills .imp-tab.is-active`, `.w-pill-btn.active` | Styling filter chips as solid primary CTAs or unstyled grey text. |
| **4. Compact Read-Only Badge** | High-density tag/status pill (`min-height: 22px`, `padding: 2px 8px`) with semantic dot/tint | `.imp-badge`, `.imp-state-pill`, `[data-node-row-tags] .imp-badge` | Stretching read-only badges to `44px` mobile touch height and exploding row density. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 4. Typography, Hierarchy, Spacing, Radii & Elevation

### 4.1 Type Scale & Hierarchy

-   **Font stacks**: `--imp-font-sans` (`ui-sans-serif, system-ui, ...`) for UI
    and prose; `--imp-font-mono` (`ui-monospace, SFMono-Regular, ...`) strictly
    for code, identifiers, paths, and raw logs — never as decorative costume.
-   **Scale (`14px` body baseline)**:
    -   `--imp-fs-2xs`: `0.6875rem` (`11px`) — hard minimum for micro-metadata;
        never render visible text smaller than **`10px`** (`max_tiny_text_count`
        audit floor).
    -   `--imp-fs-xs`: `0.75rem` (`12px`) — toolbars, badges, table cells, pane
        chrome.
    -   `--imp-fs-sm`: `0.8125rem` (`13px`) — card titles, compact rows,
        secondary controls.
    -   `--imp-fs-base`: `0.875rem` (`14px`) — default body & message prose
        (`line-height: 1.45`).
    -   `--imp-fs-md` (`1rem` / `16px`), `--imp-fs-lg` (`1.125rem` / `18px`),
        `--imp-fs-xl` (`clamp(1.125rem, 1rem + 0.5vw, 1.375rem)`).
-   **Four-tier semantic hierarchy**: At uniform sizes (`13-14px`), separate
    roles by weight and tone (`value: 600 / --fg`, `label: 500 / --fg`,
    `body: 400 / --fg`, `meta: 400 / --muted`). Never flatten a card or row into
    uniform weight/color text.
-   **Measure, wrapping & numerals**:
    -   `--imp-measure: 68ch` on `.imp-prose` (`45-75ch` comfortable reading
        width).
    -   `text-wrap: balance` on `h1`–`h3` and `.pane-title`; `text-wrap: pretty`
        on `p`.
    -   `font-variant-numeric: tabular-nums` on `.imp-num`, `.imp-badge`,
        `.imp-detail-kv dd`, `[data-tabular]`, `progress`, `meter`, and all
        table/KPI metric columns so live updates never cause horizontal jitter.

### 4.2 Spacing, Density, Concentric Radii & Layer Stack

-   **4px rhythm**: Step all margins, padding, and `gap` values from
    `--imp-space-1` (`4px`) through `--imp-space-12` (`48px`), modulated by
    `--imp-density` (`1.0` default, `0.82` `[data-density="compact"]`, `1.15`
    `[data-density="comfortable"]`). Prefer flex/grid `gap` over child margins.
-   **Concentric border radii**: `--imp-radius-xs` (`4px`), `--imp-radius-sm`
    (`6px`), `--imp-radius-md` (`8px`), `--imp-radius-lg` (`10px`),
    `--imp-radius-xl` (`14px`), `--imp-radius-pill` (`999px`). When nesting
    rounded surfaces with `padding <= 24px`, satisfy
    `outerRadius = innerRadius + padding`.
-   **Bans**: Zero decorative kickers/eyebrows above headings, zero nested
    cards, zero gradient display text, zero one-sided accent bars on rounded
    boxes, and zero emoji icons where `<imp-icon>` (`1.75px`-stroke 24x24
    `currentColor` SVG) belongs.
-   **Z-Index stack**: `--imp-z-base: 1`, `--imp-z-sticky: 20`,
    `--imp-z-dock: 40`, `--imp-z-popover: 50`, `--imp-z-modal: 60`,
    `--imp-z-toast: 80`, `--imp-z-tooltip: 90`, `--imp-z-feedback: 300`,
    `--imp-z-feedback-toast: 310`. Feedback capture overlays
    (`<imp-popup popover>`) and feedback toasts always sit above regular modals
    and drawers.

--------------------------------------------------------------------------------

## 5. Motion Budget & Interaction Restraint

1.  **Frequency Gate**:
    -   `100+/day` (keyboard shortcuts, `Mod+K` command palette,
        `.imp-cmp-ac-popup` autocomplete with `data-motion-gate="instant"`):
        **`0ms`** — never animate.
    -   `10s/day` (row hover, list selection, frequent tab switching): none or
        `<= 150ms` opacity/color only (`--imp-dur-fast: 140ms`).
    -   `Occasional` (popovers, modals, drawers, toasts, FLIP splitters):
        `130-220ms` (`--imp-dur-exit: 130ms` < `--imp-dur-enter: 190ms` <=
        `--imp-dur-spring: 220ms`), using `@starting-style` + `setPopoverOrigin`
        and `--imp-spring-linear` / `--imp-spring-settled` / `--imp-ease-out`.
2.  **Compositor-Only & Tactile Restraint**:
    -   Animate only `transform`, `opacity`, and documented `clip-path`. Never
        write `transition: all` or animate
        `width`/`height`/`top`/`left`/`margin`.
    -   Apply `:active` `transform: scale(0.99)` strictly to compact buttons,
        tabs, and pills (`>= 0.96` everywhere). Full-width list rows, menu
        items, and interactive cards (`>= 100px` wide) **must** keep
        `transform: none` and use `--imp-state-press` background feedback (hard
        audit floor: `:active` scale `< 0.985` on rows `>= 100px` fails).
    -   Frame pacing & response budget: interactive UI responses stay
        **`<= 100ms`**, and `requestAnimationFrame` max frame delta stays
        **`<= 50ms`** (target `<= 16.7ms` at 60fps).
3.  **Mandatory Reuse & Reduced Motion**:
    -   Compose `IMP_MOTION` (`ui/components/motion.ts`: `animateEnter`,
        `animateDismiss`, `animateFlip`, `animateHeight`, `animateScroll`,
        `animateIconAction`, `attachSlidingIndicator`, `attachSwipePager`,
        `attachPullToRefresh`) and `reconcileConstructionTree`
        (`ui/components/construction.ts`).
    -   Under `@media (prefers-reduced-motion: reduce)`, animations and
        transitions collapse to `0.001ms` while keeping synchronous dismiss
        cleanup and color/state cues intact.
4.  **`0ms` Optimistic Actions & Non-Lossy Recovery**:
    -   User actions respond visually on the click frame (`0ms`), even when the
        backing RPC takes time. Reversible (`two-way`) actions (accept/reject/
        defer/dismiss triage and proposals, status toggles, `Send Feedback`,
        message post) dismiss, move, or append synchronously at `0ms` via a
        non-destructive, generation-fenced overlay (updating counts/badges and
        handing focus to the adjacent row, without bumping cached `version`
        before `200`).
    -   Cue a single working `<imp-toast>` (`@imp/components/toast`,
        `tone: 'info'`, `durationMs: 0`, `aria-live="polite"`) and morph that
        same toast in place on settle (`ok`/`neutral` + bounded duration +
        `Undo` for `two-way` receipts, `(queued)` when outbox-backed, `warn` on
        `409`, `danger` + `Retry` on retryable failure); dismiss persistent
        working toasts on `401`, scope switch, or unmount.
    -   Gate irreversible (`one-way`) actions behind `<imp-confirm-gate>` first
        (fail closed offline), and show immediate working feedback without
        faking completion for server-computed outcomes. On failure, drop the
        overlay to restore the latest server state and never discard unsaved
        drafts or screenshots (full mechanics:
        `ui/skills/ui-interactions/SKILL.md` §2).

--------------------------------------------------------------------------------

## 6. Responsive Layout, Toolbars, Tabs, Placeholders & Clearances

Evaluate every surface across **four viewport classes** in both **light** and
**dark** themes:

-   **Desktop wide**: `1440×900` (multi-pane `.tmux` splits).
-   **Desktop compact**: `1280×800` (narrower splits; watch toolbar/tab
    crowding).
-   **Tablet**: `768×1024` (touch floor + compact header).
-   **Mobile + IME**: `390×844` and `390×420` (1-pane `.pane-switcher` tabs,
    `isSlackMobileNav`, mobile IME composer visibility).

### Hard Layout & Chrome Rules

1.  **Zero Horizontal Viewport Overflow**:
    `documentElement.scrollWidth <= window.innerWidth + 1px` on all viewports.
    Always set `min-width: 0` on flex/grid children so long identifiers truncate
    cleanly rather than pushing siblings off-screen.
2.  **Zero Wrapped Compact Toolbars / Tab Bars**:
    -   Header window tabs (`.w-win-tabs`), `.pane-switcher-tabs`, `<imp-tabs>`,
        and `<imp-filter-bar>` pill rows must never wrap awkwardly onto multiple
        lines (e.g., an orphaned `Delete` button or `44px`-tall wrapped pill/tab
        labels).
    -   When tabs or pills exceed pane width, use horizontal scroll with
        edge-fade masks + overflow `⋯` menu (or collapse secondary actions into
        `<imp-menu>`) rather than vertical wrapping.
3.  **Zero Clipped Labels & Zero Clipped Placeholders**:
    -   Visible headings, tabs, buttons, and labels must satisfy
        `scrollWidth <= clientWidth + 4` unless intentionally ellipsized with a
        full-text `title` attribute. Mid-word truncations without tooltips
        (e.g., `"Chann..."`, `"Quota Poo..."`) are `P1`/`P2` layout defects.
    -   `scrollHeight <= clientHeight` on hidden-overflow containers without
        tooltips (`zero_vertical_clips`).
    -   `<input>` and `<textarea>` `placeholder` strings must fit their resting
        control width cleanly without cutting off mid-word
        (`zero_clipped_placeholders`).
4.  **Touch Targets & Coarse Pointer Hygiene (`<= 768px` / `pointer: coarse`)**:
    -   `--imp-touch-min: 44px` for buttons, `<select>`, form inputs, tabs, and
        header controls (hard audit floor: `>= 30×30px` for interactive
        header/drawer controls on tablet and mobile).
    -   Suppress desktop shortcut badges (`.w-shortcut-kbd`) on mobile/coarse
        pointers.
    -   Suppress desktop hover-only affordances (e.g., `"Pull to refresh"` idle
        hints) when idle on desktop (`attachPullToRefresh` reveals only on
        active pull/drag).
5.  **Zero Floating Overlap & Splitter Persistence**:
    -   Floating onboarding pills, FABs, connection footer pills, and PTR
        indicators must never occlude underlying list rows, KPI cards, or pane
        headers (`max_floating_overlaps = 0`).
    -   Sibling controls inside rows, toolbars, and pane headers must never
        collide (`max_control_overlaps = 0`).
    -   Pane splitter drags must persist across SSE ticks (`preserveDom: true`)
        and reloads without snapping back; CLS during render or idle SSE ticks
        must stay `<= 0.02`, and idle SSE DOM mutations on `#stage` must stay
        `<= 25` over `900ms`.
6.  **List-Detail Side Pane on Larger Screens (Canonical Pattern)**:
    -   Any Workbench collection/list view with a deep-linkable item detail
        (e.g., Chat `thread`, Tasks `task`, Agents `agent`/`human`, Quota
        `focus`/`pool`) MUST keep the primary list visible beside a trailing
        detail side pane on larger screens instead of replacing the list
        full-page or covering it with a modal overlay — reusing the
        shell-owned `<imp-split>` / `[[ui.pages]]` `layout = "split"` contract
        (`.imp-wb-page-split` with `data-page-role="primary" | "detail"`).
    -   **Responsive bands**: `0 px` (hidden + `inert`, no separator) when
        closed; docked resizable side-by-side split at `>= 1120 px`
        (`--imp-surface-2` primary list, `--imp-surface-1` detail pane, single
        `1 px` `<imp-split>` separator with `border-inline-start: 0` on the
        slotted child, persisted ratio via `persist_key`); trailing overlay
        drawer (`min(380px, 85%)`) at `768..1119 px`; full-width stacked detail
        (`--imp-surface-2`, pane header hidden in favor of the topbar
        breadcrumb, left-edge swipe-back, roster topbar actions cleared) at
        `< 768 px`.
    -   **Interaction parity**: While open at `>= 768 px`, preserve primary list
        scroll, live updates, topbar actions, and active-row selection
        (`[data-selected]`); show a concise pane header with title + `×` close
        button, close in one step on `×` or plain `Escape` from either `'base'`
        or `'pane'` focus (even after switching between items, preserving active
        filters/drafts, and strictly yielding first to open overlays, popups,
        page search, focused/`tab` `ui_construct`, and inline sub-forms), and
        restore focus to the originating row or trigger.

--------------------------------------------------------------------------------

## 7. Canonical Component Reference (`@imp/components` & `ViewSpec`)

Compose every operational surface from the shared Layer-2 library in
`ui/components/` (exported via `ui/sdk/components.ts` as `@imp/components` and
`window.IMP_COMPONENTS`) or Tier-2 `ViewSpec` atoms (`ui/core/view_spec.ts`).

<!-- disableFinding(LINE_OVER_80) -->
<!-- disableFinding(SNIPPET_EM_DASH) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| UI Archetype | Canonical Component / Factory (`ui/components/`) | `ViewSpec` Atom (`ui/core/view_spec.ts`) | Mandatory Visual & A11y Contract |
|---|---|---|---|
| **Message / Activity Feed** | `<imp-feed>`, `createFeed`, `<imp-message-feed>`, `createMessageFeed` (`feed.ts`, `message_feed.ts`) | `kind: "feed"` | Grouped-author compact rows, `syncOrderedChildren` zero-flicker patching, `overflow-anchor: none`, unread divider, Jump-to-latest pill. Never fall back to `list` for chat/activity streams. |
| **Composer & Rich Input** | `<imp-composer>`, `createComposer`, `<imp-feed-composer>`, `createFeedComposer` (`composer*.ts`, `feed_composer.ts`) | — | Single-row rich/plain input, `1.75px`-stroke SVG tool icons, `0ms` `.imp-cmp-ac-popup` autocomplete, `1px` inset outline on attachment thumbnails, fits `390×420` mobile IME viewport. |
| **List & Interactive Row** | `<imp-list>`, `<imp-row>`, `attachRowDisclosure`, `createDisclosureState` (`list.ts`, `row.ts`, `row_helpers.ts`) | `kind: "list"` | Dense 0-reparent `leading`/`trailing` rows. For incremental disclosure (`<imp-row data-disclosure>`), keep the host non-interactive with non-overlapping sibling `<button aria-expanded>` toggle, `<a href>` open target (`>= 44px` coarse-pointer targets, `0` nested interactives), and `presence()` `role="region"` drawer (`disclosure-{banner,prose,kv,list,actions}`). Omit empty chevrons/drawers and unlinked/disabled-plugin links; preserve text selection and keyed expanded state across live SSE refreshes. |
| **Data & Rollup Table** | `<imp-table>`, `createTable` (`table.ts`) | `kind: "table"` | `Σ(variants) == rollup`, explicit scope/window (`Mine 1h`, `All 1h`) & units, `tabular-nums`, right-aligned numbers, `data-row-sig`/`data-cell-sig` keyed patching, `@container (max-width: 520px)` KV collapse, `[data-mobs-out-of-filter]` cue. |
| **Kanban / Status Board** | `<imp-board>`, `createBoard` (`board.ts`) | `kind: "board"` | Lane count badges, semantic column tones, clean empty-lane `<imp-state-card>` placeholders. |
| **Charts & Sparklines** | `<imp-timeseries-chart>`, `createTimeseriesChart`, `<imp-sparkline>`, `createSparkline` (`timeseries_chart.ts`, `sparkline.ts`) | `kind: "chart"`, `kind: "sparkline"` | Null-gap segment breaks (no fake bridging lines), `splitDropThreshold` on quota resets, singleton/latest `<circle>` markers, `[0..100%]` fixed percentage Y-bounds, `niceAxisMax`, `ResizeObserver` + `rAF` guard (`min-height: 80px`), `<= 100` series. |
| **Toolbar, Filter & Tabs** | `<imp-toolbar>`, `createToolbar`, `<imp-filter-bar>`, `createFilterBar`, `<imp-tabs>`, `createTabs`, `createChip` (`toolbar.ts`, `filter_bar.ts`, `tabs.ts`) | `kind: "filter_bar"` | `role="toolbar"`, `role="tablist"` + roving `tabindex` (`ArrowLeft`/`ArrowRight`/`Home`/`End`), `attachSlidingIndicator`, single-row compact height (no awkward wrapping). |
| **Form Controls & Select** | `<imp-field>`, `createField`, `<imp-button>`, `createButton` (`field.ts`, `button.ts`) | `kind: "button"` | `<label for>`, `aria-describedby` hints/errors (`role="alert"`), theme-matched `<select>` (`@supports (appearance: base-select)` vs `--select-chev` fallback), `>= 24px` right chevron clearance. |
| **Cards, KV & KPIs** | `<imp-card>`, `createCard`, `<imp-kv>`, `createDetailKV`, `<imp-kpi-strip>`, `createKpiStrip`, `<imp-section>`, `createSection` (`card.ts`, `detail_kv.ts`, `state.ts`) | `kind: "kv"`, `kind: "metric_chip"`, `kind: "text"` | Tonal `low`/`base`/`high` surface tiers, `tabular-nums` KPI values, collapsible `<button aria-expanded>` sections, zero nested cards. |
| **Overlays, Menus & Doors** | `<imp-popup>`, `createPopup`, `<imp-menu>`, `createMenu`, `<imp-confirm-gate>`, `createConfirmGate`, `<imp-proposal-bar>`, `createProposalBar` (`popup.ts`, `menu.ts`, `confirm_gate.ts`, `proposal_bar.ts`) | `kind: "confirm_gate"` | `role="dialog"`, `aria-modal="true"`, `inert` background, `Tab` trap, `Esc` dismiss + focus restore, `setPopoverOrigin`, `overscroll-behavior: contain`, mandatory `OneWay` door gating via `@imp/doors`. |
| **Status, Empty, Loading & Alerts** | `<imp-state-card>`, `createStateCard`, `<imp-skeleton>`, `createSkeleton`, `<imp-banner>`, `createBanner`, `<imp-toast>`, `showToast`, `<imp-badge>`, `<imp-dot>` (`state.ts`, `banner.ts`, `toast.ts`, `badge.ts`) | — | Actionable `empty`/`error`/`loading`/`info` state cards (`role="alert"` on error, `role="status"` on empty/loading), in-place morphed toasts (`#imp-toast-stack`), honest `— (shared pool)` / `— (no telemetry)` fallbacks. |
| **Markdown, Logs & Construction** | `renderPostMarkdown`, `renderPostAttachments`, `<imp-stream>`, `createStreamLog`, `IMP_CONSTRUCTION` (`post_markdown.ts`, `stream_log.ts`, `construction.ts`) | — | Safe DOM Markdown rendering (headings, bold, links, pipe tables, fenced code + Copy button, `aux://` & `artifact://` chips, collapsible `[AGENTS.md: ...]` watermarks), keyed `reconcileConstructionTree`. |

<!-- mdformat on -->

<!-- enableFinding(SNIPPET_EM_DASH) -->
<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 8. Markdown, Artifacts, Empty, Loading & Error State Standards

<!-- disableFinding(SNIPPET_EM_DASH) -->

1.  **Zero Raw Syntax or Internal Token Leaks (`zero_messy_leaks`)**:
    -   Rendered chat posts, artifact previews, detail drawers, and cards must
        never display raw `**bold**`, `### headings`, `[label](url)`, raw HTML
        entities (`&amp;`, `&lt;` double-escaped), raw `<imp-*>` custom tag
        names, literal `\n\n`, `<nil>`, `undefined`, `NaN`, `[object Object]`,
        or Rust panic/stack strings outside intentional fenced code blocks.
    -   Render user-facing artifact/node labels cleanly — never expose bare
        internal ID prefixes (e.g., `art-`, `art-:v4`, raw node IDs) in primary
        toolbar pills or titles when a human-readable title/version exists.
    -   Markdown deep links (`aux://<id>`, `artifact://<sha256>`) must resolve
        to interactive `[data-aux-ref]` / attachment chips that open the Aux
        drawer or lightbox with populated content.
2.  **Populated vs. Honest Empty States (`zero_unpopulated_markers`)**:
    -   Operational surfaces with backing data (active/seeded workspaces) must
        populate real Store/API snapshots cleanly — never display
        `"0 reqs · 0 tok"`, `"— / — reqs"` across all rows, all-offline/stale
        rosters, or empty trajectory/chart sections when live or seeded samples
        exist.
    -   When a surface genuinely has zero items (e.g., a fresh empty channel or
        zero search matches), render `<imp-state-card state="empty">` with a
        clear domain message and recovery CTA (`Clear search`, `Reset filters`,
        `Create item`), **never** a blank white/dark void, `TODO`/`TBD`/
        `FIXME`/`lorem ipsum`/`coming soon` placeholder text, or empty KPI
        values.
3.  **Zero Stuck Loading & Zero Unhandled Error Chrome**:
    -   `<imp-skeleton>` and `[aria-busy="true"]` spinners must resolve into
        live content or an explicit `<imp-state-card state="error">` within the
        settle window (`zero_stuck_loading`).
    -   Zero visible `[role="alert"]` error banners, JS `TypeError`s, HTTP
        `>= 400` responses, or disconnected `window.__IMP_SSE_MUX` streams
        during normal navigation (`zero_ui_error_banners`, `zero_sse_issues`,
        `zero_console_http_errors`).

<!-- enableFinding(SNIPPET_EM_DASH) -->

--------------------------------------------------------------------------------

## 9. Holistic Visual Evaluation Rubric & Fixed-Point Stability Contract

Agents (including UI reviewers, CDP sweep tests, and multimodal screenshot
auditors) must evaluate every UI change and rendered capture using **identical**
categories, severity definitions, and fixed-point exclusion rules so consecutive
evaluations reach a **zero-churn fixed point** unless a code, token, or data
change disturbs the UI.

### 9.1 Canonical Defect Categories & Severity Mapping

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Category | Deterministic Gate(s) | Agentic / Visual Audit Criteria | Severity Bar |
|---|---|---|---|
| **`layout`** | `zero-horizontal-overflow`, `cls-layout-stability` (`<= 0.02`), `no-overlapping-controls`, `floating-pill-overlap`, `zero-wrapped-toolbars`, `zero-clipped-placeholders`, `zero-vertical-clips`, `tufte-no-clipped-labels`, `mobile-touch-target-size` (`>= 30px`), `min-contrast-ratio` (`>= 2.8:1`), `zero-broken-assets`, `tufte-legible-font-floor` (`>= 10px`) | Clipped/truncated labels or placeholders lacking tooltips, overlapping pills/badges/controls, awkward toolbar/tab wrapping onto extra rows, horizontal overflow, broken SVGs/charts/images, unreadable light/dark contrast, misaligned grid/flex columns. | **`P0`**: Broken SVG/chart/img or unreachable obscured primary CTA.<br>**`P1`**: Overlap, wrapped toolbar/tab row, clipped placeholder, vertical clip, contrast `< 2.8:1`, mobile touch `< 30px`, CLS `> 0.02`.<br>**`P2`**: Minor label clip without tooltip (`> 4px`) or excess `< 10px` micro-text. |
| **`messy_ui`** | `zero-messy-leaks`, `no-raw-js-leaks`, `motion-and-click-restraint` (`scale >= 0.985` on rows `>= 100px`, `>= 0.96` everywhere), `motion-frame-pacing` (`<= 50ms`) | Unrendered Markdown (`**`, `###`, `\| col \|`), raw HTML tags/entities, `undefined`/`NaN`/`[object Object]`, bare internal IDs (`art-`, raw UUIDs) in chrome/pills, desktop `"Pull to refresh"` idle leaks, jarring scale jumps, jank (`> 50ms` rAF delta), crowded/garbled spacing. | **`P0`**: Raw `undefined`/`NaN`/`[object Object]` or panic text.<br>**`P1`**: Raw Markdown/entity leak, bare internal ID in user chrome, desktop PTR leak.<br>**`P2`**: Motion restraint (`< 0.985`), frame hitch (`> 50ms`), or minor alignment polish. |
| **`unpopulated`** | `zero-unpopulated-markers`, `zero-stuck-loading`, `tab-switch-and-populate`, `api-truth-consistency` | `TODO`/`TBD`/`FIXME`/`coming soon`, blank KPIs, empty open Aux drawer, stuck skeletons/spinners after settle, empty panels/charts or `"0 reqs · 0 tok"` when backing data exists, all-stale/offline seeded rosters, contradictory API vs. UI numbers. | **`P0`**: Stuck spinner/skeleton after settle or contradictory `api_truth_consistency` data.<br>**`P1`**: Placeholder markers, blank KPI/Aux/tab body despite backing data, or all-offline seeded roster.<br>**`P2`**: Secondary detail sub-panel unpopulated or missing telemetry sample in non-primary card. |
| **`errors`** | `zero-console-http-errors`, `zero-network-failures`, `zero-ui-error-banners`, `zero-sse-issues` | JS console/runtime errors, HTTP `>= 400` asset/API responses, visible error banners or error toasts, disconnected SSE/SharedWorker stream. | **`P0`**: Any runtime exception, HTTP `>= 400`, visible error banner, or disconnected SSE stream. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 9.2 Fixed-Point Stability & Consistency Rules

To guarantee deterministic, repeatable evaluations with **zero spurious churn**
across consecutive runs:

1.  **Anchor Every Finding to Concrete Observable Evidence**:

    -   Cite the exact visible string, element selector, bounding condition,
        viewport, and theme (`light` / `dark`), and tie it to one of the 4
        canonical categories above. Never report vague subjective impressions
        (e.g., `"could look nicer"`,
        `"feels slightly dense"`). <!-- disableFinding(SNIPPET_EM_DASH) -->

2.  **Explicit Non-Defect Exclusions (Do Not Flag)**:

    -   Intentional `<imp-state-card state="empty">` with an explicit domain
        reason and CTA when backing data is genuinely empty (do not confuse an
        honest empty state with an unpopulated bug).
    -   Intentional `— (shared pool)` / `— (no telemetry)` / `— (untracked)`
        honest cells.
    -   Single-line ellipsized identifiers (`text-overflow: ellipsis`) that
        carry a full-text `title` attribute (`<= 4px` overflow or
        tooltip-backed).
    -   Subtle resting chrome opacity (`>= 0.88`) or `<= 2px` active-tab bottom
        indicators.
    -   Healthy empty `No errors` / `0 findings` badges.

<!-- enableFinding(SNIPPET_EM_DASH) -->

3.  **Canonical Deduplication & Convergence**:
    -   Group findings by `(category, surface, viewport)` (and canonical
        subtopic slug) rather than rephrasing the same visual issue across
        screenshots.
    -   Once a surface passes all deterministic checks in §9.1 and exhibits zero
        concrete `layout` / `messy_ui` / `unpopulated` / `errors` defects,
        subsequent audits over unchanged code and Store state **must** return
        zero new findings (`{"findings": []}` — fixed point reached).
4.  **Required Verification Proof for UI Changes**:
    -   Run `./ui/scripts/build_frontend.sh --check`,
        `./verifiers/doctor.sh --strict`, and real fail-closed headless Chrome
        CDP tests (`IMP_REQUIRE_CDP=1`: `./verifiers/test.sh --ui` for
        widget-scoped changes, `./verifiers/test.sh --full-ui` for shared
        `ui/core/`, `ui/sdk/`, `ui/components/`, `ui/assets/`, `ui/layouts/`, or
        `>= 4` UI files) across light/dark and desktop/mobile viewports.
