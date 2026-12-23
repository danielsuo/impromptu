# Impromptu Shared UI Components (`ui/components/`)

<!-- disableFinding(LINE_OVER_80) -->

Reusable, zero-dependency Web Components (`<imp-*>`) and ESM helpers served via
`@imp/components` (`/assets/<sha16>/ui/components/*.js` and
`ui/dist/custom-elements.json`). See `ui/dist/llms.txt` for the generated
Custom Elements reference.

## Primitives (see `ui/dist/custom-elements.json` & `ui/core/motion.ts`)

| Tag / Factory           | File                | Key Contract & Accessibility          |
| ----------------------- | ------------------- | ------------------------------------- |
| `<imp-icon>`,           | `icon.ts`           | Unified `1.75px`-stroke 24x24 SVG     |
: `createIcon`,           :                     : icon registry (`ICON_PATHS`,          :
: `createIconSvg`         :                     : `aria-hidden="true"`, spin utility).   :
| `ui/core/motion.ts`     | `../core/motion.ts` | Zero-dep WAAPI + CSS `linear()`       |
: (`spring`, `presence`,  :                     : spring motion primitives (`isReducedMotion`, :
: `glide`, `animateScroll`) :                   : interruptible `animateScroll`).       :
| `<imp-button>`,         | `button.ts`         | `tonal` / `filled` / `outlined` /     |
: `defineButton`          :                     : `ghost` / `danger` variants, `sm` /   :
:                         :                     : `md` / `icon` sizes, `aria-busy`      :
:                         :                     : loading state, `aria-pressed`.        :
| `<imp-surface>` /       | `surface.ts`        | M3 surface tiers (`canvas` / `low` /  |
: `<imp-pane>`            | `pane.ts`           | `base` / `high`), header/actions/body.:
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
| `<imp-row>`,            | `row.ts`,           | Dense Light-DOM row with 0-reparent   |
: `defineRow`,            : `row_helpers.ts`,   : `leading`/`trailing` slots, plus      :
: `attachRowDisclosure`,  : `row.css`           : incremental disclosure (`<imp-row     :
: `createDisclosureState` :                     : data-disclosure>`): non-interactive   :
:                         :                     : host with sibling `<button            :
:                         :                     : aria-expanded>` toggle, `<a href>`    :
:                         :                     : open target, and `presence()`         :
:                         :                     : `role="region"` detail panel (`0`     :
:                         :                     : nested interactives, `>= 44px` coarse :
:                         :                     : hit targets, text selection preserved).|
| `<imp-toolbar>`,        | `toolbar.ts`        | `role="toolbar"`, `aria-label`        |
: `createToolbar`         :                     : (default `"Toolbar"`), left/right     :
:                         :                     : spacer layout.                        :
| `<imp-field>`,          | `field.ts`          | Accessible `<label for>`, `hint` +    |
: `createField`           :                     : `role="alert"` error linked via       :
:                         :                     : `aria-describedby`, `aria-invalid`,   :
:                         :                     : `44px` coarse touch min-height,       :
:                         :                     : `16px` mobile font-size.              :
| `<imp-filter-box>`,     | `filter_box.ts`     | Expandable `<imp-input type="search">`|
: `defineFilterBox`       :                     : + optional toggleable `<imp-chip>`    :
:                         :                     : shortcuts (`aria-pressed`), active    :
:                         :                     : state, `preserveDom` chip sync, and   :
:                         :                     : two-stage `Escape` (clear -> close).  :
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
| `<imp-scroll>`          | `scroll.ts`         | Native 60fps scroll primitive with    |
:                         :                     : sticky `pin="bottom"` + jump pill,    :
:                         :                     : opt-in root pull-to-refresh           :
:                         :                     : (`onRefresh`, `scroll.refresh`), and  :
:                         :                     : direction-aware progressive load-more :
:                         :                     : (`has-more`, `load-dir="start|end"`,  :
:                         :                     : `onLoadMore`, `loadMore()`,           :
:                         :                     : `loadingMore`, `imp-load-more`,       :
:                         :                     : `scroll.load_more`, anchor retention, :
:                         :                     : in-flight dedup, retry & fallback     :
:                         :                     : button for non-overflowing views).    :

