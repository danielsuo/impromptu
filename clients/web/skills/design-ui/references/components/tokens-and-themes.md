# Components: Tokens, Themes & Cascade

Canonical guide to all **158** live `--imp-*` tokens in `clients/web/theme/` (**44**
public semantic + **3** user-owned axis variables + **111** derived tokens, plus
**2** non-inheriting `@property` inputs), the **4** built-in themes, and the
**7** user-owned accessibility axes. Source of truth: `clients/web/theme/layers.css`,
`clients/web/theme/scales.css`, `clients/web/theme/tokens.css`, `clients/web/theme/base.css`,
`clients/web/theme/theme.ts`, and `clients/web/theme/themes/*.css`. Never read private
`--_scale-*` primitives outside `clients/web/theme/`.

## 1. Cascade & CSS Rules

- **Five-layer order (`clients/web/theme/layers.css`):**
  `@layer reset, tokens, base, components, widgets;`
- **Plugin CSS:** Wrap every plugin stylesheet — including lazy
  `adoptedStyleSheets` / `replaceSync` — in `@layer widgets`. Use logical
  properties (`inline-size`, `block-size`, `margin-inline-start`,
  `padding-block`), zero raw `#hex`/`rgb()`/`oklch()` literals, and zero
  `!important`.
- **Base guarantees (`clients/web/theme/base.css`):** `[hidden]` is enforced unlayered —
  never add redundant `[hidden] { display: none }` overrides. Global
  `:focus-visible` renders `outline: 2px solid var(--imp-focus-ring);
  outline-offset: 2px;`; never remove outlines without a token-backed ring.
- **Scheme-safe colors:** All theme colors use `light-dark(...)` in 100% sRGB
  OKLCH and `color-mix(in oklab, ...)`. Consume tokens directly instead of
  branching widget rules on `html[data-scheme='dark']`.

## 2. Four Built-In Themes

`clients/web/theme/theme.ts` defaults to `DEFAULT_THEME_ID = 'terminal-one-dark'` and
`DEFAULT_COLOR_SCHEME = 'dark'` (persisted under `THEME_STORAGE_KEY =
'imp:theme'`). Custom `ThemeManifest` JSON is capped at
`MAX_THEME_MANIFEST_BYTES = 16_384` and may override only the 44 public semantic
tokens (never user-owned accessibility axes).

| Theme ID (`data-theme`) | Character & Accent | `--imp-font-sans` | `--imp-measure` | Radii (`sm`/`md`/`lg`) |
| --- | --- | --- | --- | --- |
| `terminal-one-dark` | Default. Cool slate-blue surfaces (higher dark `L = 0.263..0.376`), crisp blue accent, custom chart palette | Monospace stack | `72ch` | `2px` / `2px` / `4px` |
| `default` | Calm porcelain light (`H=80`) & obsidian-graphite dark (`H=265`), slate-indigo accent | System sans stack | `68ch` | `6px` / `8px` / `12px` |
| `terminal` | Cool teal-tinted neutral surfaces, emerald-teal accent | Monospace stack | `72ch` | `2px` / `2px` / `4px` |
| `warm-paper` | Warm paper light & espresso dark, terracotta/amber accent | Inherited sans stack | `66ch` | `6px` / `8px` / `12px` |

**Test `terminal-one-dark` first:** Wider monospace glyphs expose clipped
placeholders and tight buttons early, and its `0.263` dark canvas catches subtle
contrast slips hidden on `default` (`0.140`). Check `terminal-one-dark` (dark)
plus a light theme, and all 4 on full sweeps.

## 3. Seven User-Owned Accessibility Axes

