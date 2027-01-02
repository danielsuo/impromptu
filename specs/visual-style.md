---
title: Visual Style, Component Reference & Evaluation Rubric
status: landed
summary: Calm operational workbench tokens, component rules, and UI rubric.
updated: 2026-12-30
---

# Impromptu Visual Style, Component Reference & Evaluation Rubric

Authoritative visual design philosophy, token and component specification,
behavioral interaction floor, and evaluation rubric for Impromptu web surfaces
(`clients/web/`, `packages/*/ui/`, `ViewSpec` presets, and sandboxed `<imp-frame>`
embeds). Both human authors and automated visual/UI auditors must evaluate
against this single reference so aesthetic direction, component usage, and
defect severity converge to a deterministic fixed point.

For compositional plumbing (`@imp/*` layers, `.layout.json` layouts,
`clients/web/core/`), pair with
`packages/flywheel/skills/flywheel/references/ui-architecture.md` and
`clients/web/skills/design-ui/SKILL.md` (plus `clients/web/skills/construct-view/SKILL.md` for
declarative Views and `ui_construct`). For Rust and TypeScript code standards,
see [`code-style.md`](code-style.md).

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
    -   Separate planes with subtle OKLCH lightness steps and quiet
        `--imp-border-subtle` / `--imp-border` seams (plus `--imp-border-strong`
        for `>= 3:1` control boundaries) rather than high-contrast boxes or
        heavy drop shadows.
    -   Use real CSS borders for tables, structural splitters, and focus rings;
        use layered `--imp-shadow-1` / `--imp-shadow-2` / `--imp-shadow-3`
        elevation for elevated cards, popovers, and modals.
3.  **Composition Over Invention**:
    -   Never author bespoke CSS cards, message rows, filter toolbars, tables,
        popups, or charts when `@imp/components` (`clients/web/components/`) or
        declarative `ViewSpec` (`clients/web/src/surface_verify.rs`, `clients/web/core/mount.ts`)
        already provides the primitive.
    -   All visual styling flows from the single token cascade in
        `clients/web/theme/layers.css` and `clients/web/theme/tokens.css`
        (`@layer reset, tokens, base, components, widgets;`). Zero raw
        `#hex`/`rgb()`/`oklch()` colors outside `clients/web/theme/`, zero `!important`
        overrides in widgets, and zero parallel styling systems.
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
        remain `0ms`. Interactive transitions stay `<= 230ms`
        (`--imp-duration-spatial`; `250ms` hard lint ceiling), compositor-only
        (`transform`, `opacity`, documented `clip-path`), and honor
        `prefers-reduced-motion: reduce`.

--------------------------------------------------------------------------------

## 2. Color, Surface Tiers & Contrast System (`clients/web/theme/tokens.css`)

All colors are defined in perceptually uniform 100% sRGB OKLCH using
`light-dark(...)` and `color-mix(in oklab, ...)` across 44 public semantic
tokens (158 total `--imp-*` tokens in `clients/web/theme/`; full catalog in
`clients/web/skills/design-ui/references/components/tokens-and-themes.md`) and 4
built-in themes (`terminal-one-dark` default dark, `default`, `terminal`,
`warm-paper`).

### 2.1 Surface Ladder & Backdrop

<!-- mdformat off(reason: standard GFM table rendering) -->

| Token (Canonical v2) | Role | `default` Light / Dark OKLCH `L` | Usage Rule |
|---|---|---|---|
| `--imp-bg` | App backdrop, gutters, canvas stage | `0.975` light / `0.140` dark | Workspace stage background; never used for elevated cards. |
| `--imp-surface-1` | App chrome, headers, quiet resting plane | `0.988` light / `0.175` dark | Subtle structural chrome & quiet resting rows/surfaces. |
| `--imp-surface-2` | Active pane surface, primary cards | `1.000` light / `0.210` dark | Primary reading plane for feeds, forms, tables, and details. |
| `--imp-surface-3` | Recessed wells/controls (light), raised step (dark) | `0.955` light / `0.248` dark | Interactive controls and grouped sub-panels inside base panes. |
| `--imp-surface-4` | Emphasized in-flow controls, active steps | `0.922` light / `0.288` dark | Highest non-floating surface step. |
| `--imp-surface-overlay` | Floating popovers, menus, dialogs | `1.000` light / `0.246` dark | Explicit Top-Layer overlay plane; pair with `--imp-scrim` for modal backdrops. |

<!-- mdformat on -->

### 2.2 Foreground, Accent & Semantic Status Tokens

-   **Foregrounds & borders**: `--imp-fg` (primary text/values),
    `--imp-fg-muted` (secondary labels, metadata), `--imp-fg-subtle` (tertiary
    timestamps/axes; `|dL| >= 0.060` from muted), `--imp-fg-disabled`,
    `--imp-border-subtle`, `--imp-border` (quiet `1px` divider), and
    `--imp-border-strong` (WCAG 1.4.11 `>= 3:1` control boundary).
-   **Accent**: `--imp-accent` (primary CTA fill & active indicators),
    `--imp-accent-fg` (ink on solid `--imp-accent`), `--imp-accent-text`
    (contrast-tuned accent for links/body text), and `--imp-accent-hover`.
-   **Semantic Statuses**: `--imp-ok` (healthy, active, passed), `--imp-warn`
    (stale, human-actionable warning, reconnecting), `--imp-danger` (offline,
    error, destructive), `--imp-info` (neutral informational banner).
-   **Tonal Containers**: Pair every soft fill (`--imp-accent-soft`,
    `--imp-ok-soft`, `--imp-warn-soft`, `--imp-danger-soft`, `--imp-info-soft`)
    with its matching ink (`--imp-on-accent-soft`, `--imp-on-ok-soft`,
    `--imp-on-warn-soft`, `--imp-on-danger-soft`, `--imp-on-info-soft`), and
    solid status fills with `--imp-ok-fg` / `--imp-warn-fg` / `--imp-danger-fg`
    / `--imp-info-fg`, plus `--imp-scrim` for modal backdrops. Always pair
    status color with an `<imp-icon>`, shaped dot (`<imp-badge dot>`), or
    explicit text label — never color alone.
-   **Charts**: Use CVD-safe, status-separated `--imp-chart-1` through
    `--imp-chart-8` (`--imp-chart-8` neutral graphite for `Other`),
    `--imp-chart-seq-low` / `--imp-chart-seq-mid` / `--imp-chart-seq-high`,
    `--imp-chart-div-neg` / `--imp-chart-div-zero` / `--imp-chart-div-pos`,
    `--imp-chart-grid`, `--imp-chart-axis`, `--imp-chart-selection`,
    `--imp-chart-breach-warn`, and `--imp-chart-breach-danger`.

### 2.3 Theme Parity & Contrast Floors

1.  **Theme & scheme switching**: `:root` sets `color-scheme: light dark`,
    `html[data-scheme='light']` / `html[data-scheme='dark']` control the color
    scheme, and `html[data-theme='...']` selects the theme ID
    (`terminal-one-dark`, `default`, `terminal`, `warm-paper`) — never confuse
    `data-theme` with `data-scheme`. High contrast (`data-contrast='more'` /
    `prefers-contrast: more`) and `@media (forced-colors: active)` compose
    orthogonally over any theme; use `<imp-select>` instead of raw `<select>`.
2.  **WCAG AA contrast floor**:
    -   `>= 4.5:1` contrast for all body copy, badges, inputs, and placeholders
        (`>= 7:1` on tonal containers in `data-contrast='more'`); `>= 3.0:1` for
        large headings, icons, control boundaries (`--imp-border-strong`), and
        `:focus-visible` rings.
    -   Enforced automatically by `clients/web/tests/density_audit.ts` (`contrast`
        violation code, **`P1`**) and `clients/web/tests/craft_tier_a.ts`.
