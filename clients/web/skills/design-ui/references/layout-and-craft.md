# Reference: Layout, Visual Craft, Themes & Viewports

Static hierarchy, spacing, typography, themes, truncation, responsive layout,
and zero-overlap rules. Every token lives in `clients/web/theme/tokens.css` (never read
private primitives in `clients/web/theme/scales.css` directly).

## 1. The 6-Line Pre-Code Design Brief

Post before editing `.ts`/`.css` on any new or redesigned surface (subsumes the
2-line UI Generalization Check):

```text
1. Purpose & 5s question: [archetype] - one question + 1 primary action (or read-only).
2. Data & single source: Store entity/projection, shared count/classifier fn (+ siblings),
   unit, denominator, window, and as_of sample-freshness source.
3. Sibling scan & reuse: grep packages/*/ui/ -> reuse | extend | compose |
   extract (rule of two) | local (1-line reason).
4. Layout & budgets: bands at 443x862 first, then 851x785 foldable & 1440x900/1680x1822
   desktop (+ 600px split); <= 5 regions, <= 1 primary CTA/region, <= 1 filter box,
   collapsed defaults, and never-truncate list.
5. Verbs & states: each button's canonical verb, door (read|two-way|one-way), resolving
   vs. non-resolving 0ms behavior, storage path, applicable 8 states.
6. Verification matrix: viewports, themes (terminal-one-dark + light), adversarial
   fixtures, CDP suite, and screenshot/video proof.
```

Stop at line 2 if you would scrape prose or invent boilerplate — fix the schema
first.

## 2. Visual Hierarchy, Density & Spacing Rhythm

- **Squint test:** The single focal region, secondary groups, and major
  boundaries must read clearly without reading text.
- **Single-row chrome & content floor:** Merge the 1-word title with tabs and
  actions onto **one** row. Pinned chrome leaves **`>= 65%`** viewport height on
  mobile (`375×812`, `443×862`) and **`>= 75%`** on desktop (`1440×900`,
  `1024×768`).
- **4px density-scaled spacing:** Prefer `gap` (via `<imp-stack>`, `<imp-grid>`,
  or flex/grid) over child margins; put more space *above* a heading than
  *below* it. Scale by numeric `--imp-density` (`DENSITY_PRESETS` in
  `clients/web/theme/theme.ts`: `0.85` compact, `1` default, `1.15` comfortable, clamped
  `0.8..1.25`; never `[data-density]` selectors): `--imp-space-0` (`0`),
  `--imp-space-0h` (`2px`), `--imp-space-1` (`4px`), `--imp-space-2` (`8px`),
  `--imp-space-3` (`12px`), `--imp-space-4` (`16px`), `--imp-space-5` (`20px`),
  `--imp-space-6` (`24px`), `--imp-space-8` (`32px`), `--imp-space-10`
  (`40px`), `--imp-space-11` (`44px`), `--imp-space-12` (`48px`),
  `--imp-space-16` (`64px`).
- **Row vs. card density** (`--imp-density: 1`, `--imp-text-scale: 1`):
  - Scan rows (lists, tables, suites, devices): **`<= 40px` (1L)** desktop,
    **`<= 56px` (`<= 2L`)** mobile (`<= 48px` coarse settings rows),
    hairline-separated, `var(--imp-space-0h)`–`var(--imp-space-1)` block and
    `var(--imp-space-2)`–`var(--imp-space-3)` inline/panel padding.
  - **`<imp-decision-card>` is exempt** from the 1-line clamp so questions,
    options, and trade-offs wrap legibly.
  - Read-only `<imp-badge>`: **`20-24px`**. Fine-pointer controls:
    `--imp-control-xs` (`24px`), `--imp-control-sm` (`28px`),
    `--imp-control-md` (`34px`), `--imp-control-lg` (`40px`).
  - Collapse passing/idle/secondary sections by default. Match `<imp-skeleton>`
    and transient indicator slots to real content (`CLS <= 0.01`).