| Axis | Mechanism / Values | Authoring Rule |
| --- | --- | --- |
| Color scheme | `colorScheme`: `light \| dark \| system` -> `html[data-scheme='light']` / `html[data-scheme='dark']` | Rely on `light-dark()` tokens; never confuse `data-scheme` with `data-theme`. |
| Contrast | `data-contrast`: `normal \| more` (plus `prefers-contrast: more`) | Orthogonal WCAG AAA overlay (`--imp-border-width: 1.5px`, `--imp-border-subtle` -> `--imp-border`, preserves font & radii). |
| Density | `--imp-density`: `DENSITY_PRESETS` `0.85` compact / `1` default / `1.15` comfortable, clamped `0.8..1.25` | Use `--imp-space-*` and `--imp-control-*`; never hardcode pixel padding or `[data-density]` selectors. |
| Text scale | `--imp-text-scale`: clamped `0.85..2` | Use `--imp-fs-*` and `min-block-size` (never fixed `height`) so `1.5×`–`2×` text never clips. |
| Motion | `data-motion`: `full \| reduce` (`tokens.css` also honors `none` and `reduced`, plus `prefers-reduced-motion: reduce`) -> `--imp-motion-scale` (`0` or `1`) | Collapses spatial travel and press/overlay scales to `0 ms` / `1`; keeps `--imp-duration-fade` (`80ms`). |
| Direction | `dir`: `ltr \| rtl` | Logical CSS properties only; mirror directional arrows and slide sides. |
| Forced colors | `@media (forced-colors: active)` | Mapped in `clients/web/theme/base.css`; clear decorative `box-shadow` sticky-seam seals and keep real borders/outlines. |

## 4. Public 44-Token Semantic Contract

Overridable by `clients/web/theme/themes/*.css` and `ThemeManifest` (`32` color tokens +
`12` typography/shape/depth/motion tokens):

- **Surfaces & backdrop (7):** `--imp-bg` (canvas/stage), `--imp-surface-1`
  (chrome/quiet resting plane), `--imp-surface-2` (primary reading plane/cards),
  `--imp-surface-3` (recessed wells/controls in light, raised step in dark),
  `--imp-surface-4` (highest in-flow step), `--imp-surface-overlay` (floating
  popovers/dialogs/menus), `--imp-scrim` (modal backdrop).
- **Ink & borders (5):** `--imp-fg` (primary text), `--imp-fg-muted` (secondary
  labels/metadata), `--imp-fg-subtle` (tertiary/axis/timestamps; `|dL| >= 0.060`
  from muted), `--imp-border` (quiet `1px` divider), `--imp-border-strong`
  (WCAG 1.4.11 `>= 3:1` control boundary).
- **Accent & status (7):** `--imp-accent` (primary fill/active indicator),
  `--imp-accent-fg` (ink *on* solid `--imp-accent`), `--imp-accent-text`
  (contrast-tuned accent for links/body text), `--imp-ok`, `--imp-warn`,
  `--imp-danger`, `--imp-info`.
- **Data-viz (13):** CVD-safe, status-separated categorical `--imp-chart-1`,
  `--imp-chart-2`, `--imp-chart-3`, `--imp-chart-4`, `--imp-chart-5`,
  `--imp-chart-6`, `--imp-chart-7` plus neutral graphite `--imp-chart-8`
  (`Other`); sequential `--imp-chart-seq-low`, `--imp-chart-seq-mid`,
  `--imp-chart-seq-high`; diverging `--imp-chart-div-neg`,
  `--imp-chart-div-pos`.
- **Type, shape, depth & motion (12):** `--imp-font-sans`, `--imp-font-mono`,
  `--imp-measure` (`68ch` default), `--imp-border-width` (`1px`),
  `--imp-radius-sm` (`6px`), `--imp-radius-md` (`8px`), `--imp-radius-lg`
  (`12px`), `--imp-shadow-1`, `--imp-shadow-2`, `--imp-shadow-3` (light layered
  key+ambient; dark `1px` top-edge highlight), `--imp-ease-standard`,
  `--imp-ease-spring` (critically damped, `zeta = 1.0`, `0%` overshoot).

## 5. Derived Tokens (111) & `@property` Inputs (2)

All derived tokens recompute live in `clients/web/theme/tokens.css` from the 44 public
tokens and the 3 user-owned axis variables (`--imp-density`, `--imp-text-scale`,
`--imp-motion-scale`):

- **Hairlines, states & focus (10):** `--imp-border-subtle`,
  `--imp-edge-highlight`, `--imp-state-hover`, `--imp-state-press`,
  `--imp-state-selected`, `--imp-accent-hover`, `--imp-focus-ring`,
  `--imp-selection`, `--imp-fg-disabled`, `--imp-scrollbar-thumb`.
