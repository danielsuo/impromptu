# Purpose Blueprint: Chat, Workspace Shells & Embeds

Use this blueprint for conversational feeds, threads, split-pane workbenches,
navigation chrome, the Omnibox/composer, and inline ad-hoc embeds
(`<imp-frame>`, `aux_views`).

-   **5-second question:** *"What happened, who is actively working, and where
    do I type or go next?"*
-   **Primary action:** Read the latest message/activity and send a message,
    reply, or command from the composer/Omnibox.
-   **Core invariant:** Maximize content height (`>= 65%` mobile, `>= 75%`
    desktop), keep navigation contiguous across every viewport tier, never
    lose the bottom scroll pin or a user's draft, and never flash empty on
    warm reload.

## 1. Canonical Band Anatomy (Top to Bottom)

| Band | Contents | Rules |
| --- | --- | --- |
| **B0 — Pane topbar** | Single-row `#pane-topbar`: breadcrumb (`Parent > Child`), slim inline active-filter pills, parallel `[icon + count]` badges, hoisted `[+, search, refresh]`, feedback trigger | Fixed breadcrumb spacing across pane open/close. **Zero** decorative logos or chrome tax. **Zero** duplicate back arrows on mobile detail. Feedback trigger must live on an independent layer and **never** dismiss open modals. |
| **B1 — Primary feed / canvas** | Bottom-pinned `<imp-feed>` of `<imp-message>` + `<imp-markdown>` (or split `<imp-pane>` workspace) | Compact inline `@agent looking…` indicator before the first token; reply count on the same line; `0px` resting hover action bar; stationary `Jump to bottom` pill with unseen count when scrolled up. |
| **B2 — Composer / Omnibox** | Floating centered desktop / docked mobile single-line `<imp-omnibox>` (or scoped `<imp-composer>`) | Empty = mic/voice (when available), text = send; live markdown auto-formatting (`Backspace` to unformat); adaptive unclipped placeholder. Replying focuses the thread Omnibox directly — never pop up a reply modal. |
| **B3 — Unified navigation** | Contiguous nav rail (desktop/foldable) or bottom bar (`<= 5` primary items on mobile) | Keep **all** nav items together — never split nav around both sides of the Omnibox. Place `<imp-toast>` notifications at the **top** so they never collide with the composer or bottom bar. |

### Chrome & Badge Budgets

-   **Content-height floor:** Pinned chrome leaves `>= 65%` viewport height for
    content on mobile (`375×812`, `443×862`) and `>= 75%` on desktop
    (`1440×900`, `1024×768`).
-   **One combined mention + waiting badge:** Roll thread unreads accurately up
    to their parent channel (`Σ` parity). Drop stale sigils (like `@`) once a
    badge's meaning widens past mentions. Use `ChromeIndicator.gauge` +
    `clients/web/components/dial_helpers.ts` for `%` indicators — never
    `ChromeIndicator.count`.
-   **Deduplicated autocomplete:** Deduplicate `@` mention, `#` channel, and
    command (`/` `>` `@` `#` `:`) suggestions cleanly in `<imp-omnibox>`.
-   **Live embed cap:** Mount `<= 8` live `<imp-frame>` embeds simultaneously
    across the active feed plus open thread pane; defer or placeholder-gate
    older off-screen embeds.

## 2. Streaming Stability & Scroll-Pin Mechanics

-   **`0 ms` pending message with zero post-ACK gap:** Render the sent message
    immediately on submit (`pending`), distinguish `pending`, `queued
    (offline)`, `committed`, and `failed`, and reconcile seamlessly onto the
    server-confirmed record by client op ID so the message never flickers out
    between ACK and the next SSE event.
-   **Zero warm-reload flash:** Hydrate and keep last-known-good (LKG) messages
    mounted during warm reload/reconnect. Never transition
    `messages -> empty -> messages`.
-   **Bottom-pin & prepend anchoring:** Reuse `<imp-feed>` and
    `attachBottomPinGuard` (`clients/web/components/scroll_helpers.ts`). Keep
    `overflow-anchor: none`, track bottom-pin within `~28px`, show a stationary
    `Jump to bottom` pill with `unreadCount` when scrolled up, and compensate
    `scrollTop` against an explicit DOM item anchor when prepending older
    pages (`onLoadOlder`).
