# Reference: Interactions, States, Scroll & Motion

Stateful interaction mechanics, the mutually exclusive 8-state matrix, touch
and keyboard completeness, scroll contracts, and the single canonical motion
grammar for Impromptu UIs.

## 1. The Mutually Exclusive 8-State Matrix

Every region renders **exactly one** primary lifecycle state at a time. Never
display `<imp-skeleton>`, `<imp-spinner>`, or `"Loading…"` alongside a
`role="alert"` error in the same region.

| State | Visual Contract | Transition & Edge Rule |
| --- | --- | --- |
| `loading` (cold) | Height-matched `<imp-skeleton>` (`--imp-delay-loading`, `120ms`) | Guard strictly with `!error && !hasLkg`. Never show on warm reload when cached last-known-good (LKG) data exists. |
| `empty` | `<imp-state-card kind="empty">` (`role="status"`) | Distinguish *truly empty* from *0 match filter* (offer `Clear filters`). Re-check on tab return and status change. |
| `populated` | Real data; passing/idle/secondary sections collapsed by default | Disclose `latest N loaded` (or `N of M`) when bounded/truncated. |
| `error` | `<imp-state-card kind="error">` (cold, `role="alert"`) or LKG + `<imp-callout tone="danger">` (warm) | Plain-English cause + `Retry`. Clear any loading indicator immediately. |
| `offline / stale` | LKG + calm `completeness="stale"` / `Data as of` cue (cold: `<imp-state-card kind="offline">`) | Queue outbox-backed `two-way` ops as `(queued)`; fail closed and disable `one-way` ops (`E_OFFLINE_ONE_WAY`). |
| `pending` (`0 ms` optimistic) | **Resolving:** move/remove row + update counts + focus next + morphing `<imp-toast>` (`Undo`). **Non-resolving:** keep row **in place**, morph button/chip (e.g., `Pinged lead · just now`) + toast. | Key overlay by item ID + per-op token (never a global busy lock highlighting all rows). Roll back and restore drafts on `4xx` / `5xx` / `409`. |
| `clarifying` | Decision stays **open** with all options intact + inline Q&A entry appended | Asking a clarifying question must **never** flip `blocked -> in_progress` or resolve the decision. |
| `answered` | Moves out of active amber queue into calm `Answered · waiting on agent` strip | Shows chosen option/answer + timestamp; surfaces `Still waiting · Ping lead` after the response SLA (e.g., `15m`). |

## 2. `0 ms` Optimistic Actions & Non-Lossy Recovery

Apply predictable actions on the click frame (`0 ms`) — never freeze rows,
toggles, or modals behind an RPC or follow-up `GET`.

- **Resolving vs. non-resolving:**
  - *Resolving* (`Choose`, `Other direction`, `Snooze`, `Resume`/`Requeue`,
    `Cancel`, `Delete`): move/remove at `0 ms`, update counts/badges, focus the
    adjacent row, and offer `Undo` when `two-way`.
  - *Non-resolving* (`Ping lead`, `Ask a question`, `Retry`, `Run`): keep the
    row **in place** and morph inline state/chip + working toast (prevents
    async snap-back).
  - *`one-way` / external*: gate behind `<imp-confirm-gate>`, fail closed
    offline (`E_OFFLINE_ONE_WAY`), and show working feedback after confirm
    without faking server-computed results.
- **Generation-fenced overlays:** Keep the server base untouched; key pending
  edits by item ID + op token with single-flight dedup (never bump cached
  `version` in L1/IDB before `200`). Retain across concurrent SSE/sibling
  `GET`s; on `200`, bump mutation generation and invalidate ETags so stale
  `GET`s cannot resurrect items.
- **In-place `<imp-toast>` morphing:** Use `createWorkingToasts`
  (`clients/web/components/toast.ts`): open with `tone: 'info'`, `durationMs: 0`, polite
  `role="status"` (`title` + `description`, never both `title` and `message`),
  then morph in place (`'ok'`/`'neutral'` + bounded duration + `Undo`, `'warn'`
  on `409`, `'danger'` + `Retry` on retryable error). Never stack duplicates
  (`repeatCount` tracks repeats).
- **Recovery & draft safety:** Online-only ops fail fast with a `warn` toast (no
  flash-away). On `400`/`403`/`5xx`/network error, drop the overlay to restore
  the latest server base; on `409`, restore/reload; on `404`, keep hidden and
  reload; on `401`, scope switch, or unmount, clear overlays, ignore stale
  completions, and dismiss `durationMs: 0` toasts. Never drop drafts or
  attachments.

## 3. Touch Targets, Hover Gating & Interaction Completeness

- **Touch targets (`>= 44×44px`):** Under `@media (any-pointer: coarse)`, reach
  `--imp-touch-min` via whole-row tap, `::after` hit-slop, or
  `forced-colors: none`-gated transparent-border `padding-box` (`0px` sibling
  overlap). Keep row `::after` at base layer and trailing controls at
  `z-index: var(--imp-z-raised); pointer-events: auto`.
- **Zero ungated `:hover` traps:** Wrap **every** `:hover` rule in
  `@media (hover: hover) and (pointer: fine)`. Never leave sticky hover on touch
  or hide essential actions solely behind hover.
