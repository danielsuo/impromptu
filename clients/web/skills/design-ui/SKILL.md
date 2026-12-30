---
name: design-ui
description: >-
  Design, structure, lay out, polish, and verify Impromptu UIs, dashboards,
  plugin pages (imp.module@1), <imp-*> components, --imp-* tokens, and
  <imp-frame> widgets. Covers triage queues, pipelines/DAGs, monitoring/quota,
  tables, chat/workspaces, settings/forms, data encodings, layout/density,
  responsive viewports, 0ms interactions, motion, copy/verbs, and anti-patterns.
  Use construct-view for declarative View schema, Store CRUD, and 4-stage
  ui_construct SSE streaming; use review for diff review.
license: Apache-2.0 AND MIT
tags: [ui, ux, dashboard, design-system, components, layout, accessibility]
---

# Design UI: Impromptu UI & Dashboard Craft

Canonical authoring skill for clear, calm, high-density Impromptu UIs and
dashboards on the first draft. Read from disk (with `references/` intact, never
compiled into the Rust binary) so doc edits trigger zero Rust rebuilds.

## Two-Skill MECE Boundary

- **Use `design-ui`** for *how* to design, structure, lay out, word, animate,
  and verify any Impromptu UI, dashboard, plugin page (`imp.module@1`),
  `<imp-*>` component, or `<imp-frame>` widget.
- **Use `construct-view`** (`clients/web/skills/construct-view/SKILL.md`,
  runtime-bundled) for the declarative View Class/Instance schema
  (`imp.view@1`, `imp.doc@1`, `imp.markdown@1`, `imp.frame@1`), Store
  data-modeling CRUD, validation, and 4-stage `ui_construct` SSE streaming
  (`shell -> skeleton -> controls -> live` or `error`). Pair both for new Views.
- **Use `review`** (`skills/review/SKILL.md`) for diff review and
  **`create-package`** (`skills/create-package/SKILL.md`) for packages.

## Five-Step Authoring Workflow

Run all five steps on new or redesigned surfaces; scope to touched behavior for
small mechanical tweaks.

### 1. Write the 6-Line Pre-Code Design Brief

Post before editing `.ts`/`.css` (subsumes the 2-line UI Generalization Check in
`AGENTS.md`):

1. **Purpose & 5s question:** `[archetype]` — one question a cold reader answers
   in 5 seconds, plus the primary action (or `read-only`).
2. **Data & single source:** Store entity/projection, shared count/classifier
   function (+ sibling views), unit, denominator, window, and `as_of` sample
   freshness. *Stop and fix the schema if scraping prose or faking boilerplate.*
3. **Sibling scan & reuse call:** grep `packages/*/ui/` -> `reuse | extend |
   compose | extract (rule of two) | local (1-line reason)`.
4. **Layout & budgets:** bands at `443×862` first, then foldable (`851×785`) and
   desktop (`1440×900`, `600px` split, `1680×1822`); `<= 5` regions, `<= 1`
   primary CTA/region, `<= 1` `<imp-filter-box>`, collapsed defaults, and
   **never-truncate** items.