3.  **Focus visibility**: Global `:focus-visible` in `clients/web/theme/base.css` renders
    `outline: 2px solid var(--imp-focus-ring); outline-offset: 2px;` across
    interactive controls. Never write `outline: none` without an unmistakable
    token-backed replacement (only inner borderless inputs inside a
    `:focus-within`-ringed container may suppress the inner outline).

--------------------------------------------------------------------------------

## 3. Three-Role Interactive Grammar & Control Hierarchy

`clients/web/theme/tokens.css` and `@imp/components` enforce a consistent interactive
grammar so users immediately distinguish primary actions, navigation, filters,
and read-only badges across every view:

<!-- mdformat off(reason: standard GFM table rendering) -->

| Role | Visual Treatment | Canonical Selectors / Components | Anti-Pattern to Reject |
|---|---|---|---|
| **1. Primary CTA** | Solid `--imp-accent` fill, `--imp-accent-fg` text, `--imp-fw-medium` / `--imp-fw-semibold` | `<imp-button variant="primary">` | Multiple competing solid `--imp-accent` buttons in one region/toolbar, or custom hex buttons. |
| **2. Navigation Tab** | Surface plane (`--imp-surface-2` / `--imp-surface-4`) + `--imp-accent` active indicator (animated via `glide` in `clients/web/core/motion.ts`) | `<imp-tabs>` | Using pill fill + bottom border simultaneously, hand-rolling `role="tablist"`, or wrapping tab bars onto two rows. |
| **3. Filter / Segmented Chip** | `--imp-accent-soft` fill, `--imp-on-accent-soft` text, `aria-pressed` state | `<imp-chip>`, `<imp-filter-box>` shortcut chips | Styling filter chips as solid primary CTAs or unstyled grey text. |
| **4. Compact Read-Only Badge** | High-density tag/status pill (`20-24px` painted height, `<= 24px` ceiling) with semantic `dot`/tint | `<imp-badge>` | Stretching read-only badges to `44px` mobile touch height (`--imp-touch-min`) inside repeating rows and exploding row density. |

<!-- mdformat on -->

--------------------------------------------------------------------------------

## 4. Typography, Hierarchy, Spacing, Radii & Elevation

### 4.1 Type Scale & Hierarchy

-   **Font stacks**: `--imp-font-sans` (`ui-sans-serif, system-ui, ...`) for UI
    and prose; `--imp-font-mono` (`ui-monospace, SFMono-Regular, ...`) strictly
    for code, identifiers, paths, and raw logs — never as decorative costume.
-   **Scale (`14px` body baseline)**:
    -   `--imp-fs-2xs`: `0.6875rem` (`11px`) — hard minimum for visible
        micro-metadata at `--imp-text-scale: 1` (enforced by
        `tools/verify/doctor.sh` `#10d-density` and `clients/web/tests/density_audit.ts`;
        legacy `max_tiny_text_count` DOM sweep floor is **`10px`**).
    -   `--imp-fs-xs`: `0.75rem` (`12px`) — toolbars, badges, table cells, pane
        chrome.
    -   `--imp-fs-sm`: `0.8125rem` (`13px`) — card titles, compact rows,
        secondary controls.
    -   `--imp-fs-base`: `0.875rem` (`14px`) — default body & message prose
        (`line-height: 1.45`).
    -   `--imp-fs-md` (`1rem` / `16px`), `--imp-fs-lg` (`1.125rem` / `18px`),
        `--imp-fs-xl` (`clamp(1.125rem, 1rem + 0.45vw, 1.375rem)`).
-   **Four-tier semantic hierarchy**: At uniform sizes (`13-14px`), separate
    roles by weight and tone (`value: 600 / --imp-fg`, `label: 500 / --imp-fg`,
    `body: 400 / --imp-fg`, `meta: 400 / --imp-fg-muted`). Never flatten a card
    or row into uniform weight/color text.
-   **Measure, wrapping & numerals**:
    -   `--imp-measure: 68ch` on `.imp-prose` (`45-75ch` comfortable reading
        width).
    -   `text-wrap: balance` on `h1`–`h3` and `.pane-title`; `text-wrap: pretty`
        on `p`.
    -   `font-variant-numeric: tabular-nums` on `.imp-num`, `.imp-badge`,
        `.imp-detail-kv dd`, `[data-tabular]`, `progress`, `meter`, and all
        table/KPI metric columns so live updates never cause horizontal jitter.

### 4.2 Spacing, Density, Concentric Radii & Layer Stack

-   **4px rhythm & runtime density axis**: Step all margins, padding, and `gap`
    values from `--imp-space-1` (`4px`) through `--imp-space-12` (`48px`),
    modulated by the user-owned numeric `--imp-density` custom property in
    `clients/web/theme/tokens.css` (clamped `0.8..1.25`; `DENSITY_PRESETS` in
    `clients/web/theme/theme.ts`: `compact: 0.85`, `default: 1`, `comfortable: 1.15`,
    with `--imp-text-scale` clamped `0.85..2.0`). Never branch CSS on legacy
    `[data-density="..."]` selectors (`clients/web/theme/` sets `--imp-density` directly;
    `data-density` is only a shell/gallery hint attribute). Prefer flex/grid
    `gap` over child margins.
-   **Numeric high-density & vertical budgets** (at `--imp-density: 1`,
    `--imp-text-scale: 1`; enforced by `clients/web/tests/density_audit.ts`,
    `packages/workbench/ui/tests/layout_density_cdp.test.ts`,
    `clients/web/skills/construct-view/scripts/validate_view.py`, and
    `tools/verify/doctor.sh`
    `#10d-density`):
    -   *Repeating list, suite & table rows*: Single-line **`<= 40px`** on
        desktop (`1440×900`) and max 2-line **`<= 56px`** on mobile
        (`375×812`, `443×862`), separated by `1px` hairlines — never 3–4 stacked
        metadata rows or nested cards. Move verbose metadata, secondary actions,
        and raw logs into progressive disclosure (inline `<imp-row
        data-disclosure>`, `<imp-drawer>`, or `<imp-sheet>`). Match loading
        skeleton/reserve heights to tightened row heights so `CLS <= 0.01`, and
        skip intentionally expanded disclosures when measuring row ceilings.
        (Authored prose feeds, structured human decision cards, and
        multi-control settings forms track dedicated per-view monotonic
        baselines.)
    -   *Pinned chrome-to-content ratio*: Single-row pinned top, section, and
        drawer/sheet chrome (no stacked `filter_bar` strips or wrapped header
        rows) leaving **`>= 65%`** of mobile (`375×812` / `443×862`) and
        **`>= 75%`** of desktop (`1440×900`) viewport (or open sheet/drawer)
        height for primary content. Hide redundant mobile quick-filter bars on
        tiny unfiltered lists (e.g. `<= 6` items).
    -   *Read-only badges & chips*: Compact **`20-24px`** painted height
        (`<= 24px`); never apply `--imp-touch-min` to read-only badges or
        unconditionally to desktop rows outside coarse-pointer/mobile queries.
    -   *Collapsed-by-default quiet sections*: Collapse passing, idle, inactive,
        and secondary sections by default (showing a concise count toggle) so
        actionable items stay above the fold.
    -   *Proportional scaling*: Let `relax = max(1, density) * max(1,
        textScale)`. Pixel ceilings scale by `ceil(base * relax)`, minimum
        content ratio scales by `max(0.25, 1 - (1 - base) * relax)`, and
        minimum above-the-fold counts scale by `max(1, floor(base / relax))`.
        Compact density (`0.82`–`0.85`) never loosens ceilings; the `11px`
        (`--imp-fs-2xs`) readable text floor scales only when
        `textScale < 1` (`11 * textScale`).