- **Decoupled hit areas:** Meet `>= 44×44px` (`--imp-touch-min`) only under
  `@media (any-pointer: coarse)` via whole-row tap, `::after` hit-slop, or
  `forced-colors: none`-gated transparent-border `background-clip: padding-box`
  — never inflated padding, `0px` sibling overlap, `>= 8px` visual gap,
  unclipped `:focus-visible` (`outline-offset: -2px` inside clipped rows,
  `--imp-focus-ring`).
- **Alignment & geometry:** CSS `subgrid` aligns key/value rows within `<= 1px`
  of inputs. Set `min-inline-size: 0` on flex/grid children. Radii:
  `--imp-radius-xs`, `--imp-radius-sm` (`6px`), `--imp-radius-md` (`8px`),
  `--imp-radius-lg` (`12px`), `--imp-radius-xl`, `--imp-radius-full`, and
  `--imp-radius-concentric` (on `[data-concentric]`). Icons: `<imp-icon>` with
  `currentColor`, `--imp-icon-stroke` (`1.5px`), `--imp-icon-sm` (`14px`),
  `--imp-icon-md` (`16px`), `--imp-icon-lg` (`18px`); keep icon-side button
  padding `~2px` tighter. Images: `outline: 1px solid var(--imp-border);
  outline-offset: -1px` plus intrinsic dimensions/aspect ratio.

## 3. Typography Scale & Anti-Orphaning

All font sizes scale with user-owned `--imp-text-scale` (`0.85..2`). Separate
roles with **weight and ink tone** before jumping sizes:

| Role | Size Token (at `1×`) | Weight / Leading | Ink Token |
| --- | --- | --- | --- |
| Micro label / badge (hard floor) | `--imp-fs-2xs` (`11px`) | `--imp-fw-medium` (`500`) | `--imp-fg-muted` / `--imp-fg-subtle` |
| Caption / meta / table aux | `--imp-fs-xs` (`12px`) | `--imp-fw-regular` (`400`) | `--imp-fg-muted` |
| Dense control / compact row | `--imp-fs-sm` (`13px`) | `--imp-fw-regular` / `--imp-fw-medium`, `--imp-lh-control` (`1.35`) | `--imp-fg` |
| Body baseline | `--imp-fs-base` (`14px`) | `--imp-fw-regular`, `--imp-lh-prose` (`1.5`) | `--imp-fg` |
| Section heading | `--imp-fs-md` (`16px`) | `--imp-fw-semibold` (`600`), `--imp-lh-heading` (`1.2`) | `--imp-fg` |
| Pane / dialog title | `--imp-fs-lg` (`18px`) | `--imp-fw-semibold`, `--imp-track-display` | `--imp-fg` |
| Display / KPI headline | `--imp-fs-xl` (`clamp(18..22px)`) | `--imp-fw-semibold`, `--imp-track-display` | `--imp-fg` |

- **Fonts & measure:** `--imp-font-sans` for UI/prose; `--imp-font-mono` +
  `--imp-lh-code` (`1.45`) for code/logs/diffs/keys; `--imp-fg-disabled` only on
  disabled controls. Cap prose at `var(--imp-measure)` (`68ch`). Use
  `text-wrap: balance` on headings, `text-wrap: pretty` on prose (never
  `balance` on `<p>`).
- **Numerals & orphans:** `font-variant-numeric: tabular-nums` on counters,
  metrics, timers, and tables. Keep timestamps, badges, and `value + unit`
  `white-space: nowrap`. **Zero hanging separators** (`·`, `|`) at line breaks.
  Never end-align multi-line prose.

## 4. The Truncation Contract

| Tier | Applies To | Rule |
| --- | --- | --- |
| **NEVER truncate** | Decision options & trade-offs, CTAs, `one-way` confirm targets/URLs, error causes/exit codes, KPI values/units, placeholders, validation errors, active tabs | Wrap naturally or shorten authored copy (`New secret…`, `Paste redirect URL…`). Never slice at char caps or use `"Accept default"`. |
| **Middle / start** | File paths, URLs, long branch/config paths | Keep trailing filename/leaf; `direction: ltr; unicode-bidi: isolate`; full text in `title` + copy. |
| **Wrap anywhere** | Unspaced dotted keys, hashes, CLI commands, error tokens | `overflow-wrap: anywhere; min-inline-size: 0` (no `375px` overflow). |
| **Clamp + disclose** | Scan-row titles (1L desktop / 2L mobile), setting descriptions (2L), previews | Full text 1 tap away; never glue a second sentence after an ellipsis. |

