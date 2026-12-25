---
name: ui-animations
description: >-
  Dynamic web UI motion and transitions: frequency gates, <300ms caps, easing
  curves, springs, pane slides, scale(0.99) micro-press, @starting-style, icon
  swaps, clip-path, drag/flick physics, GPU-only rules, prefers-reduced-motion,
  and Before/After/Why motion reviews. Skip for stateful interaction mechanics
  (ui-interactions), widget patterns (ui-widgets), static CSS craft (ui-craft),
  direction/a11y/forms (web-ui-design), Views (views), or .layout.json wiring
  (create-layout).
license: Apache-2.0 AND MIT
tags:
  - ui-animations
  - animations
  - motion
  - transitions
  - springs
  - reduced-motion
---

# UI Motion & Animation Engineering

Synthesized from `emilkowalski/skills`,
`jakubkrehel/make-interfaces-feel-better`, and `pbakaus/impeccable` (licenses
below). Motion must clarify **spatial continuity**, **state change**, **action
feedback**, or **one authored focal moment** — never animate gratuitously, and
always pair motion with a static cue (color, icon, or label).

## MECE Boundary

-   **Use `ui-animations`**: Whether to animate, timing caps, easing, springs,
    `@starting-style`, press/hover, icon swaps, `clip-path`, drag physics,
    GPU-only rules, `prefers-reduced-motion`, and motion reviews.
-   **Don't use `ui-animations` for**:
    -   Interaction loops (PTR, `0ms` optimistic action/dismiss, palette, URL
        state, drag/scroll/focus retention) -> **`ui-interactions`**.
    -   Tables, SVG charts, selects/trees, detail panes -> **`ui-widgets`**.
    -   Static spacing, type, color, elevation, radii, icons -> **`ui-craft`**.
    -   Aesthetic brief, copy, HTML, a11y, forms, `Intl.*`, `file:line` audits
        -> **`web-ui-design`**.
    -   Views/dashboards -> **`views`** (`ui/skills/views/SKILL.md`);
        `.layout.json`, panes, `[[widgets]]` -> **`create-layout`**.

## 1. Frequency Gate (When NOT to Animate)

Frequency | Examples | Rule
--- | --- | ---
**100+/day** | Shortcuts, command palette, keystrokes | **0ms — never animate**
**10s/day** | Row hover, selection, tabs | **None or `<=150ms` opacity/color**
**Occasional** | Modals, drawers, popovers, dropdowns, toasts | **Crisp**
**Rare/first** | Onboarding, empty reveal, hero | **Interruptible delight**

-   **No keyboard-initiated motion**: Repeated shortcuts (e.g. command palettes)
    stay `0ms` on open/close.
-   **Skip mount animations**: Use `initial={false}` on `AnimatePresence` (or
    `withHydrating` / reveal flags) so default icons, toggles, and tabs never
    replay on refresh.
-   **Non-blocking sparse stagger**: Only grouped entrances (`30-80ms`/item,
    `~100ms` across 2-3 hero chunks); never block pointer/keyboard input.

## 2. Duration, Asymmetric Timing & Easing

-   **`<300ms` UI cap**: button press `100-160ms`; dropdowns/selects
    `150-250ms`; tooltips/small popovers `125-200ms` (delay first; once open,
    adjacent tooltips switch at `transition-duration: 0ms`); panes, splits,
    drawers, sheets & nav stacks **`140-180ms` enter / `100-130ms` exit**
    (`PANE_ENTER_MS = 175`, `PANE_EXIT_MS = 125`, `zeta = 1.0`, zero bounce,
    **never `> 250ms`**). *Exceptions*: toasts `~400ms`, one focal hero
    `500-800ms`.
-   **Asymmetric enter/exit**: Exits run faster and softer (`200-250ms` in,
    `150ms` out, fixed `translateY(-12px)`, not full height). Pair deliberate
    hold (`2s linear` hold-to-delete) with snappy release
    (`200ms var(--ease-out)`).
-   **Never use `ease-in` for UI** (delays visible response): enter/exit ->
    `ease-out`; move/morph -> `ease-in-out`; hover/color -> `ease`; continuous
    progress/marquee -> `linear`.
