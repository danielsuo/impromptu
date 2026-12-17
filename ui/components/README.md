# Impromptu Shared UI Components (`ui/components/`)

<!-- disableFinding(LINE_OVER_80) -->

Reusable, zero-dependency Web Components (`imp-*`) and factory helpers exposed
via `/components.js` and `window.IMP_COMPONENTS` (`I().ui()`).

## Primitives

| Tag / Factory           | File                | Key Contract & Accessibility          |
| ----------------------- | ------------------- | ------------------------------------- |
| `<imp-icon>`,           | `icon.ts`           | Unified `1.75px`-stroke 24x24 SVG     |
: `createIcon`,           :                     : icon registry (`ICON_PATHS`,          :
: `createIconSvg`         :                     : `aria-hidden="true"`, spin utility).   :
| `IMP_MOTION`            | `motion.ts`         | Zero-dep WAAPI + `linear()` spring    |
: (`animateEnter`,        :                     : motion library (`pop`, `modal`,       :
: `animateDismiss`,       :                     : `scrim`, `toast`, `slide-forward`,    :
: `animateHeight`,        :                     : `slide-back`, `item`, `hiddenClass`,  :
: `animateScroll`)        :                     : interruptible `animateScroll`).       :
| `<imp-button>`,         | `button.ts`         | `tonal` / `filled` / `outlined` /     |
: `createButton`          :                     : `ghost` / `danger` variants, `sm` /   :
:                         :                     : `md` / `icon` sizes, `aria-busy`      :
:                         :                     : loading state, `aria-pressed`.        :
| `<imp-card>`,           | `card.ts`           | M3 surface tier (`low` / `base` /     |
: `createCard`            :                     : `high`), header/actions/body/footer,  :
:                         :                     : optional interactive keyboard button. :
| `<imp-banner>`,         | `banner.ts`         | Semantic `info` / `ok` / `warn` /     |
: `createBanner`          :                     : `bad` container (`role="alert"` on    :
:                         :                     : `warn`/`bad`, `role="status"`         :
:                         :                     : otherwise), action & dismiss buttons. :
| `<imp-menu>`,           | `menu.ts`           | `role="menu"` / `listbox`,            |
: `createMenu`            :                     : `setPopoverOrigin` + viewport flip,   :
:                         :                     : `ArrowUp`/`ArrowDown`/`Home`/`End`/   :
:                         :                     : `Esc` roving focus & outside-click    :
:                         :                     : dismissal.                            :
| `<imp-popup>`,          | `popup.ts`          | `role="dialog"`, `aria-modal="true"`, |
: `createPopup`,          :                     : `inert` background siblings while     :
: `setPopoverOrigin`      :                     : open, `aria-labelledby`, `Esc`        :
:                         :                     : dismiss, `Tab`/`Shift+Tab` focus      :
:                         :                     : trap, clean focus restore on close,   :
:                         :                     : `overscroll-behavior\: contain`,      :
:                         :                     : `@starting-style` `200ms`/`140ms`     :
:                         :                     : enter/exit, anchor origin via         :
:                         :                     : `setPopoverOrigin(pop, trigger)`.     :
| `<imp-row>`,            | `item_row.ts`       | Semantic `<article                    |
: `createItemRow`         :                     : class="imp-row-surface">` with        :
:                         :                     : `<button type="button"                :
:                         :                     : class="imp-row-trigger">` wrapping    :
:                         :                     : only non-interactive leading+title    :
:                         :                     : (`0` nested interactives).            :
:                         :                     : `\:\:after` full-row hit overlay      :
:                         :                     : keeps trailing/tag controls clickable :
:                         :                     : (`z-index\: 1`); `impRow.click()`     :
:                         :                     : forwards to `.imp-row-trigger`.       :
| `<imp-toolbar>`,        | `toolbar.ts`        | `role="toolbar"`, `aria-label`        |
: `createToolbar`         :                     : (default `"Toolbar"`), left/right     :
:                         :                     : spacer layout.                        :
| `<imp-field>`,          | `field.ts`          | Accessible `<label for>`, `hint` +    |
: `createField`           :                     : `role="alert"` error linked via       :
:                         :                     : `aria-describedby`, `aria-invalid`,   :
:                         :                     : `44px` coarse touch min-height,       :
:                         :                     : `16px` mobile font-size.              :
| `<imp-tabs>`,           | `tabs.ts`           | Roving `tabindex` (`0`/`-1`),         |
: `createTabs`,           :                     : `role="tablist"` + `role="tab"` +     :
: `createChip`            :                     : `aria-selected`,                      :
:                         :                     : `ArrowLeft`/`ArrowRight`/`Home`/`End` :
:                         :                     : keyboard wraparound, external         :
:                         :                     : `.imp-tabs-actions` slot outside      :
:                         :                     : `tablist`. `createChip` sets          :
:                         :                     : `aria-pressed`.                       :
| `<imp-section>`,        | `state.ts`          | Hairline collapsible section          |
: `createSection`         :                     : (`<button aria-expanded>`), count     :
:                         :                     : badge, trailing actions outside       :
:                         :                     : toggle button.                        :
| `<imp-kpi-strip>`,      | `state.ts`          | Responsive KPI summary grid using     |
: `createKpiStrip`        :                     : `.imp-num` (`font-variant-numeric\:   :
:                         :                     : tabular-nums`) and tone classes       :
:                         :                     : (`ok`/`warn`/`bad`/`accent`).         :
| `<imp-state-card>`,     | `state.ts`          | Unified `empty` / `error` / `loading` |
: `createStateCard`       :                     : / `info` card (`role="alert"` on      :
:                         :                     : error, `role="status"` otherwise)     :
:                         :                     : with optional action button.          :
| `<imp-skeleton>`,       | `state.ts`          | Loading placeholders (`variant:       |
: `createSkeleton`        :                     : 'list' | 'cards' | 'kv'`).            :
| `<imp-toast>`,          | `toast.ts`          | `#imp-toast-stack` (`role="status"`,  |
: `showToast`             :                     : `aria-live="polite"`),                :
:                         :                     : `@starting-style` slide-up enter (and :
:                         :                     : `data-fb-morphed="1"` in-place color  :
:                         :                     : morph), semantic `--ok` green /       :
:                         :                     : `--bad` red surface & border styling, :
:                         :                     : `.is-leaving` `140ms` exit before DOM :
:                         :                     : removal.                              :
| `<imp-badge>`,          | `badge.ts`          | Status pills and semantic dots        |
: `<imp-dot>`,            :                     : (`--working`, `--accent`,             :
: `createBadge`,          :                     : `--waiting`, `--bad`).                :
: `createStatusDot`       :                     :                                       :
| `<imp-kv>`,             | `detail_kv.ts`      | Label/value detail rows.              |
: `createDetailKV`        :                     :                                       :
| `<imp-stream>`,         | `stream_log.ts`     | Auto-scrolling mono/log stream        |
: `createStreamLog`       :                     : container.                            :
| `<imp-composer>`,       | `composer.ts`       | Single-row rich/plain composer with   |
: `createComposer`        :                     : `1.75px`-stroke SVG tool icons        :
:                         :                     : (`+` tools popover & inline `Aa`      :
:                         :                     : formatting bar), `1px` inset outline  :
:                         :                     : on `.imp-cmp-attach-thumb`,           :
:                         :                     : origin-aware emoji popover and        :
:                         :                     : `<imp-menu>` send menu, strict `0ms`  :
:                         :                     : `.imp-cmp-ac-popup` autocomplete.     :
| `<imp-list>`,            | `list.ts`           | Keyed list reconciliation with        |
: `createList`            :                     : empty and loading `<imp-state-card>`. :
| `<imp-feed>`,            | `feed.ts`           | Shared flat-hairline message &        |
: `createFeed`,           :                     : activity feed (grouped-author compact :
: `feedAuthorInitials`    :                     : rows, avatar/author/role/time, chips, :
:                         :                     : attachments slot, hover actions,      :
:                         :                     : reply-count footer button, unread &   :
:                         :                     : mention highlights, unread divider,   :
:                         :                     : `syncOrderedChildren` reconciliation).:
| `<imp-message-feed>`,    | `message_feed.ts`   | Store-free composite combining        |
: `createMessageFeed`     :                     : `<imp-pull-to-refresh>`, anchored     :
:                         :                     : bidirectional scroll & pagination     :
:                         :                     : (short-container auto-fill, Jump-to-  :
:                         :                     : latest pill, unread divider), pinned  :
:                         :                     : header slot, `<imp-feed>`, and top-   :
:                         :                     : or bottom-docked `<imp-feed-composer>`:
| `renderPostMarkdown`,    | `post_markdown.ts`  | Pure DOM-safe Markdown renderer       |
: `renderPostAttachments`,:                     : (fenced code blocks + Copy button,    :
: `bindPostMarkdown...`   :                     : collapsible long-post previews, safe  :
:                         :                     : links, injected `#channel`/`@mention`/:
:                         :                     : `aux://` hooks, attachment lightbox). :
| `IMP_CONSTRUCTION`       | `construction.ts`   | Construction Mode 4-stage lifecycle   |
: (`reconcileConstructionTree`,                 : (`shell->skeleton->controls->live`)   :
: `animateConstructionStage`,                 : & `data-build-key` DOM reconciler.    :
: `animateConstructionFlip`):                   :                                       :
| `<imp-table>`,           | `table.ts`          | Sortable table with `@container` card |
: `createTable`           :                     : fallback, tabular numerals, null `-`. |
| `<imp-board>`,           | `board.ts`          | Multi-lane status/kanban board with   |
: `createBoard`           :                     : count badges and empty-lane states.   :
| `<imp-sparkline>`,       | `sparkline.ts`      | Pure token-styled SVG sparkline with  |
: `createSparkline`       :                     : aria title and honest null gaps.      :
| `<imp-timeseries-chart>`,| `timeseries_chart.ts` | Single-Y-axis native-unit SVG chart |
: `createTimeseriesChart` :                     : (`solid`/`dotted`/`dashed`, bands w/  :
:                         :                     : `minWidthPx>=3`, thresholds, markers, :
:                         :                     : 2-of-3 & 3-of-3 breach fills,         :
:                         :                     : `linear\|log`, `syncGroup`, PT tip).  :
| `<imp-filter-bar>`,      | `filter_bar.ts`     | Boolean AST (`AND`/`OR`/`NOT`), `key:value` |
: `createFilterBar`       :                     : facets, `groupOptions`, ARIA autocomplete,  :
:                         :                     : chips, sort select, count & reset button.   :
| `<imp-proposal-bar>`,    | `proposal_bar.ts`   | Provenance + capability badges +      |
: `createProposalBar`     :                     : `[Keep/Pin/Refine/Undo/Save as Skill]`.|
| `<imp-confirm-gate>`,    | `confirm_gate.ts`   | Parent-owned One-Way door dialog      |
: `createConfirmGate`,    :                     : (`<imp-popup>` + `<imp-banner>` +     :
: `openConfirmGate`       :                     : `<imp-kv>` + capability badges).      :
| `<imp-feedback-modal>`, | `feedback_modal.ts` | Annotated screenshot feedback modal   |
: `createFeedbackModal`   :                     : hosted in `<imp-popup>`, instant      :
:                         :                     : `0ms` dismiss on Send with            :
:                         :                     : `"Sending feedback…"` toast morphing  :
:                         :                     : in-place (`data-fb-morphed="1"`) to   :
:                         :                     : green `Feedback sent` or red error    :
:                         :                     : toast + non-lossy draft/screenshot    :
:                         :                     : recovery (`<imp-banner>` +            :
:                         :                     : `Download Bundle`) on reopen, and     :
:                         :                     : optional `Compose | Triage` mode      :
:                         :                     : switch via `renderTriage`.            :
| `<imp-pull-to-refresh>`,| `pull_to_refresh.ts`| Shared Pull-to-Refresh pill + status  |
: `createPullToRefresh`,  :                     : indicator (`role="status"`,           :
: `createPullToRefreshStatus`,                  : `aria-live="polite"`) supporting both :
: `attachPullToRefresh`   :                     : separate shell+scroller (`Channels`) and :
:                         :                     : self-scrolling `.pane-body` (`Agents`,:
:                         :                     : OOP/agent widgets) with touch drag,   :
:                         :                     : optional `mouseDrag`, latched desktop :
:                         :                     : wheel overscroll, key-scoped          :
:                         :                     : `TMUX_RERENDER` persistence, and      :
:                         :                     : `prefers-reduced-motion` parity.      :