- **Full-path completeness** (trusted CDP via
  `clients/web/tests/interaction_roundtrip.ts` and `tools/verify/doctor.sh`):
  1. *Symmetric open/close:* 2nd tap/click on trigger (or inner `<imp-icon>`)
     closes; 3rd reopens. Sibling triggers switch in 1 tap, except
     click-swallowing `<imp-menu>` (1st outside tap dismisses, 2nd opens).
     Support outside/scrim tap, `Escape`, `×`/`Cancel`, swipe/Back, `Tab`, and
     item select. Sync `aria-expanded`, restore focus, and leave `0` stuck
     `inert`, `pointer-events: none`, scroll-lock, or scrims. Imperative
     `<imp-menu>`/`<imp-popover>` `.show(anchor)` callers must set
     `trigger="manual"` with `.toggle()` or an `.open` close guard.
  2. *Modality parity:* Mouse, coarse touch (`375×812`, `443×862`), keyboard
     (`Enter`/`Space`, arrows, `Escape`, `Tab`), and drag+keyboard parity. Bind
     `<imp-button>` to `imp-action`, not `click` alone.
  3. *Keyboard, IME & RTL:* Register repeatable actions via `CommandSpec`
     (`clients/web/core/dispatch.ts`, `clients/web/core/key.ts`) and WebMCP via `attachDrivable`
     (`clients/web/core/drivable.ts`, `expectEpoch`). Use `attachRovingFocus`
     (`clients/web/core/focus.ts`): `ArrowLeft`/`ArrowRight`/`Home`/`End` on
     `<imp-tabs>`, `ArrowUp`/`ArrowDown`/`Home`/`End`/`Enter`/`Escape` on
     `<imp-menu>`. Guard against IME (`isComposing` or `keyCode === 229`) and
     modifiers. Flip horizontal arrow/swipe/slide signs under `dir="rtl"`
     (`isRtl`, `clients/web/components/scroll_helpers.ts`). Hide desktop `<imp-kbd>`
     hints under `@media (max-width: 767.98px), (pointer: coarse)`.
  4. *One tap = one effect:* Never open both a page and a slide-over. Keep the
     feedback trigger on an independent layer so it never dismisses open modals.
  5. *URL & Store state:* Sync filters, grouping, sort, tab, and selected ID via
     `history.replaceState`. Layered `Escape`: clear filter -> close filter ->
     close detail. Persist open sets/dock prefs under `imp:<widget>:<storeKey>`;
     never reset `selectedId`, drawers, or filters on background SSE ticks.

## 4. Scroll Contract, Pull-to-Refresh & Swipe Partitioning

- **Single bounded scroller** (`clients/web/tests/scroll_contract.test.ts`): One per
  pane/overlay (`<imp-scroll>` or `flex: 1 1 auto; min-block-size: 0;
  overflow-y: auto; overflow-x: hidden; overscroll-behavior: contain;
  touch-action: pan-y`). Never pair `overflow-x: clip` with
  `overflow-y: auto`/`scroll`, or `min-block-size: 100%` with `max-block-size`.
- **Overlays & nested scrollers:** In `<imp-drawer>`/`<imp-sheet>`, scope
  `flex-shrink: 0` strictly to chrome and `header`/`actions`/`footer` slots. Pin
  `touch-action` before `attachDrag` (`pan-y` on horizontal drawer edges, `none`
  on sheet handles). On nested/horizontal sub-scrollers, set
  `overscroll-behavior-x: contain; overscroll-behavior-y: auto` (+
  `touch-action: pan-x pan-y` on horizontal) so vertical scroll reaches
  `maxScrollTop`.
- **Stable live bodies:** Use `createStableScrollBody`
  (`clients/web/components/scroll_helpers.ts`), never raw `replaceChildren`, on
  SSE-refreshed drawers/sheets: `bind(signal)` (`4s` mid-touch deferral cap),
  `commit({ key, token, immediate }, build)` (`immediate: true` for `0 ms` user
  actions), and `reset(true)` on target/tab switch.
- **Latched Pull-to-Refresh:** Reuse `<imp-scroll>` (`onRefresh`):
  `idle -> pulling -> armed -> refreshing (latched) -> cooldown (~150ms) ->
  idle`, with `createWheelInertiaFilter` (`clients/web/core/gesture.ts`, `~180ms` grace),
  `>= ~280ms` display floor, `~12s` cap, and cancel on `blur`/hidden tab.
- **Swipe & drag:** Compose `attachDrag`, `attachOverscroll`, `attachPinchPan`,
  `attachLongPress`, `rubberBand`, `projectSnap`, and `isInOsEdgeGuard`
  (`OS_EDGE_GUARD_PX = 16`, `clients/web/core/gesture.ts`) with `isInHorizontalScroller`
  (`clients/web/components/scroll_helpers.ts`). Flick at `|vx| > 0.35 px/ms` horizontal,
  `|distance| / elapsedMs > 0.11` vertical, or `>= 22%` width / `>= 56px`. Use
  `<imp-scroll>` `rowSwipe` (`attachRowSwipe`, `clients/web/components/swipe_helpers.ts`)
  with a visible button/keyboard peer.