-   **Concentric border radii**: `--imp-radius-xs` (`max(0, sm - 2px)`),
    `--imp-radius-sm` (`6px` default; `2px` terminal), `--imp-radius-md`
    (`8px`), `--imp-radius-lg` (`12px`), `--imp-radius-xl`
    (`min(lg * 1.3334, lg + 4px)`), `--imp-radius-full` (`9999px`), and
    `--imp-radius-concentric` (via `--imp-radius-outer` / `--imp-radius-pad` on
    `[data-concentric]`). When nesting rounded surfaces with `padding <= 24px`,
    satisfy `outerRadius = innerRadius + padding`.
-   **Bans**: Zero decorative kickers/eyebrows above headings, zero nested
    cards, zero gradient display text, zero one-sided accent bars on rounded
    boxes, and zero emoji icons where `<imp-icon>` (`1.5px`-stroke
    `14/16/18px` `currentColor` SVG) belongs.
-   **Z-Index stack**: `--imp-z-base: 0`, `--imp-z-raised: 1`,
    `--imp-z-sticky: 2`, `--imp-z-chrome: 10`, `--imp-z-float: 20`,
    `--imp-z-sheet: 30`, `--imp-z-toast: 40`. Anchored `<imp-popover>`,
    `<imp-menu>`, `<imp-tooltip>`, `<imp-dialog>`, and `<imp-toast>` overlays
    live in the browser Top Layer and need no `z-index`; feedback capture must
    never dismiss open modals or drawers.

--------------------------------------------------------------------------------

## 5. Motion Budget & Interaction Restraint

1.  **Frequency Gate**:
    -   `100+/day` (keyboard shortcuts, `Mod+K` command palette,
        `.imp-cmp-ac-popup` autocomplete with `data-motion-gate="instant"`):
        **`0ms`** — never animate.
    -   `10s/day` (row hover, list selection, frequent tab switching): none or
        `<= 150ms` opacity/color only (`--imp-duration-fast: 110ms`,
        `--imp-duration-normal: 150ms`).
    -   `Occasional` (popovers, modals, drawers, toasts, spatial glides):
        `100-230ms` (`--imp-duration-exit: 100ms`,
        `--imp-duration-normal: 150ms`, `--imp-duration-spatial: 230ms`;
        `250ms` hard lint ceiling; `--imp-duration-fade: 80ms` under reduced
        motion), using `--imp-ease-standard`, `--imp-ease-exit`, and
        `--imp-ease-spring` (`--imp-ease-bounce` for scroll rubber-band only).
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
    -   Compose `clients/web/core/motion.ts` (`spring`, `presence`, `glide`,
        `withHydrating`, `isHydrating`, `isReducedMotion`, `getMotionScale`,
        `tierDurationMs`, `hapticTick`), `clients/web/core/gesture.ts` (`attachDrag`,
        `attachOverscroll`, `attachPinchPan`, `attachLongPress`, `rubberBand`,
        `projectSnap`, `isInOsEdgeGuard`, `createWheelInertiaFilter`), and
        `<imp-scroll>` (`clients/web/components/scroll.ts`) for pull-to-refresh; mount
        progressive `ui_construct` surfaces via `mountDocument`
        (`clients/web/core/mount.ts`) and `createWorkbenchConstructHost`
        (`packages/workbench/ui/construct_host.ts`).
    -   Under `@media (prefers-reduced-motion: reduce)`,
        `[data-motion="reduce"|"reduced"|"none"]`, or `--imp-motion-scale: 0`,
        pane slides settle synchronously in `0ms` and transitions collapse while
        keeping synchronous dismiss cleanup and color/state cues intact.
4.  **Component-First Pane Slide-In/Out**:
    -   Put slide motion on shared `@imp/components` primitives (`<imp-pane>`
        `slidePane`/`pane.slide`, `<imp-split>`, `<imp-drawer>` overlay and
        `pin="docked"`, `<imp-sheet>`, `<imp-nav-stack>`) using
        `clients/web/core/motion.ts` `spring().retarget(next, { durationMs })`
        (`zeta = 1.0`, zero bounce, `translate3d` + subtle scrim/`opacity` only,
        zero per-frame `width`/grid thrash, `CLS <= 0.01`).
    -   **Timing**: `140-180ms` enter (`PANE_ENTER_MS = 175`) and faster
        `100-130ms` exit (`PANE_EXIT_MS = 125`). Bespoke instant `hidden` snap
        toggles on live pane open/close, duplicate child enter `@keyframes`, and
        slow pane transitions `> 250ms` are forbidden.
    -   **Desktop vs. mobile**: Desktop/tablet slides split detail panes,
        collapsible rails/outlines, edge-peeks, and drawers inline
        `start`/`end` (flipped under `dir="rtl"`, including swapped splits).
        Mobile slides full-pane hierarchical detail drill-ins horizontally
        (push/pop, preserving edge swipe-back) and bottom `<imp-sheet>`s
        vertically (preserving detent drag + virtual-keyboard/safe-area clamp).
    -   **Exit & `0ms` gates**: Exiting panes become `inert` +
        `pointer-events: none` and restore focus immediately, deferring final
        `hidden`/`content-visibility: hidden` until settle (interruptible
        mid-flight, zero DOM reparenting). Cold mount/reload and deep-links
        (`withHydrating`), already-open item-to-item swaps, live splitter drags,
        viewport-tier flips, and lateral primary tab/view switches stay `0ms`.
5.  **`0ms` Optimistic Actions & Non-Lossy Recovery**:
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
        `clients/web/skills/design-ui/references/interactions-and-motion.md` §2).

--------------------------------------------------------------------------------

## 6. Responsive Layout, Toolbars, Tabs, Placeholders & Clearances

Evaluate every surface across **four viewport classes** in both **light** and
**dark** themes:

-   **Desktop wide**: `1440×900` (multi-pane `.layout.json` splits).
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
    -   Header toolbars (`<imp-toolbar>`), `<imp-tabs>`, and `<imp-filter-box>`
        pill rows must never wrap awkwardly onto multiple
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
    -   `--imp-touch-min: 44px` (`>= 44×44px` effective hit target) for
        interactive buttons, `<select>`, form inputs, tabs, and header controls
        on `any-pointer: coarse` (legacy minimum `>= 30×30px` in older DOM
        sweeps; `24px` WCAG 2.5.8 floor on fine-pointer desktop).
    -   **Decouple painted box from hit box**: Never inflate visual row padding
        or badge height to reach `44px`. Use a whole-row tap target (plus at
        most one compact trailing icon action on mobile), a centered
        `::after` hit-slop pseudo-element, or a transparent-border hit ring with
        `background-clip: padding-box` and an inset `box-shadow` border (gated
        inside `@media (forced-colors: none)` so `forced-colors: active` keeps
        the standard `var(--imp-border-width)` border and thick opaque slabs
        never render). Keep sibling hit boxes non-overlapping, `:focus-visible`
        unclipped (`outline-offset: -2px` inside clipped rows), font size
        `>= 11px` (`--imp-fs-2xs`), and WCAG AA contrast (`>= 4.5:1` normal,
        `>= 3.0:1` large). Exception: stacked or multi-pill `24px` Chat message
        provenance/waiting chips keep their tight `var(--imp-space-1)` (`2px`
        compact) gap and `>= 44px` hit width while clamping shared vertical
        hit-slop edges at or inside the gap midpoint (`>= 24px` height, zero
        overlap; standalone chips stay `>= 44×44px`).
    -   Suppress desktop shortcut badges (`.w-shortcut-kbd`) on mobile/coarse
        pointers.
    -   Suppress desktop hover-only affordances (e.g., `"Pull to refresh"` idle
        hints) when idle on desktop (`<imp-scroll>` / `attachOverscroll` reveals
        only on active pull/drag).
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

## 7. Canonical Pattern -> Shared Primitive Map