-   **Strong custom curves** (built-in CSS curves are too weak):

    ```css
    :root {
      --ease-out: cubic-bezier(0.23, 1, 0.32, 1); /* enter/exit */
      --ease-in-out: cubic-bezier(0.77, 0, 0.175, 1); /* move/morph */
      --ease-drawer: cubic-bezier(0.32, 0.72, 0, 1); /* sheets/drawers */
    }
    ```

-   **Springs**: Use `{ type: "spring", duration: 0.5, bounce: 0.2 }` (or
    `mass: 1, stiffness: 100, damping: 10`) for reversible gestures; bounce
    `0.1-0.3` for drag/playful moments, `bounce: 0` for routine UI swaps.

### Component-First Pane Slide-In/Out Contract

Inherit interruptible, compositor-only (`translate3d` + subtle scrim/`opacity`;
no per-frame `width`/grid thrash) slides from `@imp/components` (`<imp-pane>`
`slidePane`/`pane.slide`, `<imp-split>`, `<imp-drawer>` incl. `pin="docked"`,
`<imp-sheet>`, `<imp-nav-stack>`) via `ui/core/motion.ts`
`spring().retarget(next, { durationMs })` at the `140-180ms` / `100-130ms`
(`zeta = 1.0`) budget above. Never ship bespoke instant `hidden`/`display: none`
snap toggles on live pane open/close, duplicate child enter `@keyframes`, or
pane transitions `> 250ms`.

Surface / Transition | Desktop / Tablet | Mobile (`< 768px`)
--- | --- | ---
Split detail, outline, peek | Inline `start`/`end` | Push/pop (keep swipe-back)
Drawer (overlay / `docked`) | Inline `start`/`end` | Inline or `<imp-sheet>`
Bottom / side sheet | Vertical / inline | Vertical (detent + VK clamp)
Collapsible nav rail | Inline `start` (`0px` icon shift) | Bottombar (`0ms`)
Boot, deep-link, swap, drag, tier, tab | **`0ms`** (`withHydrating`) | **`0ms`**

-   **Exit & reversal**: Mark exiting panes `inert` + `pointer-events: none` and
    restore focus immediately; defer final `hidden`/`content-visibility: hidden`
    until settle, and reverse cleanly mid-flight with zero DOM reparenting.
-   **RTL & reduced motion**: Flip logical `start`/`end` signs under `dir="rtl"`
    (including swapped splits); settle synchronously in `0ms` under
    `prefers-reduced-motion: reduce`, `[data-motion="reduce"|"reduced"|"none"]`,
    and `--imp-motion-scale: 0`.

## 3. Physicality & High-Leverage Micro-Interactions

-   **Tactile press**: Compact buttons, tabs, and chips use
    `transform: scale(0.99)` on `:active` with
    `transition: transform 140ms var(--ease-out)` (zero overshoot). Full-width
    rows, menu items, and interactive cards use tonal press
    (`background-color: var(--imp-state-press); transform: none`) so wide rows
    never shrink on tap. Offer a `static` opt-out where scale distracts.
-   **Never animate from `scale(0)`**: Enter from `scale(0.9-0.97)` +
    `opacity: 0`.
-   **Origin-aware popovers**: Use `transform-origin: var(--transform-origin)`
    from the trigger; keep centered modals at `transform-origin: center`.
-   **Transitions over keyframes**: Transitions retarget mid-flight;
    `@keyframes` restart from zero. Use `@starting-style` for JS-free enters:

    ```css
    .popover {
      opacity: 1; transform: scale(1);
      transform-origin: var(--transform-origin, top left);
      transition: opacity 160ms var(--ease-out),
        transform 160ms var(--ease-out);
      @starting-style { opacity: 0; transform: scale(0.95); }
    }
    ```

-   **Child-hover isolation**: Keep the hit container stationary and move an
    inner child (`.card:hover .card-surface { transform: translateY(-2px); }`)
    to prevent edge flicker.
