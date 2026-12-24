---
name: ui-interactions
description: >-
  Stateful web UI interaction mechanics: latched Pull-to-Refresh (idle -> armed
  -> refreshing with wheel-inertia cooldown), 0ms optimistic action/dismiss and
  in-place toast morphing, keyboard & IMP_COMMANDS palette ergonomics, URL and
  Store state persistence, drag/scroll-anchor/focus retention, and inline error
  honesty. Don't use for motion timing/curves/springs/GPU rules (ui-animations),
  table/chart/form/detail-pane archetypes (ui-widgets), .layout.json/[[widgets]]
  plumbing (create-layout), overall aesthetic/a11y briefs (web-ui-design), or
  static CSS craft (ui-craft).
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

-   **Use `ui-interactions`** (this skill): **Behavioral state machines and
    input/state plumbing**—how gestures latch, when optimistic updates commit or
    recover, how keyboard/command-palette actions dispatch, how URL/scroll/focus
    state survives updates, and how untracked/error states report honestly.
-   **Don't use `ui-interactions` for**:
    -   Declarative View Class & View Instance design, dashboard UX, Store data
        modeling, `ViewSpec` / `UiDocument` validation, or class/instance
        lifecycle -> **`views`** (`ui/skills/views/SKILL.md`; live SSE build
        stages -> **`ui-construct`**).
    -   Motion durations, easing curves, springs, `@starting-style`, GPU
        compositor rules, or `prefers-reduced-motion` -> **`ui-animations`**.
    -   Table reconciliation, multi-segment SVG charts, `<select>`/`tree` DOM,
        or split detail panes -> **`ui-widgets`**.
    -   `.layout.json` layouts, Workbench panes, OOP `[[ui.blocks]]` /
        `[[widgets]]`, `<imp-frame>` (`/api/frame`), cross-pane selection sync,
        or `<=768px` tab collapse -> **`create-layout`**.
    -   Overall aesthetic brief, UI copy, semantic HTML, ARIA/a11y floor,
        `Intl.*` -> **`web-ui-design`**.
    -   Static `4px` rhythm, typography, OKLCH palettes, radii, static icons ->
        **`ui-craft`**.

## 1. Latched Pull-to-Refresh (PTR)

Reuse the shared Pull-to-Refresh component documented in
`ui/components/README.md` (consolidating feed and list panes onto one state
machine—never duplicate custom PTR listeners per widget):

```text
idle ──(at top + intentional pull >= visibleMin)──> pulling
pulling ──(pullPx >= triggerPx)──> armed ("Release to refresh")
pulling ──(cancel / scroll down / blur)──> idle
armed ──(release)──> refreshing (latched; ignores re-pulls)
refreshing ──(settled + minDisplayMs elapsed)──> cooldown (~150ms) ──> idle
```

-   **Latch against trackpad wheel inertia**: Require an at-top grace window
    (`~180ms`) before wheel-up deltas accumulate pull distance, and latch on
    momentum tail (`WHEEL_INERTIA_IDLE_MS`) so scrolling fast to the top never
    fires an accidental refresh.
-   **Minimum display & safety timeout**: Hold the `Refreshing` state for at
    least `~280ms` (`MIN_REFRESH_DISPLAY_MS`) so the status doesn't flash, guard
    the async callback with a safety timeout (`~12s`), and cancel pending pulls
    on `window.blur` or `document.visibilitychange === 'hidden'`.
-   **Zero DOM thrash**: Diff-guard `<svg>` spinner updates across SSE
    re-renders and reserve top clearance (`padding-top: 40px` while active) so
    the PTR pill never overlaps history status chips.

## 2. `0ms` Optimistic Actions, Dismiss & Non-Lossy Recovery

Default: **apply predictable mutations visually on the click frame (`0ms`)**,
even for slow RPCs; never freeze cards, rows, toggles, or modals behind an HTTP
round-trip or follow-up `GET`.

