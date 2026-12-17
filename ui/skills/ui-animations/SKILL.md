---
name: ui-animations
description: >-
  Dynamic web UI motion & transitions only: frequency gates (when NOT to
  animate), <300ms duration caps, custom easing curves, springs, scale(0.99)
  micro-press, @starting-style, icon swaps, clip-path, GPU-only rules,
  prefers-reduced-motion, and Before/After/Why motion reviews
  (emilkowalski/skills + impeccable animate + make-interfaces-feel-better). Use
  when designing, tuning, or reviewing UI animations, transitions, hover/press
  feedback, popovers, drawers, or gestures. Don't use for stateful interaction
  mechanics (ui-interactions), widget-type patterns (ui-widgets), static visual
  craft (ui-craft), overall direction/a11y/forms (web-ui-design), or Impromptu
  .tmux/widget wiring (create-layout).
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

Dynamic motion, micro-interaction, and performance craft synthesized from
**`emilkowalski/skills`** (`emil-design-eng`, `review-animations`, `STANDARDS`),
**`jakubkrehel/make-interfaces-feel-better`** (`animations`, `performance`), and
**`pbakaus/impeccable`** (`animate`).

## MECE Boundary

-   **Use `ui-animations`** (this skill): Dynamic motion—deciding whether to
    animate, timing caps, easing curves, springs, `@starting-style`, press/hover
    transitions, icon swaps, `clip-path`, drag physics, GPU-only properties,
    `prefers-reduced-motion`, and motion reviews.
-   **Don't use `ui-animations` for**:
    -   Stateful interaction mechanics (latched pull-to-refresh state machine,
        `0ms` optimistic action/dismiss, command palette, URL state, drag/scroll
        anchor/focus retention) -> **`ui-interactions`**.
    -   Reusable widget archetypes (reconciled tables, SVG charts, `<select>` /
        trees, split detail panes) -> **`ui-widgets`**.
    -   Static CSS spacing, typography, colors, elevation, radii, or static
        icons -> **`ui-craft`**.
    -   Overall aesthetic direction, UI copy, semantic HTML, a11y, forms,
        `Intl.*`, or `file:line` compliance audits -> **`web-ui-design`**.
    -   Impromptu `.tmux` layouts, `W[kind]`, `[[widgets]]`, or `Store` windows
        -> **`create-layout`**.

Motion must clarify **spatial continuity**, **state change**, **action
feedback**, or **one authored focal moment**. Never animate merely because an
element exists, and always pair motion with a static cue (color, icon, or
label).

--------------------------------------------------------------------------------

## 1. Frequency Gate (When NOT to Animate)

Trigger Frequency     | Examples                                                 | Rule
--------------------- | -------------------------------------------------------- | ----
**100+ / day**        | Keyboard shortcuts, command palette toggle, keystrokes   | **0ms — never animate**
**10s / day**         | Row hovers, list selection, frequent tab switching       | **None or `<=150ms` opacity/color only**
**Occasional**        | Modals, drawers, popovers, dropdowns, toasts             | **Standard crisp transition**
**Rare / first-time** | Onboarding, empty-state reveal, single hero choreography | **Deliberate, interruptible delight**

-   **Never animate keyboard-initiated actions**: Repeated daily shortcuts (like
    command palettes) feel sluggish with open/close motion.
-   **Skip mount animations on page load**: Use `initial={false}` on
    `AnimatePresence` (or mount flags only for intentional reveals) so default
    icons, toggles, and tabs never replay on refresh.
-   **Non-blocking sparse stagger**: Only stagger grouped entrances (`30–80ms`
    between items, or `~100ms` across 2–3 semantic hero chunks); never block
    pointer/keyboard input while stagger runs.

--------------------------------------------------------------------------------

## 2. Duration, Asymmetric Timing & Easing

-   **`<300ms` general UI cap**:
    -   Button press feedback: `100–160ms`
    -   Tooltips & small popovers: `125–200ms` (initial tooltip delays; once
        open, adjacent tooltips switch with `transition-duration: 0ms`)
    -   Dropdowns & selects: `150–250ms`
    -   *Documented exceptions*: modals/drawers `200–500ms`, toasts `~400ms`,
        one authored focal hero entrance `500–800ms`.