## 5. Dark-First & All-4-Theme Discipline

- **Cascade (`clients/web/theme/layers.css`):** `@layer reset, tokens, base, components,
  widgets;`. Put all plugin CSS (incl. lazy `adoptedStyleSheets`) in
  `@layer widgets`. Skip redundant `[hidden]` rules (`clients/web/theme/base.css` owns
  it unlayered).
- **Four themes:** `terminal-one-dark` (default, dark-first), `default`,
  `warm-paper`, and `terminal`. Verify across all four (dark and light).
- **Seven user-owned axes (`clients/web/theme/theme.ts`):** `colorScheme`
  (`light | dark | system` -> `html[data-scheme='light']` /
  `html[data-scheme='dark']`; `data-theme` holds theme ID, never scheme),
  `data-contrast` (`normal | more`), `--imp-density` (`0.8..1.25`),
  `--imp-text-scale` (`0.85..2`), `data-motion` (`full | reduce`), `dir`
  (`ltr | rtl`), and `forced-colors: active`.
- **Surfaces (~60/30/10):** `--imp-bg` -> `--imp-surface-1` -> `--imp-surface-2`
  -> `--imp-surface-3` -> `--imp-surface-4` -> `--imp-surface-overlay`
  (`--imp-scrim` for backdrops), with `--imp-border-subtle`, `--imp-border`,
  `--imp-border-strong`, and `--imp-shadow-1` / `--imp-shadow-2` /
  `--imp-shadow-3` (shadows for elevation, borders for structure).
- **Accent & status ink:** `--imp-accent-fg` on `--imp-accent`;
  `--imp-on-accent-soft` on `--imp-accent-soft`; `--imp-accent-text` (never
  `--imp-accent`) for body/link text. Pair `--imp-ok-soft`, `--imp-warn-soft`,
  `--imp-danger-soft`, `--imp-info-soft` with `--imp-on-ok-soft`,
  `--imp-on-warn-soft`, `--imp-on-danger-soft`, `--imp-on-info-soft`; solid
  fills with `--imp-ok-fg`, `--imp-warn-fg`, `--imp-danger-fg`, `--imp-info-fg`.
  States: `--imp-state-hover`, `--imp-state-press`, `--imp-state-selected`.
- **WCAG AA:** `>= 4.5:1` body/label/placeholder; `>= 3.0:1` large text, icons,
  control borders, and `:focus-visible` (`clients/web/tests/density_audit.ts`).
- **Craft bans:** Zero kickers/eyebrows, nested bordered cards, gradient text,
  **one-sided `2-4px` accent bars on rounded boxes** (use uniform subtle
  `color-mix` border + status dot), emoji icons in chrome (use `<imp-icon>`),
  decorative logos, raw `#hex`/`rgb()`/`oklch()`/`!important`, or physical
  directional CSS (use `inline-start`/`inline-end`/`block-start`/`block-end`/
  `min-inline-size`/`max-inline-size`).

## 6. Container-First Breakpoints & 6-Viewport Tiered Matrix

**Mobile-first, with desktop and unfolded foldable equally first-class.** Draft
at `443×862` for ruthless priority; expand to `851×785`, `1440×900`, and
`1680×1822` with true multi-column density — aligned `<imp-table>` columns, 2–3
column `<imp-grid>` small multiples, docked `<imp-split>` panes, bounded inputs,
and `68ch` prose — **never** a stretched mobile stack.

- **Container-first:** Use `@container (max-inline-size: 40rem)` (`32.5rem` for
  sub-tables) so docked panes adapt to their own width. Reserve viewport
  `@media` for shell chrome and pointer/motion/contrast.