## Incremental-Disclosure Row Pattern (`row_helpers.ts` + `row.css`)

Use `attachRowDisclosure` (with `createDisclosureBody`, `createDisclosureState`, `hasActiveTextSelection`,
and `reconcileDisclosureChildren` from `@imp/components/row_helpers.js`) whenever
a compact list row needs both inline expandable detail and optional click-through
navigation (for example, Agent Detail `Working on` and `Recent activity`):

1. **Zero nested interactives & non-overlapping targets:** Keep `<imp-row data-disclosure>` non-interactive (`interactive = false`). Column 1 holds the sibling `<button type="button" data-part="disclosure-toggle" aria-expanded aria-controls>` (`Enter`/`Space`), columns `2 / -1` hold the sibling `<a data-part="disclosure-open" href>` (`isSafeUrl`-gated, `Enter`/`Space`, drag/selection-safe), and row 2 holds the `presence()`-driven `<div data-part="disclosure-panel" role="region" aria-labelledby>`. Both controls and `[data-part="disclosure-link"]` actions meet `>= 44px` (`--imp-touch-min`) under `@media (any-pointer: coarse)`.
2. **Honest sparse & unlinked states:** Pass `expandable: false` when a row has no extra detail (omits both chevron toggle and panel) and `href: null` when a row has no live route or its target plugin is disabled (omits the open link and trailing arrow cue).
3. **Structured drawer parts (zero `innerHTML`, `--imp-*` tokens, logical CSS):** Populate `handle.body` lazily on expand via `createDisclosureBody(doc, handle.body, opts)` (or directly using `data-part` primitives styled inside `ui/components/row.css`): `disclosure-banner` (`data-tone="warn|danger|info|neutral"`), `disclosure-prose`, `disclosure-kv` (`<dl>` with `dt`/`dd`, `data-mono`), `disclosure-group` + `disclosure-label` + `disclosure-list` (`li[data-state="done|active|todo|more"]`, `disclosure-marker`, `disclosure-item-link`, `disclosure-item-meta`), and `disclosure-actions` + `disclosure-link`.
4. **Live SSE stability:** Track expanded keys in `createDisclosureState()`, patch keyed rows and drawer slots in place, call `reconcileDisclosureChildren()` (preserving descendant focus) and `handle.ensureOrder()`, `prune(activeKeys)` removed rows, and `reset(nextScope)` when switching entities.

## Motion & Accessibility Rules

1. **Instant autocomplete (`0ms`):** `.imp-cmp-ac-popup` (`data-motion-gate="instant"`) never animates.
2. **Dialogs, Popovers & Linear Motion (`<= 220ms`):** Use `ui/core/motion.ts` (`spring`, `presence`, `glide`, `animateScroll`, `isReducedMotion`) alongside `@starting-style` / popover origin positioning.
3. **Reduced motion:** All WAAPI helpers (`isReducedMotion()`) and CSS transitions/animations collapse to instant under `@media (prefers-reduced-motion: reduce)` while preserving synchronous dismiss cleanup.
4. **Build & Check:** Run `./ui/scripts/build_frontend.sh` after editing any `.ts`/`.css` file; `ui/src/asset_pack.rs` serves `ui/dist/asset_manifest.json` ESM modules under `/assets/<sha16>/ui/*`.
5. **UI Skill Suite:** Views authoring/data-modeling, layout plumbing, widget archetypes, and stateful interaction contracts live in `ui/skills/{create-layout,ui-animations,ui-construct,ui-craft,ui-interactions,ui-widgets,views,web-ui-design}/SKILL.md`.
