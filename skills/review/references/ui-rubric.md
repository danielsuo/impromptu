# UI Craft & Comprehension Review Rubric

Screenshot-backed UI review manual for
[`skills/review/SKILL.md`](../SKILL.md) §2.8.1. Pair with
[`design-ui`](../../../clients/web/skills/design-ui/SKILL.md),
[`construct-view`](../../../clients/web/skills/construct-view/SKILL.md) (declarative
Views), and `specs/visual-style.md`.

## 1. Risk-Tiered Review Bar (Abstract Model Tiers Only)

Route UI reviews strictly by **abstract model tier** — never hardcode model,
slot, or vendor IDs.

| Change Class | Reviewer Tier | Required Proof | Ship Bar |
| --- | --- | --- | --- |
| **New or redesigned surface** (view, dashboard, plugin page, Settings panel, `<imp-*>`) | **Top-tier model** | 6-line Pre-Code Design Brief, `read_file`-inspected screenshots (6 viewports, themes, real/adversarial data), `IMP_REQUIRE_CDP=1` receipts, `R1`–`R12` scorecard | **`>= 20 / 24`, zero `0`s**; §3 gates |
| **Small mechanical UI tweak** (copy, token, spacing, single-control fix) | **Second-tier model** | 2-line Generalization Check, `read_file`-inspected screenshot of changed UI, scoped CDP & receipts | Zero `0`s on applicable items; touched §3 gates |

- **Severity defaults:** Fabricated/mock/hardcoded non-test data is **`P0`**.
  Unexplained primary metrics (missing unit, denominator, window, or `as_of`),
  missing `read_file`-inspected screenshot proof on UI changes, any `0`, or a
  new/redesigned total `< 20 / 24` are blocking **`P1`**.
- **Declarative Views** (`imp.view@1`, `imp.doc@1`, `imp.markdown@1`,
  `imp.frame@1`): validate schema, inspect empty + populated PNGs via
  `read_file`, click every control with mocked RPCs (`<= 8` live
  `<imp-frame>`s, `AP-20`).

## 2. 12-Point Rubric (`R1`–`R12`, `0-2`, Max `24`)

Score **`0`** = fail (blocking `P1`), **`1`** = minor polish defect with no `0`
failure (non-blocking `P2` fold note), **`2`** = clean. `AP-01`–`AP-22` map to
[`anti-patterns.md`](../../../clients/web/skills/design-ui/references/anti-patterns.md).

