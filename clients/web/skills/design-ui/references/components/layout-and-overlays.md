# Components: Layout, Navigation & Overlays

Judgment guide for the **17** layout, navigation, and overlay `<imp-*>`
components plus **2** companion helper modules in `clients/web/components/`. For exact
attributes, properties, slots, events, and WebMCP commands, read
`clients/web/dist/llms.txt` and `clients/web/dist/custom-elements.json` — never copy raw schemas
here. Pair with [layout-and-craft.md](../layout-and-craft.md) and
[interactions-and-motion.md](../interactions-and-motion.md).

## 1. Reuse Ladder & Overlay Selection

1. **Reuse** the owning `<imp-*>` element or helper below as-is.
2. **Extend** with a minimal, domain-free attribute or `data-slot` plus a
   `clients/web/gallery/fixtures/*.fixture.ts` case.
3. **Compose** existing primitives in `@layer widgets` (never raw `<dialog>`,
   ad-hoc `role="dialog"`, `role="tablist"`, `role="tooltip"`, or bespoke
   `position: fixed` modal wrappers).
4. **Extract** a new `clients/web/components/<name>.{ts,css}` only on the **rule of two**
   (`>= 2` views; zero cross-plugin `packages/<a>/ui` -> `packages/<b>/ui`
   imports). Keep `clients/web/dist/llms.txt` under its `16,384 B` ceiling.

Pick the lightest surface that fits the viewport and task:

- **Inline secondary detail:** `<imp-section>` (group) or `<imp-row>` disclosure
  (single list row; see [data-and-content.md](data-and-content.md)).
- **Master/detail inspection:** `<imp-split>` docked on desktop (`>= 1120px`),
  trailing `<imp-drawer>` on unfolded foldable/compact (`768..1119px`, incl.
  `851×785`), `<imp-nav-stack>` push/pop or `<imp-sheet>` on mobile (`< 768px`).
- **Focused short modal task:** `<imp-dialog>` (never for `one-way` confirms —
  use `<imp-confirm-gate>` in
  [inputs-actions-and-atoms.md](inputs-actions-and-atoms.md)).
- **Anchored ephemeral UI:** `<imp-tooltip>` (plain-text hint) ->
  `<imp-popover>` (rich preview or small panel) -> `<imp-menu>` (actions).

## 2. Layout, Navigation & Overlay Components (17)

