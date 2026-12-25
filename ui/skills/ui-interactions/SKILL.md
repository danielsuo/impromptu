---
name: ui-interactions
description: >-
  Stateful web UI interaction mechanics: latched Pull-to-Refresh, 0ms optimistic
  actions and in-place toast morphing, keyboard & CommandSpec palette
  ergonomics, URL/Store state persistence, drag/scroll-anchor/focus retention,
  and inline error honesty. Don't use for motion timing/curves/springs
  (ui-animations), widget archetypes (ui-widgets), .layout.json/[[widgets]]
  plumbing (create-layout), aesthetic/a11y briefs (web-ui-design), or static CSS
  craft (ui-craft).
tags:
  - ui-interactions
  - pull-to-refresh
  - optimistic-ui
  - keyboard
  - command-palette
  - url-state
  - focus
---

# UI Interactions: Stateful Input, Feedback & Retention Mechanics

Interaction state machines and ergonomics that make live operational UIs feel
instant, predictable, and non-lossy.

## MECE Boundary

-   **Use `ui-interactions`**: Behavioral state machines and input/state
    plumbing—gesture latching, optimistic commit/recovery, keyboard/palette
    dispatch, URL/scroll/focus retention, and honest error/untracked states.
-   **Don't use for**:
    -   View Class/Instance design, `ViewSpec`/`UiDocument`, Store data
        modeling, or lifecycle -> **`views`** (`ui/skills/views/SKILL.md`; live
        SSE build stages -> **`ui-construct`**).
    -   Durations, easing, springs, `@starting-style`, GPU rules, or
        `prefers-reduced-motion` -> **`ui-animations`**.
    -   Tables, SVG charts, `<select>`/tree DOM, detail panes ->
        **`ui-widgets`**.
    -   `.layout.json`, Workbench panes, `[[ui.blocks]]`/`[[widgets]]`,
        `<imp-frame>` (`/api/frame`), selection sync, or `<=768px` tab collapse
        -> **`create-layout`**.
    -   Aesthetic brief, copy, semantic HTML, ARIA/a11y, `Intl.*` ->
        **`web-ui-design`**.
    -   Static `4px` rhythm, typography, OKLCH, radii, icons -> **`ui-craft`**.

## 1. Latched Pull-to-Refresh (PTR)

Reuse `<imp-scroll>` (`ui/components/scroll.ts`, `ui/components/README.md`)—one
shared PTR state machine, never custom per-widget PTR listeners:

```text
idle --(at top + pull >= visibleMin)--> pulling
pulling --(pullPx >= triggerPx)--> armed ("Release to refresh")
pulling --(cancel / scroll down / blur)--> idle
armed --(release)--> refreshing (latched; ignores re-pulls)
refreshing --(settled + minDisplayMs)--> cooldown (~150ms) --> idle
```

-   **Wheel-inertia latch**: Require an at-top grace window (`~180ms`) before
    wheel-up deltas accumulate, and filter momentum tails
    (`createWheelInertiaFilter`, `ui/core/gesture.ts`) so fast scrolls to top
    never trigger accidental refreshes.
-   **Display floor & timeout**: Hold `Refreshing` for `>= ~280ms` to avoid
    flash, cap the async callback with a `~12s` safety timeout, and cancel
    pending pulls on `window.blur` or `document.visibilitychange === 'hidden'`.
-   **Zero DOM thrash**: Diff-guard `<svg>` spinners across SSE re-renders and
    reserve active top clearance (`padding-top: 40px`) above status chips.

## 2. `0ms` Optimistic Actions, Dismiss & Non-Lossy Recovery

**Apply predictable mutations visually on the click frame (`0ms`)**; never
freeze cards, rows, toggles, or modals behind an RPC or follow-up `GET`.

-   **Instant transition (`0ms`)**: For `two-way`/reversible actions (triage,
    proposals, toggles, `Send Feedback`, replies, quick edits), close modals,
    move/remove rows, update derived counts/badges, and shift focus to the
    adjacent row synchronously before awaiting the network (keep `preserveDom`
    and single-flight double-tap idempotency). Gate `one-way`/irreversible or
    external actions with `<imp-confirm-gate>`, move immediately on confirm to
    an explicit in-progress/dismissed state + feedback, and fail closed offline
    (`E_OFFLINE_ONE_WAY`). For server-computed or security-gated actions, show
    `0ms` working feedback (inline busy or toast) without faking completion.
