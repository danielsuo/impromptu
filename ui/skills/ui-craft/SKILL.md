---
name: ui-craft
description: >-
  Static web UI visual craft only: spatial rhythm, 4px spacing scale, hit
  areas, typographic ratio scales, hierarchy, OKLCH color ramps, dark-mode
  surface elevation, concentric radii, shadow-borders, and static icon polish
  (Impeccable + Interface Design + Make Interfaces Feel Better). Use when
  styling static layouts, typography, palettes, borders, cards, or themes.
  Don't use for overall direction/a11y/forms (web-ui-design), widget-type
  patterns (ui-widgets), stateful interaction mechanics (ui-interactions),
  motion/transitions (ui-animations), or Impromptu .layout.json/widget wiring
  (create-layout).
license: Apache-2.0 AND MIT
tags:
  - ui-craft
  - typography
  - color-tokens
  - spacing
  - surfaces
  - dark-mode
---

# UI Craft: Static Layout, Typography, Color & Surfaces

Static visual craft rules synthesized from **`pbakaus/impeccable`** (`layout`,
`typeset`, `colorize`, `craft-floor`), **`Dammyjay93/interface-design`**, and
**`jakubkrehel/make-interfaces-feel-better`** (`typography`, `surfaces`,
`icons`).

## MECE Boundary

-   **Use `ui-craft`** (this skill): Static CSS/visual craft—spacing rhythm,
    proportions, hit areas, type scales, hierarchy, OKLCH color tokens,
    dark/light surface layering, concentric radii, shadow-borders, image
    outlines, and icons.
-   **Don't use `ui-craft` for**:
    -   Overall aesthetic brief, UI copy, semantic HTML, a11y, forms, `Intl.*`,
        or `file:line` compliance audits -> **`web-ui-design`**.
    -   Reusable widget archetypes (reconciled tables, SVG charts, collapsible
        trees, split detail panes) -> **`ui-widgets`**.
    -   Stateful interaction mechanics (latched pull-to-refresh, `0ms`
        optimistic dismiss, keyboard/palette, URL state, scroll/focus retention)
        -> **`ui-interactions`**.
    -   Motion, easing curves, springs, `@starting-style`, GPU performance, or
        `prefers-reduced-motion` -> **`ui-animations`**.
    -   Impromptu View Classes/Instances, dashboards, Store data modeling, or
        `ViewSpec` / `UiDocument` lifecycle -> **`views`**
        (`ui/skills/views/SKILL.md`); `.layout.json` layouts, Workbench panes,
        or `[[widgets]]` -> **`create-layout`**.

--------------------------------------------------------------------------------

## Reuse Library Components & Primitives First

Before styling bespoke cards, message boxes, feeds, tables, or controls,
compose `@imp/components` (`createFeed`, `createComposer`, `createItemRow`,
`createCard`, `createTable`, `createBadge`, `createIcon`, `createPopup`,
`createStateCard`) so `--imp-*` surface elevation, spacing, radii, and
light/dark contrast stay uniform across all surfaces.

--------------------------------------------------------------------------------

## 1. Layout, Spatial Rhythm & Hit Areas

-   **Squint test**: Blur your eyes—the single focal element, secondary groups,
    and major boundaries must read clearly without reading text.
-   **4px base scale**: Step all spacing from `4px`
    (`4, 8, 12, 16, 24, 32, 48`). Never invent arbitrary pixel gaps.
-   **Uneven breathing rhythm**: Group tightly related controls, then leave
    generous air between groups; put more space *above* a heading than *below*
    it. Prefer `gap` on flex/grid containers over child margins.
