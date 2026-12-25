---
name: views
description: >-
  Design, data-model, scaffold, validate, place, move, edit, fork, and safely
  delete Impromptu View Classes and View Instances (dashboards, KPI strips,
  charts, tables, feeds, Kanban boards, and Markdown briefs) across visual,
  data, and logic layers (`imp.view@1`, `imp.doc@1`, `imp.markdown@1`,
  `imp.frame@1`). Skip for bare 4-stage `ui_construct` calls (ui-construct),
  `.layout.json` (create-layout), static CSS/motion (ui-craft, ui-animations),
  or full plugins (create-plugin).
tags:
  - views
  - dashboard
  - data-modeling
  - view-spec
  - view-class
  - view-instance
---

# Views: Authoring, Data Modeling & Class/Instance Lifecycle

Build durable, zero-flicker **Views** on Impromptu's single UI substrate:
declarative `imp.view@1` (`ViewSpec`, `ui/src/surface_verify.rs`) compiled in
Rust (`ui/src/view_compiler.rs`) to `imp.doc@1` (`UiDocument` / `UiPatch`) and
mounted by `ui/core/mount.ts` over `@imp/components` and the 44 public semantic
`--imp-*` tokens (`ui/theme/tokens.css`), plus `imp.markdown@1`
(`<imp-markdown>`) and opt-in sandboxed `imp.frame@1` (`<imp-frame>`,
`ui/src/frame.rs`, `window.impFrame`). Never add parallel renderers,
third-party chart/grid imports, or client polling loops.

## MECE Skill Routing & Bundled Toolkit

-   **Use `views`** to create, model, inspect, place, move, resize,
    promote/demote, configure, update, fork, revert, or delete a **View
    Instance** or **View Class**.
-   **Delegate to siblings (zero overlap):**
    -   `ui-construct` (`ui/skills/ui-construct/SKILL.md`): 4-stage live SSE
        (`shell -> skeleton -> controls -> live` / `error`); pair on interactive
        builds.
    -   `create-layout` (`ui/skills/create-layout/SKILL.md`): `.layout.json`,
        multi-pane chrome, plugin manifest layouts.
    -   `ui-widgets` (`ui/skills/ui-widgets/SKILL.md`): DOM/TS contracts for
        custom tables, SVG plots, forms/trees, Rung 3 `<imp-frame>`
        (`ui/dist/llms.txt`, `ui/dist/custom-elements.json`).
    -   `ui-interactions` (`ui/skills/ui-interactions/SKILL.md`): stateful
        input, PTR, optimistic actions, scroll/focus retention.
    -   `web-ui-design`, `ui-craft`, `ui-animations`: aesthetic/a11y briefs,
        spacing/type/OKLCH surfaces, `<300ms` motion/springs.
    -   `create-plugin` (`skills/create-plugin/SKILL.md`): Rung 4
        `asset`/`oop`/`inproc` plugins (`[[tables]]`, `[[ui.pages]]`,
        `[[ui.blocks]]`).
-   **Load on demand under `ui/skills/views/`:**
    -   [dashboard-design.md](references/dashboard-design.md) — encodings,
        3-band hierarchy, KPI/rollup explanation, density, WCAG AA,
        mobile/desktop layout, anti-patterns.
    -   [data-modeling.md](references/data-modeling.md) — 3-class
        `DataOwnershipSpec`, Paths A–F matrix, 5 examples, multi-store scoping,
        schema evolution.
    -   [grammar-and-lifecycle.md](references/grammar-and-lifecycle.md) —
        visual/data/logic grammar, linking/doors, trust/offline, `ViewClass` vs.
        `ViewInstance` lifecycle & deletion recipes.
    -   `ui/skills/views/scripts/scaffold_view.py` &
        `ui/skills/views/scripts/validate_view.py` — deterministic, zero-network
        stdlib Python 3 CLI tools.

## End-to-End 5-Step Authoring Workflow

1.  **Clarify question, grain & open live chrome:** Pick decision/verb, entity
    grain (dimensions vs. measures), and surface (`inline`, `split`, `pane`,
    `grid`, `page`, `glance`). On interactive asks, call
    `ui_construct(stage="shell")` first to show a blueprint pane instead of
    silent latency (`ui-construct`).
