---
title: Views Plugin, Data Modeling & Lifecycle
status: active
summary: Views plugin architecture, dashboard grammar, data modeling, and class/instance lifecycle.
updated: 2026-12-30
---

# Views Plugin, Data Modeling & Lifecycle (`packages/views`)

> **Architecture note (2026-12-30):** Following the Option B cutover
> ([`service-topology.md`](service-topology.md)), `clients/web/src/` is now a stateless
> static PWA host (`clients/web/src/static_host.rs`, `ui_plugin_dep_count = 0`) and
> Store HTTP/SSE lives in `state/http/src/` (wired by
> `imp/src/store_server.rs`); all LOC caps/ratchets (including
> `ui_domain_api_loc`) are removed. Citations below to
> `clients/web/src/{server,sse,api*,mvp_*,*_rpc}.rs` reflect the pre-cutover snapshot.

First-principles specification formalizing **Views** in Impromptu — graduating
the existing live widget-construction choreography (`clients/web/src/ui_construct.rs`,
`clients/web/skills/construct-view/SKILL.md`) from transient build chrome into a
complete, plugin-owned **`packages/views`** architecture, dashboard UX rubric,
data-modeling methodology, three-layer visual/data/logic grammar, symmetric
human/agent **View Class vs. View Instance** lifecycle, and companion authoring
skill contract — with **zero edits in `core/` or `imp/`**.

Status: **Active (`M0`–`M3` shipped; `M4` planned)** — `M0` companion
skill (`clients/web/skills/construct-view/`), `M1` `packages/views`
schema/registry/safe-deletion & `<ui_dir>/widgets/<slug>.view.json` mirror, `M2`
runtime host/catalog/dashboard (`packages/views/ui/`), decoupled
`ui_construct(stage="live")` auto-graduation via `PluginHost` RPC
(`clients/web/src/{ui_construct,views_rpc}.rs`), and
dynamic `/?view=v_<slug>` (`page_nav = "primary" | "none"`) page promotion and
deregistration (`clients/web/src/{mvp_pages,views_rpc}.rs`), and `M3` cycle-checked
`follows_selection` + `link_bindings` (`link_param`) cross-filtering,
schema-validated `view_annotation` / `view_saved_filter` / `view_rollup`
overlays (`view_annotation_*`, `view_saved_filter_*`, `view_rollup_*`),
Store-first budgeted `owns_trigger` cron ingestion with idle auto-sleep & reap
(`view_trigger_*`), principal-scoped `view_instance_select`, and end-to-end
`param_migrations` (`rename`, `set_default`, `drop`, `map_value`) + automatic
LKG pinning + staged capability-widening `<imp-confirm-gate>` diff approval
(`view_class_approve_staged`) are shipped; `M4` (§9) remains planned with
`OD-1`–`OD-8` (§10) resolved (`OD-3(A)` secondary `nav = "none"` default for
Workbench nav; `OD-6(B)` for multi-source dashboards; `(A)` defaults for the
remaining items).

Pair with `clients/web/SPEC.md`, [`blocks.md`](blocks.md),
[`workbench.md`](workbench.md), [`store.md`](store.md),
[`offline.md`](offline.md),
[`concentric-trust-rings.md`](concentric-trust-rings.md),
[`visual-style.md`](visual-style.md), [`tasks.md`](tasks.md),
[`tool-access.md`](tool-access.md), [`trust.md`](trust.md), and
[`mobile-native.md`](mobile-native.md).

--------------------------------------------------------------------------------

## 1. Thesis, Baseline Audit & Non-Goals

### 1.1 Executive Summary

1.  **From construction chrome to first-class Views.** Today `ui_construct`
    (`clients/web/src/ui_construct.rs`) choreographs a calm four-stage build animation
    (`shell -> skeleton -> controls -> live` or `error`) and saves a verified
    `ViewSpec` to `~/.config/impromptu/ui/widgets/<id>.view.json`. That solved
    *how a widget looks while being built*, not what a **View** is as a durable,
    composable, queryable, evolvable, and safely deletable object.
2.  **One canonical rendering & hosting substrate, zero parallel stacks.**
    `packages/views` adds **zero** new browser renderers and **zero** LOC in
    `core/` or `imp/`. Every View compiles onto the exact canonical substrate
    already shipped or specified in [`blocks.md`](blocks.md) and
    [`workbench.md`](workbench.md):
    -   Declarative **`imp.view@1`** (`ViewSpec`, `clients/web/src/surface_verify.rs`)
        compiled in Rust (`clients/web/src/view_compiler.rs`) to **`imp.doc@1`**
        (`UiDocument` / `UiPatch`) and rendered by the sole browser declarative
        host **`clients/web/core/mount.ts`** (`mountDocument`) over **`@imp/components`**
        and **`@imp/theme`** (`clients/web/theme/tokens.css`).
    -   Sandboxed **`imp.frame@1`** (`<imp-frame>`, `clients/web/src/frame.rs`
        `/api/frame` + `/api/frame/{cap}`, `clients/web/components/frame.ts`,
        `window.impFrame` in `clients/web/src/widget_sandbox.d.ts`) only when the
        declarative grammar genuinely cannot express an interactive surface.
    -   Semantic **`imp.markdown@1`** (`<imp-markdown>`) for prose-first views,
        assistive-technology (`prefer_semantic_text`) fallback, and CLI/headless
        rendering.
    -   Compiled Ring-1 **`imp.module@1`** (`ring1a | ring1b`,
        `trust = "first-party"`, `origin = "builtin" | "plugin"`, never
        `cmd`-overridden or downgraded; [`blocks.md`](blocks.md) §2.6 `G1`,
        §6.1, `OD-5(A)`): projects every enabled built-in and plugin
        `[[ui.pages]]` + `[[ui.blocks]]` view (`chat`, `brief`, `tasks`,
        `flywheel`, `agents`, `quota`, `settings`, plus enabled secondary
        user-pinnable pages such as `drafts`, `views` itself as `views.views`,
        `diff`, and `runtimes`, while Ring 2 out-of-process
        `mode = "frame"` pages with effective `Capability::Widgets` project as
        `imp.frame@1`), every enabled plugin's prebuilt declarative views
        (`[[ui.views]]` manifest-declared `imp.view@1` / `imp.doc@1` views such
        as `packages/flywheel/ui/views/flywheel.view.json` ->
        `flywheel.flywheel`
        with `origin = "plugin"`, `[[ui.blocks]]` `spec_ref` such as
        `packages/flywheel/ui/glance.view.json` -> `flywheel.glance`, confined
        `ui/views/*.view.json` & `widgets/*.view.json`, and `mode = "spec"`
        `[[widgets]]`, all verified fail-closed with `<= 32 KiB` / symlink /
        traversal / taint checks),
        standalone non-chrome non-duplicate `[[ui.blocks]]` / `[[widgets]]`
        (`imp.module@1` strictly Ring-1, `imp.frame@1` gated on
        `Capability::Widgets`, omitting chrome-only blocks and internal
        `views.{catalog,host,dashboard,page}` sub-blocks), and unmirrored
        `<ui_dir>/widgets/*.view.json` files (deduplicated against Store
        `vc_<slug>` classes, ignoring `.trash/` & `exports/`) into the canonical
        `ViewClass` (`<plugin>.<page_id|slug>` / `vc_<slug>`) + active
        `surface = "page"` `ViewInstance` (`vp_<plugin>_<page_id>`,
        `page_nav = "primary" | "actions" | "none"`, `order = nav_order`)
        catalog and inspector with **zero** hardcoded plugin/page lists,
        stamp/tree caching, 1:1 HTTP-vs-tool parity, 1-click `view_class_fork`
        and `view_instance_create` on prebuilt declarative views, structural
        non-recursive guard on `views.views` (renders summary, inspector, and
        configure card and applies `tab`/`origin`/`status`/`workbench`/`q`
        defaults while clearing `view_id`, never mounting nested `views.catalog`
        or embedding into `grid`/`split`/`inline`), immutable
        `E_VIEW_CLASS_BUILTIN` protection on delete/save/revert/restore for
        compiled `builtin`/`plugin` classes (and delete/revert/restore for
        unmirrored `local:widgets` files, which `origin = "user"`
        `view_class_save` / `ui_construct` graduation may adopt into
        Store-managed `vc_<slug>`), live catalog revalidation on
        `plugins` enablement deltas, and fail-closed rejection of all
        user/agent/repo/Ring 2/Ring 3/tainted `imp.module@1` or
        `origin = "builtin" | "plugin"` saves.
    -   Dynamic **`[[ui.blocks]]`** (`packages/services/src/blocks.rs`) and
        **`[[ui.pages]]`** (`clients/web/src/mvp_pages.rs`,
        [`workbench.md`](workbench.md) §7) for placement into Workbench with
        zero hardcoded shell branches.
3.  **Three orthogonal View layers.** Every View is specified cleanly across
    **(1) Visual components & layout/state grammar** (§4.1), **(2) Data
    components & explicit data-modeling ownership** (§4.2), and **(3) Logic,
    linking, reactivity & door-gated actions** (§4.3), backed by
    literature-grounded dashboard design rules (§2).
4.  **First-class Class vs. Instance separation.** A **View Class**
    (`view_class`) is a versioned, parameterized, capability-declared definition
    with optional owned data schemas and LKG revision history. A **View
    Instance** (`view_instance`) is a placed binding of a class onto a surface
    (`inline`, `split`, `pane`, `grid`, `page`, `glance`) with isolated
    parameter values, filters, and per-tier layout geometry. Humans and agents
    symmetrically **add**, **move**, **manipulate**, and **delete** both
    instances and classes — with strict ownership boundaries so removing an
    instance never damages its class or shared data, and deleting a class audits
    live instances and view-owned artifacts under a crash-safe, door-gated
    contract (§5–§6).

### 1.2 Verified `@HEAD` Baseline & Gaps Closed

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Capability | Verified `@HEAD` Substrate | Gap Closed by `specs/views.md` (`packages/views`) |
|---|---|---|
| **Declarative View IR & verifier** | `clients/web/src/surface_verify.rs` (`ViewSpec` 15 atoms, `MAX_VIEW_SPEC_BYTES = 32 KiB`, `MAX_VIEW_ATOMS = 64`, `MAX_VIEW_DEPTH = 5`, `MAX_VIEW_SOURCES = 8`, `MAX_VIEW_QUERY_LIMIT = 500`, `verify_view_spec_json`, `verify_widget_spec`) | Formalizes visual/data/logic grammar, bounded multi-source queries, dashboard UX lint rules, parameter schemas/migrations, and explicit `data_ownership` metadata. |
| **Rust compiler & web renderer** | `clients/web/src/view_compiler.rs` (`compile_view_spec_with_options`, `transition_document_patches`, `UiDocument`/`UiPatch`) + `clients/web/core/mount.ts` (`mountDocument`, `MODES` `inline`/`widget`/`layout`, `E_OFFLINE_ONE_WAY`) | Keeps `mount.ts` as the single web declarative renderer (`0 B` added to `@imp/core`); adds multi-instance dashboard composition and class/instance binding. |
| **Live construction chrome** | `clients/web/src/ui_construct.rs` (`UI_CONSTRUCT_TOOL_NAME`, `UI_CONSTRUCT_NODE_KIND = "ui_construction"`, `UI_CONSTRUCT_EVENT_KIND = "ui.construct"`, 4 stages + `error`, atomic save to `<ui_dir>/widgets/<id>.view.json`) + `clients/web/src/sse.rs` | Graduates `ui_construct` from one-off widget creation into the live authoring front-end for versioned `ViewClass` + `ViewInstance` creation and live editing. |
| **Sandboxed escape hatch** | `clients/web/src/frame.rs` (`/api/frame` + single-use 128-bit `/api/frame/{cap}`, `FrameProtocol::{Imp, McpApps}`, `FrameAssetScope`) + `clients/web/components/frame.ts` + `clients/web/src/widget_sandbox.d.ts` (`window.impFrame`) | Defines the exact progressive escalation ladder from `imp.view@1` -> `imp.doc@1` -> `imp.frame@1` -> full `Plugin`, with Ring 3b taint clamping (`0` JS). |
| **Blocks, Pages & Trust Rings** | `packages/services/src/blocks.rs` (`TrustRing`, `BrowserTrust`, `BlockKindDecl`, `StageAFilter`, `clamp_tainted_manifest`) + `clients/web/src/mvp_pages.rs` (`[[ui.pages]]`) + `clients/web/src/standalone_assets.rs` | Maps View Classes onto `[[ui.blocks]]`, supports dynamic promotion/deregistration of View pages, and guarantees clean Workbench omission when `packages/views` is disabled. |
| **Store schemas & multi-store** | `state/store/src/{orm,policy,backend}.rs` (`TypedNode`, `TypedEdge`, `GraphSchemaRegistry`, `GraphSchemaProvider`, `TableSchema`, `ProtectedWrites`) + `clients/web/src/multistore.rs` | Registers `ViewsSchemaProvider` inside `ProtectedWrites` (`0` new `store.commit.before` hooks); formalizes the 6-path data-modeling framework and `store_id` scoping. |
| **Authoring skills** | `clients/web/skills/construct-view/SKILL.md` (sole bundled UI skill), `clients/web/skills/design-ui/SKILL.md` (disk-discovered authoring & craft), `clients/web/src/api_skills.rs` (`BUNDLED_UI_SKILLS`) | Specifies the unified MECE `clients/web/skills/construct-view/` skill (declarative schema, data-modeling/lifecycle `references/`, 4-stage `ui_construct` SSE protocol, and deterministic validation/scaffolding `scripts/`), paired with `clients/web/skills/design-ui/`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 1.3 Non-Goals

-   **`0 LOC` in `core/` or `imp/`:** All Views domain models, tools, RPCs,
    reapers, and UI modules live in `packages/views/` (plus thin server wiring
    in
    `clients/web/src/` where already owned by `impromptu_ui`).
-   **No parallel renderer or third-party UI/chart libraries:** Never resurrect
    deleted client-side `ViewSpec` JS compilers, never introduce npm/third-party
    chart or grid packages, and never nest `<imp-frame>` inside `<imp-frame>` or
    embed nested window managers inside a View.
-   **No bespoke SQL/query engine:** Views query `Store` strictly through
    canonical `StoreRead` (`state/store/src/backend.rs`), typed
    `GraphSchemaRegistry` schemas, plugin-owned `[[tables]]`, and bounded
    read-only RPC/MCP ingestion.
-   **No cross-plugin UI imports or hardcoded Workbench branches:**
    `packages/views/ui/*` never imports
    `packages/{workbench,swarm,tasks,models,flywheel}/ui/*`; disabling
    `packages/views` leaves Workbench with zero orphan chrome, routes, or
    console
    errors.