-   **Explicit high-density budgets & proportions** (`specs/visual-style.md`
    §4.2, at `--imp-density: 1`, `--imp-text-scale: 1`): Use compact `2–4px`
    row block padding (`8–12px` inline, `8–12px` panel padding; avoid `16–24px`
    airy card padding in operational panes). Scale via numeric `--imp-density`
    (`ui/theme/tokens.css`, `DENSITY_PRESETS` in `ui/theme/theme.ts`: `0.85`
    compact, `1` default, `1.15` comfortable, clamped `0.8..1.25`) — never
    `[data-density]` CSS selectors. Widths declare role (`280px` supporting
    sidebar vs `360px` peer split).
    -   *Repeating list/suite/table rows*: 1 line (`<= 40px`) desktop, max 2
        lines (`<= 56px`) mobile, hairline-separated; move secondary metadata
        into inline disclosure or a drawer/sheet (never 3–4 stacked metadata
        rows). Match skeleton/reserve heights to row heights (`CLS <= 0.01`).
    -   *Chrome & badges*: Single-row pinned top/section/drawer chrome leaving
        `>= 65%` of mobile (`375x812`/`443x862`) and `>= 75%` of desktop
        (`1440x900`) height for primary content. Keep read-only badges/chips
        `20–24px` painted height (`<= 24px`), never `--imp-touch-min`. Collapse
        passing, idle, and secondary sections by default.
    -   *Readable floor*: Keep visible text `>= 11px` (`--imp-fs-2xs`, scaled
        only when `--imp-text-scale < 1`) with WCAG AA contrast and `0px`
        horizontal overflow.
-   **Decoupled hit areas (never inflate visual padding)**: Meet `>= 44×44px`
    on `any-pointer: coarse` (`>= 24×24px` WCAG 2.5.8 floor, `24–34px`
    `--imp-control-xs..md` on fine-pointer desktop; never lock desktop rows to
    `--imp-touch-min`). Keep visuals compact via whole-row tap targets, a
    centered `::after` hit-slop pseudo-element, or transparent-border
    `background-clip: padding-box` + inset `box-shadow` gated on
    `forced-colors: none` (avoiding thick opaque borders in
    `forced-colors: active`), with zero overlapping sibling hit boxes and
    unclipped `:focus-visible` (`outline-offset: -2px` inside clipped rows).
-   **Flex truncation safety**: Set `min-width: 0` on flex children so text
    truncation never pushes sibling controls out of bounds.
-   **Visual craft bans**: Zero kickers/eyebrows above headings, zero nested
    cards, zero gradient text, zero one-sided accent bars on rounded boxes (use
    full borders, subtle tints, or leading icons), zero emoji icons, and style
    native browser surfaces (text selection, caret, scrollbars) from the
    palette.

--------------------------------------------------------------------------------

## 2. Typography & Visual Hierarchy

-   **Ratio-driven scale**: Step from a `14–16px` body floor using `1.2` (dense
    UI), `1.25` (product UI: `11 / 14 / 16 / 18 / 22 / 28px`), or `1.333`
    (expressive). Round to whole pixels on the `4px` grid.
-   **Weight & tone beat size**: At a single `14px` size, separate roles with
    weight and contrast—`value: 600 / primary`, `label: 500 / secondary`,
    `meta: 400 / muted`—across four text tiers (`primary`, `secondary`,
    `tertiary`, `muted`). Never leave flat two-tier text.
-   **Measure & optical tracking**: Keep prose at `45–75ch` (`<80ch`), tighten
    letter-spacing on large headings (floor `-0.04em`), and keep body leading
    comfortable (`~1.5`, tuned inversely with line width).
-   **Line breaks & numerals**:
    -   `text-wrap: balance` on headings and short blocks.
    -   `text-wrap: pretty` on body prose and captions to avoid lone tail words.
    -   `font-variant-numeric: tabular-nums` on live counters, prices, timers,
        and metric/table columns to eliminate horizontal jitter.
-   **Dark-mode & macOS rendering**: Apply `-webkit-font-smoothing: antialiased`
    on dark/macOS UI; compensate light text on dark backgrounds with slightly
    more leading, tracking, and one weight step if needed.
-   **Optical label centering**: Where supported, apply
    `text-box: trim-both cap alphabetic` on a block-level `<span>` label inside
    buttons (with `size-adjust` fallback metrics on `@font-face`), not on the
    flex container.