- **Exact mobile seam:** `resolveViewportTier` (`clients/web/core/focus.ts`): `mobile`
  (`< 768px`), `compact` (`768..1023px`), `medium` (`1024..1279px`), `wide`
  (`>= 1280px`). Write `max-width: 767.98px` (never `767px` or `768px`).
  Decouple `@media (any-pointer: coarse)` hit sizing from narrow stacking.

| Tier / ID | Size & DPR | Pointer | Tier | Catches | When Run |
| --- | --- | --- | --- | --- | --- |
| **T1** `m375` | `375×812 @2x` | coarse | `mobile` | Narrow phone overflow, clipped placeholders | Every UI CDP run |
| **T1** `m443` | `443×862 @2.44x` | coarse | `mobile` | Primary phone, fractional-DPR sticky seams, gesture bar | Every UI CDP run |
| **T1** `m443-kb` | `443×511 @2.44x` | coarse | `mobile` KB-up | Submit reachability, composer, above-the-fold rows | Forms, modals, feeds, drawers |
| **T1** `c851` | `851×785 @2.44x` | coarse | `compact` | Foldable/tablet: contiguous nav, 2-col grids, trailing drawer | New/changed views |
| **T1** `split600` | `600px` `@container` in `1440×900` | fine | narrow pane | Missing `@container` rules & fine-pointer density | Split panes & settings |
| **T1** `d1440` | `1440×900 @1x` | fine | `wide` | Desktop density, tight vertical fold, docked splits | Every UI CDP run |
| **T2** `d1680` | `1680×1822 @2x` | fine | tall `wide` | Tall desktop: plot ratios, no stretched stacks | Full sweep / merge gate |
| **T2** `seam` | `767`/`768px` (+ `1024×768`) | both | seam / `medium` | `767.98px` boundary & `1024px` drawer-trail | Full sweep / merge gate |

Verify Tier 1 across all 4 themes (incl. `terminal-one-dark` dark + light,
`data-contrast="more"`, `forced-colors: active` via `clients/web/tests/craft_tier_a.ts`
and `clients/web/tests/density_audit.ts`).

## 7. Zero-Overlap, Stacking, Sticky & Safe-Area Contract

1. **7-step z-index ladder:** `--imp-z-base` (`0`), `--imp-z-raised` (`1`),
   `--imp-z-sticky` (`2`; nested `< chrome`), `--imp-z-chrome` (`10`),
   `--imp-z-float` (`20`), `--imp-z-sheet` (`30`), `--imp-z-toast` (`40`).
   Popovers/menus/dialogs use browser **Top Layer** (never `z-index: 9999`).
2. **Sticky headers:** Opaque surface token, `overflow-x: clip` only on
   non-scrolling wrappers (never with `overflow-y: auto`),
   `box-shadow: 0 -2px 0 var(--imp-surface-2)` (`none` in
   `forced-colors: active`) to seal `dpr: 2.44` seams, matching
   `scroll-padding-block-start`, collapsed sections non-sticky, and
   `attachStickySections` (`clients/web/components/section.ts`) re-measuring on
   `ResizeObserver`, `matchMedia`, and async/lazy mount.
3. **Bottom clearance:** Pad from `safeWorkRect` (`var(--imp-reserve-bottom)` +
   `env(safe-area-inset-bottom)`) so the last row clears the floating Omnibox
   and bottom bar at `maxScrollTop`. Keep flanks `pointer-events: none`.
4. **Full-bleed safe area:** Paint `html`/`body` with `100dvh`,
   `viewport-fit=cover`, `env(safe-area-inset-bottom)`, and synced `theme-color`
   — zero uncovered strip behind the mobile gesture bar.

## Upstream Attribution & Licenses

`anthropics/skills` (`frontend-design`, **Apache-2.0**) ·
`vercel-labs/web-interface-guidelines` (**MIT**) · `pbakaus/impeccable`
(`layout`, `typeset`, `colorize`, `craft-floor`, **Apache-2.0**) ·
`Dammyjay93/interface-design` (**MIT**) ·
`jakubkrehel/make-interfaces-feel-better` (`typography`, `surfaces`, `icons`,
**MIT**).