- **Tonal containers, solid-fill inks & code roles (20):** Pair every `-soft`
  fill with its matching `--imp-on-*-soft` ink (`>= 4.5:1` normal, `>= 7:1` in
  `data-contrast='more'`), and every solid status fill with its `-fg` ink:
  - Accent: `--imp-accent-soft`, `--imp-on-accent-soft` (solid ink is
    `--imp-accent-fg`).
  - Status: `--imp-ok-soft`, `--imp-on-ok-soft`, `--imp-ok-fg`,
    `--imp-warn-soft`, `--imp-on-warn-soft`, `--imp-warn-fg`,
    `--imp-danger-soft`, `--imp-on-danger-soft`, `--imp-danger-fg`,
    `--imp-info-soft`, `--imp-on-info-soft`, `--imp-info-fg`.
  - Syntax/literal: `--imp-syntax`, `--imp-syntax-soft`, `--imp-on-syntax-soft`,
    `--imp-literal`, `--imp-literal-soft`, `--imp-on-literal-soft`.
- **Chart chrome & thresholds (6):** `--imp-chart-div-zero`, `--imp-chart-grid`,
  `--imp-chart-axis`, `--imp-chart-selection`, `--imp-chart-breach-warn`,
  `--imp-chart-breach-danger`.
- **Spacing (13, `× --imp-density`, integer-px):** `--imp-space-0` (`0`),
  `--imp-space-0h` (`2`), `--imp-space-1` (`4`), `--imp-space-2` (`8`),
  `--imp-space-3` (`12`), `--imp-space-4` (`16`), `--imp-space-5` (`20`),
  `--imp-space-6` (`24`), `--imp-space-8` (`32`), `--imp-space-10` (`40`),
  `--imp-space-11` (`44`), `--imp-space-12` (`48`), `--imp-space-16` (`64px`).
- **Typography (18):**
  - Sizes (`× --imp-text-scale`, `11px` hard floor): `--imp-fs-2xs` (`11px`),
    `--imp-fs-xs` (`12px`), `--imp-fs-sm` (`13px`), `--imp-fs-base` (`14px`),
    `--imp-fs-md` (`16px`), `--imp-fs-lg` (`18px`), `--imp-fs-xl`
    (`clamp(18px..22px)`).
  - Weights: `--imp-fw-regular` (`400`), `--imp-fw-medium` (`500`),
    `--imp-fw-semibold` (`600`).
  - Line heights: `--imp-lh-heading` (`1.2`), `--imp-lh-control` (even-px),
    `--imp-lh-row` (even-px), `--imp-lh-prose` (`1.5`), `--imp-lh-code`
    (`1.45`).
  - Tracking: `--imp-track-display` (`-0.018em`), `--imp-track-body`
    (`-0.005em`), `--imp-track-caps` (`0.05em`).
- **Derived radii (4) + `@property` inputs (2):** `--imp-radius-xs`
  (`max(0, sm - 2px)`), `--imp-radius-xl` (`min(lg * 1.3334, lg + 4px)`),
  `--imp-radius-full` (`9999px`), `--imp-radius-concentric` (recomputed on
  `[data-concentric]` / `.imp-concentric` from non-inheriting
  `--imp-radius-outer` and `--imp-radius-pad` in `clients/web/theme/scales.css`).
- **Controls, touch & icons (9):** `--imp-touch-min` (`44px`),
  `--imp-control-xs` (`24px`), `--imp-control-sm` (`28px`), `--imp-control-md`
  (`34px`), `--imp-control-lg` (`40px`) — all grow to prevent clipping at large
  `--imp-text-scale` and lift their floor to `44px` under
  `@media (any-pointer: coarse)`; `--imp-icon-sm` (`14px`), `--imp-icon-md`
  (`16px`), `--imp-icon-lg` (`18px`), `--imp-icon-stroke` (`1.5px`).
- **In-flow z-index ladder (7):** `--imp-z-base` (`0`), `--imp-z-raised` (`1`),
  `--imp-z-sticky` (`2`), `--imp-z-chrome` (`10`), `--imp-z-float` (`20`),
  `--imp-z-sheet` (`30`), `--imp-z-toast` (`40`). Anchored `[popover]` and
  `<dialog>` overlays live in the browser Top Layer and need no `z-index`.