| # | Criterion | `0` (Blocking `P1`) | `2` (Clean) |
| --- | --- | --- | --- |
| **R1** | **5-second question & single job** (`AP-02`, `AP-03`) | Unclear purpose, scrapes prose instead of a typed Store model, or bolts on a duplicate queue/tab | Typed domain model; one question answered in 5s; single focal region; `<= 5` regions |
| **R2** | **Stranger Test & copy** (`AP-02`, `AP-20`, `AP-21`) | Unexplained acronyms/codes, raw UUIDs/tags in L0/L1, `"class"` jargon, canned `Fix:` boilerplate, raw `**`/`###` | Plain-English sentence case, proper nouns kept, `<imp-markdown>` for rich text, raw IDs/spec in L2 |
| **R3** | **Data truth & `explain-the-number`** (`AP-04`, `AP-05`, `AP-09`) | Missing unit/denominator/window, fake `0`, fetch vs. sample `as_of` conflict, ratio in `ChromeIndicator.count`, mismatched counts | Shared count fn + snapshot, 1:1 parity, explicit `unit`/`% of X`/window/`as_of`, honest "—" & `latest N loaded` |
| **R4** | **Filter & comparison scope** (`AP-08`, `AP-18`) | Unscoped filter/window chips, `mine`/`total`/`limit` split across scroll, duplicate dropdowns, mismatched buckets, pie/donut `> 2`/3D/radar/dual Y | Controls enclosed in driven region; 1:1 stage parity; in-place compare; `<= 1` `<imp-filter-box>`; linear/zero-based bars, `<= 7` series |
| **R5** | **Verb & action semantics** (`AP-06`, `AP-07`) | Conflicting verb vs. sibling view, 1 tap = 2 effects, non-resolving action hides row, missing `0 ms`/rollback, faked `one-way` | Canonical verbs ([`copy-and-verbs.md`](../../../clients/web/skills/design-ui/references/copy-and-verbs.md)), `door` honored, resolving vs. non-resolving `0 ms` + rollback + `Undo` |
| **R6** | **Component reuse & subtraction** (`AP-03`, `AP-10`, `AP-18`) | Duplicate drawer/card, raw `<select>`/`<dialog>`, skipped `<imp-*>`, omitted brief, `> 1` primary CTA/region, `0`-span `<imp-meter>` `danger` | Reuses 56 `<imp-*>` + 11 helpers; `<= 1` rendering/fact; `<= 1` primary CTA/region; `0` empty `"Nothing selected"` panes |
| **R7** | **Hierarchy, density & chrome** (`AP-14`) | Multi-row/wrapped header, `< 65%`/`75%` content ratio, stacked KPI wall, uncollapsed quiet sections, stretched mobile stack on foldable/desktop | 1-row chrome, `<= 40/56px` scan rows, quiet sections collapsed, squint test; **mobile-first, foldable & desktop equally first-class** |
| **R8** | **Truncation & typography** (`AP-01`, `AP-16`) | Truncated option/CTA/confirm target/error/placeholder, hanging `·`/`\|`, split timestamp, `< 11px`, right-aligned prose | Never-truncate tier wraps; `tabular-nums`; `>= 11px` (`--imp-fs-2xs`); `nowrap` timestamps; aligned `subgrid`/columns |
| **R9** | **Color, tokens & craft bans** (`AP-15`) | Undefined `--imp-*` token, raw color, `!important`, missing `@layer widgets`, hue collision, `2-4px` left bar on rounded box, emoji icon, `< AA` | Live 158 `--imp-*` tokens, ~60/30/10 calm until exception, CVD non-color cue, all 4 themes + `data-contrast="more"` + `forced-colors` |
| **R10** | **Overlap, sticky, scroll & safe area** (`AP-11`–`AP-13`, `AP-17`) | Overlap, sticky seam/bleed, trapped scroll, Omnibox occlusion, gesture-bar chin, `CLS > 0.01` | Zero overlap at `scrollTop = 0/mid/max`, sealed `dpr: 2.44`, 1 scroller, `safeWorkRect`, full-bleed, `CLS <= 0.01` |
| **R11** | **States & interaction completeness** (`AP-10`, `AP-19`) | Missing state, `loading` + `error`, broken 2nd-tap close/`Escape`, `< 44px` target, ungated `:hover`, `> 250ms`, broken IME/RTL/keys | All 8 applicable states exclusive; `interaction_roundtrip.ts` green; IME/RTL/keys, a11y & reduced-motion clean |
| **R12** | **Rendered proof (real/adversarial)** (`AP-22`) | No `read_file`-inspected screenshots, toy mocks only, `1440×900` only, no video/strip on dynamic bug | `read_file`-inspected Tier 1 PNGs in `terminal-one-dark` + light (all 4 + Tier 2 on full sweeps), real/adversarial data; video/strip if dynamic |

## 3. Six Blocking (`P1`) Structural UI Gates

Every violation blocks (`P1`) regardless of total score.

1. **Generalization & reuse** (`specs/visual-style.md` §7, `clients/web/dist/llms.txt`,
   `clients/web/dist/custom-elements.json`): Require the 2-line Generalization Check
   (sibling scan across `packages/*/ui/` + abstraction call; subsumed by the
   6-line brief). Reject single-plugin fixes to shared patterns or duplicates of
   `@imp/components` (56 `<imp-*>` + 11 helpers) / `@imp/core` lacking a 1-line
   domain-unique reason or linked sibling-adoption task (shared primitive
   first). Enforce rule of two (`>= 2` views -> `clients/web/components/` or `clients/web/core/`),
   one drawer/card per entity, zero 1-caller wrappers, and zero
   `packages/<a>/ui` -> `packages/<b>/ui` imports; graduate `2x`-repeated feedback
   into a shared primitive + verifier check.