-   **Instant transition (`0ms`)**: For `two-way`/reversible actions (triage
    accept/reject/defer/dismiss, proposals, status toggles, `Send Feedback`,
    post reply, quick edits), close modals, remove/move rows, update derived
    counts/badges, and move keyboard focus to the adjacent row synchronously
    before awaiting the network (keeping `preserveDom` and single-flight
    double-tap idempotency). Gate `one-way`/irreversible or external actions
    with `<imp-confirm-gate>` (or explicit confirmation), shift immediately on
    confirm to an explicit in-progress/dismissed state + feedback, and fail
    closed offline (`E_OFFLINE_ONE_WAY`). For server-computed or security-gated
    actions, show `0ms` working feedback (inline busy state or working toast)
    without faking completion.
-   **Non-destructive, generation-fenced overlays**: Keep the authoritative
    server base snapshot untouched; project pending edits via an overlay keyed
    by item ID + per-op token (no global busy string; never bump cached
    `version` in L1/IDB before `200`). Hide `pending` entries across concurrent
    SSE/sibling `GET`s; on `200`, bump mutation generation and invalidate ETags
    so pre-`200` `GET`s cannot resurrect items while the post-`200` reload
    reconciles.
-   **In-place `<imp-toast>` morphing (`@imp/components/toast`)**: Use
    `createWorkingToasts` to cue a working toast immediately (`tone: 'info'`,
    `durationMs: 0`, polite `role="status"`, e.g. `"Accepting — queuing task…"`,
    secondary copy in `description`, never both `title` and `message`), then
    morph that `ImpToast` in place on settle (`tone: 'ok'`/`'neutral'` + bounded
    `duration` + `Undo` from a `two-way` receipt, `'warn'` on `409` conflict,
    `'danger'` + `Retry` on retryable failure). Never stack duplicates per
    action; it guards coalesced duplicates (ownership count / `repeatCount`) and
    re-emits only `warn`/`danger` if already dismissed.
-   **Offline, scope-switch & non-lossy recovery**: Outbox-backed actions queue
    offline as `(queued)`; online-only actions fail fast with a `warn` toast (no
    flash-away). On `400`/`403`/`5xx`/network error, drop the overlay to restore
    the latest server base (keeping order, expanded state, newer SSE updates);
    on `409`, restore/reload fresh revision; on `404`, keep hidden and reload;
    on `401`, store/scope switch, or unmount, clear overlays, ignore stale
    completions, and dismiss persistent (`durationMs: 0`) working toasts. Never
    discard drafts or attachments on failure—keep/re-open with an
    `<imp-callout>` error and explicit fallback (retry or download bundle).

## 3. Keyboard & Command Palette Ergonomics

-   **Register into `ui/core/dispatch.ts`** (`ui/core/key.ts`, `plugins/workbench/ui/omnibox.ts`):
    Expose repeatable navigation and pane actions via `CommandSpec` (`/`, `>`, `@`, `#`,
    `:`) so power users can jump or split without hunting menus.
-   **Roving `tabindex` & modal focus contracts**:
    -   Tab bars (`<imp-tabs>`) support `ArrowLeft` / `ArrowRight` / `Home` /
        `End` wraparound with `tabindex="0"` on the active tab and `-1` on
        siblings.
    -   Menus and autocomplete popups (`<imp-menu>`, comboboxes) support
        `ArrowUp` / `ArrowDown` / `Home` / `End` / `Enter` / `Escape`.
    -   Dialogs (`<imp-dialog>`) mark background siblings `inert`, trap `Tab` /
        `Shift+Tab`, and restore focus to the invoking trigger on close.
-   **Coarse-pointer hint hygiene**: Suppress desktop keyboard-shortcut badges
    (`.w-shortcut-kbd`) under `@media (max-width: 768px), (pointer: coarse)` so
    touch screens stay clean.

## 4. URL, Store & Local State Persistence

-   **Shareable view state in URL params**: Sync active filters, grouping, sort
    order, active tab, and selected entity ID to URL query parameters
    (`history.replaceState`) so reloads and shared links reconstruct the exact
    view.