5. **Verbs & states:** each action's canonical verb, `door` (`read | two-way |
   one-way`), **resolving vs. non-resolving** `0 ms` behavior, storage path, and
   applicable states of the 8-state matrix.
6. **Verification matrix:** viewports, themes (`terminal-one-dark` + light),
   adversarial fixtures, CDP suite, and screenshot/video proof.

### 2. Load Only the Needed References

Each reference targets `~13 KiB` purely as a progressive-disclosure single-read
guideline (not a hard line-count rule). Load one purpose blueprint plus
triggered craft files; read `clients/web/dist/llms.txt` and
`clients/web/dist/custom-elements.json` for exact attrs, props, slots, and events.

| Need | Read |
| --- | --- |
| Inbox, brief, approvals, decisions | [triage-and-decisions.md](references/purposes/triage-and-decisions.md) |
| Tasks, kanban, pipelines, DAGs | [pipeline-and-work.md](references/purposes/pipeline-and-work.md) |
| Telemetry, health, quota, status | [monitoring-and-quota.md](references/purposes/monitoring-and-quota.md) |
| Lists, tables, search, filters | [exploration-and-tables.md](references/purposes/exploration-and-tables.md) |
| Chat, threads, splits, shells, embeds | [chat-and-workspaces.md](references/purposes/chat-and-workspaces.md) |
| Settings, forms, onboarding, CRUD | [settings-and-forms.md](references/purposes/settings-and-forms.md) |
| Data-shape encodings, units, charts | [data-types.md](references/data-types.md) |
| Hierarchy, tokens, themes, 6 viewports | [layout-and-craft.md](references/layout-and-craft.md) |
| 8 states, `0 ms` actions, scroll, motion | [interactions-and-motion.md](references/interactions-and-motion.md) |
| Canonical verbs, Stranger Test, copy | [copy-and-verbs.md](references/copy-and-verbs.md) |
| 22 `Wrong -> Right` traps & v1 pitfalls | [anti-patterns.md](references/anti-patterns.md) |
| Layout, nav, overlays (17 + 2 helpers) | [layout-and-overlays.md](references/components/layout-and-overlays.md) |
| Data, content, states (18 + 3 helpers) | [data-and-content.md](references/components/data-and-content.md) |
| Inputs, actions, frames (21 + 6 helpers) | [inputs-actions-and-atoms.md](references/components/inputs-actions-and-atoms.md) |
| 158 `--imp-*` tokens, 4 themes, 7 axes | [tokens-and-themes.md](references/components/tokens-and-themes.md) |

### 3. Build on the Highest Rung & Shared Primitives

Pick the simplest safe rung:

1. `imp.view@1` — 0 JS, 15 atoms, `<= 32 KiB`, Store-first.
2. `imp.doc@1` — 0 JS, safe declarative `<imp-*>` composition.
3. `imp.frame@1` — sandboxed `<imp-frame>` (`<= 64 KiB` strict TS,
   `connect-src 'none'`, `window.impFrame`, host-confirmed `one-way` commits).
4. `imp.module@1` — first-party plugin UI only; DAG
   `theme -> core -> components -> packages/<name>/ui/*` (0 cross-plugin imports,
   0 third-party deps, 0 Shadow DOM).

**Reuse ladder:** (1) **reuse** `<imp-*>`, `clients/web/components/*_helpers.ts`, or
`clients/web/core/*.ts` — including `clients/web/core/reactive.ts` (`signal`, `computed`,
`effect`, `batch`, `reconcileKeyed`) and `clients/web/core/state.ts` (`createState`,
`applyMergePatch`); (2) **extend** with a minimal domain-free attr/slot +
`clients/web/gallery/fixtures/*.fixture.ts` case; (3) **compose** `<imp-*>` primitives
(never raw `<select>`, `<dialog>`, or bespoke tablists/filters/toasts/decision
cards); (4) **extract** into `clients/web/components/` only on the **rule of two**
(`>= 2` views; no 1-caller wrappers).

- **Zero-duplicate-drawer/card rule:** One detail surface and one card primitive
  per entity app-wide (one task drawer, one `<imp-decision-card>`, one agent
  detail pane). Sibling views link to or invoke it.
- **CSS contract:** Wrap plugin CSS (incl. lazy `adoptedStyleSheets`) in
  `@layer widgets` (`clients/web/theme/layers.css`). Use logical properties, `@container`
  queries, and `clients/web/theme/tokens.css` tokens only — zero raw colors,
  `!important`, or redundant `[hidden]` rules (`clients/web/theme/base.css` owns it).
- **Motion contract:** Use `clients/web/theme/tokens.css` durations (`<= 230ms` spatial
  via `--imp-duration-spatial`; pane slides `140-180ms` enter / `100-130ms`
  exit; `250ms` hard lint ceiling; `0 ms` for chords and hydration).

### 4. Run the Deterministic Ladder

Test against **adversarial fixtures** (80-char shared-prefix options, 120-char
paths, unspaced dotted keys, `0`/`null`/stale, zero-capacity meters, 4-digit
counts, RTL, `--imp-text-scale: 1.5`) — never toy mocks:

- `./tools/verify/verify_ui_fast.sh` and `./tools/verify/doctor.sh --ui-only --strict`
- `clients/web/tests/invariants.test.ts` and diff-scoped CDP (`IMP_REQUIRE_CDP=1`) with
  `clients/web/tests/density_audit.ts`, `clients/web/tests/interaction_roundtrip.ts`, and
  `clients/web/tests/scroll_contract.test.ts`
- `clients/web/scripts/cdp_capture.ts` for PNGs across the viewport/theme matrix
- Declarative Views: validate, render empty + populated PNGs, click every
  control with mocked RPCs.

### 5. Two-Pass Rendered Visual Audit & Review Tiers

Inspect every captured PNG multimodally (plus video/frame strip for scroll,
streaming, drag, or transitions). Score new or redesigned surfaces on the
**12-point ship rubric** (`0` = blocking `P1`, `1` = minor `P2`, `2` = clean;
**ship bar: `>= 20 / 24`, zero `0`s**):

1. 5-second question & single job
2. Stranger Test & plain-English copy
3. Data truth (unit, denominator, window, `as_of`, shared count)
4. Filter & comparison scope (enclosed controls, in-place compare)
5. Verb & action semantics (`door`, resolving vs. non-resolving `0 ms`)
6. Component reuse & subtraction (no duplicate drawer/card, `<= 1` primary CTA)
7. Hierarchy, density & chrome (1-row header; first-class mobile/fold/desktop)
8. Truncation & typography (never-truncate tier, `tabular-nums`, `>= 11px`)
9. Color, tokens & craft bans (4 themes, WCAG AA, CVD cue, `forced-colors`)
10. Overlap, sticky, scroll & safe area (`dpr: 2.44`, 1 scroller, `CLS <= 0.01`)
11. States & interaction completeness (8 states, 2nd-tap close, `Esc`, IME/RTL)
12. Rendered proof on real/adversarial data across viewports and themes

Fix every `0` and any total `< 20`, then re-capture. Route review by abstract
model tier only (never hardcode model names):

- **Top-tier model:** new/redesigned views, dashboards, or settings panels
  (6-line brief, inspected screenshots, `>= 20/24` with zero `0`s; unexplained
  primary metrics and missing screenshots are `P1`).
- **Second-tier model:** small mechanical UI tweaks (applicable rubric items +
  diff-scoped CDP and deterministic receipts).

## Ten Core Engineering Laws

1. **Model before pixels.** Never scrape prose or invent canned fallback copy;
   fix the typed Store schema or projection first.
2. **One surface, one job.** Answer one 5-second question per view; never bolt a
   second attention queue onto a monitoring or pipeline page.
3. **One fact, one formula, one scope.** Share one classifier, count function,
   and snapshot across badges, chevrons, tabs, charts, and tables. Enclose every
   filter/time-window control inside the region it drives.
4. **Compare in place, never across scroll.** Keep `mine / total / limit` in one
   row or aligned columns. Default to linear scales and zero-based bars; ban
   pie/donut (`> 2` slices), 3D, radar, and dual independent Y-axes.
5. **Explain every number.** Name unit, denominator (`% of X`), window, and
   sample `as_of` separately from HTTP fetch time. Show "—" for missing data,
   never a fabricated `0`.
6. **Three-layer disclosure without hiding the decision.** L0 glance, L1
   in-place disclosure/drawer/sheet, L2 collapsed raw spec/logs/IDs. Density is
   for scanning lists; legibility is for deciding.
7. **Calm until exception.** ~60/30/10 tonal neutrality. Reserve `--imp-warn`
   and `--imp-danger` for human-actionable breaches; pair hue with text, shape,
   or `<imp-icon>`.
8. **Cognitive-load budgets.** `<= 5` regions, `<= 4-6` KPIs in 1 row, `<= 6`
   desktop table columns (`<= 3` mobile data points/row), `<= 7` chart series
   (`+ Other`), `<= 1` primary CTA/region, `<= 1` filter box/view, `<= 1`
   rendering per fact, `0` empty "Nothing selected" panes.
9. **One verb = one mutation = one effect.** One tap does one thing. Resolving
   actions move/remove at `0 ms` with `Undo`; non-resolving actions stay in
   place and morph inline state + working `<imp-toast>`.
10. **Mobile-first; desktop and foldable equally first-class.** Draft at
    `443×862 @2.44x` (`443×511` KB-up, `375×812`) in `terminal-one-dark`,
    **and** compose unfolded foldable (`851×785 @2.44x`) and desktop
    (`1440×900`, `600px` split-pane, `1680×1822` tall) as first-class layouts
    (multi-column density, small multiples, docked splits) — never stretched
    mobile stacks. Check Tier 2 (`1680×1822`, `767/768` seam) and all 4 themes
    (`default`, `warm-paper`, `terminal`, `terminal-one-dark`) on full sweeps.

## Upstream Attribution & Licenses

`Apache-2.0 AND MIT`. Adapts `anthropics/skills` (`frontend-design`,
Apache-2.0), `vercel-labs/web-interface-guidelines` (MIT), `pbakaus/impeccable`
(Apache-2.0), `Dammyjay93/interface-design` (MIT),
`jakubkrehel/make-interfaces-feel-better` (MIT), and `emilkowalski/skills`
(MIT).