- **Motion timings, curves & scales (15):** `--imp-duration-instant` (`0ms`),
  `--imp-duration-fast` (`110ms`), `--imp-duration-normal` (`150ms`),
  `--imp-duration-exit` (`100ms`), `--imp-duration-spatial` (`230ms`; `250ms`
  hard lint ceiling), `--imp-duration-fade` (`80ms`, preserved under reduced
  motion), `--imp-delay-loading` (`120ms`), `--imp-delay-tooltip` (`400ms`),
  `--imp-handoff-tooltip` (`300ms`), `--imp-ease-exit`, `--imp-ease-bounce`
  (`zeta = 0.80`, scroll rubber-band only), `--imp-scale-press` (`0.98`),
  `--imp-scale-press-wide` (`0.992`), `--imp-scale-overlay-enter` (`0.97`),
  `--imp-transform-origin` (`center`).
- **Safe-area, keyboard & reserved insets (9):** `--imp-inset-top`,
  `--imp-inset-right`, `--imp-inset-bottom`, `--imp-inset-left`,
  `--imp-inset-kb`, `--imp-reserve-top`, `--imp-reserve-bottom`,
  `--imp-reserve-start`, `--imp-reserve-end`. (Component-scoped sticky offset
  input: `--imp-sticky-base`, read by `clients/web/components/section.ts`.)

## 6. Contrast & Pairing Rules

- **WCAG AA:** `>= 4.5:1` body/badges/inputs/placeholders; `>= 3.0:1` large
  headings, icons, `--imp-border-strong`, and focus rings.
- **Calm until exception:** ~60% `--imp-bg`, ~30% `--imp-surface-1`..
  `--imp-surface-4`, ~10% accent/status. Reserve `--imp-warn`/`--imp-danger` for
  human-actionable problems; pair hue with text, shape, or `<imp-icon>`.
- **Accent ink:** `--imp-accent-text` on neutral surfaces, `--imp-accent-fg` on
  solid `--imp-accent`, `--imp-on-accent-soft` on `--imp-accent-soft`.
- **Badge height:** Never apply `--imp-control-xs` or `--imp-touch-min` to
  `<imp-badge>` (coarse pointers lift `--imp-control-*` to `44px` vs. `24px`
  cap).

## 7. Dead v1 & Hallucinated Token Traps

Fenced for `tools/verify/doctor.sh` `#11i` (see also
[anti-patterns.md](../anti-patterns.md)):

<!-- legacy-token-examples -->
| Wrong (Dead v1 / Hallucinated) | Right (Canonical v2) |
| --- | --- |
| `--imp-on-accent` | `--imp-accent-fg` (or `--imp-on-accent-soft` on `--imp-accent-soft`) |
| `--imp-accent` on body/link text | `--imp-accent-text` (WCAG AA text contrast) |
| `--imp-fw-normal`, `--imp-fw-bold` | `--imp-fw-regular`, `--imp-fw-semibold` |
| `--imp-ok-text` | `--imp-ok`, `--imp-on-ok-soft`, or `--imp-ok-fg` |
| `--imp-surface-canvas`, `--imp-surface-low`, `--imp-surface-base`, `--imp-surface-high`, `--imp-surface-highest` | `--imp-bg`, `--imp-surface-1`, `--imp-surface-2`, `--imp-surface-3`, `--imp-surface-4`, `--imp-surface-overlay` |
| `--imp-hairline`, `--imp-hairline-strong`, `--imp-muted`, `--imp-bad`, `--imp-ring-active` | `--imp-border-subtle`, `--imp-border`, `--imp-border-strong`, `--imp-fg-muted`, `--imp-danger`, `--imp-focus-ring` |
| `--imp-on-accent-container`, `--imp-accent-container` | `--imp-on-accent-soft`, `--imp-accent-soft` |
| `--imp-radius-pill` | `--imp-radius-full` |
| `--imp-dur-fast`, `--imp-dur-enter`, `--imp-dur-exit`, `--imp-dur-spring`, `--imp-ease-out` | `--imp-duration-fast`, `--imp-duration-normal`, `--imp-duration-exit`, `--imp-duration-spatial`, `--imp-ease-standard` |
| `--imp-z-dock`, `--imp-z-popover`, `--imp-z-modal`, `--imp-z-tooltip` | `--imp-z-chrome`, `--imp-z-float`, `--imp-z-sheet`, or browser Top Layer |
| `:root[data-theme="dark"]` | `html[data-scheme='dark']` (prefer `light-dark()` tokens) |
| `[data-density="compact"]` | Numeric `var(--imp-density)` via `--imp-space-*` |
<!-- /legacy-token-examples -->