This is the single canonical lookup table linking every recurring UI concern to
its owning shared module so changing a behavior once updates every view and
declarative View consumer. TypeScript sources import `@imp/components/<module>`
(`clients/web/components/<module>.ts`) and `@imp/core/<module>` (`clients/web/core/<module>.ts`),
emitted as `.js` under the `@imp/components/` and `@imp/core/` import map
(`tsconfig.json`); for the full generated `<imp-*>` catalog, see
`clients/web/dist/custom-elements.json` and `clients/web/dist/llms.txt`. Declarative `ViewSpec`
(`imp.view@1`, `clients/web/src/surface_verify.rs`) compiles via `compile_view_spec`
(`clients/web/src/view_compiler.rs`) to `UiDocument` (`imp.doc@1`) and mounts via
`mountDocument` (`clients/web/core/mount.ts`).

Apply the **rule of two** via the mandatory 2-line UI Generalization Check
(`AGENTS.md`): scan all `packages/*/ui/` before editing; when `>= 2` views share
a concern, reuse/extend its owner below or extract a new primitive into
`clients/web/components/` or `clients/web/core/` (updating this table in the same change). Keep a
single genuinely domain-unique surface local with a 1-line rationale — never add
speculative 1-caller wrappers or cross-plugin `packages/<a>/ui` ->
`packages/<b>/ui` imports. Split large migrations into a shared-primitive-first
slice plus an immediately queued sibling-adoption slice, and graduate any
`2x`-repeated UI feedback into a shared primitive + verifier check.

<!-- mdformat off(reason: standard GFM table rendering) -->