| Component | Use For | Do NOT Use For (Prefer) | Composition Rules & Pitfalls |
| --- | --- | --- | --- |
| `<imp-shell>` | `100dvh` workspace root, skip link, F6 region ring, `safeWorkRect` solver | Inside widgets, cards, or panes (`<imp-stack>`, `<imp-grid>`) | Allowed only in `MountMode::Layout` for `UiDocument`. Extend background under OS safe-area insets so mobile shows no bottom gesture-bar chin. |
| `<imp-split>` | N-pane resizable master/detail with zero-reparent collapse modes (`drawer-trail`, `drawer-lead`, `tabs`, `nav-stack`) | Static 2-column card grids (`<imp-grid>`) | Keep unselected detail at `0px` + `inert` (never an empty 35% "Nothing selected" pane). Reuse `[[ui.pages]]` `layout = "split"` (`>= 1120px` docked, `768..1119px` drawer, `< 768px` stack). |
| `<imp-pane>` | Split or floating workspace pane with 3-level pin and `slidePane` (`data-slide-side`) | Generic bordered boxes (`<imp-section>`, `<imp-stack>`) | `MountMode::Layout` only in `UiDocument`. Clamp floats with `SAFE_FLOAT_MARGIN_PX = 8` inside `safeWorkRect`. Settle at `0 ms` on mount/deep-link (`withHydrating`), drag, and item swaps. |
| `<imp-stack>` | 1D logical flex layout (0-reparent, `gap`-driven) | Aligned 2D columns or form grids (`<imp-grid>`, CSS `subgrid`) | Set `min-inline-size: 0` on shrinking children so long tokens or paths never push siblings off-screen. Prefer `gap` over child margins. |
| `<imp-grid>` | 2D responsive grids and small multiples with narrow-viewport span clamping | Cross-row key/value input alignment (CSS `subgrid`) | Denied in `MountMode::Inline`. Use `minmax(0, 1fr)` tracks; collapse KPIs to one compact horizontal row on `443px` instead of tall stacked cards. |
| `<imp-scroll>` | Bounded 60fps scroller (`pin="bottom"`, latched PTR `onRefresh`, `onLoadMore`, opt-in `rowSwipe`) | Nested vertical scrollers; 10k+ variable-height streams (`<imp-feed>`) | One bounded scroller per pane or overlay (`min-block-size: 0`, `overscroll-behavior: contain`). Never pair `overflow-x: clip` with `overflow-y: auto`. Yield edge swipes to `OS_EDGE_GUARD_PX = 16`. |
| `<imp-section>` | `0fr -> 1fr` collapsible disclosure, exclusive `group` accordion, `lazy` body, `sticky` headers | Single-row inline expand inside a list (`<imp-row>` + `row_helpers.ts`) | Pair `sticky` with `attachStickySections` (see §3). Collapse passing, idle, and secondary groups by default; cap at `<= 2` mobile / `<= 3` desktop sticky levels. |
| `<imp-nav-stack>` | Mobile push/pop drill-in stack with RTL edge swipe-back and `CloseWatcher` | Lateral primary view or tab switches (must be `0 ms`, no slide) | Never add a second in-page back arrow duplicating the shell nav bar. Exiting views stay non-hit-testable (`pointer-events: none`). |
| `<imp-toolbar>` | Single-row RTL-aware roving toolbar with auto overflow popover | Multi-row wrapping button bars or primary nav (`<imp-tabs>`) | Never wrap onto 2 lines. Inside Workbench, hoist CRUD `+` and refresh via `imp-workbench-view-actions` (see §5) and hide duplicate in-page header CTAs. |
| `<imp-statusbar>` | Compact priority-slotted passive status strip (`aria-live="polite"`) | Flashing "Syncing…" text that shifts layout; interactive toolbars | Reserve fixed inline width for transient status text so updates cause `0px` CLS. Keep passive; move actions to `<imp-toolbar>`. |
| `<imp-tabs>` | Roving-focus view, phase, or subtab switcher with `glide()` and `keep-alive` | Single-value filter facets (`<imp-filter-box>`); redundant `N = 1` tabs | Match tab buckets 1:1 with any summary chevron strip above. Never hand-roll `role="tablist"` (blocked by `tools/verify/doctor.sh` `ui-primitive-drift`). |
| `<imp-dialog>` | Native Top-Layer modal for focused short tasks/forms (raw config, QR, create) | `one-way` confirms (`<imp-confirm-gate>`); mobile pickers (`<imp-sheet>`); desktop inspection (`<imp-drawer>`) | Never nest a modal inside a modal or open raw `<dialog>`. Keep the body scrollable and submit reachable at `443×511` keyboard-up. Do not let feedback capture dismiss it. |
| `<imp-drawer>` | RTL-logical `start`/`end` overlay or `pin="docked"` detail inspector | Mobile quick-pickers (`<imp-sheet>`); cloning a sibling's entity drawer | One canonical drawer per entity app-wide. Scope `flex-shrink: 0` strictly to `header`/`actions`/`footer` so the inner scroll body shrinks. Docked drawers skip double-slide inside `imp-pane[data-slide-side]`. |
| `<imp-sheet>` | Mobile bottom/side detent sheet with velocity snap and safe-area/VK clamp | Desktop primary detail inspection (docked `<imp-split>`/`<imp-drawer>`) | Pin `touch-action: none` on the drag handle before `attachDrag`; keep `:focus-visible` ring visible on the handle pill. Verify at `443×511` with soft keyboard open. |
| `<imp-popover>` | Top-Layer anchored popover, `[data-imp-aux]` hover/glance preview, chord HUD | Action/context menus (`<imp-menu>`); plain-text hints (`<imp-tooltip>`) | Imperative `.show(anchor)` must set `trigger="manual"` and use `.toggle(anchor)` or an `.open` guard so a 2nd tap closes. Clamp `[data-imp-aux]` to `<= 20rem` and `safeWorkRect`. |
| `<imp-tooltip>` | WCAG 1.4.13 short hover/focus hint (`TOOLTIP_COLD_DELAY_MS = 400`, `0 ms` warm handoff within `WARM_HANDOFF_MS = 300`, `chord`) | Essential mobile-only info, decision trade-offs, or interactive content (`<imp-popover>`) | Never rely on a tooltip alone to explain a cryptic icon on touch. Dismisses on single-level `Escape` without closing parent overlays. |
| `<imp-menu>` | Top-Layer dropdown, context, or overflow menu (roving focus, typeahead, check/radio, submenus) | Form value selection (`<imp-select>`); inline 2–3 action bars (`<imp-button>`) | Click-swallowing: 1st outside tap dismisses, 2nd opens a sibling (unlike 1-tap sibling popovers). 2nd tap on the trigger (or inner icon) must close; never click through to or highlight the whole row beneath. |