2. **`0 ms` optimistic UI & toast**
   ([`interactions-and-motion.md`](../../../clients/web/skills/design-ui/references/interactions-and-motion.md)
   §2): Reject await-before-paint delays, missing rollback, lost drafts, or
   faked `one-way` completion. Apply `two-way` actions at `0 ms` via per-item
   overlays keyed by ID + op token (keep newer SSE, `preserveDom`, focus
   handoff, single-flight dedup): **resolving** moves/removes + updates counts +
   `Undo`; **non-resolving** stays in place and morphs inline. Morph one
   `<imp-toast>` (`createWorkingToasts`, `title` + `description`) to
   `ok`/`neutral` (+ `Undo`), `(queued)` offline, `warn` (`409` + re-sync), or
   `danger` (`4xx`/`5xx`/network). Gate `one-way` with `<imp-confirm-gate>`,
   show immediate in-progress feedback, and fail closed offline
   (`E_OFFLINE_ONE_WAY`). Require gated slow-response + `500`/`409` rollback
   tests.
3. **Interaction completeness** (`interactions-and-motion.md` §3): Require
   trigger/inner-icon 2nd-tap close (3rd reopens; sibling 1-tap switch, or
   dismiss-then-open on `<imp-menu>`; `trigger="manual"` + `.toggle()`/`.open`
   guard on `.show(anchor)`), outside/`Escape`/`×`/Back/swipe/`Tab`/item-select
   close, coarse-touch (`>= 44px` `--imp-touch-min`) + keyboard parity
   (`imp-action` on `<imp-button>`, IME/modifiers, drag+keyboard), `:hover`
   inside `@media (hover: hover) and (pointer: fine)`, delete cleanup, URL
   deep-link/reload + `Escape` unwind (RTL, themes, density), synced
   `aria-expanded`, focus restore, and `0` stuck `inert`/`pointer-events: none`/
   scroll-lock. Require `clients/web/tests/interaction_roundtrip.ts` and clean
   `ui-interaction-contract` in `tools/verify/doctor.sh`.
4. **Density & vertical budget** (`specs/visual-style.md` §4.2,
   [`layout-and-craft.md`](../../../clients/web/skills/design-ui/references/layout-and-craft.md)
   §2): Reject 3–4 stacked lines/row, wrapped headers/toolbars, nested cards,
   kickers, redundant labels/actions, uncollapsed quiet sections, read-only
   badges `> 24px` (`20-24px`), scan rows `> 40px` desktop (1L) / `> 56px`
   mobile (`<= 2L`; `<imp-decision-card>` exempt), or content height `< 65%`
   (`375×812`/`443×862`) / `< 75%` (`1440×900`), scaled by `--imp-density` and
   `--imp-text-scale`. Require decoupled `>= 44×44px` coarse hit targets
   (whole-row, `::after`, or `forced-colors`-clean `padding-box`, zero overlap),
   `>= 11px` (`--imp-fs-2xs`), WCAG AA (`>= 4.5:1` text, `>= 3.0:1` large/icons/
   borders/`--imp-focus-ring`), `0px` overflow, `CLS <= 0.01`, and
   `clients/web/tests/density_audit.ts` /
   `packages/workbench/ui/tests/layout_density_cdp.test.ts` receipts.
5. **Pane slide & motion** (`interactions-and-motion.md` §5): Use
   `clients/web/theme/tokens.css` (`<= 230ms` `--imp-duration-spatial`). Reuse
   `<imp-pane>`, `<imp-split>`, `<imp-drawer>`, `<imp-sheet>`, `<imp-nav-stack>`
   (`140-180ms` enter, `100-130ms` exit, `translate3d`/`opacity`, RTL, mobile
   push/pop & sheet). Reject instant `hidden` toggles, `transition: all`, layout
   animation, `> 250ms`, or non-`0ms` mount/swap/tab/drag/tier-change/
   reduced-motion (`--imp-motion-scale: 0` keeps `<= 80ms`
   `--imp-duration-fade`).