-   **Ephemeral UI state in `localStorage` keyed by store**: Persist tree
    open/close sets, theme choice (`imp_theme`), and dock preferences per store
    key (`imp:<widget>:<storeKey>`), hydrating once on store switch rather than
    re-reading `localStorage` every render.
-   **Preserve selection across SSE ticks**: Never reset `selectedId`, open
    drawers, or active filters when background `store_changed` events arrive.

## 5. Drag, Scroll-Anchor & Focus Retention

-   **Zero snap-back drag drops & FLIP settle**: During pointer drag
    (`setPointerCapture`), mutate `transform` directly; for free-positioned
    triggers commit final coordinates synchronously with
    `transition: none` *before* removing `.dragging`; for slotted reorders/swaps
    wrap the DOM commit in `ui/core/motion.ts` (`glide` / `spring`) so elements
    spring-settle smoothly into their new slots without teleporting.
-   **Continuous horizontal tab/pane swipe (`attachSwipePager`)**: On mobile
    1-pane views, track horizontal touch/pointer drags 1:1 via `translate3d`
    while driving `.pane-switcher-tabs` `attachSlidingIndicator.setProgress()`
    in lockstep, apply exponential rubber-band resistance at first/last edges,
    honor `<= 20px` OS back-edge exclusion and inner horizontal-scroller yield
    (tables/code/tab bars), and commit on distance (`>= 22%` / `56px`) or flick
    velocity (`>= 0.35 px/ms`) with directional spring handoff. Keep pane-tab
    swiping (`#stage .pane-stage-body` on multi-pane windows), Channel mobile
    right-swipe back (`channel-feed` / `thread`), and top-level window swiping
    (`.w-win-mobile-label` or single-pane windows) cleanly partitioned with zero
    gesture conflict.
-   **Alive action-icon feedback (`animateIconAction`)**: Trigger `gear-spin`
    while Settings activates, `bug-scurry` across header/pane/FAB bug buttons
    while Feedback opens & captures screenshots (`minDurationMs: 420`),
    `refresh-spin` on Refresh triggers, `icon-swap` on Theme toggle & collapse
    chevrons, and pointer-only `nudge` on Back/Search clicks (keyboard `Mod+K`
    remains `0ms`).
-   **Bottom-anchored feed scroll retention**: For chat/channel feeds, disable
    browser anchor guesswork (`overflow-anchor: none`), track `stuckToBottom`
    within `~28px`, surface a `Jump to bottom` button with unseen count when
    scrolled up, and compensate `scrollTop` against an explicit DOM item anchor
    when prepending older pages (`scrollHeight` delta).
-   **Non-overlapping hit targets**: Keep row triggers (`::after`) at base layer
    and trailing pills/buttons/selects at `z-index: 1; pointer-events: auto` so
    tapping secondary controls never triggers row navigation. Preserve text
    selection (`window.getSelection()?.toString()`) before treating a post tap
    as thread drill-down.

## 6. Inline Error & Untracked State Honesty

-   **Never mask missing data as `0`**: Display explicit status strings
    (`— (untracked)`, `— (shared pool)`, `— (no telemetry)`) and disable
    unavailable filter controls with an explanatory `title` rather than showing
    misleading empty zeroes.
-   **Actionable inline states**: Render `<imp-state-card>` (`role="alert"` on
    `error`, `role="status"` on `empty` / `loading`) with a direct recovery CTA
    (`Retry`, `Clear search`, `Reset filters`, `Open Agent Manager`).
-   **Top-right action consistency**: Keep top-right header action icons aligned
    to uniform `1.75px`-stroke 24×24 SVG proportions and `>= 40–44px` mobile
    touch targets without stray floating duplicates.
-   **Reuse canonical interaction primitives**: Prefer `<imp-composer>`
    (`composer.ts`), `<imp-feed>` (`feed.ts`), `<imp-omnibox>` (`omnibox.ts`),
    `<imp-confirm-gate>` (`confirm_gate.ts`), and
    `<imp-scroll>` (`scroll.ts`) from `@imp/components` before
    authoring widget-local keyboard, filter, or scroll handlers.