## 3. Companion Helper Modules (2)

| Helper Module | Key Exports | Canonical Role & Pitfalls |
| --- | --- | --- |
| `scroll_helpers.ts` | `createStableScrollBody`, `attachKeyboardScrollAnchor`, `attachKeyboardScrollDismiss`, `attachBottomPinGuard`, `createVisibleResizeObserver`, `attachVisibleListVirtualizer`, `isInHorizontalScroller`, `syncPaneContainment`, `isInInactivePane`, `setOverlayScrollLock`, `readVisualViewportInsets`, `runPaneSlide`, `cancelPaneSlide`, `PANE_ENTER_MS`, `PANE_EXIT_MS`, `OVERLAY_ESC_SEQ`, `isRtl` | Use `createStableScrollBody` on live drawers/panels so SSE keeps scroll and DOM without `replaceChildren` wipes. Gate horizontal swipes with `isInHorizontalScroller`; clear `setOverlayScrollLock` on every close path. |
| `swipe_helpers.ts` | `attachRowSwipe`, `ensureRowSwipeStyles`, `computeSwipeLongThreshold`, `resolveSwipeTier` | Lazy 4-slot logical `start`/`end` × `short`/`long` touch/pen row swipes (backing `<imp-scroll>.rowSwipe`, `+0 B` cold CSS) with hysteresis, RTL-correct `translate3d`, `one_way` gate-safe reset, and click suppression. Always pair every swipe action with a visible button or keyboard equivalent. |

Related component and core exports:

- **Sticky sections** (`clients/web/components/section.ts`): `attachStickySections` and
  `anchorCollapsedStickyHeader`. Use opaque surface tokens, a stuck-only bottom
  hairline, and `--imp-sticky-base` / `--imp-reserve-top` offsets. Call
  `measure()` after `lazy` mounts, `any-pointer: coarse` flips, and density,
  theme, or `dir` changes. Seal fractional-DPR (`dpr: 2.44`) subpixel seams with
  `box-shadow: 0 -2px 0` in the header's opaque surface color, cleared under
  `@media (forced-colors: active)`. Keep `scroll-padding-block-start` aligned
  with total stuck height so focused controls never tuck behind sticky headers.
- **Pane slides** (`clients/web/components/pane.ts`): `slidePane`, `SAFE_FLOAT_MARGIN_PX`.
- **Headless core:** `clients/web/core/layout.ts` (`resolveLayout`, `resizeSplit`,
  `setSplitCollapsed`, `setPanePin`, `applyReservedInsets`), `clients/web/core/focus.ts`
  (`resolveViewportTier`, `computeSafeWorkRect`, `pushFocusScope`,
  `attachRovingFocus`, `ensureFocusVisible`), `clients/web/core/floating.ts`
  (`attachFloating`, `computeFloatingPosition`), `clients/web/core/gesture.ts`
  (`attachDrag`, `OS_EDGE_GUARD_PX`), and `clients/web/core/motion.ts` (`spring`,
  `presence`, `glide`, `withHydrating`).