| UI Pattern | Owning `@imp/components` / `@imp/core` Module & Symbols | Declarative `ViewSpec` / `UiDocument` Counterpart | Shared Contract |
|---|---|---|---|
| **Rows & inline disclosures** | `@imp/components/list` (`clients/web/components/list.ts`: `<imp-list>`, `defineList`); `@imp/components/row` (`clients/web/components/row.ts`, `clients/web/components/row.css`: `<imp-row>`, `data-disclosure`, `defineRow`); `@imp/components/row_helpers` (`clients/web/components/row_helpers.ts`: `attachRowDisclosure`, `createDisclosureBody`, `createDisclosureState`, `reconcileDisclosureChildren`, `hasActiveTextSelection`); `@imp/components/section` (`clients/web/components/section.ts`, `clients/web/components/section.css`: `<imp-section>`, `<imp-section sticky>`, `defineSection`, `attachStickySections`, `anchorCollapsedStickyHeader`, `.imp-section-sticky-head`, `[data-imp-sticky-section]`/`[data-imp-sticky-head]`); `@imp/core/reactive` (`clients/web/core/reactive.ts`: `reconcileKeyed`) | `kind: "list"` (`ViewAtom::List` -> `<imp-list>` + `<imp-row>`); `kind: "kv"` (`ViewAtom::Kv` -> `<imp-section>` + `<imp-grid>`/`<imp-stack>` + `<imp-row>`). Inline `data-disclosure` is 1P-only; use `<imp-section>` in `UiDocument`. | `<= 40px` desktop (1 line) / `<= 56px` mobile (`<= 2` lines). Keep `<imp-row data-disclosure>` non-interactive with sibling toggle, `isSafeUrl`-gated open link, and `role="region"` panel (zero nested interactives); preserve expanded keys across SSE ticks; collapse quiet sections by default. For scrollable sectioned views, opt into `@imp/components/section` hierarchical sticky headers (`<imp-section sticky>` or `[data-imp-sticky-section]` + `.imp-section-sticky-head[data-imp-sticky-head]` with `attachStickySections`): native `position: sticky`, opaque surface tokens, stuck-only bottom hairline, `--imp-sticky-base`/`--imp-reserve-top` offsets, `ResizeObserver`-measured nested offsets capped at `<= 2` mobile / `<= 3` desktop levels (folding deeper ancestors into `data-imp-sticky-trail`), ordered z-index strictly above `--imp-z-raised` and below `--imp-z-chrome` (`calc(var(--imp-z-sticky) + 2)` down to `var(--imp-z-sticky)`, below pinned base headers, chrome, and all overlays), collapsed sections non-sticky, scroll-anchored collapse via `anchorCollapsedStickyHeader`, and nested focus/keyboard scroll clearance (`ensureFocusVisible`, `attachKeyboardScrollAnchor`, `scroll-padding-block-start`). |
| **Decision & triage cards** | `@imp/components/decision_card` (`clients/web/components/decision_card.ts`, `clients/web/components/decision_card.css`: `<imp-decision-card>`, `defineDecisionCard`, `setDecisionLine`, `renderDecisionPacket`, `normalizeDecisionText`, `isDuplicateDecisionText`, `.imp-decision-card-*`; lazy `@imp/components-extra`, `+0 B` cold `/`) | No dedicated `ViewAtom` (compose `kind: "list"` / `kind: "kv"` + `kind: "button"` in `imp.view@1`); `UiDocument` may mount `<imp-decision-card>`. | Hairline card (never nested inside another bordered card) with clickable `.imp-decision-card-main` surface (outside buttons), provenance header, deduplicated labeled `From:`/`Why:`/`Decide:`/`Fix:`/`Options:`/`Recommended:`/`Trade-off:` lines (never hidden via mobile `@media` `display: none`; `lineSig` no-op DOM stability; plain-text `textContent` default + optional rich-text hook), and `<= 3` labeled action buttons in `.imp-decision-card-actions` (zero unlabeled `iconOnly` actions, `>= 44×44px` coarse hit boxes, LTR/RTL logical CSS, `forced-colors`; guarded by `doctor.sh` `ui-decision-card-contract`). |
| **Headers & toolbars** | `@imp/components/toolbar` (`clients/web/components/toolbar.ts`: `<imp-toolbar>`, `defineToolbar`); `@imp/components/tabs` (`clients/web/components/tabs.ts`: `<imp-tabs>`, `defineTabs`); `@imp/components/statusbar` (`clients/web/components/statusbar.ts`: `<imp-statusbar>`, `defineStatusbar`); `@imp/components/menu` (`clients/web/components/menu.ts`: `<imp-menu>`, `ImpMenu`); `@imp/components/shell` (`clients/web/components/shell.ts`: `<imp-shell>`, `defineShell`); `@imp/core/motion` (`clients/web/core/motion.ts`: `glide`) | `kind: "text"` with `variant: "heading"` (`TextVariant::Heading` -> `<imp-markdown>`); non-empty `kind: "filter_bar"` wraps controls in `<imp-toolbar>`. `UiDocument`: `<imp-toolbar>`, `<imp-tabs>`, `<imp-statusbar>`, `<imp-menu>` (`<imp-shell>` only in `MountMode::Layout`). | Single-row pinned chrome (`>= 65%` mobile / `>= 75%` desktop content height), RTL-aware roving focus, auto overflow popover or `<imp-menu>` (never wrap). Inside Workbench, hoist CRUD create (`role: 'create'`, icon-only `plus`) and refresh via `imp-workbench-view-actions` with no duplicate in-page header CTAs (`specs/workbench.md`). |
| **Split detail panes** | `@imp/components/split` (`clients/web/components/split.ts`: `<imp-split>`, `defineSplit`); `@imp/components/pane` (`clients/web/components/pane.ts`: `<imp-pane>`, `definePane`, `slidePane`); `@imp/components/nav_stack` (`clients/web/components/nav_stack.ts`: `<imp-nav-stack>`, `defineNavStack`); `@imp/components/scroll_helpers` (`clients/web/components/scroll_helpers.ts`: `syncPaneContainment`, `isInInactivePane`); `@imp/core/layout` (`clients/web/core/layout.ts`: `resolveLayout`, `resizeSplit`, `setSplitCollapsed`, `setPanePin`, `movePaneElement`) | `layout: "split"` (`ViewLayout::Split`) with `region` `"nav"`, `"main"`, or `"detail"` (`ViewRegion`) -> `<imp-split>` + `<imp-stack>` in `MountMode::Widget` / `MountMode::Layout` (`<imp-stack>` in `MountMode::Inline`); pair `select_as` with `kind: "kv"` (`bind: "$selected"`). `<imp-pane>` only in `MountMode::Layout`. | Reuse `[[ui.pages]]` `layout = "split"` (§6.6): `0 px` hidden + `inert` when closed, docked resizable split at `>= 1120 px`, trailing overlay drawer at `768..1119 px`, full-width stacked detail with swipe-back at `< 768 px`; preserve primary scroll/selection and zero DOM reparenting. |
| **Drawers, sheets & modal dialogs** | `@imp/components/drawer` (`clients/web/components/drawer.ts`: `<imp-drawer>`, `ImpDrawer`); `@imp/components/sheet` (`clients/web/components/sheet.ts`: `<imp-sheet>`, `ImpSheet`); `@imp/components/dialog` (`clients/web/components/dialog.ts`: `<imp-dialog>`, `ImpDialog`); `@imp/components/scroll_helpers` (`clients/web/components/scroll_helpers.ts`: `setOverlayScrollLock`, `readVisualViewportInsets`); `@imp/core/gesture` (`clients/web/core/gesture.ts`: `attachDrag`, `projectSnap`, `rubberBand`) | No dedicated `ViewAtom` (host-placed via responsive split collapse or View surface); `UiDocument` may mount `<imp-drawer>`, `<imp-sheet>`, and `<imp-dialog>`. | Zero raw `<dialog>`, ad-hoc `role="dialog"` / `role="alertdialog"`, or bespoke `position: fixed` modal wrappers. Use overlay or `pin="docked"` `<imp-drawer>`, detent-draggable `<imp-sheet>` with `visualViewport` + safe-area clamping, scroll lock, and `Escape` / backdrop / swipe dismiss with focus restore. |
| **Hover / aux overlays (`[data-imp-aux]`)** | `@imp/components/popover` (`clients/web/components/popover.ts`, `clients/web/components/popover.css`: `<imp-popover>`, `ImpPopover`, `[data-imp-aux]`, `resolveAuxPlacement`, `resolveAuxOpenKey`, `clampPopoverSafeRect`, `isCoarseOnlyTouch`; paired rules in `clients/web/components/list.css`, `clients/web/components/row.css`, `clients/web/components/meter.css`); `@imp/components/tooltip` (`clients/web/components/tooltip.ts`: `<imp-tooltip>`, `ImpTooltip`, `TOOLTIP_COLD_DELAY_MS`); `@imp/core/floating` (`clients/web/core/floating.ts`: `attachFloating`, `computeFloatingPosition`, `resolveSafeWorkRect`) | No dedicated `ViewAtom` (compact `imp.view@1` specs place on `inline` / `glance` surfaces); `UiDocument` may mount `<imp-popover>` and `<imp-tooltip>`. | Zero ad-hoc `role="tooltip"` or unclamped hover cards. Use `[data-imp-aux]` (`hover`, `glance`, `inline`) with `data-aux` slots (`header`, `summary`, `body`, `empty`, `footer`, `main`, `metric`), clamped to `safeWorkRect` and `visualViewport` minus `[data-slot="rail"]` (`0px` bleed), hover suppressed on coarse-only touch, keyboard open (`resolveAuxOpenKey`) + `Escape` close (`specs/workbench.md`). |
| **Bounded scroll containers** | `@imp/components/scroll` (`clients/web/components/scroll.ts`, `clients/web/components/scroll.css`: `<imp-scroll>`, `defineScroll`, opt-in `rowSwipe`); `@imp/components/scroll_helpers` (`clients/web/components/scroll_helpers.ts`: `createStableScrollBody`, `attachKeyboardScrollAnchor`, `createVisibleResizeObserver`, `attachVisibleListVirtualizer`, `isInHorizontalScroller`); `@imp/components/swipe_helpers` (`clients/web/components/swipe_helpers.ts`: `attachRowSwipe`, `resolveSwipeTier`, `computeSwipeLongThreshold`, `ensureRowSwipeStyles`; lazy `@imp/components-extra`, `0` paired `.css`, `+0 B` cold CSS); `@imp/core/virtual` (`clients/web/core/virtual.ts`: `createVirtualizer`); `@imp/core/gesture` (`clients/web/core/gesture.ts`: `attachOverscroll`, `createWheelInertiaFilter`) | Inherited by `kind: "feed"` (`<imp-feed>` over `<imp-scroll>`, `pin="bottom"`), `kind: "list"` (`<imp-list>`), and `kind: "table"` (`<imp-table>`); `UiDocument` may mount `<imp-scroll>`. | One bounded scroller per pane/overlay (`min-block-size: 0`, `overflow-y: auto` with `overflow-x: hidden`, never `overflow-x: clip` or `min-block-size: 100%` paired with `max-block-size`, `overscroll-behavior: contain`). Reuse `<imp-scroll>` for `pin="bottom"`, root `onRefresh`, `onLoadMore`, and opt-in `rowSwipe` (or synchronous `attachRowSwipe` for 4-slot logical `start`/`end` × `short`/`long` touch/pen inbox row swipes with hysteresis, RTL-correct `translate3d`, `rubberBand`, `one_way` gate-safe reset, reduced-motion banner, and click suppression), and `createStableScrollBody` for scroll-preserving swaps (`clients/web/tests/scroll_contract.test.ts`). |
| **Filter / search inputs & selects** | `@imp/components/filter_box` (`clients/web/components/filter_box.ts`: `<imp-filter-box>`, `defineFilterBox`, `createFilterBoxDisclosure`, `resolveFilterBoxEscape`, `isFilterBoxActive`); `@imp/components/input` (`clients/web/components/input.ts`: `<imp-input>`, `defineInput`); `@imp/components/select` (`clients/web/components/select.ts`: `<imp-select>`, `defineSelect`); `@imp/components/chip` (`clients/web/components/chip.ts`: `<imp-chip>`, `defineChip`); `@imp/components/omnibox_search` (`clients/web/components/omnibox_search.ts`: `registerPageSearch`, `requestPageSearch`, `parsePageSearchQuery`) | `kind: "filter_bar"` (`ViewAtom::FilterBar`: `search_param` -> `<imp-filter-box>`, `filters` / `sort_param` -> `<imp-select>`, wrapped in `<imp-toolbar>` when non-empty, bound to `params`). `UiDocument`: `<imp-filter-box>`, `<imp-input>`, `<imp-select>`, `<imp-chip>`. | Zero raw `<select>` in plugin UIs. Single-row filter strip (hide redundant mobile quick-filters on `<= 6` unfiltered items), two-stage `Escape` (clear then close), IME-safe input, `preserveDom` chip sync, and `registerPageSearch` for page-scoped omnibox search. |
| **Badges, counts & KPIs** | `@imp/components/badge` (`clients/web/components/badge.ts`: `<imp-badge>`, `defineBadge`); `@imp/components/chip` (`clients/web/components/chip.ts`: `<imp-chip>`, `defineChip`); `@imp/components/kpi` (`clients/web/components/kpi.ts`: `<imp-kpi>`, `defineKpi`, `formatKpiValue`, `resolveKpiDelta`, `describeKpiCompleteness`); `@imp/components/meter` (`clients/web/components/meter.ts`: `<imp-meter>`, `defineMeter`); `@imp/components/dial_helpers` (`clients/web/components/dial_helpers.ts`, `clients/web/components/icon.css`: `[data-imp-dial]`, `createDialStage`, `syncDialStage`, `formatDialPctNumber`); `@imp/core/format` (`clients/web/core/format.ts`: `formatCount`, `formatNumber`, `formatPercent`, `formatValue`, `MISSING_VALUE`) | `kind: "metric_chip"` (`ViewAtom::MetricChip` -> `<imp-kpi>`, requiring `label`, `unit`, `explain`, `empty_label`); `badge` on `kind: "list"` and `chips` on `kind: "feed"`. `UiDocument`: `<imp-badge>`, `<imp-chip>`, `<imp-kpi>`, `<imp-meter>`. | Read-only `<imp-badge>` stays `20-24px` (`<= 24px`, never `size="lg"` or `--imp-touch-min` inside repeating rows); use `<imp-chip>` for interactive tags. Enforce `tabular-nums`, explicit units, non-color dot/label/glyph cues, and `MISSING_VALUE` (never fake `0`) for absent data; render compact nav/chrome utilization percentages as `[data-imp-dial]` gauges, never corner count badges. |
| **5-state feedback (empty, loading, error, offline, populated)** | `@imp/components/state_card` (`clients/web/components/state_card.ts`: `<imp-state-card>`, `defineStateCard`); `@imp/components/skeleton` (`clients/web/components/skeleton.ts`: `<imp-skeleton>`, `defineSkeleton`); `@imp/components/spinner` (`clients/web/components/spinner.ts`: `<imp-spinner>`, `defineSpinner`); `@imp/components/progress` (`clients/web/components/progress.ts`: `<imp-progress>`, `defineProgress`); `@imp/components/callout` (`clients/web/components/callout.ts`: `<imp-callout>`, `defineCallout`); `@imp/components/error_boundary` (`clients/web/components/error_boundary.ts`: `<imp-error-boundary>`, `defineErrorBoundary`, `formatBoundaryError`); `@imp/core/state` (`clients/web/core/state.ts`: `QueryCompleteness`, `SyncStatus`, `SyncPhase`); `@imp/core/motion` (`clients/web/core/motion.ts`: `LOADING_DELAY_MS`) | `empty_label` (and `empty_lane_label` on `kind: "board"`); `kind: "text"` with `variant: "banner"` (`TextVariant::Banner` -> `<imp-callout>`). `UiDocument`: `UiNode.skeleton`, `sync` binding scope, `<imp-state-card>`, `<imp-skeleton>`, `<imp-spinner>`, `<imp-progress>`, `<imp-callout>`, `<imp-error-boundary>`. | Cover all 5 states: `loading` (row-height-matched `<imp-skeleton>` / `120ms`-delayed `<imp-spinner>`, `CLS <= 0.01`), `empty` (`kind="empty"` + reason/next action), `error` (`kind="error"` `role="alert"` / `<imp-error-boundary>` / `<imp-callout>`), `offline` (`kind="offline"` when cold, or `QueryCompleteness` / `completeness` cue over cached data), and `populated` (live keyed content, zero stuck skeletons or fake zeros). |
| **`0 ms` optimistic actions, toasts & confirm gates** | `@imp/components/toast` (`clients/web/components/toast.ts`: `<imp-toast>`, `ImpToast`, `createWorkingToasts`, `toast`, `showToast`, `clearToasts`); `@imp/components/confirm_gate` (`clients/web/components/confirm_gate.ts`: `<imp-confirm-gate>`, `defineConfirmGate`, `confirmGate`, `installConfirmGate`); `@imp/core/state` (`clients/web/core/state.ts`: `createState`, `UiState`); `@imp/core/doors` (`clients/web/core/doors.ts`: `DoorClass`, `requestConfirm`, `sealConfirmHandler`, `createUndoStack`, `defaultUndoStack`); `@imp/core/dispatch` (`clients/web/core/dispatch.ts`: `dispatch`, `mintClientOpId`) | `kind: "button"` (`ViewAtom::Button`) + `ViewActionSpec` (`door`: `read`, `two_way` with `undo`, `one_way` with `ConfirmSpec`); `kind: "confirm_gate"` (`ViewAtom::ConfirmGate` -> `<imp-button>` + `one-way` `DeclarativeCommand.confirm`; raw `<imp-confirm-gate>` is denied in every `MountMode` and rendered only by the sealed host). | Zero `window.alert` / `window.confirm` / `window.prompt` or bespoke `position: fixed` toast stacks. Apply `two-way` edits on the click frame via non-destructive overlays (`UiState` `mutate`/`enqueue`/`outbox`/`resolveConflict`) and morph one working `<imp-toast>` (`tone: 'info'`, `durationMs: 0`) in place (`ok`/`neutral` + `Undo`, `(queued)`, or rollback + `warn`/`danger`); confirm `one-way` upfront and fail closed offline (`E_OFFLINE_ONE_WAY`, §5.5). |
| **Keyboard, `Escape` & focus-restore** | `@imp/core/focus` (`clients/web/core/focus.ts`: `FocusLayer`, `pushFocusScope`, `attachRovingFocus`, `registerEscapePreemptor`, `setFocusRestoreGuard`, `hasOpenOverlay`, `isEditableElement`, `registerFocusRegion`, `cycleFocusRegion`, `ensureFocusVisible`, `setAnchorOwner`, `announce`); `@imp/core/key` (`clients/web/core/key.ts`: `createKeyEngine`, `canonicalizeChord`, `formatChord`, `eventToStroke`, `validateBindings`); `@imp/core/dispatch` (`clients/web/core/dispatch.ts`: `registerCommand`, `CommandSpec`); `@imp/core/press` (`clients/web/core/press.ts`: `attachPress`); `@imp/components/kbd` (`clients/web/components/kbd.ts`: `<imp-kbd>`, `defineKbd`, `formatKbdSequence`); `@imp/components/scroll_helpers` (`clients/web/components/scroll_helpers.ts`: `OVERLAY_ESC_SEQ`) | Inherited from mounted `<imp-*>` primitives and `mountDocument` (`DeclarativeCommand` + `ActionBinding`); `UiDocument` may mount `<imp-kbd>`. | Layer focus via `pushFocusScope` (7-layer `FocusLayer` stack, `restoreFocus`, `CloseWatcher`), never ad-hoc global `Escape` traps. Yield `Escape` to the topmost open overlay/preemptor, ignore IME composition, restore focus to the opener (or adjacent row on removal), and register repeatable actions via `registerCommand`. |
| **Quick pane slide transitions** | `@imp/components/pane` (`clients/web/components/pane.ts`: `<imp-pane>`, `ImpPane`, `slidePane`); `@imp/components/split` (`clients/web/components/split.ts`: `<imp-split>`); `@imp/components/drawer` (`clients/web/components/drawer.ts`: `<imp-drawer>`); `@imp/components/sheet` (`clients/web/components/sheet.ts`: `<imp-sheet>`); `@imp/components/nav_stack` (`clients/web/components/nav_stack.ts`: `<imp-nav-stack>`); `@imp/components/scroll_helpers` (`clients/web/components/scroll_helpers.ts`: `runPaneSlide`, `cancelPaneSlide`, `PANE_ENTER_MS`, `PANE_EXIT_MS`, `isRtl`); `@imp/core/motion` (`clients/web/core/motion.ts`: `spring`, `presence`, `withHydrating`, `isHydrating`, `isReducedMotion`, `getMotionScale`) | Inherited from `layout: "split"` (`<imp-split>`) and host/mounted `<imp-pane>`, `<imp-drawer>`, `<imp-sheet>`, and `<imp-nav-stack>` (no separate `ViewAtom`). | Compositor-only `translate3d` + `opacity`, `140-180ms` enter (`PANE_ENTER_MS = 175`) / `100-130ms` exit (`PANE_EXIT_MS = 125`), RTL-logical `start`/`end` (`data-slide-side`), immediate `inert` + non-hit-testable exit, CSS hides guarded with `:not([data-slide-state='exiting'])`. Zero bespoke instant `hidden` toggles or `> 250ms` transitions; `0ms` on cold mount (`withHydrating`), item swap, drag, tier flip, lateral tab switch, and reduced motion (§5.4). |
| **Feeds & messages** | `@imp/components/feed` (`clients/web/components/feed.ts`: `<imp-feed>`, `defineFeed`); `@imp/components/message` (`clients/web/components/message.ts`: `<imp-message>`, `defineMessage`); `@imp/components/message_helpers` (`clients/web/components/message_helpers.ts`: `displayMessageAuthor`, `syncMessageAuthor`, `attachMessageSelectScope`, `attachSurfaceLongPress`); `@imp/components/avatar` (`clients/web/components/avatar.ts`: `<imp-avatar>`, `defineAvatar`) | `kind: "feed"` (`ViewAtom::Feed` -> `<imp-feed>` with `pin="bottom"` + `<imp-message>`). | Virtualized stream over `<imp-scroll>` with keyed zero-flicker updates; never fall back to `kind: "list"` for chat or activity streams. |
| **Composers & omnibox** | `@imp/components/composer` (`clients/web/components/composer.ts`: `<imp-composer>`, `defineComposer`); `@imp/components/omnibox` (`clients/web/components/omnibox.ts`: `<imp-omnibox>`, `defineOmnibox`, `bindOmniboxHost`, `installComposerFocusRestoreGuard`); `@imp/components/omnibox_helpers` (`clients/web/components/omnibox_helpers.ts`: `isImeComposing`, `shouldSuppressAutoFocus`); `@imp/components/omnibox_markdown` (`clients/web/components/omnibox_markdown.ts`: `attachOmniboxMarkdownEditor`) | No `ViewAtom` (host/1P-owned; `UiDocument` may mount `<imp-composer>` or `<imp-omnibox>`). | `0ms` autocomplete/palette popups, IME-safe submit, per-target draft retention (never discard unsaved drafts or attachments on error), and `390×420` mobile IME fit. |
| **Data tables & status boards** | `@imp/components/table` (`clients/web/components/table.ts`: `<imp-table>`, `defineTable`, `describeCompleteness`, `sortTableIndices`); `@imp/components/grid` (`clients/web/components/grid.ts`: `<imp-grid>`, `defineGrid`); `@imp/components/stack` (`clients/web/components/stack.ts`: `<imp-stack>`, `defineStack`) | `kind: "table"` (`ViewAtom::Table` -> `<imp-table>`); `kind: "board"` (`ViewAtom::Board` -> `<imp-grid>` or `<imp-stack>` of `<imp-section>` + `<imp-list>` + `<imp-row>`, `move_action` must be `two_way`). `<imp-grid>` is denied in `MountMode::Inline`. | `tabular-nums`, end-aligned numeric columns, explicit units and scope/window, reconciled rollups (`Σ(variants) == rollup`), `QueryCompleteness` honesty, and `empty_lane_label` on empty board lanes. |
| **Charts & sparklines** | `@imp/components/plot` (`clients/web/components/plot.ts`: `<imp-plot>`, `definePlot`, `createPlotRingBuffer`); `@imp/components/sparkline` (`clients/web/components/sparkline.ts`: `<imp-sparkline>`, `defineSparkline`); `@imp/core/plot_math` (`clients/web/core/plot_math.ts`: `decimateM4`, `computeContinuousDomain`, `computeSeriesStats`) | `kind: "chart"` (`ViewAtom::Chart` -> `<imp-plot>`); `kind: "sparkline"` (`ViewAtom::Sparkline` -> `<imp-sparkline>`), both requiring `label`, `unit`, `explain`, `empty_label`. | Null/`gapMs` breaks (no fake bridging lines), explicit units, `sync-key` cross-filtering, `--imp-chart-*` tokens (zero hardcoded colors), and zero-height/empty-state honesty. |
| **Forms, buttons & icons** | `@imp/components/button` (`clients/web/components/button.ts`: `<imp-button>`, `defineButton`); `@imp/components/field` (`clients/web/components/field.ts`: `<imp-field>`, `defineField`); `@imp/components/form` (`clients/web/components/form.ts`: `<imp-form>`, `defineForm`); `@imp/components/textarea` (`clients/web/components/textarea.ts`: `<imp-textarea>`, `defineTextarea`); `@imp/components/checkbox` (`clients/web/components/checkbox.ts`: `<imp-checkbox>`, `defineCheckbox`); `@imp/components/switch` (`clients/web/components/switch.ts`: `<imp-switch>`, `defineSwitch`); `@imp/components/icon` (`clients/web/components/icon.ts`: `<imp-icon>`, `defineIcon`, `renderIconSvg`) | `kind: "button"` (`ViewAtom::Button` -> `<imp-button>`); `UiDocument` supports `<imp-form>`, `<imp-field>`, `<imp-textarea>`, `<imp-checkbox>`, `<imp-switch>`, and `<imp-icon>` with `TwoWayBinding` (`form` / `param` / `local`). | Associated label + `aria-describedby` hint/error, dirty guard and inline validation, `>= 44×44px` coarse hit targets, and `<imp-icon>` instead of emoji UI icons (never `<div onClick>`). |
| **Markdown, code, diffs & sandboxed embeds** | `@imp/components/markdown` (`clients/web/components/markdown.ts`: `<imp-markdown>`, `defineMarkdown`, `sanitizeMarkdownUrl`); `@imp/components/code_block` (`clients/web/components/code_block.ts`: `<imp-code-block>`, `defineCodeBlock`); `@imp/components/diff_view` (`clients/web/components/diff_view.ts`: `<imp-diff-view>`, `defineDiffView`, lazy); `@imp/components/frame` (`clients/web/components/frame.ts`: `<imp-frame>`, `ImpFrame`); `@imp/core/format` (`clients/web/core/format.ts`: `isSafeUrl`) | `kind: "text"` (`ViewAtom::Text`: `heading`, `body`, `muted` -> `<imp-markdown>`; `banner` -> `<imp-callout>`). `UiDocument`: `<imp-markdown>`, `<imp-code-block>`, `<imp-diff-view>` (`<imp-frame>` is denied in every `MountMode`; use `imp.frame@1` via `clients/web/src/frame.rs`). | Sanitized DOM rendering (`isSafeUrl`, zero raw `innerHTML` wipes or leaked syntax), virtualized large code/diff views, and strict-CSP `imp.frame@1` isolation for untrusted/out-of-process embeds. |
| **Screenshot & image markup** | `@imp/components/canvas_annotator` (`clients/web/components/canvas_annotator.ts`, `clients/web/components/canvas_annotator.css`: `<imp-canvas-annotator>`, `ImpCanvasAnnotator`, `ANNOTATOR_TOOLS`) | No dedicated `ViewAtom` (1P/host-owned; listed in CEM and `validate_view.py`). | DPR 2D `<canvas>` markup (`box`, `arrow`, `pen`, `text`, `redact`, `crop`) with undo/redo, irreversible redaction, and non-destructive crop; keep the tool palette on one line on mobile and preserve the full uncropped image with pan/zoom. |