-   **Non-destructive, generation-fenced overlays**: Leave the authoritative
    server base untouched; project pending edits via an overlay keyed by item
    ID + per-op token (no global busy string; never bump cached `version` in
    L1/IDB before `200`). Hide `pending` items across concurrent SSE/sibling
    `GET`s; on `200`, bump mutation generation and invalidate ETags so
    pre-`200` `GET`s cannot resurrect items before the post-`200` reload.
-   **In-place `<imp-toast>` morphing (`@imp/components/toast`)**: Call
    `createWorkingToasts` for an immediate working toast (`tone: 'info'`,
    `durationMs: 0`, polite `role="status"`, `title` + secondary `description`,
    never both `title` and `message`), then morph that `ImpToast` in place on
    settle (`'ok'`/`'neutral'` + bounded `duration` + `Undo` from a `two-way`
    receipt, `'warn'` on `409`, `'danger'` + `Retry` on retryable failure).
    Never stack duplicates per action; it tracks coalesced ownership /
    `repeatCount` and re-emits only `warn`/`danger` if already dismissed.
-   **Offline, scope-switch & recovery**: Outbox-backed actions queue offline as
    `(queued)`; online-only actions fail fast with a `warn` toast (no
    flash-away). On `400`/`403`/`5xx`/network error, drop the overlay to restore
    the latest server base (order, expanded state, newer SSE updates); on `409`,
    restore/reload fresh revision; on `404`, keep hidden and reload; on `401`,
    store/scope switch, or unmount, clear overlays, ignore stale completions,
    and dismiss persistent (`durationMs: 0`) working toasts. Never drop drafts
    or attachments on failure—keep/re-open with an `<imp-callout>` error and
    fallback (retry or download bundle).

## 3. Keyboard & Command Palette Ergonomics

-   **Register into `ui/core/dispatch.ts`** (`ui/core/key.ts`,
    `plugins/workbench/ui/omnibox.ts`): Expose repeatable navigation and pane
    actions via `CommandSpec` (`/`, `>`, `@`, `#`, `:`).
-   **Roving `tabindex` & modal focus**:
    -   `<imp-tabs>`: `ArrowLeft`/`ArrowRight`/`Home`/`End` wraparound;
        `tabindex="0"` on active, `-1` on siblings.
    -   `<imp-menu>` & comboboxes:
        `ArrowUp`/`ArrowDown`/`Home`/`End`/`Enter`/`Escape`.
    -   `<imp-dialog>`: mark background siblings `inert`, trap
        `Tab`/`Shift+Tab`, and restore focus to the invoking trigger on close.
-   **Coarse-pointer hints**: Hide desktop shortcut badges under
    `@media (max-width: 768px), (pointer: coarse)`.

## 4. URL, Store & Local State Persistence

-   **Shareable URL state**: Sync filters, grouping, sort, active tab, and
    selected entity ID to query params (`history.replaceState`) so reloads and
    shared links restore the exact view.
-   **Store-keyed `localStorage`**: Persist tree open sets, theme (`imp_theme`),
    and dock prefs per store (`imp:<widget>:<storeKey>`); hydrate once on store
    switch, never every render.
-   **SSE stability**: Never reset `selectedId`, open drawers, or active filters
    on background `store_changed` events.

## 5. Drag, Scroll-Anchor & Focus Retention

-   **Zero snap-back drag & FLIP settle**: During `setPointerCapture` drag,
    mutate `transform` directly. Commit free-positioned coords synchronously
    with `transition: none` *before* removing `.dragging`; wrap slotted
    reorders/swaps in `ui/core/motion.ts` (`glide` / `spring`).