--------------------------------------------------------------------------------

## 3. Color Discipline & Surface Layering

-   **~60/30/10 distribution**: Dominant neutral canvas/structure (~60%),
    secondary surface tone (~30%), intentional semantic/brand accent (~10%).
    Name tokens semantically by domain/role (`--ink`, `--surface-elevated`).
-   **OKLCH ramps & WCAG AA**: Build palettes in OKLCH, lowering chroma near
    white and black. Verify `>=4.5:1` contrast for body/placeholder text and
    `>=3:1` for large text, icons, and focus indicators. On colored surfaces,
    tint secondary text from the surface/foreground hue—never washed-out gray.
    Always pair status color with a static icon, shape, or label.
-   **Dark-mode elevation (tonal steps, not heavy shadows)**:
    -   Step surface lightness subtly: `canvas -> +7% -> +9% -> +12%`.
    -   Keep sidebars on the same canvas background separated by a subtle
        border.
    -   Make inputs slightly *darker* than their surrounding surface to signal
        an inset typing area.
    -   Lift dropdowns and popovers one elevation step above their parent.
    -   Use low-opacity hairlines (`rgba(255,255,255,0.06–0.12)` dark; slightly
        higher light) rather than harsh solid hex borders.
-   **Shadows for elevation, borders for structure**: For cards and elevated
    controls, prefer layered transparent `box-shadow` rings (adapting cleanly
    over any background) while keeping real CSS borders for layout dividers,
    tables, and accessible input outlines:

    ```css
    :root {
      --shadow-border:
        0 0 0 1px oklch(0 0 0 / 0.06),
        0 1px 2px -1px oklch(0 0 0 / 0.06),
        0 2px 4px 0 oklch(0 0 0 / 0.04);
      --shadow-border-hover:
        0 0 0 1px oklch(0 0 0 / 0.08),
        0 1px 2px -1px oklch(0 0 0 / 0.08),
        0 2px 4px 0 oklch(0 0 0 / 0.06);
    }
    :root[data-theme="dark"] {
      --shadow-border: 0 0 0 1px oklch(1 0 0 / 0.08);
      --shadow-border-hover: 0 0 0 1px oklch(1 0 0 / 0.13);
    }
    ```

--------------------------------------------------------------------------------

## 4. Micro-Geometry, Images & Static Icons

-   **Concentric border radius**: When nested rounded surfaces sit within
    `padding <= 24px`, satisfy `outerRadius = innerRadius + padding` (e.g.
    `20px` card with `8px` padding wraps a `12px` inner element).
-   **Optical over geometric alignment**:
    -   Icon + text buttons: `iconSidePadding = textSidePadding - 2px`.
    -   Play triangles: shift `~2px` right so visual mass centers cleanly.
    -   Asymmetric stars/carets: tune SVG `viewBox` or nudge by `1px`.
-   **Image outlines**: Add an inset `1px` border that never shifts layout:
    `outline: 1px solid oklch(0 0 0 / 0.1)` (light) or `oklch(1 0 0 / 0.1)`
    (dark) with `outline-offset: -1px`. Never use tinted neutrals or accent
    colors.
-   **Static icon consistency**: Match stroke width to adjacent text weight
    (`1.5px` beside `400`, `2px` beside `600`); keep one icon library per
    surface. Use a single `currentColor` SVG recolored via CSS color/opacity
    across states (outline default, filled active).
-   **Token-backed component reuse**: Compose `@imp/components` primitives
    (`createFeed`, `createItemRow`, `createCard`, `createBadge`, `createIcon`)
    styled with `--imp-*` tokens rather than duplicating inline-styled cards.

## Upstream Attribution & Licenses

`pbakaus/impeccable` (`layout`, `typeset`, `colorize`, `craft-floor`,
**Apache-2.0**) · `Dammyjay93/interface-design` (**MIT**) ·
`jakubkrehel/make-interfaces-feel-better` (`typography`, `surfaces`, `icons`,
**MIT**).