## 5. Single Canonical Motion Grammar & Cap

Motion clarifies spatial continuity, state change, or action feedback — always
paired with a static cue. **One canonical cap governs the entire design
system:** author strictly with `clients/web/theme/tokens.css` duration tokens
(**`<= 230ms`** spatial cap via `--imp-duration-spatial`), and never exceed the
**`250ms`** hard lint ceiling enforced by `tools/verify/doctor.sh` (superseding
older conflicting `220ms` and `300ms` notes).

| Tier / Frequency | Token | Value | Use |
| --- | --- | --- | --- |
| `100+/day` (chords, palette, keystrokes, boot) | `--imp-duration-instant` | `0ms` | Never animate; wrap initial mount in `withHydrating` |
| Reduced-motion / subtle opacity | `--imp-duration-fade` | `80ms` | Non-spatial opacity fade (preserved when `--imp-motion-scale: 0`) |
| Exits (faster than enters) | `--imp-duration-exit` | `100ms` | Pair with `--imp-ease-exit` |
| `10s/day` (press, hover, selection) | `--imp-duration-fast` | `110ms` | Pair with `--imp-ease-standard` (never `ease-in` on input) |
| Occasional enters (popover, menu, tab) | `--imp-duration-normal` | `150ms` | Pair with `--imp-ease-standard` |
| Spatial / spring (canonical token cap) | `--imp-duration-spatial` | `230ms` | Pair with `--imp-ease-spring` (`zeta = 1.0`, `0%` overshoot) |
| Pane, split, drawer, sheet, nav-stack slides | `PANE_ENTER_MS` / `PANE_EXIT_MS` | `140-180ms` enter (`175ms`) / `100-130ms` exit (`125ms`) | Compositor-only `translate3d` + `opacity`, `zeta = 1.0`, never `> 250ms` |

-   **Delays & handoff:** `--imp-delay-loading` (`120ms`, `LOADING_DELAY_MS`),
    `--imp-delay-tooltip` (`400ms`), `--imp-handoff-tooltip` (`300ms`,
    `WARM_HANDOFF_MS` — once open, adjacent tooltips switch at `0ms`). Reserve
    `--imp-ease-bounce` (`zeta = 0.80`) strictly for scroll rubber-banding.
-   **Pane-slide contract:** Inherit slides from `<imp-pane>` (`slidePane`),
    `<imp-split>`, `<imp-drawer>` (incl. `pin="docked"`), `<imp-sheet>`, and
    `<imp-nav-stack>` via `clients/web/core/motion.ts` (`spring`, `presence`, `glide`,
    `withHydrating`, `isHydrating`, `isReducedMotion`, `getMotionScale`,
    `tierDurationMs`, `hapticTick`). Mark exiting panes `inert` +
    `pointer-events: none`, restore focus immediately, defer `hidden` until
    settle, reverse cleanly mid-flight with zero DOM reparenting, and settle at
    `0ms` on boot, deep-link, swap, drag, tier change, and tab switch.
-   **Physicality & GPU-only rules:**
    -   Compact buttons/chips press with `var(--imp-scale-press)` (`0.98`) or
        `var(--imp-scale-press-wide)` (`0.992`); full-width rows, menu items,
        and cards use tonal `var(--imp-state-press)` with `transform: none`.
    -   Never enter from `scale(0)`; use `var(--imp-scale-overlay-enter)`
        (`0.97`) + `opacity: 0` and `transform-origin:
        var(--imp-transform-origin)` (centered modals stay `center`). Prefer
        interruptible CSS transitions + `@starting-style` over `@keyframes`.
    -   Animate **only** `transform` and `opacity` (plus documented
        `clip-path`). Never write `transition: all` or animate `width`,
        `height`, `top`, `left`, `margin`, or `padding`. Keep the hover hit
        container stationary and move an inner child. Mutate
        `element.style.transform` directly during drag (not parent CSS vars).
-   **`prefers-reduced-motion`:** `clients/web/theme/tokens.css` sets
    `--imp-motion-scale: 0` and resets press/overlay scales to `1` under
    `@media (prefers-reduced-motion: reduce)` (unless `data-motion="full"`) and
    under `[data-motion="none"]` / `html[data-motion="reduce"]` /
    `html[data-motion="reduced"]`, collapsing all spatial travel to `0ms` while
    preserving `<= 80ms` opacity fades and static cues. Always gate custom
    hover and motion cleanly:

```css
@media (hover: hover) and (pointer: fine) {
  .item:hover .item-surface { background-color: var(--imp-state-hover); }
}
@media (prefers-reduced-motion: reduce) {
  .animated { transition-property: opacity, color, background-color; transform: none; }
}
```

## Upstream Attribution & Licenses

`emilkowalski/skills` (`emil-design-eng`, `review-animations`, `STANDARDS`,
**MIT**) · `jakubkrehel/make-interfaces-feel-better` (`animations`,
`performance`, **MIT**) · `pbakaus/impeccable` (`animate`, **Apache-2.0**).