## 4. Pane Slide, Scroll & Symmetric Close Contracts

- **Pane slide timing:** Route split detail panes, collapsible rails, drawers
  (overlay and `pin="docked"`), sheets, and drill-ins through `<imp-pane>`,
  `<imp-split>`, `<imp-drawer>`, `<imp-sheet>`, or `<imp-nav-stack>`. Slides are
  interruptible, RTL-logical, compositor-only (`translate3d` + `opacity`,
  `zeta = 1.0`) at **`140-180ms` enter** (`PANE_ENTER_MS = 175`) and
  **`100-130ms` exit** (`PANE_EXIT_MS = 125`), **never `> 250ms`**.
- **When to stay `0 ms`:** Cold mount and deep-links (`withHydrating`),
  already-open item-to-item swaps, splitter drags, viewport-tier resizes,
  lateral primary tab/view switches, and reduced motion.
- **Exit hygiene:** Mark exiting panes `inert` + `pointer-events: none` and
  restore focus immediately before setting final `hidden`. Guard CSS hides with
  `:not([data-slide-state='exiting'])` (or `[data-state='exiting']` on docked
  drawers) so exit transitions are not clipped to an instant pop.
- **Single bounded scroller:** Every pane/overlay owns exactly one vertical
  scroller. Use `overflow-y: auto` with `overflow-x: hidden` (never `clip`), and
  never pair `min-block-size: 100%` with `max-block-size`. Add bottom clearance
  from `var(--imp-reserve-bottom)` + `var(--imp-inset-bottom)` so the final row
  clears floating chrome.
- **Symmetric open/close:** Every overlay must pass
  `clients/web/tests/interaction_roundtrip.ts`: 2nd tap on trigger (or inner icon)
  closes, 3rd reopens, outside tap, single-level `Escape`, close/Cancel button,
  mobile swipe/Back, synced `aria-expanded`, focus restore, and zero stuck
  `inert`, `pointer-events: none`, or scroll lock.

## 5. Layout Plumbing, Hoisted Actions & `aux_views`

- **Declarative `.layout.json`:** Compose workspace layouts via
  `clients/web/core/layout.ts` and `clients/web/core/mount.ts` (see
  `packages/workbench/ui/layouts/default.layout.json`). Reflow across
  `resolveViewportTier` (`wide >= 1280`, `medium >= 1024`, `compact >= 768`,
  `mobile < 768`; CSS `max-width: 767.98px`) without DOM reparenting. Adapt
  docked panes (such as `600px` splits) with `@container (max-inline-size:
  40rem)` rather than viewport width alone.
- **Hoisted CRUD topbar actions:** Inside Workbench, publish primary create
  actions via `imp-workbench-view-actions` with `role: 'create'` (icon-only
  `plus`, `ariaLabel`/`title` `'New <entity>'`, default `hasPopup: 'dialog'`,
  offline `disabled` when non-outbox) so it sits inline-start of refresh. Keep
  standalone headers ordered `[plus, refresh]` icon-only (`specs/workbench.md`).
- **Reusable `[[ui.pages.aux_views]]`:** Declare up to `4` typed sub-views per
  page (`hover | glance | inline`, each claimed once; `max_rows` `1..=5`;
  `size_slot` `sm | md`) rendered on `[data-imp-aux]` (`<= 20rem`, `0 B` cold
  boot, non-recursive, suppressed on coarse-only touch hover, "—" for missing
  values). Ring 2/3 and tainted views use verified read-only `imp.view@1` or
  `imp.doc@1` `spec_ref`s; see `clients/web/skills/construct-view/SKILL.md`.
