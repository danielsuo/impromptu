---
name: web-ui-design
description: >-
  Overall web UI direction, anti-slop planning, UI copy, semantic HTML,
  accessibility/keyboard/focus, forms, Intl formatting, URL state, and terse
  file:line audits (Anthropic frontend-design + Vercel web-design-guidelines).
  Use when starting a UI brief, planning visual direction/copy, or auditing
  HTML/a11y/forms/state/performance. Don't use for Impromptu .layout.json/widget
  plumbing (create-layout), reusable widget archetypes (ui-widgets), stateful
  interaction mechanics (ui-interactions), static CSS typography/colors/surfaces
  (ui-craft), or motion/transitions (ui-animations).
license: Apache-2.0 AND MIT
tags:
  - web-ui
  - frontend-design
  - web-design-guidelines
  - accessibility
  - a11y
---

# Web UI Design & Audit Guidelines

Top-level aesthetic direction and technical quality floor combining **Anthropic
`frontend-design`** and **Vercel `web-design-guidelines`**, plus **Interface
Design**'s pre-code intent & native-first discipline.

## MECE Boundary (When to Use Which `ui/skills/` Skill)

-   **Use `web-ui-design`** (this skill): Overall aesthetic brief, anti-slop
    direction, UI copy, semantic HTML, ARIA/keyboard/focus, forms, URL state,
    `Intl.*`, virtualization, media CLS, and `file:line` compliance audits.
-   **Don't use `web-ui-design` for**:
    -   Impromptu View Classes & View Instances, dashboard encoding rules, Store
        data modeling, `ViewSpec` / `UiDocument` validation, or class/instance
        lifecycle -> load **`views`** (`ui/skills/views/SKILL.md`, paired with
        **`ui-construct`** for live SSE build choreography).
    -   Impromptu `.layout.json` layouts, splits, Workbench panes / `[[widgets]]`
        wiring, or cross-pane layout chrome -> load **`create-layout`**
        (`ui/skills/create-layout/SKILL.md`).
    -   Reusable widget archetypes (reconciled tables, multi-segment SVG charts,
        `<select>`/trees, split detail panes) -> load **`ui-widgets`**
        (`ui/skills/ui-widgets/SKILL.md`).
    -   Stateful interaction mechanics (latched pull-to-refresh, `0ms`
        optimistic dismiss, command palette, URL state, scroll/focus retention)
        -> load **`ui-interactions`** (`ui/skills/ui-interactions/SKILL.md`).
    -   Static visual craft (spacing rhythm, typography, OKLCH colors, dark
        elevation, concentric radii, shadows, icons) -> load **`ui-craft`**
        (`ui/skills/ui-craft/SKILL.md`).
    -   Dynamic motion, curves, springs, `@starting-style`, GPU rules, or
        `prefers-reduced-motion` -> load **`ui-animations`**
        (`ui/skills/ui-animations/SKILL.md`).

Match the project's existing styling system; never introduce a second one.

--------------------------------------------------------------------------------

## 1. Aesthetic Direction & Anti-Slop (Anthropic `frontend-design`)

-   **Ground in the subject**: Identify the human, their primary verb/task, and
    the real product domain before designing. A live operational workbench looks
    nothing like an editorial showcase.
-   **7-field Intent Checkpoint** (`interface-design`): Before writing a view,
    settle `Intent` (who/task/feel) · `Hierarchy` (single focal point) ·
    `Palette` (domain-named tokens) · `Depth` (one strategy) · `Surfaces`
    (elevation steps) · `Typography` (faces/roles) · `Spacing` (4px density).
-   **Work in two passes**: Draft a short token & layout plan (**Color** 4–6
    named tokens, **Type** 1–2 families, **Layout** alignment + compact ASCII
    wireframe, **Principles**); review it against boilerplate defaults and
    revise before writing code.
-   **Spend boldness in one place**: Let one focal element or orchestrated
    moment lead; keep everything around it quiet and disciplined.
-   **Reject AI-slop tells** (unless the brief explicitly requests them):
    -   Warm cream (`#F4F1EA`) + serif display + terracotta (`#D97757`), or
        near-black + single acid-green/vermilion accent.
    -   Generic SaaS card-kit repetition (uniform rounded-card grids, hero-stat
        clichés), `01/02/03` numbering on non-sequences, `→` appended to every
        CTA, or monospace used as costume rather than code/data/metrics.
-   **Write sharp UI copy**: Plain active-voice verbs matching the outcome
    (`"Save changes"`, not `"Submit"`; `"Publish"` -> toast `"Published"`).
    Error and empty states explain what failed and the exact next action—never
    apologize or stay vague.

--------------------------------------------------------------------------------

## 2. Native-First Controls & Reuse (`interface-design`)

1.  **Native HTML first**: `<button>` for actions, `<a href>` for navigation,
    `<label>`, `<dialog>`, `<details>`—never `<div onClick>`.