-   **Asymmetric enter/exit**: Make exits faster and softer than enters (e.g.
    enter `200–250ms`, exit `150ms` using a small fixed `translateY(-12px)`
    instead of full container height). Pair deliberate user hold (`2s linear`
    hold-to-delete) with snappy cancel/release (`200ms var(--ease-out)`).
-   **Never use `ease-in` for UI**: Starting slow delays movement at the exact
    moment the user watches most closely. Pick easing by job:
    -   Entering or exiting -> `ease-out`
    -   Moving or morphing on screen -> `ease-in-out`
    -   Hover / color change -> `ease`
    -   Continuous progress / marquee -> `linear`
-   **Strong custom curves** (built-in CSS curves are too weak):

    ```css
    :root {
      --ease-out: cubic-bezier(0.23, 1, 0.32, 1);     /* crisp UI arrivals/exits */
      --ease-in-out: cubic-bezier(0.77, 0, 0.175, 1); /* on-screen movement */
      --ease-drawer: cubic-bezier(0.32, 0.72, 0, 1);  /* iOS-style sheets/drawers */
    }
    ```
-   **Springs for interruptible physics**: Use springs
    (`{ type: "spring", duration: 0.5, bounce: 0.2 }`, or
    `mass: 1, stiffness: 100, damping: 10`) when gestures can reverse
    mid-flight; keep bounce subtle (`0.1–0.3`) for drag/playful moments and
    `bounce: 0` for routine UI swaps.

--------------------------------------------------------------------------------

## 3. Physicality & High-Leverage Micro-Interactions

-   **Tactile press**: For compact buttons, tabs, and chips, apply a restrained
    `transform: scale(0.99)` on `:active` with
    `transition: transform 140ms var(--ease-out)` (zero overshoot). For
    full-width list rows, menu items, and interactive cards, use tonal
    background press (`background-color: var(--imp-state-press);
    transform: none`) so wide rows never visibly shrink horizontally on tap.
    Offer a `static` opt-out where scale motion would distract.
-   **Never animate from `scale(0)`**: Start entrances from `scale(0.9–0.97)`
    plus `opacity: 0`—nothing in reality materializes from zero area.
-   **Origin-aware popovers**: Set `transform-origin: var(--transform-origin)`
    so popovers/menus scale from their trigger; keep viewport-centered modals at
    `transform-origin: center`.
-   **Interruptible CSS transitions over keyframes**: Transitions retarget
    smoothly mid-flight on rapid toggles, whereas `@keyframes` restart from
    zero. Use `@starting-style` for JS-free CSS enter transitions:

    ```css
    .popover {
      opacity: 1; transform: scale(1);
      transform-origin: var(--transform-origin, top left);
      transition: opacity 160ms var(--ease-out), transform 160ms var(--ease-out);
      @starting-style { opacity: 0; transform: scale(0.95); }
    }
    ```
-   **Child-hover target isolation**: Keep the hit container stationary and
    translate an inner child
    (`.card:hover .card-surface { transform: translateY(-2px); }`) so edges
    never flicker under the pointer.
-   **Contextual icon swaps**: Cross-fade with exact
    transitions—`scale(0.25 -> 1)`, `opacity(0 -> 1)`,
    `filter: blur(4px -> 0)`—using
    `{ type: "spring", duration: 0.3, bounce: 0 }` (never non-zero bounce), or
    keep both icons in the DOM and cross-fade with
    `300ms cubic-bezier(0.2, 0, 0, 1)`.
-   **Mask imperfect crossfades**: Add subtle `filter: blur(2px)` (strictly
    `<20px`) during rapid state swaps so overlapping elements blend cleanly.
-   **Percentage `translate` & `clip-path: inset(...)`**: Use `translateY(100%)`
    to offset drawers/toasts by their own height without hardcoded px. Use
    `clip-path: inset(t r b l)` for scroll reveals, seamless active-tab fill
    clips, comparison sliders, and hold-to-delete overlays.