<!-- mdformat on -->

--------------------------------------------------------------------------------

## 8. Markdown, Artifacts, Empty, Loading & Error State Standards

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
        `"0 reqs · 0 tok"`, "— / — reqs" across all rows, all-offline/stale
        rosters, or empty trajectory/chart sections when live or seeded samples
        exist.
    -   When a surface genuinely has zero items (e.g., a fresh empty channel or
        zero search matches), render `<imp-state-card kind="empty">` with a
        clear domain message and recovery CTA (`Clear search`, `Reset filters`,
        `Create item`), **never** a blank white/dark void, `TODO`/`TBD`/
        `FIXME`/`lorem ipsum`/`coming soon` placeholder text, or empty KPI
        values.
3.  **Zero Stuck Loading & Zero Unhandled Error Chrome**:
    -   `<imp-skeleton>` and `[aria-busy="true"]` spinners must resolve into
        live content or an explicit `<imp-state-card kind="error">` within the
        settle window (`zero_stuck_loading`).
    -   Zero visible `[role="alert"]` error banners, JS `TypeError`s, HTTP
        `>= 400` responses, or disconnected `window.__IMP_SSE_MUX` streams
        during normal navigation (`zero_ui_error_banners`, `zero_sse_issues`,
        `zero_console_http_errors`).