6. **Single-bounded scroller & stacking** (`interactions-and-motion.md` §4,
   `layout-and-craft.md` §7): Reject `clip`+`auto`/`scroll`,
   `min-block-size: 100%` + `max-*`, blanket overlay `flex-shrink: 0`, clobbered
   `pan-y`, nested `overscroll-behavior(-y): contain` (use `-x: contain; -y:
   auto`), or raw SSE `replaceChildren` (use `createStableScrollBody`). Use the
   7-step ladder (`--imp-z-base`..`--imp-z-toast`) + Top Layer, opaque sticky
   headers (`attachStickySections`, `box-shadow: 0 -2px 0 var(--imp-surface-2)`,
   `none` in `forced-colors: active`), `safeWorkRect` (`--imp-reserve-bottom` +
   `env(safe-area-inset-bottom)`), and full-bleed `100dvh` paint.

## 4. Viewports, Themes & Eight States

**Mobile-first, with desktop and unfolded foldable equally first-class.** Verify
multi-column density (`<imp-table>`, `<imp-grid>` small multiples, docked
`<imp-split>`, bounded inputs) on `851×785`, `1440×900`, `600px` split-pane, and
`1680×1822` — never stretched mobile stacks. Use
`@container (max-inline-size: 40rem)` for panes and `max-width: 767.98px` (never
`767px`/`768px`) for the mobile seam.

| Tier / ID | Size & DPR | Pointer | When Run |
| --- | --- | --- | --- |
| **T1** `m375` | `375×812 @2x` | coarse | Every UI CDP run |
| **T1** `m443` | `443×862 @2.44x` | coarse | Every UI CDP run (DPR seams) |
| **T1** `m443-kb` | `443×511 @2.44x` | coarse | Forms, modals, feeds, drawers |
| **T1** `c851` | `851×785 @2.44x` | coarse | New/changed (foldable) |
| **T1** `split600` | `600px` `@container` in `1440×900` | fine | Split panes & Settings |
| **T1** `d1440` | `1440×900 @1x` | fine | Every UI CDP run (desktop) |
| **T2** `d1680` | `1680×1822 @2x` | fine | Full sweep (tall desktop) |
| **T2** `seam` | `767`/`768px` (+ `1024×768`) | both | Full sweep (seam/drawer) |

- **Four themes**
  ([`tokens-and-themes.md`](../../../clients/web/skills/design-ui/references/components/tokens-and-themes.md)):
  `terminal-one-dark` (default; test first), `default`, `terminal`,
  `warm-paper`. Pair `terminal-one-dark` (dark) + light; check all 4,
  `data-contrast="more"`, and `forced-colors: active` on full sweeps
  (`light-dark()`, `data-scheme` != `data-theme`). Reserve
  `--imp-warn`/`--imp-danger` for actionable breaches.
- **Eight mutually exclusive states** (`!error && !hasLkg` for cold load):
  `loading`, `empty` (true empty vs. `Clear filters`), `populated`, `error`,
  `offline / stale`, `pending` (`0 ms`), `clarifying` (open, options intact),
  `answered` (calm waiting strip).

## 5. Adversarial Fixtures, Proof & Scorecard

Open every submitted PNG via `read_file` (`clients/web/scripts/cdp_capture.ts`,
`IMP_REQUIRE_CDP=1`). Audit `./tools/verify/verify_ui_fast.sh`,
`./tools/verify/doctor.sh --ui-only --strict`, `clients/web/tests/invariants.test.ts`,
`clients/web/tests/scroll_contract.test.ts`, and `clients/web/tests/craft_tier_a.ts` receipts as
applicable.

- **Adversarial fixtures:** 80-char shared-prefix options, 120-char paths,
  unspaced dotted keys, `0`/`null`/stale, `max <= min` meters, 4-digit counts,
  RTL (`dir="rtl"`), `--imp-text-scale: 1.5`; video/frame strip for scroll,
  streaming, drag, or transitions.
- **Scorecard:** Emit `Tier: top-tier | second-tier`, `Score: X/24 (zeros: N)`
  (or applicable items), compact `R1`–`R12` table citing viewport/theme +
  `file:line` for every score `< 2`, and exact PNGs opened via `read_file`.