-   **Low-churn SSE updates:** Deduplicate unchanged snapshots, use keyed
    patching (`reconcileKeyed` from `clients/web/core/reactive.ts`), and stay at
    `<= 25` DOM mutations per `900ms` idle SSE window. Never wipe a live pane
    with `innerHTML` or `replaceChildren`; wrap live detail drawers/sheets in
    `createStableScrollBody`.
-   **Before-first-token presence:** Show a compact inline `@agent looking…`
    cue before the first streamed token arrives, using one consistent calm
    semantic tone for `looking` vs. `working` (no arbitrary color churn).
-   **Selection-safe drill-down:** Check `hasActiveTextSelection` before
    treating a tap on a message body as opening its thread.

## 3. Composer Ergonomics Under Mobile Soft-Keyboard (`443×511`)

More than a third of mobile interaction happens with the soft keyboard open,
shrinking vertical space to `~447-511px`. Design for that frame explicitly:

-   **Single-line resting composer:** Keep the mobile `<imp-omnibox>` /
    `<imp-composer>` to 1 compact line at rest (never a 2-line chrome block)
    and grow smoothly up to a bounded `max-rows` with internal scroll when
    multi-line.
-   **Feed rises with the keyboard:** Compose `readVisualViewportInsets`,
    `attachKeyboardScrollAnchor`, and `attachKeyboardScrollDismiss`
    (`clients/web/components/scroll_helpers.ts`) with `--imp-inset-kb` and
    `safeWorkRect` so the latest message stays visible above the composer when
    the keyboard opens.
-   **Send & IME safety:** Dismiss the soft keyboard on mobile send when
    appropriate; never submit on `Enter` while an IME is composing
    (`isComposing` or `keyCode === 229`). Respect `submit-key` and preserve
    drafts and attachments across errors, offline transitions, and pane
    switches.
-   **No orphaned filter chips:** Keep active filter pills in B0 — never float
    a filter chip directly above the composer where it steals keyboard-up
    reading lines.
-   **Full-bleed safe area:** Paint `html`/`body` to the physical bottom edge
    (`100dvh`, `viewport-fit=cover`, `env(safe-area-inset-bottom)`, synced
    `theme-color`) so no white or black strip ("chin") appears behind the
    mobile OS gesture bar.

## 4. Sticky Headers, Floating Footers & Split-Pane Transitions

-   **Sticky headers:** Use opaque surface tokens (never translucent bleed),
    `var(--imp-z-sticky)` (nested sticky strictly below `var(--imp-z-chrome)`),
    `box-shadow: 0 -2px 0 var(--imp-surface-2)` (cleared to `none` in
    `forced-colors: active`) to seal fractional-DPR seams, and
    `scroll-padding-block-start` matching total stuck height.
-   **Floating desktop Omnibox & bottom clearance:** Float the centered desktop
    Omnibox at `var(--imp-z-float)` — never let a multi-line Omnibox expand a
    solid bottom "chin" across the viewport. Reserve bottom scroll padding from
    `safeWorkRect` (`var(--imp-reserve-bottom)` +
    `env(safe-area-inset-bottom)`) so the last message, row, or button scrolls
    completely clear even when the Omnibox grows multi-line. Keep the flanking
    space on both sides `pointer-events: none` so clicks pass through to the
    content behind it.
-   **No cross-component CSS leakage:** Scope plugin styles in `@layer widgets`
    and never borrow `omnibox.css` classes for unrelated chip lists (use
    `<imp-chip>`).
-   **Pane slides:** Inherit interruptible, compositor-only (`translate3d` +
    `opacity`) slides from `<imp-pane>` (`slidePane`), `<imp-split>`,
    `<imp-drawer>`, `<imp-sheet>`, and `<imp-nav-stack>` at `140-180ms` enter /
    `100-130ms` exit (`PANE_ENTER_MS = 175`, `PANE_EXIT_MS = 125`, never
    `> 250ms`; `0 ms` on boot, deep-link, tab swap, and `withHydrating`).

## 5. Ad-Hoc Embeds, `<imp-frame>` & `aux_views`

For self-contained interactive artifacts inside chat or side popovers, pick the
highest safe rung (see `clients/web/skills/construct-view/SKILL.md` for declarative View
CRUD and the 4-stage `ui_construct` SSE protocol):