--------------------------------------------------------------------------------

## 9. Holistic Visual Evaluation Rubric & Fixed-Point Stability Contract

Agents (including UI reviewers, CDP sweep tests, and multimodal screenshot
auditors) must evaluate every UI change and rendered capture using **identical**
categories, severity definitions, and fixed-point exclusion rules so consecutive
evaluations reach a **zero-churn fixed point** unless a code, token, or data
change disturbs the UI.

### 9.1 Canonical Defect Categories & Severity Mapping

<!-- mdformat off(reason: standard GFM table rendering) -->

| Category | Deterministic Gate(s) | Agentic / Visual Audit Criteria | Severity Bar |
|---|---|---|---|
| **`layout`** | `clients/web/tests/density_audit.ts`: `overflow`, `cls` (`<= 0.01`), `content_ratio` (`>= 65%` mobile / `>= 75%` desktop), `row_height` (`<= 40px` desktop / `<= 56px` mobile), `above_fold`, `badge_height` (`<= 24px`), `hit_target` (`>= 44px` coarse), `hit_overlap`, `font_floor` (`>= 11px` `--imp-fs-2xs`), `contrast` (WCAG AA `4.5:1`/`3.0:1`), `kicker`, `hidden_leak`; `tools/verify/doctor.sh`: `ui-density-budget`, `ui-scroll-contract`, `v2-component-css`, `token-and-primitive-purity`; `clients/web/tests/scroll_contract.test.ts` & `clients/web/tests/craft_tier_a.ts` *(visual/screenshot audit covers general text overlap, wrapped toolbars, clipped placeholders, and floating-bar clearance until hoisted into shared CDP)* | Clipped/truncated labels or placeholders lacking tooltips, overlapping pills/badges/controls, awkward toolbar/tab wrapping onto extra rows, multi-line metadata sprawl, nested cards, kickers/eyebrows, oversized chrome pushing primary content below the fold, horizontal overflow, broken SVGs/charts/images, unreadable light/dark contrast, misaligned grid/flex columns. | **`P0`**: Broken SVG/chart/img or unreachable obscured primary CTA.<br>**`P1`**: Overlap, wrapped toolbar/tab row, row-height/content-ratio density breach, nested card or kicker, clipped placeholder, vertical clip, contrast below WCAG AA (`4.5:1`/`3.0:1`), coarse hit target `< 44px`, CLS `> 0.01`.<br>**`P2`**: Minor label clip without tooltip (`> 4px`) or excess micro-text. |
| **`messy_ui`** | `tools/verify/doctor.sh`: `ui-primitive-drift` (`<= 250ms` transition ceiling, no raw `<select>`/`<dialog>`), `ui-interaction-contract`, `ui-decision-card-contract`, `ui-skills-inventory-sync`, `cem-llms-and-fixture-parity`; `clients/web/tests/invariants.test.ts` & `clients/web/tests/pane_slide.test.ts` *(visual/screenshot audit covers raw-syntax/ID leaks and frame pacing)* | Unrendered Markdown (`**`, `###`, `\| col \|`), raw HTML tags/entities, `undefined`/`NaN`/`[object Object]`, bare internal IDs (`art-`, raw UUIDs) in chrome/pills, desktop `"Pull to refresh"` idle leaks, jarring scale jumps, jank (`> 50ms` rAF delta), crowded/garbled spacing. | **`P0`**: Raw `undefined`/`NaN`/`[object Object]` or panic text.<br>**`P1`**: Raw Markdown/entity leak, bare internal ID in user chrome, desktop PTR leak.<br>**`P2`**: Motion restraint (`< 0.985`), frame hitch (`> 50ms`), or minor alignment polish. |
| **`unpopulated`** | `clients/web/tests/density_audit.ts`: `row_empty`; `clients/web/skills/construct-view/scripts/validate_view.py` (mandatory `label`/`unit`/`explain`/`empty_label`); `clients/web/tests/interaction_roundtrip.ts` & per-view CDP suites *(visual/screenshot audit covers placeholder markers, stuck loading, and API-vs-UI count parity)* | `TODO`/`TBD`/`FIXME`/`coming soon`, blank KPIs, empty open Aux drawer, stuck skeletons/spinners after settle, empty panels/charts or `"0 reqs · 0 tok"` when backing data exists, all-stale/offline seeded rosters, contradictory API vs. UI numbers. | **`P0`**: Stuck spinner/skeleton after settle or contradictory API vs. UI data.<br>**`P1`**: Placeholder markers, blank KPI/Aux/tab body despite backing data, or all-offline seeded roster.<br>**`P2`**: Secondary detail sub-panel unpopulated or missing telemetry sample in non-primary card. |
| **`errors`** | `clients/web/tests/interaction_roundtrip.ts`, `packages/workbench/ui/tests/layout_density_cdp.test.ts`, `packages/workbench/ui/tests/ui_consistency_all_views_cdp.test.ts`, and `tools/verify/doctor.sh` `ui-cdp-coverage-and-guard` (console/pageerror/HTTP `>= 400` assertions in CDP) | JS console/runtime errors, HTTP `>= 400` asset/API responses, visible error banners or error toasts, disconnected SSE/SharedWorker stream. | **`P0`**: Any runtime exception, HTTP `>= 400`, visible error banner, or disconnected SSE stream. |