2.  **Pick the lightest data path & declare ownership**
    ([data-modeling.md](references/data-modeling.md)):
    -   **Path A — Read-only projection:** Existing Store entities (`task`,
        `message`, `actor`, `knowledge`, `models`, `quota_snapshots`) -> bounded
        `StoreRead`, zero shadow copies (`shared_reads`).
    -   **Path B — Single table/collection:** One uniform scalar entity ->
        `view_record` (`<= 5,000` rows, `owned_data.record_collections`) or one
        plugin `[[tables]]` table.
    -   **Path C — Multi-table vs. typed graph:** Dense 1:N series -> plugin
        `[[tables]]`; polymorphic entities, DAGs, lifecycles, or cross-plugin
        links -> typed `Node` + `Edge` in `GraphSchemaRegistry` (`0` new
        `store.commit.before` hooks; no entity arrays in one `Node.body`).
    -   **Path D — View-owned overlays:** Bookmarks, notes, saved filters, or
        rollups over shared entities -> `view_annotation` (`annotates`),
        `view_saved_filter`, `view_rollup` (`owned_by_class`).
    -   **Path E — Markdown/workspace files:** Prose, runbooks, or VCS docs ->
        `<imp-markdown>` (`imp.markdown@1`), optional frontmatter index
        (`shared_reads` for repo; `owned_data.markdown_paths` for view-private).
    -   **Path F — Store-first ingestion:** External APIs/CI/MCP/logs ->
        budgeted `owns_trigger` cron/plugin sync writes normalized Store rows
        (`as_of_ms`, `source_uri`); View reads Store SSE (`0` tokens/tick,
        offline-safe). Reserve `RpcSourceSpec` (`poll_ms` `1000..=3600000`) for
        live-only probes.
    -   Keep `shared_reads`, `owned_data`, and `ephemeral_keys` disjoint; set
        `federated_store_badge: true` on multi-store `store_id` views; forbid
        cross-store write transactions.
3.  **Compose visual, data & logic on the highest rung that fits:**
    -   *Ladder:* **Rung 1** `imp.view@1` (default, 12 atoms, `0` JS,
        `<= 32 KiB`, `MAX_VIEW_SOURCES = 1`, Ring 1–3b & glance safe) -> **Rung
        2** `imp.doc@1` (safe `@imp/components`, `<= 4/12/24` queries on
        `inline/widget/layout`, depth-3 `BindingExpr`, `0` JS, Ring 1–3b) ->
        **Rung 3** `imp.frame@1` (`<imp-frame>`, `<= 64 KiB` strict TS,
        `connect-src 'none'`, `window.impFrame`, untainted Ring 1/2/3a) ->
        **Rung 4** Plugin (`create-plugin`).
    -   *Dashboard UX:* 3-band scan: top filter/freshness + `<= 1` primary CTA;
        middle `<= 6` `<imp-kpi>` tiles + 1–2 focal
        `<imp-plot>`/`<imp-table>`/`<imp-feed>`/board regions (`<= 5` primary
        total); on-demand `<imp-split>` detail `<imp-pane>` (`0 px` empty) or
        mobile `<imp-sheet>`. Aligned position/zero-based length (`<= 7` series
        + `Other`, `gapMs` breaks, no pie/3D/dual axes), `tabular-nums`
        (`numeric: true`), `--imp-*` tokens only (no
        `#hex`/`rgb()`/`oklch()`/`!important`), non-color status cues, WCAG AA,
        `>= 44x44 px` touch targets, `0 px` horizontal overflow.
    -   *Honesty & 5 states:* Require `label`, `unit`, `explain`, `empty_label`
        on `metric_chip`, `sparkline`, `chart`; show missing values as "—"
        (never fake `0`). Cover `loading` (`<imp-skeleton>`), `empty`
        (`<imp-state-card kind="empty">`), `error` (`<imp-error-boundary>` +
        LKG), `offline/stale` (`completeness` cue or cold
        `<imp-state-card kind="offline">`), and `populated`. Use `feed`
        (`<imp-feed>`) for message/activity streams.
    -   *Logic, linking & doors:* Explicit `limit` (`1..=500`, default `100`) on
        row queries and bounded `Edges`. Link via typed `params` (`filter_bar`,
        `select_as` -> `kv`, `<imp-plot sync-key>`), principal-scoped
        `follows_selection`, acyclic `link_param` (`E_VIEW_LINK_CYCLE`). Doors
        (`read | two_way | one_way` in `ViewSpec`; `read | two-way | one-way` in
        `UiDocument`): `two_way` uses CAS, undo, offline outbox; `one_way` needs
        `confirm` + `confirm_gate` (host-sealed `<imp-confirm-gate>`, never raw
        in `UiDocument`), failing closed offline (`E_OFFLINE_ONE_WAY`). Ring
        3b/tainted clamps to `read`-only (`0` JS, `E_TAINT_BLOCKED`).