-   **Contextual icon swaps**: Cross-fade `scale(0.25 -> 1)`, `opacity(0 -> 1)`,
    `filter: blur(4px -> 0)` with `{ type: "spring", duration: 0.3, bounce: 0 }`
    (never non-zero bounce), or keep both icons in DOM and cross-fade with
    `300ms cubic-bezier(0.2, 0, 0, 1)`.
-   **Mask crossfades**: Add subtle `filter: blur(2px)` (strictly `<20px`)
    during rapid state swaps to blend overlapping elements.
-   **Percentage `translate` & `clip-path`**: Use `translateY(100%)` to offset
    drawers/toasts by their own height without hardcoded px; use
    `clip-path: inset(t r b l)` for scroll reveals, active-tab fill clips,
    comparison sliders, and hold-to-delete overlays.
-   **Drag & flick physics**: Dismiss drawers or switch tabs on flick velocity
    (`|vx| > 0.35 px/ms` horizontal; `|distance| / elapsedMs > 0.11` vertical)
    or threshold (`>= 22%` width / `>= 56px`). Capture pointer/touch events,
    guard multi-touch jumps and OS back edges (`OS_EDGE_GUARD_PX = 16`;
    `<= 20px` on custom pagers), yield to inner horizontal scrollers
    (`isInHorizontalScroller`, `ui/components/scroll_helpers.ts`), apply
    `rubberBand` damping past edges, and snap detents via `projectSnap`.
-   **Shared `@imp/core` primitives**: Never hand-roll tab indicators, icon spin
    keyframes, swipe/drag pagers, drop-settle transforms, keyframe timers, or
    scroll-resetting `innerHTML = ''` swaps. Compose:
    -   `ui/core/motion.ts`: `spring` (C1 `retarget`, WAAPI `effects`),
        `presence` (4-state show/hide), `glide` (FLIP `translate3d` + `scale`
        indicator, e.g. `<imp-tabs>`), `withHydrating`/`isHydrating`,
        `isReducedMotion`/`getMotionScale`, `tierDurationMs`,
        `LOADING_DELAY_MS`, `WARM_HANDOFF_MS`, `hapticTick`.
    -   `ui/core/gesture.ts`: `attachDrag`, `attachOverscroll`,
        `attachPinchPan`, `attachLongPress`, `rubberBand`, `projectSnap`,
        `isInOsEdgeGuard`, `createWheelInertiaFilter`.

## 4. GPU Performance, Accessibility & Motion Review

-   **Compositor-only**: Animate `transform` and `opacity` (plus documented
    `clip-path`). Never write `transition: all` or animate `width`, `height`,
    `top`, `left`, `margin`, or `padding`.
-   **No parent CSS vars on drag**: Mutate `element.style.transform` directly on
    `pointermove`, not `--swipe-amount` on a parent (avoids child style recalc).
-   **CSS / WAAPI under load**: Keep `transform`/`opacity` in CSS or WAAPI
    (`element.animate(...)`) off the main thread; avoid `layout`/`layoutId`
    during heavy page transitions.
-   **Sparing `will-change`**: Apply only to `transform`/`opacity`/`filter` for
    observed first-frame stutter; never `will-change: all`.
-   **Touch hover guard & `prefers-reduced-motion`** (gentler non-spatial
    feedback, not zero — keep subtle opacity/color shifts and static cues):

    ```css
    @media (hover: hover) and (pointer: fine) {
      .interactive:hover .surface { transform: translateY(-2px); }
    }
    @media (prefers-reduced-motion: reduce) {
      .animated {
        transition-property: opacity, color, background-color;
        transform: none;
      }
    }
    ```

-   **Slow-motion review**: Replay at 10%-20% speed (2-5x duration) and
    frame-by-frame in DevTools Animations across normal and
    `prefers-reduced-motion` states; report findings in one
    `Location | Before | After | Why` Markdown table.

## Upstream Attribution & Licenses

`emilkowalski/skills` (`emil-design-eng`, `review-animations`, `STANDARDS`,
**MIT**) · `jakubkrehel/make-interfaces-feel-better` (`animations`,
`performance`, **MIT**) · `pbakaus/impeccable` (`animate`, **Apache-2.0**).