-   **Rung ladder:** `imp.view@1` (0 JS, 15 atoms, `<= 32 KiB`) -> `imp.doc@1`
    (0 JS, safe `<imp-*>`) -> `imp.frame@1` (`<= 64 KiB` strict TS,
    `connect-src 'none'`, `window.impFrame`, `clients/web/components/frame_helpers.ts`
    and `clients/web/components/frame_commit.ts`) -> `imp.module@1` (first-party only).
-   **Budgets & safety:** Store-first ingress (zero ephemeral polling loops
    wiping DOM); `<= 4 / 12 / 24` queries for `inline / widget / layout`
    mounts; `limit <= 500` (default `100`); wrap in `<imp-error-boundary>`;
    every `one-way` commit is host-confirmed via `<imp-confirm-gate>`. Skip
    sticky headers on compact `inline` / `glance` mounts; `inline` degrades
    `split` to `stack`.
-   **`aux_views` (`[data-imp-aux]`):** `<= 4` per page, `<= 20rem` wide,
    header + `1..5` hairline rows + footer inside `<imp-popover>`, clamped to
    `safeWorkRect` with `>= 8px` margin so hover/tap popovers never overflow
    off-screen.
-   **3-part embed verification:** Validate -> render both empty and populated
    PNGs at `443×862` and `1440×900` -> click every control with mocked RPCs.
    Never rebuild a bespoke chat/feed inside a frame, and always run demos on
    the unmodified real UI over a seeded Store (never a fake hand-rolled demo).

## 6. Responsive Composition (Mobile-First, First-Class Foldable & Desktop)

-   **Mobile (`375×812`, `443×862 @2.44x`):** Eyes-top, hands-bottom.
    Single-row topbar, full-width `<imp-feed>`, docked 1-line `<imp-omnibox>`,
    contiguous `<= 5`-item bottom bar, `<imp-nav-stack>` push/pop with
    swipe-back (respecting `OS_EDGE_GUARD_PX = 16`).
-   **Mobile keyboard-up (`443×511 @2.44x`):** Hide/collapse non-essential
    bottom nav while typing, lift feed with the keyboard, keep the latest
    message + composer + send button unobstructed.
-   **Unfolded foldable (`851×785 @2.44x`):** Keep all navigation contiguous
    (compact rail or unified bar — **never** split nav around both sides of the
    Omnibox). Open threads or agent detail in a trailing `<imp-drawer>` or
    balanced side-by-side split so the user reads the channel and thread
    together without cramped columns.
-   **Split-pane (`600px` `@container`):** Each docked `<imp-pane>` adapts via
    `@container (max-inline-size: 40rem)`: compact message headers, wrapped
    inline embeds, and single-row topbar without overlapping reply counts or
    filter pills.
-   **Desktop (`1440×900`) & tall desktop (`1680×1822`):** First-class
    multi-pane workbench: collapsible nav rail (`0px` icon shift), primary
    `<imp-feed>` with readable `var(--imp-measure)` prose, docked thread or
    canonical detail `<imp-pane>` (`0px` + `inert` when unselected), and
    floating centered `<imp-omnibox>` with pass-through flanks. On `1680×1822`,
    preserve crisp prose measure and let long threads, inline diffs, and
    embeds breathe vertically without inflating chrome or composer margins.

## 7. Primary Primitives

`<imp-shell>`, `<imp-split>`, `<imp-pane>`, `<imp-nav-stack>`, `<imp-feed>`,
`<imp-message>` (+ `clients/web/components/message_helpers.ts`), `<imp-markdown>`,
`<imp-omnibox>`, `<imp-composer>`, `<imp-filter-box>`, `<imp-toast>`,
`<imp-popover>`, `<imp-avatar>`, `<imp-kbd>`, `<imp-frame>`,
`<imp-error-boundary>`, `<imp-confirm-gate>`, `<imp-canvas-annotator>` (keep
screenshot-markup tool palette on 1 line on mobile; preserve full uncropped
image + pan/zoom).

## 8. Failure Traps to Reject

-   Warm-reload `messages -> empty -> messages` flash, or post-ACK flicker gap.
-   Multi-line desktop Omnibox growing a solid bottom "chin", or splitting nav
    around both sides of the Omnibox at `851×785`.
-   Feedback button dismissing open modals, or replying via a popup modal
    instead of focusing the thread Omnibox.
-   Uncovered white/black strip behind the mobile OS gesture bar.
-   Filter chips floating above the composer, duplicate `@` autocomplete rows,
    or `> 8` simultaneously mounted `<imp-frame>` embeds.
-   Stopping at saving a View without rendering and clicking every control.