-   **Drag & flick physics**: Dismiss drawers or switch tabs on flick velocity
    (`|vx| > 0.35 px/ms` for horizontal pagers; `|distance| / elapsedMs > 0.11`
    for vertical drawers) as well as threshold (`>= 22%` width / `>= 56px`),
    capture pointer/touch events, guard against multi-touch jumps and `<= 20px`
    OS back edges, yield to inner horizontal scrollers, and apply exponential
    rubber-band damping past natural edges
    (`IMP_COMPONENTS.motion.attachSwipePager`).
-   **Shared motion library primitives (`ui/components/motion.ts`)**: Never
    hand-roll duplicate tab indicators, icon spin keyframes, swipe pagers, or
    drop-settle transforms per widget. Compose from
    `window.IMP_COMPONENTS.motion`:
    - `attachSwipePager`: 1:1 finger-tracking horizontal pager (`translate3d`),
      OS edge guard (`<= 20px`), inner horizontal-scroller yield, rubber-band
      edges, live `onProgress` hook, and velocity-aware spring settle.
    - `attachSlidingIndicator`: GPU `translateX + scaleX` underline or pill
      indicator for tablists (`<imp-tabs>`, `.w-win-tabs`,
      `.pane-switcher-tabs`) with `sync()` and continuous `setProgress()`
      finger tracking.
    - `animateIconAction`: unified `gear-spin` (Settings), `bug-scurry`
      (Feedback modal opening/capture), `refresh-spin` (Refresh), `icon-swap`
      (Theme toggle / collapse chevron), and pointer-only `nudge` (Back/Search).
    - `animateFlip`: compositor-only WAAPI FLIP for drag/drop settle, pane
      collapse/expand, and split equalize.

--------------------------------------------------------------------------------

## 4. GPU Performance, Accessibility & Motion Review

-   **Compositor-only properties**: Animate `transform` and `opacity` (plus
    documented `clip-path`). Never write `transition: all`, and never animate
    `width`, `height`, `top`, `left`, `margin`, or `padding`.
-   **Never drive drag frames via parent CSS vars**: Mutate
    `element.style.transform` directly during `pointermove` instead of setting
    `--swipe-amount` on a parent (which recalculates styles on every child).
-   **Prefer CSS / WAAPI under load**: CSS `transform`/`opacity` animations and
    WAAPI (`element.animate(...)`) stay off the main thread when the browser
    loads pages; avoid main-thread layout animations (`layout`, `layoutId`)
    during heavy page transitions.
-   **Sparing `will-change`**: Only apply to `transform`/`opacity`/`filter` when
    fixing observed first-frame stutter—never `will-change: all`.
-   **Touch hover guard & `prefers-reduced-motion`**:

    ```css
    @media (hover: hover) and (pointer: fine) {
      .interactive:hover .surface { transform: translateY(-2px); }
    }
    @media (prefers-reduced-motion: reduce) {
      .animated { transition-property: opacity, color, background-color; transform: none; }
    }
    ```

    Reduced motion means gentler non-spatial transitions, not zero feedback—keep
    subtle opacity/color shifts and static cues intact.
-   **Slow-motion review & output format**: Replay transitions at 10%–20% speed
    (2–5× duration) and frame-by-frame in DevTools Animations across normal and
    `prefers-reduced-motion` states; report findings in a single
    `Location | Before | After | Why` Markdown table.
-   **Canonical `@imp/motion` & `construction.ts` reuse**: Use `IMP_MOTION`
    (`animateEnter`, `animateDismiss`, `animateFlip`, `animateHeight`) and
    `ui/components/construction.ts` (`reconcileConstructionTree`,
    `animateConstructionStage`, `animateConstructionFlip`) instead of custom
    keyframe timers or scroll-resetting `innerHTML = ''` swaps.

## Upstream Attribution & Licenses

`emilkowalski/skills` (`emil-design-eng`, `review-animations`, `STANDARDS`,
**MIT**) · `jakubkrehel/make-interfaces-feel-better` (`animations`,
`performance`, **MIT**) · `pbakaus/impeccable` (`animate`, **Apache-2.0**).