2.  **Headless primitives over hand-rolling**: For comboboxes, dialogs,
    popovers, menus, or tabs, compose an accessible primitive rather than
    re-implementing focus traps and ARIA roles. If hand-rolling, ship the full
    keyboard (`Tab`, arrows, `Enter`, `Escape`), focus-return, and ARIA
    contract.
3.  **Rule of two (`>= 2` views)**: Replace repeated styles or behaviors shared
    by two or more views with a shared component, helper, or token; keep a
    single genuinely domain-unique surface local (never speculative 1-caller
    wrappers).

--------------------------------------------------------------------------------

## 3. Technical, Accessibility & Platform Floor (Vercel `web-design-guidelines`)

### Accessibility & Focus

-   Icon-only buttons require `aria-label`; form controls require `<label>` or
    `aria-label`; decorative icons require `aria-hidden="true"`; async status
    updates (toasts, validation) require `aria-live="polite"`.
-   Hierarchical headings (`<h1>`–`<h6>`), `scroll-margin-top` on anchors,
    Cmd/Ctrl/middle-click support on links, and full keyboard handlers.
-   Visible `:focus-visible` rings on every interactive control; never
    `outline: none` without an unmistakable replacement. Sticky headers/overlays
    must not obscure focused elements.

### Forms, Content Handling & State

-   Set proper `type`, `inputmode`, and `autocomplete` (`off` on non-auth
    fields); clickable labels (`htmlFor`); never block paste (`onPaste` +
    `preventDefault`); `spellCheck={false}` on emails, IDs, and codes.
-   Keep submit enabled until the request starts; render errors inline next to
    fields and focus the first invalid field; warn before discarding unsaved
    edits.
-   Handle empty, loading, error, and extreme-length inputs (`truncate`,
    `line-clamp-*`, break long words). Confirm or provide undo on destructive
    actions.
-   Sync shareable filters, tabs, pagination, and active panels to URL query
    params.

### Copy Mechanics, Media, Performance & i18n

-   Use `…` (not `...`), curly quotes, `&nbsp;` (`10&nbsp;MB`, `⌘&nbsp;K`),
    `"Loading…"` on pending states, and `translate="no"` on brand names,
    identifiers, and code tokens.
-   Give `<img>` explicit `width`/`height` (zero CLS), `loading="lazy"` below
    the fold, and prefer `<video autoplay muted loop playsinline>` over GIFs.
-   Virtualize lists `>50` items (`content-visibility: auto` or windowing);
    never interleave DOM layout reads and writes inside render loops.
-   Set `touch-action: manipulation`, `overscroll-behavior: contain` on modals
    and drawers, `env(safe-area-inset-*)` on full-bleed views, `color-scheme`
    +   `<meta name="theme-color">`, and explicit background/color on
        `<select>`.
-   Format dates, times, numbers, and currency via `Intl.DateTimeFormat` and
    `Intl.NumberFormat`—never hardcoded formats.

--------------------------------------------------------------------------------

## 4. Technical Audit Output Format

Inspect real states (hover, focus-visible, active, disabled, loading, empty,
error, light/dark, `<=768px` mobile, `+30–50%` text expansion) and emit terse
findings grouped by file (`✓ pass` when clean):

```text
## src/Button.tsx
src/Button.tsx:42 - icon button missing aria-label
src/Button.tsx:55 - missing :focus-visible replacement for outline: none
```

## Library-First Component Composition & Generalization Check

Before authoring or editing any UI HTML, CSS, or interaction, record the
mandatory 2-line **UI Generalization Check** against the canonical Pattern ->
Shared Primitive map (`specs/visual-style.md` §7):

1.  **Sibling scan**: Grep all `plugins/*/ui/` for every other view or surface
    sharing the element or interaction (never only the page named).
2.  **Abstraction call**: Reuse/extend the owning `@imp/components` or
    `@imp/core` primitive, extract a new one into `ui/components/` or `ui/core/`
    on the rule of two (`>= 2` views; never speculative 1-caller wrappers or
    cross-plugin `plugins/<a>/ui` -> `plugins/<b>/ui` imports), or stay local
    with a 1-line domain-unique rationale. Split large migrations into a
    shared-primitive-first slice plus an immediately queued sibling-adoption
    slice; graduate any `2x`-repeated UI feedback into a shared primitive +
    verifier check.

Compose `@imp/components` primitives (`ui/components/`: `<imp-feed>`,
`<imp-composer>`, `<imp-table>`, `<imp-list>`, `<imp-row>`, `<imp-omnibox>`,
`<imp-field>`, `<imp-dialog>`, `<imp-button>`, `<imp-state-card>`,
`<imp-confirm-gate>`) so ARIA roles, focus management, and light/dark tokens
remain uniform across every surface.

## Upstream Attribution & Licenses

`anthropics/skills` (`frontend-design`, **Apache-2.0**) ·
`vercel-labs/web-interface-guidelines` (**MIT**; skill wrapper in
`vercel-labs/agent-skills`) · `Dammyjay93/interface-design` (Intent & Reuse
sections, **MIT**).