4.  **Scaffold & validate hermetically before publishing:**

    ```bash
    python3 ui/skills/views/scripts/scaffold_view.py \
      --template kpi-dashboard --slug task-pulse --title "Task Pulse" \
      --source-tag task --out /tmp/task-pulse.view-class.json
    python3 ui/skills/views/scripts/validate_view.py \
      /tmp/task-pulse.view-class.json
    ```

    Templates: `kpi-dashboard`, `worklist-detail`, `feed-pulse`,
    `table-explorer`, `board-kanban`, `markdown-brief`
    (`--format view-class | view-spec | view-bundle`). Fix every diagnostic
    before advancing.
5.  **Operate Class vs. Instance lifecycle symmetrically**
    ([grammar-and-lifecycle.md](references/grammar-and-lifecycle.md)):
    -   **Identity:** `ViewClass` (`vc_<slug>`) holds versioned spec, LKG
        `view_revision`s, `params_schema`, `capabilities`, `data_ownership`;
        `ViewInstance` (`vi_<uuidv7>`) places it on a surface with isolated
        `param_values`, `filter_state`, and per-tier layout.
        (`ui_construct(stage="live")` atomically saves
        `<ui_dir>/widgets/<id>.view.json` via `ui/src/standalone_assets.rs`;
        `plugins/views/` [planned] adds Store `view_class`/`view_instance` nodes
        and `view_*` tools.)
    -   **Add:** Create class (`ui_construct` / `view_construct` ->
        `view_class_save`), instantiate (`view_instance_create`), *clone
        instance* (new placement/filters, same class), or *fork class*
        (`view_class_fork`, new `slug` + `derived_from`).
    -   **Move:** Reorder, resize, float/dock, or promote/demote across
        `inline <-> split <-> pane/grid <-> page` (`view_instance_move`),
        keeping ID/params/filters, per-tier layout (`ui/core/layout.ts`), and
        `<= 32`-char `v_<page_key>` slugs (`nav = "none"` default, non-reserved
        in `ui/src/mvp_pages.rs`).
    -   **Manipulate:** Edit one instance (`view_instance_update`, `two_way`)
        without touching siblings. Class edits (`view_class_save`): swap
        compatible updates live; run declarative `param_migrations` or LKG-pin
        breaking instances at `vN`; hold capability widening in `staged_version`
        until human `<imp-confirm-gate>`; recover via `view_class_revert`.
    -   **Delete Instance** (`view_instance_delete`, `two_way`; never conflate
        with class): 30 s soft-close + undo; drops only its edges,
        `block:${instanceId}:*` keys, instance triggers, and sole-owned dynamic
        page; **never** deletes class, siblings, `owned_data`, or
        `shared_reads`.
    -   **Delete Class** (`view_class_delete_plan` `read` -> `view_class_delete`
        `one_way`; builtins: `E_VIEW_CLASS_BUILTIN`): audit live instances,
        triggers, `owned_data`, untouched `shared_reads`, routes, `plan_hash`;
        human confirm with `instance_policy` (`block_if_active` default |
        `detach_snapshot` | `cascade_remove`) + `data_policy` (`retain` default
        | `export_then_purge` | `trash_then_purge` 7 d `.trash/` | `purge_now`
        typed slug); fail closed offline (`E_OFFLINE_ONE_WAY`) or stale
        (`E_PLAN_STALE`); deregister routes/blocks/omnibox; **never** touch
        `shared_reads`.