-   **Horizontal swipe partitioning**: Compose `attachDrag`, `rubberBand`,
    `projectSnap`, and `isInOsEdgeGuard` (`OS_EDGE_GUARD_PX = 16`,
    `ui/core/gesture.ts`) with `isInHorizontalScroller`
    (`ui/components/scroll_helpers.ts`) so swipes yield to OS back edges and
    inner horizontal scrollers (tables/code/tab bars). Keep pane/tab swipes,
    mobile back-swipe, and drawer-edge dismiss disjoint; keep keyboard triggers
    (`Mod+K`) `0ms` and defer flick/icon-motion curves to **`ui-animations`**.
-   **Bottom-anchored feeds**: Set `overflow-anchor: none`, track
    `stuckToBottom` within `~28px`, show `Jump to bottom` with unseen count when
    scrolled up, and compensate `scrollTop` against an explicit DOM item anchor
    (`scrollHeight` delta) when prepending older pages.
-   **Single bounded scroller & nested chaining**
    (`ui/tests/scroll_contract.test.ts`, enforced by `verifiers/doctor.sh`):
    Keep plugin CSS in `@layer widgets` so `@scope (imp-*)` proximity never
    overrides it. Give each pane/overlay one bounded scroller (`<imp-scroll>` or
    `flex: 1 1 auto; min-block-size: 0; overflow-y: auto; overflow-x: hidden;
    overscroll-behavior: contain; -webkit-overflow-scrolling: touch;
    touch-action: pan-y`). Never pair `clip` with `auto`/`scroll` (reserve
    `overflow-x: clip` for non-scrolling sticky wrappers) or
    `min-block-size: 100%` with `max-block-size`. In `<imp-drawer>` and
    `<imp-sheet>`, scope `flex-shrink: 0` strictly to chrome and
    `header`/`actions`/`footer` slots so slotted inner scroll bodies shrink, and
    pin `touch-action` on drag handles before `attachDrag` (`pan-y` on
    horizontal drawer edges, `none` on sheet handles). On nested inline, capped,
    or horizontal-only sub-scrollers inside a scrolling ancestor, set
    `overscroll-behavior-x: contain; overscroll-behavior-y: auto` (plus
    `touch-action: pan-x pan-y` on horizontal scrollers) so non-overflowing
    boxes (including `overflow: hidden`) never swallow vertical wheel/touch
    scroll; verify real wheel and touch reachability to `maxScrollTop`.
-   **Stable live-refreshed scroll bodies (`createStableScrollBody`)**: Use
    `createStableScrollBody` (`ui/components/scroll_helpers.ts`) instead of raw
    `replaceChildren` on SSE-refreshed detail, drawer, and sheet bodies. Call
    `bind(signal)` for passive mid-touch deferral (`4s` cap),
    `commit({ key, token, immediate }, build)` for detached DOM+token no-op
    skips and insert-before-remove `scrollTop` preservation (`immediate: true`
    for `0ms` user actions), and `reset(true)` (or `reset()` / a new `key` on
    next commit) to return `scrollTop` to `0` on target/tab switch or reopen.
-   **Non-overlapping hit targets**: Keep row `::after` triggers at base layer
    and trailing controls at `z-index: 1; pointer-events: auto`. Check
    `window.getSelection()?.toString()` before treating a post tap as thread
    drill-down.

## 6. Inline Error & Untracked State Honesty

-   **Never mask missing data as `0`**: Show explicit labels ("— (untracked)",
    "— (shared pool)", "— (no telemetry)") and disable unavailable filters with
    an explanatory `title`.
-   **Actionable inline states**: Render `<imp-state-card>` (`role="alert"` on
    `error`, `role="status"` on `empty`/`offline`) with a direct recovery CTA
    (`Retry`, `Clear search`, `Reset filters`, `Open Agent Manager`).
-   **Header actions**: Keep top-right action icons at uniform `1.75px`-stroke
    24×24 SVG proportions and `>= 44px` mobile hit targets, with no stray
    floating duplicates.
-   **Canonical primitives**: Prefer `<imp-composer>` (`composer.ts`),
    `<imp-feed>` (`feed.ts`), `<imp-omnibox>` (`omnibox.ts`),
    `<imp-confirm-gate>` (`confirm_gate.ts`), and `<imp-scroll>` (`scroll.ts`)
    from `@imp/components` over widget-local keyboard, filter, or scroll
    handlers.