## Pull-to-Refresh Usage (`built-in` & OOP/agent widgets)

- **Attach to an existing scroller (`.pane-body` or custom scroll container):**
  `I().ui().attachPullToRefresh({ container: body, scroller: body, key: 'my-pane:' + pane.id, statusEl, mouseDrag: true, onRefresh: () => I().refresh() })`.
- **Declarative / wrapper element:**
  Drop `<imp-pull-to-refresh show-status mouse-drag>` around widget content (listen for `'imp-refresh'` and call `e.detail.waitUntil(promise)`) or call `I().ui().createPullToRefresh({ showStatus: true, mouseDrag: true, onRefresh })`.

## Motion & Accessibility Rules

1. **Instant autocomplete (`0ms`):** `.imp-cmp-ac-popup` (`data-motion-gate="instant"`) never animates.
2. **Dialogs, Popovers & Linear Motion (`<= 220ms`):** Use `IMP_MOTION` (`motion.ts`: WAAPI + CSS `linear()` springs `--imp-spring-linear` / `--imp-spring-settled`, `animateEnter`, `animateDismiss` before hide/remove, `animateHeight`, interruptible `animateScroll`, `animateIconAction` for gear/bug/refresh/swap/nudge icons, `attachSlidingIndicator` for `<imp-tabs>`/`.w-win-tabs`/`.pane-switcher-tabs`, `attachSwipePager` for continuous 1:1 finger-tracking horizontal swipe with edge guard + inner-scroller yield, and `animateFlip` for drop/collapse/equalize settle) alongside `@starting-style` / `setPopoverOrigin(popEl, triggerEl)`.
3. **Reduced motion:** All WAAPI helpers (`prefersReducedMotion()`) and CSS transitions/animations collapse to instant under `@media (prefers-reduced-motion: reduce)` while preserving synchronous dismiss cleanup.
4. **Build & Check:** Run `./ui/scripts/build_frontend.sh` after editing any `.ts` file; `ui/src/tmux_ui/assets.rs` (`COMPONENT_MODULES`) bundles `ui/components/dist/*.js` into `/components.js`.
5. **UI Skill Suite:** Layout plumbing, widget archetypes, and stateful interaction contracts live in `ui/skills/{create-layout,ui-widgets,ui-interactions,web-ui-design,ui-craft,ui-animations}/SKILL.md`.