<!-- mdformat on -->

### 9.2 Fixed-Point Stability & Consistency Rules

To guarantee deterministic, repeatable evaluations with **zero spurious churn**
across consecutive runs:

1.  **Anchor Every Finding to Concrete Observable Evidence**:

    -   Cite the exact visible string, element selector, bounding condition,
        viewport, and theme (`light` / `dark`), and tie it to one of the 4
        canonical categories above. Never report vague subjective impressions
        (e.g., `"could look nicer"`,
        `"feels slightly dense"`).

2.  **Explicit Non-Defect Exclusions (Do Not Flag)**:

    -   Intentional `<imp-state-card kind="empty">` with an explicit domain
        reason and CTA when backing data is genuinely empty (do not confuse an
        honest empty state with an unpopulated bug).
    -   Intentional "— (shared pool)" / "— (no telemetry)" / "— (untracked)"
        honest cells.
    -   Single-line ellipsized identifiers (`text-overflow: ellipsis`) that
        carry a full-text `title` attribute (`<= 4px` overflow or
        tooltip-backed).
    -   Subtle resting chrome opacity (`>= 0.88`) or `<= 2px` active-tab bottom
        indicators.
    -   Healthy empty `No errors` / `0 findings` badges.

3.  **Canonical Deduplication & Convergence**:
    -   Group findings by `(category, surface, viewport)` (and canonical
        subtopic slug) rather than rephrasing the same visual issue across
        screenshots.
    -   Once a surface passes all deterministic checks in §9.1 and exhibits zero
        concrete `layout` / `messy_ui` / `unpopulated` / `errors` defects,
        subsequent audits over unchanged code and Store state **must** return
        zero new findings (`{"findings": []}` — fixed point reached).
4.  **Required Verification Proof for UI Changes**:
    -   Run `./clients/web/scripts/build_frontend.sh --check`,
        `./tools/verify/doctor.sh --strict`, and real fail-closed headless
        Chrome
        CDP tests (`IMP_REQUIRE_CDP=1`: `./tools/verify/test.sh --ui` for
        widget-scoped changes, `./tools/verify/test.sh --full-ui` for shared
        `clients/web/theme/`, `clients/web/core/`, `clients/web/components/`, or
        `>= 4` UI files) across light/dark and desktop/mobile viewports.