-   **No runtime or skill file edits in this spec slice:** Companion skill
    files, `references/`, and `scripts/` land in the immediately sequenced
    skills slice (§8); runtime milestones follow owner sign-off (§9).

--------------------------------------------------------------------------------

## 2. Literature Foundations & Dashboard UX / UI Contract

Great operational dashboards fail far more often from perceptual, structural,
and semantic mistakes than from missing visual effects. Impromptu Views distills
ten primary bodies of visualization, dashboard, semantic-layer, and malleable-UI
literature into concrete, machine-checkable rules bound to
[`visual-style.md`](visual-style.md), `clients/web/theme/tokens.css`, `clients/web/components/`,
and `clients/web/src/surface_verify.rs`.

### 2.1 Primary Literature: Adopted Rules vs. Rejected Anti-Patterns

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Literature Pillar | Core Insight | Adopted Impromptu View Rule | Rejected Anti-Pattern |
|---|---|---|---|
| **Edward Tufte** (*Visual Display of Quantitative Information*, *Envisioning Information*, *Beautiful Evidence*) | Maximize data-ink ratio; prefer small multiples and word-sized graphics (`sparklines`); keep scales and units explicit. | Quiet neutral surfaces (`clients/web/theme/tokens.css`, 60/30/10 tonal restraint), `1 px` `--imp-border` hairlines, `<imp-sparkline>` inline trends, aligned small multiples via `<imp-grid>`, `tabular-nums lining-nums`, mandatory `unit` + `explain` on KPIs/charts. | 3D charts, heavy drop shadows, decorative gauges/speedometers, card-inside-card chrome boxing, unlabeled naked numbers. |
| **William Cleveland & Robert McGill** (*Graphical Perception*, 1984) | Human quantitative accuracy ranks strictly: *position on common scale > position on unaligned scales > length > direction/angle > area > volume/color lightness/hue*. | Default comparisons to aligned horizontal/vertical bars, dot plots, or line marks in `<imp-plot>` (`zero` baseline for bars/areas); use color for categorical grouping (`--imp-chart-1`..`--imp-chart-7`, graphite `--imp-chart-8`) or status semantics, never as sole quantitative encoding. | Pie/donut charts for >2-part comparisons, radar/spider charts, bubble-area encoding for precise values, rainbow colormaps, dual independent Y-axes. |
| **Stephen Few** (*Information Dashboard Design*, *Show Me the Numbers*, *Now You See It*) | Monitoring dashboards must communicate status at a glance on a single screen with clear target/baseline context and visual restraint. | Three-band visual hierarchy (§2.2); KPIs always carry value + unit + delta/reference + polarity (`<imp-kpi polarity="up-good\|up-bad\|neutral">`) + completeness cue; reserve saturated accents for exceptions/breaches (`--imp-warn`, `--imp-danger`). | Vertically sprawling "wall of 20 widgets", equal visual weight on every tile, flashing/rainbow status badges, uncalibrated KPIs lacking target or prior-period delta. |
| **Tamara Munzner** (*Visualization Analysis and Design*) | Nested four-level model (*domain -> data/task abstraction -> encoding/interaction idiom -> algorithm*); expressiveness (encode all and only the data's attributes) and effectiveness (rank channels by attribute importance). | Authoring workflow (§8) starts from user question + entity/grain abstraction before choosing atoms; encode ordered data with ordered channels (`--imp-chart-seq-*`), diverging deltas with `--imp-chart-div-{neg,pos}`, categorical series with `--imp-chart-1..7` (`<= 7` series + `Other`). | Choosing a chart widget before clarifying the entity grain; using nominal rainbow hues for continuous numbers; truncating bar baselines to exaggerate deltas. |
| **Ben Shneiderman** (*The Eyes Have It*, 1996) | Visual Information-Seeking Mantra: *Overview first, zoom and filter, then details-on-demand*. | Default multi-region pattern: top `<imp-kpi>` / status overview strip -> `<imp-filter-box>` / `<imp-plot brush="x">` narrowing -> master-detail `<imp-split>` `<imp-pane>` or mobile `<imp-sheet>` on selection (`select_as`). | Dumping 10,000 raw JSON rows on initial load; permanently occupying 35% of screen width with an empty "Nothing selected" detail pane (`0 px` when closed). |
| **Leland Wilkinson** (*Grammar of Graphics*), **Vega-Lite** (Satyanarayan et al., 2017) & **Observable Plot** | Orthogonal composition of *data*, *transforms*, *marks*, *scales*, *guides*, *facets*, and *selections* beats monolithic chart-type catalogs. | `<imp-plot>` composes `MarkType` (`line \| area \| bar \| dot \| rule \| band \| rect \| text`) over `clients/web/core/plot_math.ts` scales (`linear \| log \| symlog \| time \| band \| ordinal`) with explicit `AxisSpec` units, `gapMs` honest missing-data breaks, and `PlotBrushMode`. | Bespoke per-dashboard canvas/SVG hacks; interpolating straight lines across missing telemetry gaps; hiding scale transforms (`log`/`symlog`) without axis labeling. |
| **Jeffrey Heer & Ben Shneiderman** (*Interactive Dynamics for Visual Analysis*, 2012) | 12 interactive analysis tasks span *data/view specification*, *view manipulation* (select, navigate, coordinate, organize), and *process/provenance* (record, annotate, share, guide). | First-class synchronized selection (`follows_selection`, `<imp-plot syncKey>`), saved filter presets (`view_saved_filter`), view-owned annotations (`view_annotation`), LKG revision history, and explicit data provenance (`as_of_seq` / `last_synced_at`). | Ephemeral click-filters lost on reload; ad-hoc screenshots pasted in chat with zero link back to live Store state; uncoordinated tiles that do not cross-filter. |
| **Chris Stolte, Diane Tang & Pat Hanrahan** (*Polaris / VizQL*, 2002) | Algebraic table/small-multiple composition over typed *dimensions* (categorical/temporal) and *measures* (aggregated quantities) keeps multi-facet views legible. | Distinguish dimension fields (group/facet/filter keys) from measure fields (aggregated via `MetricAgg` or rollup tables) in data modeling (§4.2); prefer small-multiple `<imp-grid>` tiles or `<imp-table>` grouped rows over overcrowded 15-line spaghetti charts. | Plotting raw unaggregated event rows on dense line charts; mixing unrelated dimensions on one axis; >7 overlaid lines in a single plot. |
| **Semantic & Metrics Layers** (dbt MetricFlow, Cube, LookML, Malloy) | Define metric formulas, grains, filters, units, and freshness once in a canonical layer so every view reports consistent numbers. | Materialize reusable rollups once in Store (`view_rollup` or plugin `[[tables]]`, e.g., [`model-usage-quota.md`](model-usage-quota.md)); enforce `explain-the-number` (`unit`, `explain`, `empty_label`, honest `MISSING_VALUE` (`U+2014` em dash), `completeness: exact \| partial \| stale \| unknown`). | Copy-pasting divergent JS aggregation math across 4 widgets; silently coercing `null`/`NaN`/uninstrumented metrics to `0`; dividing coarse buckets to fake fine-grained charts. |
| **Morphic** (Maloney & Smith) & **Local-First Malleable Software** (Kleppmann et al.; Ink & Switch *Cambria* / *Potluck*) | Users should directly inspect, move, clone, fork, and adapt live views on local-first data with schema-lens evolution and zero fear of data loss. | Symmetric human/agent Class vs. Instance lifecycle (§5–§6): direct move/resize/configure/fork, Store-canonical state + `imp-ui-v2` IDB offline cache, `param_migrations` + LKG version pinning, and two-phase impact-audited deletion with trash/rollback. | Read-only brittle dashboards requiring code deploys for minor filter tweaks; storing canonical user state solely in volatile browser `localStorage`; destructive silent deletes. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.2 Visual Hierarchy, Density, Accessibility & Responsive UX Rules

Every View Class and View Instance MUST satisfy five measurable UX invariants
aligned with [`visual-style.md`](visual-style.md) and `clients/web/theme/tokens.css`:

1.  **Three-Band Scan Hierarchy:**
    -   *Band 1 (Orientation & Glance — top):* View title (quiet, single line),
        freshness/completeness indicator (`as_of_seq`, `stale-offline` when
        disconnected), compact `<imp-filter-box>` / time-window controls, and at
        most `1` primary CTA (`--imp-accent`).
    -   *Band 2 (Summary & Primary Comparison — middle):* At most `4`–`6`
        `<imp-kpi>` tiles (`<imp-grid min-col-width="160px">`), followed by
        `1`–`2` focal visual regions (`<imp-plot>`, `<imp-table>`, `<imp-feed>`,
        or Kanban `Board`).
    -   *Band 3 (Details-on-Demand — split/drawer/sheet):* Secondary inspector
        (`Kv`, `<imp-markdown>`, `<imp-diff-view>`, related edges) opens in a
        responsive `<imp-split>` detail `<imp-pane>` (`0 px` and `inert` when no
        item is selected) or mobile `<imp-sheet>`.
2.  **Cognitive & Density Budgets:**
    -   A single dashboard screen SHOULD hold `<= 5` primary visual regions
        (`<= 6` KPI tiles in one strip; `<= 7` categorical plot series plus an
        aggregated `Other` bucket).
    -   All numeric cells, KPIs, counters, percentages, and timestamps MUST use
        `font-variant-numeric: tabular-nums lining-nums` and right-aligned
        numeric table columns (`numeric: true` in `TableColSpec`).
    -   Never render visible text smaller than `10 px` (`--imp-fs-2xs` `11 px`
        floor), never truncate a KPI number with ellipsis, and never nest cards
        inside cards (separate sub-sections with `1 px` `--imp-border` hairlines
        and spacing rhythm).
    -   Use only the 44 public semantic `--imp-*` tokens in `@layer widgets`
        (`clients/web/theme/layers.css`:
        `@layer reset, tokens, base, components, widgets`); zero hardcoded
        `#hex`/`rgb()`/`oklch()` literals and zero `!important` overrides.
3.  **Data Honesty & Five-State Completeness:**
    -   Missing, null, or uninstrumented values MUST render as `MISSING_VALUE`
        (`U+2014` em dash, `clients/web/core/format.ts`) — never `0` or `"NaN"`.
    -   Every View and data-bound region MUST handle all five states cleanly:
        *loading* (`<imp-skeleton>` delayed by `LOADING_DELAY_MS = 120` ms),
        *empty* (`<imp-state-card kind="empty">` with explicit reason and next
        action), *error* (`<imp-error-boundary>` /
        `<imp-state-card kind="error">` preserving LKG when available),
        *offline/stale* (`completeness` cue `'partial-cache' | 'stale-offline'`,
        falling back to `<imp-state-card kind="offline">` only on cold cache
        miss), and *populated*.
4.  **Accessibility & Theme Parity:**
    -   Meet WCAG AA contrast targets (`>= 4.5:1` body/labels, `>= 3.0:1` large
        headings, icons, focus rings; automated hard floor `>= 2.8:1` per
        [`visual-style.md`](visual-style.md) §2.3) across all shipped themes
        (`default`, `warm-paper`, `terminal`, `terminal-one-dark` in light and
        dark, plus orthogonal `data-contrast="more"`).
    -   Never convey status or polarity by color alone: pair `--imp-ok` /
        `--imp-warn` / `--imp-danger` with explicit text, `<imp-icon>`, or
        directional glyphs (`▲`, `▼`, or neutral `U+2014` dash in
        `clients/web/components/kpi.ts`).
    -   Preserve `:focus-visible`, full keyboard navigation (`Tab`, roving
        arrows, `Escape` unwind), `prefers-reduced-motion: reduce`
        (`--imp-motion-scale: 0`), and `0 ms` latency on daily keyboard actions.
5.  **Desktop & Mobile Responsive Craft (`clients/web/core/focus.ts` `ViewportTier`):**
    -   Reflow deterministically across `wide` (`>= 1280 px`), `medium`
        (`>= 1024 px`), `compact` (`>= 768 px`), and `mobile` (`< 768 px`) with
        `0 px` horizontal overflow
        (`document.documentElement.scrollWidth <= clientWidth`).
    -   `<imp-grid>` automatically clamps child `data-col-span` to
        `activeColumns`; `<imp-split>` collapses via `drawer-trail`
        (`< 1120 px`) and `nav-stack` (`< 768 px`) with zero DOM reparenting.
    -   Interactive controls on coarse-pointer viewports MUST meet `>= 44x44 px`
        touch targets while keeping compact read-only `<imp-badge>` pills
        high-density (`min-height: 22 px`).

--------------------------------------------------------------------------------

## 3. `packages/views` Architecture & Substrate Composition

### 3.1 Proposed Plugin Layout, Groups & Manifest (`packages/views/`)

Views is implemented as a first-party Ring 1a OSS plugin crate
(`packages/views/`, bare domain Rust struct `Views`, `0 LOC` in `core/` or
`imp/`), keeping `clients/web/` strictly domain-free and allowing operators to disable or
omit Views cleanly.

```text
packages/views/                   (proposed: Ring 1a OSS crate)
├── Cargo.toml                   (strict G1 DAG: impromptu_{core,store,turn} only; 0 L2 sibling edges)
├── plugin.toml                  ([[groups]], [[ui.blocks]], [[ui.pages]], [[tools]])
├── src/
│   ├── lib.rs                   (Views core::Plugin, run_plugin_io, EMBEDDED_UI_ASSETS)
│   ├── schema.rs                (ViewsSchemaProvider: TypedNode/TypedEdge -> GraphSchemaRegistry)
│   ├── model.rs                 (ViewClass, ViewRevision, ViewInstance, DataOwnershipSpec)
│   ├── lifecycle.rs             (create, evolve, migrate/LKG, move, soft-close, 3-phase delete)
│   ├── disk_mirror.rs           (atomic <ui_dir>/widgets/<slug>.view.json & .trash/ bridge)
│   └── tools.rs                 (view_* agent/human tools & views/* core::rpc handlers)
└── ui/                          (strict erasable TS; imports ONLY @imp/{theme,core,components})
    ├── index.ts                 (plugin entry registering views.{catalog,host,dashboard})
    ├── views_host.ts            (mounts compiled imp.doc@1 via mountDocument or imp.frame@1)
    ├── views_dashboard.ts       (multi-instance responsive grid/split + move/resize/reorder)
    ├── views_catalog.ts         (View Class gallery, inspector, diff/LKG & deletion modal)
    └── views.css                (@layer widgets layout rules only, <= 4 KiB gz)
```

**Independent `[[groups]]` (capability vs. policy separation):**

-   `views` (`scope = "agent"`, `kind = "capability"`,
    `default_enabled = true`): exposes typed `view_*` tools (`view_class_list`,
    `view_class_get`, `view_class_save`, `view_class_fork`, `view_class_revert`,
    `view_class_delete_plan`, `view_class_delete`, `view_instance_list`,
    `view_instance_create`, `view_instance_update`, `view_instance_move`,
    `view_instance_delete`, plus `view_construct` wrapping `ui_construct`
    choreography) and `views/*` `core::rpc` v1 methods.
-   `views_lifecycle` (`scope = "store"`, `kind = "policy"`,
    `default_enabled = true`, `requires = ["store"]`): registers
    `ViewsSchemaProvider` onto `GraphSchemaRegistry` inside the existing
    `ProtectedWrites` pre-commit hook (**`0` new `store.commit.before` hooks**,
    matching [`store.md`](store.md) §3) and runs `store.commit.after` /
    `cron.tick` maintenance (pausing/reaping `owns_trigger` cron jobs on
    soft-close/delete, expiring `soft_closed` instances and `trashed` class
    artifacts, and replaying incomplete crash-recovery `view_deletion_journal`
    entries).

**Declarative UI registration (`plugin.toml`):**

-   `[[ui.blocks]]`: registers `views.catalog` (View Class gallery & inspector),
    `views.host` (universal runtime host for any `ViewInstance`), and
    `views.dashboard` (multi-instance composable grid/split dashboard
    container), plus projects every active user/plugin `ViewClass` into the
    Blocks catalog under `views.<slug>` (or `local.<slug>` for standalone
    discovered `*.view.json` assets via `clients/web/src/standalone_assets.rs`).
-   `[[ui.pages]]`: registers `id = "views"` (`title = "Views"`, `icon = "eye"`
    from `clients/web/components/icon.ts` `ICON_GLYPHS`, `nav = "none"`,
    `nav_order = 45` default per `OD-3(A)` — user-pinnable,
    `default_priority = 910`,
    `slash = "views"`, `omnibox = true`, `focus = true`, `layout = "split"`,
    `widget = "views.catalog"`, `detail_widget = "views.host"`,
    `detail_param = "view_id"`). Promoted View Instances (`surface = "page"`)
    register dynamic page entries through the same `[[ui.pages]]` wire contract
    (`GET /api/mvp/plugins` `pages[]`, `clients/web/src/mvp_pages.rs`) under the reserved
    `v_` slug prefix (`/?view=v_<slug>`) and deregister atomically on
    instance/class deletion.
-   `[[ui.shortcuts]]`: owns pinned navigation view-slot shortcuts
    `views.switch_slot_1`..`views.switch_slot_9` (`Mod+1`..`Mod+9`) and
    default-unbound `views.switch_slot_10` (`""`, leaving sacred browser
    `Mod+0` zoom reset intact) with `args = { slot = 1..10 }` and
    `when = "!focus.capture && !(focus.layer in ['modal', 'confirm'])"`.
    Commands dispatch through the generic `WorkbenchNavHandle.switchSlot(slot)`
    (`NavHost.switchSlot`) capability (`0` sibling IDs in Workbench; lazy
    `packages/views/ui/index.ts` stays `<= 960 B` gz). Sparse user overrides
    live in `[ui.shortcuts.plugins.views]` (with legacy `layout.switch_view*`
    compatibility) and are edited in Settings → **Keyboard Shortcuts**.

### 3.2 Clean Absence, Decoupling & Budget Discipline

1.  **Zero cross-plugin UI imports:** `packages/views/ui/*` imports strictly
    `@imp/theme`, `@imp/core`, `@imp/components`, and intra-plugin `./*`. It
    never imports `packages/workbench/ui/*`, `packages/swarm/ui/*`,
    `packages/tasks/ui/*`, `packages/models/ui/*`, or `packages/flywheel/ui/*`.
2.  **Clean disablement / omission:** When `packages/views` is omitted from
    `BundleCatalog` or disabled in `config.toml`, `GET /api/mvp/plugins` omits
    `views` blocks, `views` page, `views.switch_slot_*` shortcuts
    (`Mod+1..9`), and dynamic `v_*` View pages (preserving any custom
    `[ui.shortcuts.plugins.views]` overrides inertly under Settings' collapsed
    **Inactive plugin overrides** group until re-enabled). Workbench boots
    cleanly with zero orphan nav buttons, zero broken `/views` or `/?view=v_*`
    routes (stale deep links fall back deterministically to the top enabled page
    or `settings` per [`workbench.md`](workbench.md) §7.3), and zero console
    errors. On-disk `~/.config/impromptu/ui/widgets/*.view.json` files are left
    untouched.
3.  **Strict bundle budgets (`tools/verify/doctor.sh`):** Views adds **`0 B`**
    to
    `@imp/core` (holding `CORE_MODULE_BUDGET_GZ = 12 KiB`,
    `CORE_TOTAL_BUDGET_GZ = 124 KiB`, `PACKED_BOOT_MAX_GZ = 30 KiB`, and
    `SHELL_BOOT_MAX_GZ = 30 KiB`). Compilation (`ViewSpec -> UiDocument`) stays
    in Rust (`clients/web/src/view_compiler.rs`); browser rendering reuses existing
    `clients/web/core/mount.ts` (`mountDocument`) and `clients/web/components/frame.ts`
    (`<imp-frame>`).

### 3.3 End-to-End Pipeline & Blocks / `ui_construct` Alignment

```text
  Human prompt / catalog click / agent tool (`view_construct`, `view_class_save`)
         │
         ▼
  [ Stage 1: Authoring & Live Chrome (`ui_construct` / `view_construct`) ]
    shell ─▶ skeleton ─▶ controls ─▶ live (or error)
    emits `ui.construct` SSE (`clients/web/src/sse.rs`) + `UiPatch` batches
         │
         ▼
  [ Stage 2: Verify, Compile & Trust-Clamp (Rust: `clients/web/src/` + `packages/services/`) ]
    1. `surface_verify::verify_view_spec_json` (or `verify_widget_spec` for `imp.frame@1`)
    2. Server stamps immutable `TrustRing` + `BrowserTrust` (`StageAFilter`, `blocks.rs`)
    3. Ring 3b / tainted ─▶ `clamp_tainted_manifest` (strict `read`-only, `0` JS)
    4. `view_compiler::compile_view_spec_with_options` ─▶ verified `UiDocument` (`imp.doc@1`)
         │
         ▼
  [ Stage 3: Persist Canonical Class & Instance (`packages/views/` -> `Store`) ]
    `view_class` + `view_revision` (LKG) + `view_instance` + `instance_of`/`placed_in` edges
    (validated in O(1) by `GraphSchemaRegistry` inside `ProtectedWrites`; optional `.view.json` mirror)
         │
         ▼
  [ Stage 4: Negotiated Render (`packages/views/ui/views_host.ts`) ]
    ├── imp.view@1 / imp.doc@1  ──▶ `clients/web/core/mount.ts::mountDocument` (`@imp/components`, 0 JS)
    ├── imp.frame@1             ──▶ `<imp-frame>` (`/api/frame/{cap}`, `window.impFrame`, Ring 1/2/3a)
    └── imp.markdown@1          ──▶ `<imp-markdown>` (semantic/AT/CLI fallback, 0 JS)
         │
         ▼
  [ Steady-State Updates: `0` LLM tokens ]
    Store commit ─▶ `/api/events` SSE ─▶ `clients/web/core/state.ts` (`createState`) ─▶ keyed DOM diff
```

--------------------------------------------------------------------------------

## 4. Three-Layer View Contract: Visual, Data & Logic Grammar

Every View Class separates **what is drawn** (Visual), **what is stored and
owned** (Data), and **how data transforms, links, and mutates** (Logic).

### 4.1 Layer 1 — Visual Components, Layout & State Grammar

#### 4.1.1 Canonical Atom & Component Mapping

Declarative Views (`imp.view@1`) compose from the closed 15-atom `ViewAtom`
vocabulary (`clients/web/src/surface_verify.rs`) lowered in Rust
(`clients/web/src/view_compiler.rs`) to canonical `@imp/components` tags rendered by
`clients/web/core/mount.ts`. Richer `imp.doc@1` Views may directly address additional
read-safe `@imp/components` primitives subject to `MountMode` budgets.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Visual Category | `imp.view@1` `ViewAtom` | Lowered `@imp/components` Target | Key Contract & UX Guardrails |
|---|---|---|---|
| **KPI / Stat** | `metric_chip` | `<imp-kpi>` (`clients/web/components/kpi.ts`) | Requires `label`, `unit`, `explain`, `empty_label`; tabular numerals; honest `MISSING_VALUE` (`U+2014`); CVD-safe `▲`/`▼`/neutral `U+2014` polarity + `completeness` cue. |
| **Inline Trend** | `sparkline` | `<imp-sparkline>` (`clients/web/components/sparkline.ts`) | Requires `value_path`, `label`, `unit`, `explain`, `empty_label`; `line \| area \| bar`; optional `threshold` reference line. |
| **2D Analytical Plot** | `chart` | `<imp-plot>` (`clients/web/components/plot.ts`, `clients/web/core/plot_math.ts`) | Requires `label`, `unit`, `explain`, `empty_label`; `line \| area \| bar` (extended to `dot \| rule \| band \| rect` in `imp.doc@1`), `linear \| log \| symlog \| time \| band \| ordinal`, `brush`, `syncKey`, `gapMs` honest breaks, `<= 7` series. |
| **Tabular Data** | `table` | `<imp-table>` (`clients/web/components/table.ts`) | Virtualized grid, `row_key`, `TableColSpec` (`format`, `numeric` right-align), sort, pin, formula-safe TSV copy, `select_as`. |
| **Activity / Chat Stream** | `feed` | `<imp-feed>` + `<imp-message>` (`feed.ts`, `message.ts`) | Mandatory for message/mention/activity streams (never hand-rolled HTML); keyed zero-flicker updates, `author`, `timestamp`, `body`, `chips`, `unread`, `select_as`. |
| **Structured List** | `list` | `<imp-list>` + `<imp-row>` (`list.ts`, `row.ts`) | Keyed rows (`0` nested interactives), `primary`/`secondary`/`badge`, `row_actions`, `select_as`, `empty_label`. |
| **Kanban / Grouped Board** | `board` | `<imp-grid>` + `<imp-section>` + `<imp-list>` (`<imp-stack>` in `inline` mode) | Grouped by `lane_path` over explicit `BoardLaneSpec[]`; optional reversible `move_action` (`two_way`). |
| **Key-Value Inspector** | `kv` | `<imp-section>` + `<imp-grid>` + `<imp-row>` (`<imp-stack>` in `inline` mode) | Detail inspector bound to `$selected` (`bind`) or single-row `source`; explicit `format` and `empty_label`. |
| **Narrative / Callout** | `text` | `<imp-markdown>` (`markdown.ts`) or `<imp-callout>` (`callout.ts`) | `heading \| body \| muted \| banner`; optional paired `source` + `value_path` binding row `0` with `template` fallback; sanitized GFM via `isSafeUrl`; never raw `innerHTML`. |
| **Search & Filter Controls** | `filter_bar` | `<imp-filter-box>`, `<imp-toolbar>`, `<imp-select>`, `<imp-chip>` | Two-way bound to `params` (`search_param`, `filters[]` with optional per-item `source`, `sort_param`); debounced; two-stage `Escape` (clear -> close). |
| **Action Trigger** | `button` | `<imp-button>` (`button.ts`) | Bound to declared `ViewActionSpec` (`read` or `two_way`); `<= 1` solid `--imp-accent` primary CTA per toolbar. |
| **One-Way Safety Gate** | `confirm_gate` | `<imp-button door="one-way">` -> host-sealed `<imp-confirm-gate>` (`confirm_gate.ts`) | Required for every `one_way` action (or via `action_bar` with `ConfirmSpec`); `mount.ts` denies raw `<imp-confirm-gate>` tags in untrusted trees and routes through the write-once host `ConfirmSeal` (`isTrusted`). |
| **Collapsible Section** | `section` | `<imp-section>` + `<imp-stack>` / `<imp-grid>` (`<imp-stack>` in `inline` mode) | Groups non-empty `atoms[]` with `title`, `open` (default `true`), `layout` (`stack \| grid`), optional `columns` (`1..=6`); nesting depth `<= 2` (`MAX_SECTION_NESTING_DEPTH`). |
| **Tabbed Overview** | `tabs` | `<imp-tabs>` + `[data-panel]` `<imp-stack>` (`tabs.ts`) | `1..=8` (`MAX_VIEW_TABS`) uniquely keyed `{ id, label, atoms[] }` panels; optional `param` binding and `default_tab`; scopes KPI/CTA/focal budgets per tab. |
| **Door-Gated Action Bar** | `action_bar` | `<imp-stack role="group">` + `<imp-button>`s (`stack.ts`, `button.ts`) | `1..=12` (`MAX_ACTION_BAR_ITEMS`) `read` / `two_way` / confirmed `one_way` items (`ConfirmSpec` on action or item override); routes `one_way` through host-sealed `<imp-confirm-gate>` (`E_OFFLINE_ONE_WAY` offline) and disables/strips mutating items when tainted. |
| **Extended `imp.doc@1` Atoms** | *(compiled / direct `imp.doc@1`)* | `<imp-meter>`, `<imp-progress>`, `<imp-code-block>`, `<imp-diff-view>`, `<imp-tabs>`, `<imp-badge>`, `<imp-avatar>`, `<imp-state-card>`, `<imp-skeleton>` | Subject to `MountMode` tag deny lists and node/depth/byte caps (`clients/web/core/mount.ts`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

#### 4.1.2 Layout Grammar & Surface Budgets

Views declare a top-level `layout` (`stack | grid | split` in `ViewLayout`) and
optional `ViewRegion` assignments (`nav | main | detail`), plus optional
size-slot profiles (`sm | md | lg` from `packages/services/src/blocks.rs`
`SizeSlot`). Runtime rendering obeys exact `clients/web/core/mount.ts` `MountMode`
ceilings (mirrored in `clients/web/src/view_compiler.rs::MountMode::limits`):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Surface / `MountMode` | Max Bytes | Max Nodes | Max Depth | Max Queries | Denied Tags | Intended Use |
|---|---|---|---|---|---|---|
| **`inline`** (chat embed, compact card) | `32 KiB` | `64` | `8` | `4` | `imp-shell`, `imp-pane`, `imp-split`, `imp-grid`, `imp-frame`, `imp-confirm-gate` | Single KPI/sparkline/mini-table/status embed inside a conversation turn (`sm`). |
| **`widget`** (split pane, dashboard tile) | `96 KiB` | `256` | `12` | `12` | `imp-shell`, `imp-pane`, `imp-frame`, `imp-confirm-gate` | Standalone interactive view, side-split pane, or dashboard tile (`md` / `lg`). |
| **`layout`** (full page, multi-region dashboard) | `256 KiB` | `1,024` | `16` | `24` | `imp-frame`, `imp-confirm-gate` | Top-level `/?view=v_<slug>` page or multi-region Workbench dashboard (`views.dashboard`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.2 Layer 2 — Data Components & Data-Modeling Decision Framework

Choosing *where data lives* and *who owns it* is the single highest-leverage
decision when an agent or human designs a View. Getting it wrong produces shadow
copies that drift out of sync, flat tables that duplicate parent fields across
thousands of rows, unbounded client polling loops, or catastrophic data loss
when a View is deleted.

#### 4.2.1 Canonical Three-Class Data Ownership Contract

Every `ViewClass` MUST declare a typed `DataOwnershipSpec` separating all data
touched by the View into three strictly disjoint ownership classes:

```ts
export interface DataOwnershipSpec {
  /** Shared Store nodes/edges/tables queried read-only (or via domain plugin actions).
      NEVER mutated or purged by View Class deletion. */
  readonly shared_reads: readonly SharedSourceRef[];

  /** Optional Store collections/tables/files created and owned exclusively by this View Class.
      Governed by the explicit retention/purge contract on View Class deletion (§6.4). */
  readonly owned_data?: {
    readonly store_id?: string;                          // default: primary store
    readonly record_collections?: readonly OwnedCollectionSpec[]; // `view_record` TypedNodes
    readonly owned_tables?: readonly string[];           // plugin `[[tables]]` owned by class plugin
    readonly markdown_paths?: readonly OwnedPathSpec[];  // workspace-relative or config-dir `*.md`
    readonly annotations_enabled?: boolean;              // `view_annotation` nodes
    readonly saved_filters_enabled?: boolean;            // `view_saved_filter` nodes
    readonly rollups_enabled?: boolean;                  // `view_rollup` nodes (default enabled unless false)
  };

  /** Ephemeral per-instance UI state (sort, scroll, collapsed sections, transient filters).
      Stored in `local.persisted` (IDB) or `ViewInstance.filter_state`; always safe to drop on instance remove. */
  readonly ephemeral_keys?: readonly string[];
}
```

#### 4.2.2 Six-Path Data-Modeling Decision Framework

When a user asks for a new View, the author (human or agent) MUST walk this
decision sequence in order — picking the **lightest canonical path** that fits
the entity shape, cardinality, concurrency, and lifecycle:

```text
  Q1: Does the canonical data ALREADY exist in Store (tasks, messages, actors, quota, diffs, knowledge)?
    ├─ YES ─▶ Do users also need view-specific notes, bookmarks, saved filters, or cached rollups?
    │           ├─ NO  ──▶ [Path A] Read-Only Projection over existing Store nodes/edges/tables (0 new writes)
    │           └─ YES ──▶ [Path A + D] Read-Only Projection + View-Owned Store overlays (`view_annotation` / `view_saved_filter` / `view_rollup`)
    └─ NO  ─▶ Q2: Does the data originate in an external API, MCP server, VCS, or local log?
                ├─ YES ──▶ [Path F] Store-First Ingestion (budgeted `owns_trigger` cron/plugin sync -> Store) + SSE View
                └─ NO  ──▶ Q3: Is the artifact primarily long-form prose, narrative, ADR/spec, or repo-checked docs?
                             ├─ YES ──▶ [Path E] Markdown / Workspace Files (`<imp-markdown>` + optional frontmatter index)
                             └─ NO  ──▶ Q4: How many entity types & what access pattern?
                                          ├─ 1 uniform entity, scalar columns/time-series, no M:N graph ──▶ [Path B] Single Table / Homogeneous `view_record`
                                          └─ Multiple related entities, 1:N / M:N links, DAGs, cross-plugin edges, or multi-actor workflow ──▶ [Path C] Multi-Table (`[[tables]]`) or Typed Graph (`Node` + `Edge` in `GraphSchemaRegistry`)
```

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Modeling Path | Concrete Store / File Mechanism | Choose When | Reject / Avoid When | Ownership & Deletion Semantics |
|---|---|---|---|---|
| **Path A: Read-Only Store Projection** | `StoreRead::{Nodes, NodeTagEntries, Edges, TableQuery, TagCounts, EventsSince}` (`state/store/src/backend.rs`) | Source entities already live in Store (`task`, `message`, `actor`, `knowledge`, `models`, `quota_snapshots`, `diff_*`). | Never copy existing Store entities into a new view-owned table just to "reshape" them — use transforms/rollups instead. | `shared_read_only`: **untouched** on both instance and class deletion. |
| **Path B: Single Table / Flat Collection** | Ring 3a user views: typed `view_record` `TypedNode`s (schema-validated via `OwnedCollectionSpec`, `<= 5,000` rows). Ring 1/2 plugins or `> 5,000` rows / heavy SQL range queries: single plugin `[[tables]]` (`TableSchema`, `ColType::{Text, Int, Real, Bool, Blob, Json}`). | One homogeneous entity with fixed scalar attributes (e.g., personal habit log, lightweight inventory, single metric series) and simple filtering/sorting. | Entities have repeating parent groups (denormalization bloat), hierarchical containment, or links to tasks/messages/actors. | `view_owned`: governed by explicit `data_policy` (`retain` default) on class deletion; untouched on instance removal. |
| **Path C: Multiple Normalized Tables vs. Typed Graph (`Node` + `Edge`)** | **Multi-table** (`[[tables]]` in owning plugin): rigid high-volume 1:N relational data (parent runs + dense metric samples). **Typed Graph** (`TypedNode` + `TypedEdge` registered via `GraphSchemaProvider` in `GraphSchemaRegistry`, `0` new `store.commit.before` hooks): polymorphic entities, DAGs, tags, comments, provenance, cross-plugin references. | Multiple distinct entity types with 1:N or M:N relationships, lifecycle states (`status:*`), ownership, or links to existing Store actors/messages/tasks. | Do not invent a 5-table relational schema for 30 simple records, and do not jam multi-entity JSON blobs into one untyped `Node.body` array (causes CAS write contention). | Plugin-owned `[[tables]]` / domain `NodeKind`s are `shared_read_only` to views; class-scoped `view_record` multi-collections are `view_owned`. |
| **Path D: View-Owned Store Overlays** | `view_annotation` (`annotates` edge -> target node), `view_saved_filter`, `view_rollup` (each linked via `owned_by_class` -> `view_class`, with rollup source query/grain recorded in body) — all registered in `ViewsSchemaProvider`. | View needs bookmarks, triage notes, comparison baselines, saved filter chips, or precomputed rollups *on top of* existing read-only domain data. | Do not write view-only UI flags (like "starred in my dashboard") onto core domain nodes (`task`, `message`), polluting upstream schemas. | `view_owned`: cleanly isolated from upstream domain nodes; governed by `data_policy` on class deletion. |
| **Path E: Markdown & Workspace Files** | Workspace/repo `*.md` (optional YAML frontmatter) read via `packages/fs/` and rendered via `<imp-markdown>`, optionally mirrored into a read-only Store index for search/filtering. | Narrative reports, runbooks, lab notebooks, ADRs, literate specs, or artifacts that belong in git/VCS review and human text editors. | High-frequency counters, concurrent multi-agent mutations, checklists updated from mobile offline, or relational queries (use Store instead). | Repo/shared files are `shared_read_only` (never deleted by View deletion); explicitly declared view-private docs under `owned_data.markdown_paths` obey `data_policy`. |
| **Path F: Store-First External / RPC / MCP Ingestion** | Budgeted `packages/automations/` trigger (`owns_trigger` edge) or plugin/MCP sync action writes normalized records (`as_of_ms`, `source_uri`, `etag`) into Store (`view_record` or plugin `[[tables]]`); View reads Store via SSE. Ephemeral `RpcSourceSpec` (`poll_ms` `1_000..=3_600_000`) only for lightweight non-offline probes. | Data lives in external APIs, CI systems, GitHub, MCP tools, or local build logs. | Never build client-side `setInterval` fetch loops that wipe/repopulate DOM, break offline mode, or burn LLM tokens on every tick. | Ingested cache records are `view_owned` (or connector-plugin owned); `owns_trigger` cron jobs auto-pause on soft-close and auto-reap on delete. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

#### 4.2.3 Five Worked Data-Modeling Examples

1.  **"Show blocked tasks, review queue, and cycle time"** -> **Path A
    (Read-Only Projection).** Queries existing `task` nodes + `waiting:*` /
    `review_by` / `depends_on` edges (`StoreRead::Nodes` + `StoreRead::Edges`).
    Zero new tables or view-owned nodes; zero shadow state.
2.  **"Track my daily reading/workout log with streaks"** -> **Path B (Single
    View-Owned Collection).** Declares one `view_record` collection
    `workout_entries` (`date`, `kind`, `minutes`, `notes`) in
    `owned_data.record_collections`. Store-canonical (survives reload, sign-out,
    and phone/desktop sync; never IDB-only).
3.  **"Build an experiment tracker with benchmarks, runs, metrics, and lab
    notes"** -> **Hybrid Path C + Path E.** Normalized entities: `experiments`
    (config/owner) + `runs` (status/commit/timestamp, `run_of` edge) +
    `metric_samples` (high-cardinality time-series in a plugin `[[tables]]`
    table), linked by `ref_path` to repo-checked Markdown lab notes rendered in
    the detail `<imp-pane>` via `<imp-markdown>`.
4.  **"Let me star, tag, and write private triage notes on swarm messages and
    tasks for a weekly digest"** -> **Hybrid Path A + Path D.** Queries
    `message` and `task` nodes read-only (`shared_reads`), and stores user
    stars/notes as `view_annotation` nodes linked via `annotates` edges plus
    named filter presets as `view_saved_filter` nodes (`owned_data`). Deleting
    this View Class never touches a single message or task.
5.  **"Monitor live CI workflow runs and open PR review latency"** -> **Path F
    (Store-First Ingestion).** A budgeted `owns_trigger` cron sync (or
    `packages/github` sync) writes normalized `ci_runs` records with `as_of_ms`
    and `source_uri` into Store. The View binds to Store SSE (`0` polling
    flicker, `0` LLM tokens, works offline with `stale-offline` badge).

#### 4.2.4 Multi-Store Scoping & Schema Evolution

-   **Multi-store binding (`clients/web/src/multistore.rs`):** Every source in a View
    Class accepts an optional `store_id` (defaulting to the primary Store;
    validated via `validate_identifier`). Cross-store dashboards compose
    explicitly scoped tiles or queries and MUST display a source-store badge on
    federated rows so operators never confuse staging/dev with primary data.
    Cross-store mutations are forbidden inside a single `CommitOp` transaction.
-   **Schema evolution without orphan schemas:**
    -   Each `OwnedCollectionSpec` carries a monotonic `schema_version` and JSON
        Schema (`NodeSchema` validated in O(1) by `GraphSchemaRegistry`,
        [`store.md`](store.md) §3).
    -   *Additive evolution* (new optional property with default): backward
        compatible; existing `view_record` nodes remain valid immediately.
    -   *Breaking evolution* (field rename, type change, split collection):
        requires either an explicit declarative read-lens (`field_aliases` /
        `default_if_missing`, inspired by *Cambria*) or an idempotent, chunked
        Store migration (mirroring `backfill_typed_edges` in
        [`store.md`](store.md) §4). Never silently drop existing fields or leave
        unowned `[[tables]]` behind (`arch_gates.rs` enforces every `[[tables]]`
        declaration has a single owning plugin).

### 4.3 Layer 3 — Logic, Linking, Reactivity & Door-Gated Actions

#### 4.3.1 Queries, Bounded Transforms & Metric Rollups

-   **Bounded queries by default:** Every `StoreRead::Nodes` and
    `StoreRead::TableQuery` MUST specify an explicit `limit` (`default 100`,
    hard ceiling `500` per query in `imp.view@1` / `imp.doc@1`) with cursor
    pagination (`nextCursor` / `loadMore` in `clients/web/core/mount.ts`). Unbounded
    full-store scans fail validation.
-   **Deterministic transform pipeline (`0` JS):**
    1.  *Filter:* `FilterClause` (`eq | neq | in | contains`) referencing
        literals or `$params.<key>` in `ViewSpec` (lowered to `param.<key>` in
        `UiDocument` and pushed down to `UiTableFilter` / `NodeQuery` tags
        whenever indexed).
    2.  *Sort:* `SortSpec` (`path`, `asc | desc`).
    3.  *Aggregate & Rollup:* `MetricAgg`
        (`count | sum | avg | min | max | pct`,
        `clients/web/src/view_compiler.rs::compute_metric_agg`), plus optional
        `RollupSpec` (`group_by`, `bucket_ms`, `metrics[]`) for time-series and
        grouped bar summaries computed server-side or in materialized
        `view_rollup` nodes.
    4.  *Display Expressions:* Bounded depth-3 `BindingExpr`
        (`clients/web/core/mount.ts`: scopes
        `query | node | item | form | param | local | args | event | sync`; pure
        functions `eq | ne | gt | gte | lt | lte | in | and | or | not | if |
        coalesce | count | get`; locale-safe `FormatKind` formatters in
        `clients/web/core/format.ts`).
-   **Bounded multi-source `imp.view@1` dashboards (`OD-6(B)`):** `imp.view@1`
    supports up to `MAX_VIEW_SOURCES = 8` named Store or read-only RPC sources
    (`clients/web/src/surface_verify.rs`, `1..=8` when `sources` is explicitly declared;
    omit `sources` for static/glance views). Explicit empty `sources: {}`,
    duplicate source keys, undeclared source references, and `> 8` sources fail
    closed. Multi-source specs (`>= 2` sources) require an explicit bounded
    `limit` in `1..=500` (`MAX_VIEW_QUERY_LIMIT`) on every row/RPC source and a
    concrete, non-wildcard `state.read:<scope>` declaration in `$.capabilities`
    (plus optional per-source `capability`). `MountMode::Inline` still caps live
    Store queries at `4`; larger fan-in composes `ViewInstance` tiles inside
    `views.dashboard`, uses `imp.doc@1` (`<= 12` widget / `<= 24` layout
    queries), or reads an aggregator rollup.
-   **Plugin-shipped declarative Views (`[[ui.views]]`):** Plugins may declare
    strict `deny_unknown_fields` `[[ui.views]]` entries in `plugin.toml` (`id`,
    `spec_ref` confined `*.json` in the plugin asset tree, optional `paradigm`
    `imp.view@1 | imp.doc@1`, optional `page` binding onto a sibling
    `[[ui.pages]]` entry, `title`, `description`, `icon`, `surfaces`,
    `default_size_slot`). Verified entries project as `origin = "plugin"` in
    both `clients/web/src/views_pages.rs` and `packages/views/src/catalog/prebuilt.rs`,
    render live via `GET /api/views/render` (`clients/web/src/views_render.rs` hydrates
    allowlisted read-only `rpc.endpoint` sources + `?params=` overrides into
    `compile_view_spec_with_options` -> `mountDocument`), dispatch door-gated
    actions via `POST /api/views/action` (enforcing `granted_manifest`,
    `E_TAINT_BLOCKED`, `E_OFFLINE_ONE_WAY`, and confirmed `one-way`), support
    1-click `view_class_fork` into an editable Ring 3a `vc_<new_slug>` copy
    (leaving the plugin source untouched; later widening stages for approval),
    reject save/delete/revert/restore with `E_VIEW_CLASS_BUILTIN`, and disappear
    automatically when the owning plugin is disabled.

#### 4.3.2 Parameters, Cross-Filtering & Selection Sync

-   **Typed Parameters (`ParamDef`):** Every View Class declares named
    parameters (`string | number | boolean | string_list`, optional `enum`,
    `min`/`max`, `default`, `required`, and `url: bool` for deep-linkable URL
    sync matching `clients/web/core/mount.ts` `UiDocument.params` and
    `clients/web/src/view_compiler.rs::UiParamField`).
-   **Three clean linking scopes (zero global untyped event buses):**
    1.  *Intra-view:* `TwoWayBinding` (`scope: form | param | local`,
        `debounceMs`) binds `<imp-filter-box>` / `<imp-select>` directly to
        query filters; `select_as` populates a local selection key for inline
        detail `Kv` atoms; `<imp-plot syncKey>` synchronizes hover crosshairs
        and X-axis brushes across sibling charts in one dashboard.
    2.  *Inter-view selection (`follows_selection`):* An instance links to a
        source instance via a `follows_selection` `TypedEdge`
        ([`blocks.md`](blocks.md) §§4.3, 5.1), consuming principal-keyed
        `selection[principal]` (`FrameSelectionRef[]`, `blocks.md` `OD-4(B)`) so
        `human:alice` selecting a row never clobbers `human:bob`'s inspector.
    3.  *Inter-view parameter linking (`link_param`):* Inside `views.dashboard`,
        a shared dashboard filter bar or source instance exports typed
        `{ from_instance, source_key, target_instance, target_param }` bindings.
        The Views lifecycle validator checks the link graph for cycles at
        save/link time and rejects cyclic parameter loops (`E_VIEW_LINK_CYCLE`).

#### 4.3.3 Zero-Token Reactivity & Budgeted Refresh

-   Steady-state Views subscribe exclusively to Store SSE (`/api/events` ->
    `clients/web/core/state.ts::createState` -> reactive signals -> keyed DOM updates).
    Refreshing a live View consumes **`0` LLM tokens**.
-   Optional scheduled ingestion or agentic summarization uses an explicit
    `packages/automations/` `CronTriggerNode` linked by `owns_trigger` with
    mandatory
    `min_interval_ms`, `max_runs_per_day`, and `max_tokens_per_run` budgets.
    Triggers auto-sleep when `attachments == 0 && !keep_alive_detached`
    ([`blocks.md`](blocks.md) §5.3).

#### 4.3.4 Door-Gated Actions & Progressive Escape Hatches

-   **Canonical `DoorClass` (`impromptu_turn::DoorClass`,
    [`blocks.md`](blocks.md) `OD-6(A)`):**
    -   `read`: filter, sort, drill down, copy TSV, open linked entity. Always
        allowed offline on cached data and in tainted/Ring 3b views.
    -   `two_way`: reversible Store edits (`CommitOp::{PutNode, PatchNode,
        AddTags, RemoveTags, TablePut, TablePatch}`), Kanban lane moves, adding
        annotations, saving filters. Must carry CAS `expected_version` or
        idempotent `client_op_id`, support `undo` (`defaultUndoStack`,
        `HUMAN_UNDO_LIMIT = 50`), and queue durably in `createState`'s causal
        offline outbox when disconnected.
    -   `one_way`: irreversible deletes, class deletion, external RPC writes, or
        bulk purges. MUST declare `ConfirmSpec` (`title`, `summary`,
        `blast_radius`, `confirm_label`), MUST pass host-sealed
        `<imp-confirm-gate>` (`clients/web/core/doors.ts::ConfirmSeal`, `isTrusted` human
        gesture), and MUST fail closed offline with **`E_OFFLINE_ONE_WAY`** and
        in tainted/Ring 3b contexts with **`E_TAINT_BLOCKED`**.
-   **Progressive Escape Hatch Ladder (stay on the highest rung that fits):**
    1.  *Rung 1 — `imp.view@1` (default):* 15 atoms, `<= 8` bounded sources,
        `0` JS, `<= 32 KiB`, Ring 1–3b safe, native iOS/Android widget portable.
    2.  *Rung 2 — `imp.doc@1`:* full safe `@imp/components` catalog, up to
        `12`/`24` queries, depth-3 `BindingExpr`, `0` JS, Ring 1–3b safe.
        Save-time (`packages/views/src/validate/doc.rs`), render-time
        (`clients/web/src/view_compiler.rs`), and CLI
        (`clients/web/skills/construct-view/scripts/validate_view.py`) enforce fail-closed wire
        parity: `params` as `UiParamField`
        (`{ default: string, url?: boolean }`), `form` as
        `{ default, schema? }`, `queries` (`nodes | table`) with matching
        `capabilities` + `capabilities.reads` scopes and direct array
        `query.<name>` refs (no `.rows`/`.items`), strict `$ref`/`$fn`
        `BindingExpr` (rejecting unknown `$*` keys, literal `when` or
        `each.source`, undeclared `query`/`param`, and `item.*` outside `each`),
        `each` as `{ source, key?: string, template }` (no `as`, recursively
        validated `template.children`), kebab-case `aria-*`,
        `imp-state-card.title` (not `heading`), `imp-markdown.markdown` (not
        `content`), and `imp-button` `on["imp-action"]` (not `imp-click`).
        Component-agnostic `mountDocument` (`clients/web/core/mount.ts`) enforces the
        structural `params`/`form`/`each`/`when`/strict-`$ref`/`$fn` and
        `canRead` checks, validates and renders `each.template.children`, and
        applies `TwoWayBinding` `imp-change` updates in place (keeping tainted
        `param` updates in memory); `views_host.ts` projects scalar content
        attrs (`markdown`, `text`, `label`, `badge`, `empty-label`), resets
        `*-filter` selects on `Escape`, and forwards the host-sealed dispatcher
        so `one-way` commands open `<imp-confirm-gate>`.
    3.  *Rung 3 — `imp.frame@1` (`<imp-frame>`):* custom interactive `@imp/*`
        ESM module verified via `surface_verify::verify_widget_spec` (bounded
        `tsc --strict`, `<= 64 KiB`), served under `/api/frame/{cap}` with
        `connect-src 'none'` and `window.impFrame` `MessageChannel` bridge.
        Permitted only in Ring 1/2/3a (never Ring 3b/tainted).
    4.  *Rung 4 — Full Plugin (`skills/create-package/SKILL.md`):* when a View
        needs custom backend business logic, high-volume SQL `[[tables]]`, or
        external OAuth/streaming integrations.

#### 4.3.5 Six-View Capability-Parity Matrix (Slice 1 -> Slice 2 Roadmap)

Every Workbench page view (`chat`, `brief`, `tasks`, `flywheel`, `agents`,
`quota`, `settings`, plus secondary user-pinnable pages such as `drafts`,
`views`, `diff`, and `runtimes`) is projected dynamically from its owning
`plugin.toml` `[[ui.pages]]` + `[[ui.blocks]]` manifest as a first-class
`ViewClass` + `surface = "page"` `ViewInstance` (`imp.module@1`, with
`views.views` structurally guarded against recursive self-mount and
`flywheel.dashboard`'s glanceable `imp.view@1` `spec_ref` also projected as
`flywheel.glance`). The table below records the exact declarative
(`imp.view@1` / `imp.doc@1`) gaps keeping each view on `imp.module@1` today and
feeding Slice 2:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| View (`class_id`) | Nav & Layout | Manifest Params / Filters & Data Scope | Already Expressible in `imp.view@1` / `imp.doc@1` | Remaining `imp.module@1` Gaps for Slice 2 |
|---|---|---|---|---|
| **Chat** (`swarm.chat`) | `primary` (`20`) · `split` `swarm.feed` + `swarm.thread` (`?thread=`, `64/36`) | `params`: `channel, thread, focus, q, filter`; `filters`: `q, filter`; offline `channel, actor, agent, message, task, goal` + `message_reactions` | Chronological feed/list query, search/filter binding, thread selection param, basic message rendering (`<imp-feed>`, `<imp-message>`, `<imp-markdown>`). | Streaming token deltas, multimodal attachment picker + speech-to-text `<imp-composer>`, emoji reactions, slash/mention autocomplete, virtualized scrollback + unread anchor, offline causal message outbox. |
| **Tasks** (`tasks.tasks`) | `primary` (`30`) · `split` `tasks.board` + `tasks.detail` (`?task=`, `58/42`) | `params`: `task, tab, scope, focus, status, filter, q` (`status=all`); `filters`: `tab, scope, status, filter, q`; `tasks:*`, `sync:*` | Filtered table/Kanban board lanes, status/priority badges, KPI counts, `select_as` detail `Kv`, two-way status transitions. | Interactive workstream DAG graph, hierarchical container rollup/tree expand, decision-queue triage actions + review verdict quorum flow, inline origin/diff jump links, optimistic `0 ms` drag/lane overlays with CAS undo. |
| **Flywheel** (`flywheel.flywheel`) | `primary` (`35`) · `pane` `flywheel.dashboard` (`[[ui.views]]` `imp.view@1` `ui/views/flywheel.view.json`, `origin = "plugin"` + `imp.module@1` + `ui/glance.view.json`) | `params`: `tab, window, scope, executor, source, section, focus, drawer`; `filters`: `window, executor, source`; reads `state.read:flywheel` + scoped `plugin.action:flywheel.*` | **Shipped in Slice 2 (`imp.view@1`, 7 bounded RPC sources, forkable):** live verdict banner, 6 overview KPIs (`unit`/`explain`/`empty_label`), `filter_bar` (`scope`/`window`/`source`/`executor`), tabbed Triaging / Auto-Fixing / Health / Sources & Executors (`section` + `table`), split-detail `kv` (`$selected`), and door-gated `action_bar` (`two_way` + confirmed `one_way` `reset_breaker`). | `/?view=flywheel` retains its `imp.module@1` shell for swipe-to-snooze, inline finding/ratchet drawers, and legacy pipeline deep-link forwarding to `/?view=tasks&tab=pipeline` (pipeline bands live in Tasks). |
| **Agents** (`swarm.agents`) | `primary` (`40`) · `split` `swarm.agents` + `swarm.agent_detail` (`?agent=`, `nav_widget = swarm.agents_pet`) | `params`: `agent, human, focus, status, q` (`status=all`); `filters`: `status, q`; reads `*` (`actor, agent` + activity stream) | Roster list/table with status filter + search, presence/role badges, selection-linked detail `Kv` + recent activity list. | Live animated `swarm.agents_pet` mood/nav indicator, real-time turn/tool trace tailing, direct `agent_send` / wake / pause controls, and merged human+agent presence timeline. |
| **Quota** (`models.quota`) | `primary` (`50`) · `split` `models.quota` + `models.quota_detail` (`?focus=`, `60/40`, `nav_widget = models.quota_pill`, aliases `guardrails, slots, models`) | `params`: `tab, window, scope, focus, pool, model, q`; `filters`: `window`; tables `models, quota_profiles, quota_snapshots, usage_events` + `plugin.action:models` | Meter/progress bars, per-bucket utilization tables, windowed usage `<imp-plot>` series, threshold warning badges, split detail `Kv`. | Multi-table join (`models` + `quota_profiles` + `quota_snapshots` + `usage_events`) / materialized rollup source, live `models.quota_pill` nav chrome, route aliases (`guardrails`, `slots`, `models`), and guardrail/refresh `plugin.action:models` mutations. |
| **Settings** (`workbench.settings`) | `actions` (`100`) · `pane` `workbench.settings` | `params`: `section, q, modified`; `filters`: `q, modified`; reads/writes `config` | Sectioned key/value display, search + `modified`-only filter, basic `<imp-form>` controls (`<imp-input>`, `<imp-select>`, `<imp-switch>`). | Dynamic JSON-Schema-driven form generation across all installed plugins' `config_schema` (`x-section`, `x-reload` hot/restart badges, sparse diff-only CAS patch, secret redaction), plugin enable/disable toggles, and theme/device-auth controls. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 5. First-Class Identity: View Classes vs. View Instances

Separating **View Classes** (reusable, versioned definitions) from **View
Instances** (placed, parameterized occurrences) makes multi-instance reuse, safe
live evolution, and non-destructive deletion structurally clean.

### 5.1 `ViewClass` & `ViewRevision` (`view_class`, `view_revision`)

```ts
export interface ViewClassBody {                // TypedNode: NodeKind = 'view_class'
  readonly id: string;                          // 'vc_<slug>' (or '<plugin>.<slug>' for builtins)
  readonly slug: string;                        // ^[a-z][a-z0-9_-]{0,47}$
  readonly title: string;
  readonly description: string;
  readonly icon: string;                        // registered <imp-icon> slug
  readonly origin: 'builtin' | 'plugin' | 'user' | 'workspace_repo';
  readonly plugin?: string;                     // owning plugin name when origin === 'plugin' | 'builtin'
  readonly paradigm: 'imp.view@1' | 'imp.doc@1' | 'imp.frame@1' | 'imp.markdown@1' | 'imp.module@1'; // imp.module@1 is Ring-1-only (OD-5(A))
  readonly class_version: number;               // monotonic >= 1
  readonly lkg_version: number;                 // last verified working revision
  readonly prev_version?: number;               // immediate prior revision for 1-tap [Revert]
  readonly staged_version?: number;             // held pending human capability-widening approval
  readonly spec: JsonObject;                    // verified ViewSpec / UiDocument / FrameSpec ref
  readonly spec_sha256: string;                 // content digest for drift/mirror sync
  readonly disk_mirror_path?: string;           // optional confined <ui_dir>/widgets/<slug>.view.json
  readonly params_schema: Record<string, ParamDef>;
  readonly param_migrations?: readonly ParamMigration[]; // declarative vN -> vN+1 transforms
  readonly capabilities: CapabilityManifest;    // declared capabilities
  readonly granted_manifest: CapabilityManifest;// human/server-only (ProtectedWrites)
  readonly data_ownership: DataOwnershipSpec;   // shared_reads vs. owned_data vs. ephemeral_keys
  readonly page?: ViewPageSpec; // server-projected page/blocks/aux_views meta
  readonly supported_surfaces: readonly ViewSurface[];
  readonly default_size_slot: 'sm' | 'md' | 'lg';
  readonly ring: 'ring1a' | 'ring1b' | 'ring2' | 'ring3a' | 'ring3b'; // server-assigned, ProtectedWrites
  readonly trust: 'first-party' | 'sandboxed';  // server-assigned, ProtectedWrites
  readonly tainted: boolean;                    // monotone-up for non-human callers
  readonly lifecycle: 'active' | 'deprecated' | 'trashed' | 'deleted';
  readonly trash_expires_ms?: number;
  readonly deletion_journal_id?: string;
}
```

Each edit commits an immutable `view_revision` (`vrev_<slug>_<version>`, linked
via `revision_of` -> `view_class`, capped to the latest `20` revisions plus
`lkg_version` and any `pinned_class_version` referenced by a live instance) so
reverts and LKG-pinned instances never lose their exact verified spec.

Projected page `ViewClass`es also carry `page.aux_views?: ViewPageAuxSpec[]`
(`id`, `title?`, `description?`, `contexts: ('hover' | 'glance' | 'inline')[]`,
`paradigm`, `block?`, `spec_ref?`, `spec_url?`, `size_slot: 'sm' | 'md'`,
`max_rows: 1..=5`, server-clamped read-only `capabilities`, `tainted`) mirrored
from `[[ui.pages.aux_views]]` (`specs/workbench.md` §7.2). `views.host` surfaces
declared `aux_views` in Preview (`[data-part="page-aux-preview"]`, mounting the
`glance` or `inline` entry via Workbench's `mountAuxView` with strict
`[data-imp-aux-host]` non-recursion, never mounting a nested `views.catalog` or
`<iframe>`) and lists them in Inspect; `imp.module@1` stays Ring-1-only, Ring
2/3 entries require `Capability::Widgets` and stay read-only, and disabling a
plugin omits its `aux_views` immediately.

### 5.2 `ViewInstance` (`NodeKind = "view_instance"`)

```ts
export type ViewSurface = 'inline' | 'split' | 'pane' | 'grid' | 'page' | 'glance';

export interface ViewInstanceBody {             // TypedNode: NodeKind = 'view_instance'
  readonly id: string;                          // 'vi_<uuidv7>' (or 'vp_<plugin>_<page_id>' for projected pages)
  readonly class_id: string;                    // references ViewClass.id
  readonly block_id?: string;                   // 1:1 BlockInstance ('blk_*') link
  readonly title_override?: string;
  readonly upgrade_policy: 'follow_latest' | 'pin_version';
  readonly pinned_class_version?: number;       // required when pin_version or LKG-pinned on breaking update
  readonly surface: ViewSurface;
  readonly placement: {
    readonly workbench_id: string;              // default 'default'
    readonly workbench_scope?: 'personal' | 'shared';
    readonly container_id?: string;             // dashboard ID, split ID, thread/message ID, or page slug
    readonly page_slug?: string;                // 'v_<slug>' when promoted (or '<page_id>' for projected pages)
    readonly page_nav?: 'primary' | 'actions' | 'none'; // 'actions' reserved for built-in pages; default 'none'
    readonly order: number;                     // deterministic ordering in stack/tabs/grid
    readonly grid?: { readonly col?: number; readonly row?: number; readonly col_span: number; readonly row_span: number };
    readonly split_ratio?: number;              // 0.20..=0.80
    readonly size_slot: 'sm' | 'md' | 'lg';
    readonly pinned: boolean;
  };
  readonly param_values: JsonObject;            // validated against active class revision's params_schema
  readonly filter_state: JsonObject;            // durable saved filter overrides
  readonly link_bindings?: readonly ParamLinkBinding[];
  readonly detached_snapshot?: {                // populated iff class deleted with `detach_snapshot`
    readonly captured_at_ms: number;
    readonly source_class_id: string;
    readonly source_class_version: number;
    readonly frozen_document: JsonObject;       // read-only UiDocument with 0 mutating commands
  };
  readonly lifecycle: 'constructing' | 'active' | 'soft_closed' | 'closed';
  readonly soft_close_expires_ms?: number;
}
```

### 5.3 Registered Store Graph Schemas (`0` New `store.commit.before` Hooks)

`ViewsSchemaProvider` implements `GraphSchemaProvider`
(`state/store/src/orm.rs`) and registers all `TypedNode`s and `TypedEdge`s
into `GraphSchemaRegistry` inside `ProtectedWrites`:

-   **`TypedNode` kinds** (all matching `GRAPH_KIND_PATTERN`, `1..=64` bytes,
    and excluded from chat posts in `EXCLUDED_CHAT_POST_TAGS`): `view_class`,
    `view_revision`, `view_instance`, `view_record`, `view_annotation`,
    `view_saved_filter`, `view_rollup`, `view_deletion_journal`.
-   **`TypedEdge` kinds**:
    -   `instance_of` (`view_instance -> view_class`)
    -   `revision_of` (`view_revision -> view_class`)
    -   `owned_by_class` (`view_record | view_annotation | view_saved_filter |
        view_rollup -> view_class`)
    -   `placed_in` (`view_instance -> workbench`)
    -   `follows_selection` (`view_instance -> view_instance`)
    -   `owns_trigger` (`view_class | view_instance -> cron_trigger`)
    -   `annotates` (`view_annotation -> node`)
    -   `derived_from`
        (`view_class | view_instance -> view_class | message | node`)
-   **Anti-self-escalation:** `ProtectedWrites` forbids non-human callers from
    mutating `ring`, `trust`, `granted_manifest`, or clearing `tainted` on
    `view_class` nodes (`403` / `CommitError::Validation`), matching
    [`blocks.md`](blocks.md) §6.1.
-   **Workbench vs. workspace boundary & migration:** `workbench`
    (`packages/workbench`, `workbench_id`, `workbench_scope`,
    `view:workbench:<id>`, `?workbench=`) names the UI container grouping placed
    views, pages, and pane layouts; `workspace` (`packages/workspace`,
    `origin = "workspace_repo"`) stays strictly reserved for code checkouts.
    `ViewInstanceBody::from_node` normalizes pre-rename persisted
    `placement.{workspace_id,workspace_scope}` on read (canonical keys win,
    fail-closed), and `view_recover` idempotently rewrites those fields and
    `view:workspace:<id>` tags to canonical `workbench_id`/`workbench_scope` and
    `view:workbench:<id>` (leaving zero stale `view:workspace:*` tags).

--------------------------------------------------------------------------------

## 6. Symmetric Human & Agent Lifecycle: Add, Move, Manipulate & Delete

Every lifecycle verb works identically via direct UI manipulation and via typed
`view_*` agent tools / `views/*` RPCs, mediated by the same server boundary,
`DoorClass`, RBAC, taint, and offline gates.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Verb | Target | Human UX Surface | Agent Tool / RPC | Default `DoorClass` |
|---|---|---|---|---|
| **Add** | View Class | Prompt (`"Build a dashboard for…"`) -> live `ui_construct` pane -> `[Allow & Pin]` | `view_construct` / `view_class_save` | `two_way` *(elevates to `one_way` if granting write/external caps)* |
| **Add** | View Instance | Dashboard or view detail `[Add to dashboard]` (`grid` views), `/views add <slug>`, or `[Duplicate]` on a tile | `view_instance_create` | `two_way` |
| **Move** | View Instance | Drag handle / `Alt+Arrow` reorder, resize corner, menu `Move to…` / `Promote to page` / `Demote to split` | `view_instance_move` | `two_way` |
| **Manipulate** | View Instance | Filter bar, param drawer, saved filter chips, `Pin version` toggle, `Undo` | `view_instance_update` | `two_way` |
| **Manipulate** | View Class | `"Edit this view…"` prompt, spec inspector, `[Fork view]`, `[Revert to vN]` | `view_class_save`, `view_class_fork`, `view_class_revert` | `two_way` *(widening diff -> `one_way` human confirm)* |
| **Delete** | View Instance | Tile `×` / menu `Remove view` + undo toast (`30 s` soft-close) | `view_instance_delete` | `two_way` |
| **Delete** | View Class | Catalog `Delete view` -> impact preview sheet -> explicit `instance_policy` + `data_policy` -> `<imp-confirm-gate>` | `view_class_delete_plan` (`read`) -> `view_class_delete` (`one_way`) | **`one_way`** *(always human-confirmed; fails closed offline)* |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 6.1 Add: Create, Instantiate, Clone & Compose

1.  **Create Class (live choreography):** When a user requests a new view in
    chat, the omnibox, or the catalog's minimal prompt-first `New View`
    dialog (single `<imp-textarea>` prompting for layout, data model, behaviors,
    and inputs; `0 ms` close with morphing working `<imp-toast>`, offline
    fail-closed gate, scope-wiped draft preservation on failure, canonical
    `POST /api/reply` dispatch, and manual JSON spec authoring collapsed behind
    `Advanced`), the agent calls `view_construct(stage="shell")` (backed
    by `ui_construct`) immediately, progresses through `skeleton` -> `controls`
    -> `live`, and passes a verified `ViewSpec` + `DataOwnershipSpec`. On
    `live`, `packages/views` creates `view_class` + `view_revision(v1)` +
    initial
    `view_instance`, mirrors `<ui_dir>/widgets/<slug>.view.json` atomically for
    Ring 3a user classes, and mounts live via `mountDocument` with zero
    blanking.
2.  **Instantiate Class:** Creating a `ViewInstance` from an existing
    `ViewClass` validates `param_values` against `params_schema`, applies
    defaults, allocates a unique `vi_<uuidv7>` ID with isolated
    `block:${instanceId}:*` `local.persisted` storage, and places it atomically
    in the target workbench/surface (`placed_in` edge + `workbench` CAS patch).
    Catalog rows omit a per-row `+` button (reserving the topbar `+` for
    `New view` and keeping row actions focused on inspect, pin, open, restore,
    and delete). Dashboard placement lives behind an explicit label-only
    `Add to dashboard` button in the Dashboard tab and view detail, shown only
    for active non-module views whose `supported_surfaces` includes `grid`, with
    a `0 ms` optimistic tile overlay, single-flight dedup, in-place morphing
    `<imp-toast>` (`Undo`, plus `View dashboard` from view detail), and clean
    rollback on error, conflict, read-only rejection, or offline state.
3.  **Clone Instance vs. Fork Class:**
    -   *Clone Instance* copies `param_values` and `filter_state` into a new
        `ViewInstance` sharing the same `class_id` (future class updates flow to
        both).
    -   *Fork Class* (`view_class_fork`) creates a brand-new `ViewClass`
        (`derived_from` the source class, new `slug`, fresh `v1`) and optionally
        rebinds the active instance to the fork so experiments never affect
        other instances or shared dashboards.

### 6.2 Move: Reposition, Resize, Reorder & Promote/Demote Across Surfaces

1.  **Reposition, Reorder & Resize:**
    -   *Grid dashboards (`views.dashboard`):* Pointer drag-handle and full
        keyboard equivalents (`Move earlier/later`, `Grow/Shrink width`,
        `col_span` / `row_span`) update `placement.order` and `placement.grid`
        via CAS `PatchNode`. On narrow viewports, `<imp-grid>` automatically
        clamps spans to `activeColumns` without mutating desktop spans.
    -   *Split & floated panes:* Reuse `clients/web/core/layout.ts` `LayoutMutation`
        (`split | swap | float | dock | close`) and `PerTierLayoutDeltas`
        (`wide | medium | compact | mobile`), preserving the invariant that
        collapsing or reordering a split on mobile never mutates desktop
        geometry.
    -   *Mobile ergonomics (`< 768 px`):* Every tile header/overflow menu
        exposes `>= 44x44 px` touch actions (`Move up`, `Move down`, `Move to…`,
        `Resize`, `Remove`) so touch users never rely on tiny drag handles.
2.  **Lossless Surface Promotion & Demotion (`view_instance_move`):**
    -   Any `ViewInstance` can move seamlessly across
        `inline <-> split <-> pane/grid <-> page` while preserving
        `ViewInstance.id`, `param_values`, `filter_state`, and `selection`:
        -   *Promote to page (`surface = "page"`):* Allocates a clean
            `/?view=v_<page_key>` route (validated `<= 30`-char suffix under
            `MAX_PAGE_ID_LEN = 32`, bounded by `MAX_PAGES_PER_PLUGIN = 8` — up
            to 7 promoted pages alongside `/views`) via the dynamic
            `[[ui.pages]]` table (`nav = "none"` default; user may explicitly
            pin to primary nav), registers `/v_<page_key>` if not
            shell-reserved or already claimed (`clients/web/src/mvp_pages.rs`), and
            projects into the omnibox.
        -   *Drag to nav (`views.catalog`):* Rows in `/?view=views` may be
            dragged onto `#pane-rail` or `#pane-bottombar` via `attachDrag` +
            `attachLongPress` (`6 px` fine-pointer threshold, `420 ms`
            touch/coarse long-press with scoped `lockScroll`, `<= 20 px` OS edge
            guard, `translate3d` preview, `Escape`/`pointercancel`/blur/outside
            cancel) using `host.nav.beginDrop` and `setPinned(..., { index })`.
            Page-backed and promoted `v_<slug>` views pin or reorder at the
            exact slot; unpromoted Store-backed classes supporting `page`
            auto-promote to `surface = "page"`, `page_nav = "primary"` (reusing
            any live page instance) with `0 ms` provisional placement,
            `refreshPages()`, rollback on error, and one `Undo` reversing both
            the nav layout and promotion (force-closing newly created
            instances). Row `Pin to nav` buttons keep single-pointer/keyboard
            parity (WCAG 2.5.7); non-page, tainted/Ring 3b, projected/read-only,
            disabled, trashed, and offline-unpinned custom rows stay blocked.
            The catalog groups rows into two independent, default-open
            `<imp-section>` disclosures — `Pinned (N)` (live `host.nav.pinned`
            order, falling back to `filterClasses` order) above `Unpinned (N)`
            (`filterClasses` order) — hiding empty sections, persisting collapse
            state under `views:catalog:sections` via
            `state.local('persisted', ...)`, and temporarily expanding matching
            sections while a filter is active without overwriting saved state.
        -   *Demote from page to split/grid/inline:* Atomically deregisters the
            dynamic `/?view=v_<slug>` page entry and re-attaches the instance in
            the target split/dashboard with zero data loss.

### 6.3 Manipulate: Configure, Live Edit, Class Evolution & LKG Recovery

1.  **Instance Configuration:** Editing `param_values`, `filter_state`,
    `title_override`, or `upgrade_policy` mutates only that `ViewInstance`
    (`DoorClass::TwoWay`, undoable via `defaultUndoStack`). Sibling instances of
    the same `ViewClass` remain unaffected.
2.  **Safe Class Evolution (`view_class_save`, Must-Handle Edge Case #3):**
    Updating a `ViewClass` validates the candidate spec, diffs `params_schema`
    and `capabilities` against `lkg_version`, commits `view_revision(vN+1)`, and
    applies one of three deterministic rules:
    -   **Compatible, non-widening update:** Advances `lkg_version = vN+1` and
        double-buffer swaps all `follow_latest` instances (zero blanking) with a
        1-tap `[Undo]` / `[Revert to vN]` toast. `pin_version` instances keep
        running their pinned revision and show a quiet `vN+1 available` badge.
    -   **Breaking parameter update** (removed required param, narrowed enum, or
        incompatible `ParamType`):
        -   If a valid declarative `ParamMigration` maps an instance's
            `param_values` losslessly to `vN+1`, migrate and swap atomically.
        -   Otherwise, **never break or wipe the live instance**: keep that
            instance **LKG-pinned** at its previous compatible `vN`
            (`upgrade_policy = "pin_version"`, `pinned_class_version = vN`) and
            display a calm non-blocking banner
            (`"View updated to vN+1: parameter changes needed"`) with
            `[Review & Migrate]` and `[Stay on vN]`.
    -   **Capability-widening update** (adding any `state.write*`,
        `plugin.action*`, `one_way` action, `imp.frame@1` escalation, or new
        external source): held in `staged_version` — **never auto-applied** to
        existing instances — until an authorized human approves an explicit
        before/after capability diff in `<imp-confirm-gate>`.
3.  **Crash / Render Fault Recovery:** Every mounted view runs inside
    `<imp-error-boundary>`. If a new revision faults at compile, mount, or
    runtime, the host retains the LKG DOM/Store snapshot visible (marked `inert`
    with a crisp status banner) and offers `[Retry]`, `[Revert to vN]`
    (`view_class_revert`), and `[Fix with Impromptu]`.

### 6.4 Delete: Instance Removal vs. Class Deletion & Data Ownership

Instance removal and Class deletion are **structurally distinct operations**
with different `DoorClass` tiers, blast radii, and data-ownership guarantees.

#### 6.4.1 Deleting a View Instance (`view_instance_delete`, `two_way`)

1.  **Strict isolation:** Deleting a `ViewInstance` **never** deletes,
    deprecates, or edits its `ViewClass`, any sibling `ViewInstance`, any
    `shared_read_only` Store nodes/tables, or any `view_owned` class data.
2.  **Soft-close undo window:** Transitions `lifecycle: active -> soft_closed`
    (`soft_close_expires_ms = now + undoable_ttl_ms`, default `30_000 ms`,
    capped `<= 300_000 ms`), pauses any instance-scoped `owns_trigger` cron
    jobs, removes the tile/pane from the visible workbench (recording a
    `ClosedPaneEntry`), and shows a reversible `[Undo]` toast. Restoring before
    expiry recovers the exact placement, `param_values`, and `filter_state`.
3.  **Final cleanup on expiry (or explicit `force_close`):** Transitions
    `lifecycle = closed`, strips residual `view:*` index tags from the closed
    instance and external `view:instance:<id>` tags across Store nodes (never
    deleting or modifying shared node bodies or non-`view:` tags), deletes
    `instance_of`, `placed_in`, and inbound/outbound `follows_selection` edges,
    prunes inbound `link_bindings` on sibling `ViewInstance`s, detaches
    `instance_id` / `view:instance:<id>` on surviving overlays (soft-close
    stashes these in `view_deletion_journal` for lossless `[Undo]` restore
    before TTL expiry), reaps instance-scoped `owns_trigger` cron jobs via
    host-mediated `store_delete_trigger` / `RPC_TRIGGER_DELETE`
    (`packages/automations/src/trigger.rs`, zero sibling Cargo edge), wipes
    persisted
    `block:${instanceId}:*` ephemeral keys, and deregisters any dynamic
    `/?view=v_<slug>` page/nav/slash/omnibox entry owned solely by that
    instance.

#### 6.4.2 Deleting a View Class (`view_class_delete`, `DoorClass::OneWay`)

Compiled Ring 1 `builtin`/`plugin` View Classes are **non-deletable** (they can
only be disabled via `[plugins.<name>]` in `config.toml`; attempting deletion
returns `E_VIEW_CLASS_BUILTIN`). Deleting a user or operator `ViewClass` MUST
execute a deterministic, crash-safe **Three-Phase Protocol**:

1.  **Phase 1 — Impact Enumeration (`view_class_delete_plan`,
    `DoorClass::Read`):** Computes an authoritative `ClassDeletionPlan`
    snapshot + CAS `plan_hash`:
    -   `live_instances[]`: every `active` / `constructing` / `soft_closed`
        `ViewInstance` referencing `class_id`, tagged with `pinned`,
        `workbench_scope` (`personal | shared`), and `owner`.
    -   `owned_triggers[]`: every `CronTriggerNode` linked via `owns_trigger`.
    -   `owned_data_summary`: exact counts and byte estimates of `view_owned`
        Store records (`view_record`, `view_annotation`, `view_saved_filter`,
        `view_rollup`), view-owned Markdown files (`owned_data.markdown_paths`),
        and disk spec mirror (`disk_mirror_path`).
    -   `cross_app_impact`: symmetric enumeration (included in `plan_hash`) of
        every cross-app Store reference created under `owns_tags = ["view:",
        "view_data_orphaned:"]` — external nodes tagged `view:<slug>` (never
        colliding with reserved `view:class|slug|collection|surface|workbench|
        instance|target:*`), `view:slug:<slug>`, `view:class:<class_id>`, or
        `view:instance:<instance_id>`, plus inbound sibling `link_bindings` /
        `follows_selection` edges and instance-scoped overlay bindings.
    -   `shared_reads_untouched[]`: explicit list of queried shared Store tags,
        edges, and tables confirmed **never modified or purged**.
    -   `registered_surfaces[]`: block catalog IDs, dynamic `[[ui.pages]]`
        routes, `/slash` triggers, and omnibox entries to deregister.
2.  **Phase 2 — Explicit Policy Selection & Human Confirmation (`one_way`):**
    The caller MUST explicitly provide two orthogonal policies (validated
    against `plan_hash`; fails closed offline with `E_OFFLINE_ONE_WAY` and on
    stale `plan_hash` with `E_PLAN_STALE`):

    <!-- disableFinding(LINE_OVER_80) -->

    <!-- mdformat off(reason: standard GFM table rendering) -->

    | Policy Axis | Allowed Values | Behavior & Safety Guarantee |
    |---|---|---|
    | **`instance_policy`** *(how to handle `live_instances`)* | `block_if_active` *(default)* | Fail closed with `E_VIEW_CLASS_IN_USE` if any live/pinned instance exists. |
    | | `detach_snapshot` | Freeze each live instance into a read-only `detached_snapshot` (zero mutating commands, `"View deleted: read-only snapshot"` badge, `[Remove]` button) and unlink `instance_of`. |
    | | `cascade_remove` | Remove all authorized live instances cleanly (reaping instance bindings/routes). In `MultiUser`, never cascades another principal's personal pinned instances unless `Owner`/`Admin` passes `include_other_principals: true`. |
    | **`data_policy`** *(applies **only** to `view_owned` artifacts; **never** to `shared_read_only`)* | `retain` *(default)* | Leave all `view_owned` Store records and Markdown files intact; tag orphaned Store records `view_data_orphaned:<class_id>` so they stay queryable, exportable, or adoptable. |
    | | `export_then_purge` | Write a timestamped portable JSON + Markdown archive under `<ui_dir>/exports/<slug>-<ts>/` before executing `trash_then_purge`. |
    | | `trash_then_purge` | Mark `view_owned` Store records `trashed` with `trash_expires_ms` (`7 days` default, `OD-7`) and atomically move view-owned spec/Markdown files into `<ui_dir>/.trash/<slug>-<ts>/`; 1-tap restore recovers everything until expiry. |
    | | `purge_now` | Immediately delete `view_owned` Store records and view-owned spec/Markdown files after journal commit; requires typed `requireMatch = <slug>` confirmation in `<imp-confirm-gate>`. |

    <!-- mdformat on -->

    <!-- enableFinding(LINE_OVER_80) -->

3.  **Phase 3 — Crash-Safe Atomic Execution, Journal Recovery &
    Deregistration:**

    -   **Atomic Store transaction:** Verifies `plan_hash` and `NodeVersion` CAS
        preconditions; writes a durable `view_deletion_journal` node recording
        exact target IDs, policies, and `.trash/` move plan; transitions
        `view_class` to `trashed` (or `deleted`); executes `instance_policy` on
        all listed `view_instance` nodes; pauses/deletes `owns_trigger` cron
        triggers; applies `data_policy` tags/deletes strictly to `view_owned`
        Store records (never touching `shared_reads`); atomically strips
        cross-app `view:<slug>`, `view:slug:<slug>`, `view:class:<class_id>`,
        deregistered `view:v_<page>`, and cascaded `view:instance:<id>` tags
        (stashing them in `view_deletion_journal.stashed_tag_refs` on reversible
        policies for lossless `view_class_restore`, purging permanently on
        `purge_now` / expired `view_recover` along with residual `view:*` index
        tags on `deleted`/`closed` artifacts and `completed` journals while
        preserving `view_data_orphaned:<class_id>` on `retain`ed data and
        leaving shared node bodies/domain tags untouched), prunes dangling
        sibling `link_bindings` and `derived_from` / `instance_of` edges; emits
        `view.class.deleted` and `block_catalog` generation bump.
    -   **Dynamic surface & ephemeral key deregistration:** Immediately
        refreshes dynamic `[[ui.pages]]` across the acting and sibling open tabs
        on `view.class.deleted`, removing the class from the Views block
        catalog, route table, nav items/saved nav pins, `/slash` commands, and
        omnibox registry, and purging persisted `block:<instanceId>:*`,
        `view:<classId>:*`, `{block,widget}:views.<slug>:*`, and
        `views:page_defaults:*` / `views:page-defaults:*` keys without touching
        unsent drafts. Open tabs viewing a cascaded `/?view=v_<slug>` page
        redirect cleanly to `/?view=views` (or the default enabled page);
        detached snapshot tabs switch seamlessly into their read-only snapshot
        banner.
    -   **Filesystem move & crash-safe replay:** Atomically renames
        `<ui_dir>/widgets/<slug>.view.json` (and any declared view-owned
        Markdown files under `trash_then_purge` / `purge_now`) into confined
        `<ui_dir>/.trash/<slug>-<ts>/` (verified via `canonical_root_check`,
        refusing symlinks just like `clients/web/src/ui_construct.rs`), then marks the
        `view_deletion_journal` entry `completed`. If the server crashes between
        the Store commit and filesystem cleanup, `views_lifecycle` startup
        reconciliation replays incomplete journal entries idempotently — never
        leaving phantom routes, half-deleted spec files, or resurrected classes.

--------------------------------------------------------------------------------

## 7. Trust Rings, Offline Continuity & Multi-User Isolation

### 7.1 Concentric Trust-Ring Matrix (`packages/services/src/blocks.rs`)

Server provenance assigns `TrustRing` and `BrowserTrust` at load/save time
(never self-asserted in `ViewSpec` or `plugin.toml`, matching
[`concentric-trust-rings.md`](concentric-trust-rings.md) and
[`blocks.md`](blocks.md) §6.1):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `TrustRing` | Source Provenance | `BrowserTrust` | Permitted Paradigms | Default Capabilities & Taint Rule |
|---|---|---|---|---|
| **Ring 0** | `core/`, `imp/` | `first-party` | *(mechanism only — 0 domain Views)* | `allows_domain_blocks() == false`. |
| **Ring 1a / 1b** | Compiled-in OSS (`packages/views`) & distro plugins | `first-party` | `imp.module@1`, `imp.doc@1`, `imp.view@1`, `imp.frame@1`, `imp.markdown@1` | Manifest-declared capabilities within signed `BundleCatalog`. |
| **Ring 2** | External out-of-process plugins & MCP servers | `sandboxed` | `imp.view@1`, `imp.doc@1`, `imp.frame@1`, `mcp.app@2026-01-26`, `imp.markdown@1` (`0` `imp.module@1`) | `grant_manifest = false` default; requires explicit `widgets` + scoped `state.read:*` / `state.write:*` operator grant. |
| **Ring 3a** | Operator `~/.config/impromptu/ui/` & user-authored Store `ViewClass`es | `sandboxed` | `imp.view@1`, `imp.doc@1`, `imp.markdown@1` (opt-in `imp.frame@1`; `0` `imp.module@1` per `blocks.md` `OD-5(A)`) | Scoped to declared sources; any `state.write:*` or `one_way` action requires explicit human approval & widening diff. |
| **Ring 3b / Tainted** | Repo-local `.impromptu/` views or untrusted/tainted previews | `sandboxed` (`tainted: true`) | `imp.view@1`, `imp.doc@1`, `imp.markdown@1` ONLY (**`0` JS**; `imp.frame@1` stripped) | Clamped strictly to **`read`-only** via `clamp_tainted_manifest`: only `ui.read` and `state.read[:<scope>]` survive; all `two_way`/`one_way` triggers disabled/rejected (`E_TAINT_BLOCKED`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 7.2 Offline Continuity (`specs/offline.md`)

-   **Read-through & non-blanking:** `ViewClass`, active `ViewInstance`s, and
    queried Store records hydrate from the partitioned `imp-ui-v2` IndexedDB
    cache (`clients/web/core/idb.ts`, partitioned by
    `(instance_id, principalHash, storeId)`). Transient disconnects within
    `reconnectMaskMs` (`2,000 ms`) stay calm; sustained offline switches mounted
    views to a `stale-offline` completeness cue
    (`<imp-kpi completeness="stale">`,
    `<imp-plot completeness="stale-offline">`) without unmounting or blanking
    DOM.
-   **`two-way` outbox-first writes & `0 ms` `Pending` (`specs/offline.md`
    §5.4):** Every reversible Views mutation — dashboard tile place, clone,
    move/resize/reorder (with per-instance queued move coalescing), instance
    update/select/pin-to-nav/soft-close/restore, `view_annotation` save/delete,
    `view_saved_filter` save/delete, and `view_record` save/delete — routes
    through `@imp/core/state`'s partitioned durable outbox (`views.op` action
    executor) backed by `/api/views/*` 2-phase `client_op_id` reservation/replay
    (`clients/web/src/views_rpc.rs`, including `/api/views/records`) and
    `GET /api/ops/{client_op_id}` probe dedupe. Causal `dependsOn` links
    post-create moves/updates/pins/overlays to pending `vi_pending_<op>`
    creates with deterministic server-ID substitution across reloads; `Undo`
    cancels unsent queued ops before send or enqueues the causal inverse;
    affected tiles, catalog rows, host headers, annotations, saved filters, and
    records show the shared `<imp-badge data-commit-state>` (`Pending` at
    `0 ms` -> `Queued` on stall/offline -> `Needs review` on `409`
    `E_CAS_CONFLICT` / `unknown` -> cleared on commit) with `0` layout shift.
    Ring 3b/tainted views enqueue `0` mutations (`E_TAINT_BLOCKED`), and
    sign-out or store switch isolates/wipes pending state.
-   **`one-way` fail-closed:** Every `one-way` view action — including
    `view_class_delete`, `purge_now`, `view_class_approve_staged`, and external
    RPC triggers — remains online-only with `<imp-confirm-gate>`, disabled
    with an explicit offline explanation in the UI, and rejected fail-closed
    with **`E_OFFLINE_ONE_WAY`** at `mount.ts`, `dispatch.ts`, and `state.ts`.

### 7.3 Multi-User (`TenancyMode::MultiUser`) & `DeviceScope`

-   Personal workbenches, personal `ViewInstance`s, and `local.persisted` IDB
    keys are strictly scoped per authenticated principal (`human:<id>`).
-   Shared dashboards project per-actor offers through `StageAFilter`
    (`packages/services/src/blocks.rs`): `DeviceScope::ReadOnly`
    (`clients/web/src/device_auth.rs`) and `Member`/`Guest` roles automatically strip
    unauthorized `two_way` / `one_way` actions and `Owner`-only approval gates
    before the document reaches the client.

--------------------------------------------------------------------------------

## 8. Companion Skill, Reference & Script Contract

The immediately sequenced skills slice implements the agent-facing authoring
toolkit defined here so agents design, model, validate, and manage Views
deterministically on the first try.

### 8.1 MECE Skill Routing Boundaries

-   **`clients/web/skills/construct-view/SKILL.md` *(unified bundled Views skill)***:
    End-to-end guide for the 4-stage live `ui_construct` SSE protocol
    (`shell -> skeleton -> controls -> live` / `error`) plus data-modeling,
    compiling, validating, placing, moving, updating, forking, and safely
    deleting **View Classes** and **View Instances** (kept strictly `< 12,000 B`
    and below `DEFAULT_SKILL_WARN_BYTES = 16_384` in
    `tools/eval/src/skill_suite.rs`).
-   **Sibling skills (zero overlap or contradiction):**
    -   `clients/web/skills/design-ui/SKILL.md` *(disk-discovered)*: purpose blueprints,
        dashboard design & data encodings, `<imp-*>` component/token guides,
        `.layout.json`, Rung 3 `<imp-frame>` craft (`window.impFrame`), density,
        responsive viewports, `0 ms` interactions, motion, copy/verbs, and
        anti-patterns.
    -   `skills/create-package/SKILL.md`: Rung 4 full package/plugin
        scaffolding (including `[[tables]]`, `[[ui.blocks]]`, and
        `[[ui.pages]]`).

### 8.2 Bundled `references/` & Deterministic `scripts/`

Under `clients/web/skills/construct-view/` (dashboard-design encodings, density, WCAG AA,
and anti-patterns live in `clients/web/skills/design-ui/references/`):

-   **`references/data-modeling.md`**: The 6-path decision tree (§4.2.2),
    single-table vs. multi-table vs. `GraphSchemaRegistry` `Node`+`Edge` vs.
    view-owned Store state vs. Markdown vs. Store-first ingestion, multi-store
    scoping, schema evolution, and the 5 worked examples (§4.2.3).
-   **`references/grammar-and-lifecycle.md`**: Complete `ViewSpec` /
    `UiDocument` / `<imp-frame>` visual+data+logic recipes, cross-filtering,
    door-gated `ConfirmSpec` templates, and exact playbooks for `add`, `move`,
    `manipulate`, `delete instance`, and 3-phase `delete class` with
    `instance_policy` / `data_policy`.
-   **`scripts/scaffold_view.py`** *(stdlib Python 3, zero network, zero
    external deps)*: Scaffolds validated starter View Class bundles
    (`kpi-dashboard`, `worklist-detail`, `feed-pulse`, `table-explorer`,
    `board-kanban`, `ops-console`, `markdown-brief`) with compliant
    `unit`/`explain`/
    `empty_label`, bounded `limit`, and explicit `data_ownership`.
-   **`scripts/validate_view.py`** *(stdlib Python 3, zero network, zero
    external deps)*: Deterministically audits a `ViewSpec` / `ViewClass` JSON
    bundle against schema rules (`clients/web/src/surface_verify.rs` &
    `clients/web/src/view_compiler.rs` parity), dashboard UX lint rules (mandatory KPI
    `unit`/`explain`/`empty_label`, no raw hex, `<= 6` KPIs per strip, bounded
    query `limit`, no unconfirmed `one_way` actions, Ring 3b/tainted read-only
    clamp, explicit `data_ownership`, and safe class-deletion plan schema),
    exiting `0` on valid bundles and non-zero with actionable path/code
    diagnostics on violations.

### 8.3 Inventory & Verifier Sync Checklist (for the Skills Slice)

When `clients/web/skills/construct-view/` changes:

1.  Register `clients/web/skills/construct-view/SKILL.md` in `clients/web/src/api_skills.rs`
    (`BUNDLED_UI_SKILLS`) and `clients/web/BUILD`.
2.  Keep `construct-view` in `clients/web/README.md` and `skills/README.md` (keeping the
    bundled UI skill count exact).
3.  Wire hermetic positive & negative fixture tests for `scaffold_view.py` and
    `validate_view.py` into `tools/verify/`.
4.  Verify `./tools/verify/doctor.sh --strict` (`ui-skills-inventory-sync`,
    `skill-agent-budgets`, `docs-generated-parity`, `oss-leak-guard`).

--------------------------------------------------------------------------------

## 9. Sequenced Implementation Milestones (`M0`–`M4`)

Every milestone maintains **`0 LOC` in `core/` and `imp/`**, **`0 B` added to
`@imp/core`**, and 100% OSS purity.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Milestone | Scope & Deliverables | Key Exit Oracles |
|---|---|---|
| **M0 — Authoring Skill, References & Scripts** *(sequenced sibling slice)* | `clients/web/skills/construct-view/{SKILL.md,references/*,scripts/*}` (unified Views + `ui_construct` skill), inventory sync (`api_skills.rs`, `clients/web/BUILD`, `clients/web/README.md`, `skills/README.md`), hermetic script tests. | Positive/negative fixtures pass (`validate_view.py` rejects missing KPI `unit`/`explain`, unbounded queries, tainted writes, unconfirmed `one_way`, unsafe class deletion); `doctor.sh --strict` & `pre_push_audit.sh` exit `0`. |
| **M1 — `packages/views` Core Schema, Registry & Safe Deletion** | New `packages/views/` crate (`Views` plugin), `ViewsSchemaProvider` in `GraphSchemaRegistry` (`0` new `store.commit.before` hooks), `view_class` / `view_revision` / `view_instance` CRUD, `view_class_delete_plan` + 3-phase crash-safe deletion + `.trash/` journal recovery, atomic `<ui_dir>/widgets/<slug>.view.json` mirror, `view_*` tools & `views/*` RPCs. | Unit + integration tests prove: instance delete leaves class & shared data intact; class delete `block_if_active` / `detach_snapshot` / `cascade_remove` + `retain` / `trash_then_purge` / `purge_now` never mutates `shared_reads`; crash mid-delete replays cleanly; Ring 3b/tainted write rejected; `doctor.sh --strict` exit `0`. |
| **M2 — Runtime Host, Live `ui_construct` Graduation & Placement** | `packages/views/ui/{views_host,views_dashboard,views_catalog}.ts` (`@imp/components` + `mountDocument` + `<imp-frame>`, `0` cross-plugin UI imports), `ui_construct` graduation into `ViewClass`+`ViewInstance`, dynamic `[[ui.pages]]` promotion/deregistration (`/?view=v_<slug>`), desktop/mobile move/resize/reorder with `PerTierLayoutDeltas`, offline IDB hydration & `E_OFFLINE_ONE_WAY`. | Live `ui_construct` creates durable class+instance surviving reload; move/resize on mobile leaves desktop intact; promoted page deregisters cleanly on delete; offline views render cached data and fail closed with `E_OFFLINE_ONE_WAY` on `one_way`; disabling `packages/views` leaves Workbench with `0` orphan chrome/errors; `0 px` overflow at `375x812` & `1440x900`. |
| **M3 — Data Overlays, Cross-Filtering & Class Evolution** | `view_annotation`, `view_saved_filter`, `view_rollup` helpers; `follows_selection` + `link_param` (cycle-checked) cross-filtering; Store-first `owns_trigger` cron ingestion with auto-sleep & reap; `param_migrations` + LKG pinning + staged capability-widening diff approval. | Breaking class update LKG-pins incompatible instances without crashing; capability-widening edit holds in `staged_version` until human confirm; cyclic `link_param` rejected; deleting a class/instance reaps `owns_trigger` cron jobs; `0` LLM tokens on steady-state SSE updates. |
| **M4 — Portable Native Views & Bundle Export** | Responsive `sm`/`md`/`lg` glanceable layouts for iOS `WidgetKit` / Android Glance ([`mobile-native.md`](mobile-native.md)), starter template gallery, portable `.view-bundle.json` export/import, and visual regression captures across all 4 themes + `contrast: more`. | Same `imp.view@1` class renders on desktop, mobile web, and native glance surfaces; exported bundle round-trips hermetically; WCAG AA contrast and budget gates green. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 10. Open Decisions (`OD-1`–`OD-8`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Decision | Options | Recommended Default |
|---|---|---|---|
| **OD-1** | **Runtime crate home for Views** | (A) Dedicated first-party Ring 1a `packages/views/` crate. (B) Keep all Views logic inside `clients/web/src/`. | **(A).** Keeps `clients/web/` domain-free, enables clean disable/omission, and separates `views` capability tools from `views_lifecycle` Store policy cleanly. |
| **OD-2** | **Canonical source of truth for Ring 3a user View Classes** | (A) Store `view_class` `TypedNode` canonical + atomic `<ui_dir>/widgets/<slug>.view.json` mirror (synced by `spec_sha256`). (B) Disk `*.view.json` files only. | **(A).** Gives multi-device sync, CAS versioning, LKG history, and atomic deletion journals while preserving human-editable local `.view.json` compatibility. |
| **OD-3** | **Default Workbench nav placement for Views Catalog** | (A) `nav = "none"` (accessed via `Customize navigation` -> `Available`, `/views`, `>` Go, and `/?view=views`; user-pinnable). (B) `nav = "primary"` icon in the main rail/bottombar. | **(A).** Keeps the default rail/bottombar focused on primary workspace views (`chat`, `brief`, `tasks`, `flywheel`, `agents`, `quota`, `settings`) while exposing Views as a declarative user-pinnable `[[ui.pages]]` page (`nav = "none"`, `nav_order = 45`, `default_priority = 910`) in `Customize navigation` -> `Available`, `/views`, and `>` Go ([`workbench.md`](workbench.md)); dynamically promoted `v_*` pages stay `nav = "none"` by default until explicitly pinned. |
| **OD-4** | **Default `view_class_delete` policies** | (A) Fail-safe defaults: `instance_policy = "block_if_active"`, `data_policy = "retain"`. (B) Auto-cascade instances and auto-purge owned data. | **(A).** Zero accidental data loss; destructive `cascade_remove` / `trash_then_purge` / `purge_now` always require explicit opt-in and `<imp-confirm-gate>`. |
| **OD-5** | **User-authored tabular storage without a Rust plugin** | (A) Schema-validated `view_record` `TypedNode`s in Store (`<= 5,000` rows), escalating to plugin `[[tables]]` for high-volume SQL workloads. (B) Runtime dynamic `CREATE TABLE` DDL from user JSON. | **(A).** Preserves `GraphSchemaRegistry` O(1) validation, single-owner `[[tables]]` governance (`arch_gates.rs`), and zero runtime DDL migration hazards. |
| **OD-6** | **Multi-source dashboards vs. `MAX_VIEW_SOURCES`** | (A) Keep `MAX_VIEW_SOURCES = 1` on `imp.view@1`; compose multi-source dashboards via `views.dashboard`, `imp.doc@1` (`<= 12`/`24` queries), or aggregator rollups. (B) Raise `MAX_VIEW_SOURCES` to a strict bounded ceiling (`8`) with per-source `limit <= 500` and concrete `state.read:<scope>` declarations. | **(B) (updated in Slice 2).** Lets operational views like Flywheel ship as inspectable, forkable `imp.view@1` Views while keeping capability scoping, duplicate/empty rejection, and `MountMode` query budgets strict (`0 B` added to `@imp/core`). |
| **OD-7** | **Trash retention TTL for `trash_then_purge`** | (A) `7 days` (`604_800_000 ms`, configurable via `[plugins.views].trash_ttl_ms`) with manual `one_way` empty-trash command. (B) `24 hours`. (C) Permanent retain until manual purge. | **(A).** Long enough to recover from mistaken class deletions across a workweek without accumulating unbounded orphan storage. |
| **OD-8** | **Companion skill home (`clients/web/skills/construct-view/` vs. `packages/views/skills/views/`)** | (A) Keep unified `clients/web/skills/construct-view/` under `clients/web/skills/` (bundled via `BUNDLED_UI_SKILLS` so `impromptu-ui` always ships it), keeping `packages/views` wired cleanly at M1. (B) Move to `packages/views/skills/views/`. | **(A).** Unblocks immediate agent authoring quality on top of existing `ui_construct`/`ViewSpec`/`view_compiler` today, with zero dead paths. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->
