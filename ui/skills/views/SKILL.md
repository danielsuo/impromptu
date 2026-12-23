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

Build durable, zero-flicker, literature-grounded **Views** over Impromptu's
single canonical UI substrate: declarative `imp.view@1` (`ViewSpec`,
`ui/src/surface_verify.rs`) compiled in Rust (`ui/src/view_compiler.rs`) to
`imp.doc@1` (`UiDocument` / `UiPatch`) and mounted by `ui/core/mount.ts` over
`@imp/components` and the 44 public semantic `--imp-*` tokens
(`ui/theme/tokens.css`), plus `imp.markdown@1` (`<imp-markdown>`) and opt-in
sandboxed `imp.frame@1` (`<imp-frame>`, `ui/src/frame.rs`, `window.impFrame`).
Never invent parallel renderers, third-party chart/grid imports, or client
polling loops.

## MECE Skill Routing & Bundled Toolkit

-   **Use `views` (this skill)** whenever a user or task creates, models,
    inspects, places, moves, resizes, promotes/demotes, configures, updates,
    forks, reverts, or deletes a **View Instance** or **View Class**.
-   **Delegate cleanly to sibling skills (zero overlap):**
    -   `ui-construct` (`ui/skills/ui-construct/SKILL.md`): 4-stage live SSE
        construction choreography (`shell -> skeleton -> controls -> live` /
        `error`) — pair with `views` during interactive builds.
    -   `create-layout` (`ui/skills/create-layout/SKILL.md`): `.layout.json`
        files, multi-pane chrome, and plugin manifest layout wiring.
    -   `ui-widgets` (`ui/skills/ui-widgets/SKILL.md`): DOM/TypeScript contracts
        for custom tables, SVG plots, forms/trees, and Rung 3 `<imp-frame>`
        modules (`ui/dist/llms.txt`, `ui/dist/custom-elements.json`).
    -   `ui-interactions` (`ui/skills/ui-interactions/SKILL.md`): Stateful
        input, pull-to-refresh, optimistic actions, and scroll/focus retention.
    -   `web-ui-design`, `ui-craft`, `ui-animations`: Aesthetic/a11y briefs,
        static spacing/type/OKLCH surfaces, and `<300ms` motion/springs.
    -   `create-plugin` (`skills/create-plugin/SKILL.md`): Rung 4 `asset`,
        `oop`, or `inproc` plugins (`[[tables]]`, `[[ui.pages]]`,
        `[[ui.blocks]]`).
-   **Load on demand under `ui/skills/views/`:**
    -   [`references/dashboard-design.md`](references/dashboard-design.md) —
        literature-backed encodings, 3-band hierarchy, KPI/rollup explanation,
        density, WCAG AA, mobile/desktop layout, and anti-patterns.
    -   [`references/data-modeling.md`](references/data-modeling.md) — 3-class
        `DataOwnershipSpec`, 6-path matrix (Paths A–F), 5 worked examples,
        multi-store scoping, and schema evolution.
    -   [`references/grammar-and-lifecycle.md`](references/grammar-and-lifecycle.md)
        — visual/data/logic grammar, linking/doors, trust/offline rules, and
        `ViewClass` vs. `ViewInstance` lifecycle & deletion recipes.
    -   `ui/skills/views/scripts/scaffold_view.py` &
        `ui/skills/views/scripts/validate_view.py` — deterministic, zero-network
        stdlib Python 3 scaffolder and validator.

## End-to-End 5-Step Authoring Workflow

1.  **Clarify question, grain & open live chrome:** Identify the decision/verb,
    entity grain (dimensions vs. measures), and target surface (`inline`,
    `split`, `pane`, `grid`, `page`, `glance`). On interactive user requests,
    call `ui_construct(stage="shell")` immediately so connected browsers show a
    calm blueprint pane instead of silent latency (`ui-construct`).
2.  **Pick the lightest data-modeling path & declare ownership** (details in
    [`references/data-modeling.md`](references/data-modeling.md)):
    -   **Path A — Read-only projection:** Canonical entities exist in Store
        (`task`, `message`, `actor`, `knowledge`, `models`, `quota_snapshots`)
        -> bounded `StoreRead`, zero shadow copies (`shared_reads`).
    -   **Path B — Single table / collection:** One uniform scalar entity ->
        `view_record` (`<= 5,000` rows, `owned_data.record_collections`) or one
        plugin `[[tables]]` table.
    -   **Path C — Multi-table vs. typed graph (`Node` + `Edge`):** Dense 1:N
        series -> plugin `[[tables]]`; polymorphic entities, DAGs, lifecycles,
        or cross-plugin links -> typed `Node` + `Edge` in `GraphSchemaRegistry`
        (`0` new `store.commit.before` hooks; never pack entity arrays into one
        `Node.body`).
    -   **Path D — View-owned overlays:** Bookmarks, triage notes, saved
        filters, or rollups over shared entities -> `view_annotation`
        (`annotates`), `view_saved_filter`, `view_rollup` (`owned_by_class`),
        keeping shared schemas clean.
    -   **Path E — Markdown / workspace files:** Prose, runbooks, lab notes, or
        VCS-reviewed docs -> `<imp-markdown>` (`imp.markdown@1`) with optional
        frontmatter index (`shared_reads` for repo docs;
        `owned_data.markdown_paths` for view-private docs).
    -   **Path F — Store-first external ingestion:** External APIs, CI, MCP, or
        logs -> budgeted `owns_trigger` cron/plugin sync writes normalized Store
        rows (`as_of_ms`, `source_uri`), View reads Store SSE (`0` tokens/tick,
        offline-safe); reserve `RpcSourceSpec` (`poll_ms` `1000..=3600000`) for
        live-only probes.
    -   Keep `shared_reads`, `owned_data`, and `ephemeral_keys` disjoint; set
        `federated_store_badge: true` on multi-store `store_id` views and forbid
        cross-store write transactions.
3.  **Compose visual, data & logic layers on the highest rung that fits:**
    -   *Escape ladder:* **Rung 1** `imp.view@1` (default, 12 atoms, `0` JS,
        `<= 32 KiB`, `MAX_VIEW_SOURCES = 1`, Ring 1–3b & glance safe) -> **Rung
        2** `imp.doc@1` (safe `@imp/components`, `<= 4/12/24` queries on
        `inline/widget/layout`, depth-3 `BindingExpr`, `0` JS, Ring 1–3b) ->
        **Rung 3** `imp.frame@1` (`<imp-frame>`, `<= 64 KiB` strict TS,
        `connect-src 'none'`, `window.impFrame`, untainted Ring 1/2/3a only) ->
        **Rung 4** Plugin (`skills/create-plugin/SKILL.md`).
    -   *Dashboard UX:* 3-band scan (top filter/freshness plus `<= 1` primary
        CTA; middle `<= 6` `<imp-kpi>` tiles and `1–2` focal
        `<imp-plot>`/`<imp-table>`/`<imp-feed>`/board regions, `<= 5` primary
        regions total; on-demand `<imp-split>` detail `<imp-pane>` at `0 px`
        when empty or mobile `<imp-sheet>`). Use aligned position/zero-based
        length (`<= 7` series plus `Other`, `gapMs` breaks, no pie/3D/dual
        axes), `tabular-nums` (`numeric: true`), only `--imp-*` tokens (zero
        `#hex`/`rgb()`/`oklch()`/`!important`), non-color status cues, WCAG AA
        contrast, `>= 44x44 px` touch targets, and `0 px` horizontal overflow.
    -   *Honesty & 5 states:* Require `label`, `unit`, `explain`, and
        `empty_label` on every `metric_chip`, `sparkline`, and `chart`; render
        missing values as `'—'` (never fake `0`); cover `loading`
        (`<imp-skeleton>`), `empty` (`<imp-state-card kind="empty">`), `error`
        (`<imp-error-boundary>` + LKG), `offline/stale` (`completeness` cue or
        cold `<imp-state-card kind="offline">`), and `populated`. Use `feed`
        (`<imp-feed>`) for message/activity streams.
    -   *Logic, linking & doors:* Require explicit `limit` (`1..=500`, default
        `100`) on row queries and bounded `Edges`. Link via typed `params`
        (`filter_bar`, `select_as` -> `kv`, `<imp-plot sync-key>`),
        principal-scoped `follows_selection`, and acyclic `link_param`
        (`E_VIEW_LINK_CYCLE`). Gate doors (`read | two_way | one_way` in
        `ViewSpec`; `read | two-way | one-way` in `UiDocument`): `two_way` uses
        CAS, undo, and offline outbox; `one_way` requires `confirm` and
        `confirm_gate` (host-sealed `<imp-confirm-gate>`, never raw in
        `UiDocument`) and fails closed offline (`E_OFFLINE_ONE_WAY`); Ring
        3b/tainted views clamp to `read`-only (`0` JS, `E_TAINT_BLOCKED`).
4.  **Scaffold & validate hermetically before publishing:**

    ```bash
    python3 ui/skills/views/scripts/scaffold_view.py \
      --template kpi-dashboard --slug task-pulse --title "Task Pulse" \
      --source-tag task --out /tmp/task-pulse.view-class.json
    python3 ui/skills/views/scripts/validate_view.py /tmp/task-pulse.view-class.json
    ```

    Starter templates: `kpi-dashboard`, `worklist-detail`, `feed-pulse`,
    `table-explorer`, `board-kanban`, `markdown-brief`
    (`--format view-class | view-spec | view-bundle`). Fix every reported
    diagnostic before advancing.
5.  **Deliver & operate Class vs. Instance lifecycle symmetrically** (recipes in
    [`references/grammar-and-lifecycle.md`](references/grammar-and-lifecycle.md)):

    -   **Separate identity:** `ViewClass` (`vc_<slug>`) holds the versioned
        spec, LKG `view_revision`s, `params_schema`, `capabilities`, and
        `data_ownership`; `ViewInstance` (`vi_<uuidv7>`) places a class onto a
        surface with isolated `param_values`, `filter_state`, and per-tier
        layout. (`ui_construct(stage="live")` atomically saves
        `<ui_dir>/widgets/<id>.view.json` via `ui/src/standalone_assets.rs`
        today; `plugins/views/` [planned] adds Store
        `view_class`/`view_instance` nodes and `view_*` tools.)
    -   **Add:** Create class (`ui_construct` / `view_construct` ->
        `view_class_save`), instantiate (`view_instance_create`), *clone
        instance* (new placement/filters, same class), or *fork class*
        (`view_class_fork`, new `slug` + `derived_from` for isolated edits).
    -   **Move:** Reorder, resize, float/dock, or promote/demote across
        `inline <-> split <-> pane/grid <-> page` (`view_instance_move`) keeping
        ID/params/filters, per-tier desktop/mobile layout (`ui/core/layout.ts`),
        and `<= 32`-char `v_<page_key>` slugs (`nav = "none"` default,
        non-reserved in `ui/src/mvp_pages.rs`).
    -   **Manipulate:** Edit one instance (`view_instance_update`, `two_way`)
        without affecting siblings. On class edits (`view_class_save`): swap
        compatible updates live; migrate via declarative `param_migrations` or
        LKG-pin breaking instances at `vN`; hold capability-widening diffs in
        `staged_version` until human `<imp-confirm-gate>` confirm; recover via
        `view_class_revert`.
    -   **Delete Instance vs. Delete Class (never conflate):**
        -   *Instance* (`view_instance_delete`, `two_way`): 30 s soft-close +
            undo, cleans only that instance's edges, `block:${instanceId}:*`
            keys, instance triggers, and sole-owned dynamic page; **never**
            deletes the class, siblings, `owned_data`, or `shared_reads`.
        -   *Class* (`view_class_delete_plan` `read` -> `view_class_delete`
            `one_way`; builtins return `E_VIEW_CLASS_BUILTIN`): audit live
            instances, triggers, `owned_data`, untouched `shared_reads`, routes,
            and `plan_hash`; require human confirm with `instance_policy`
            (`block_if_active` default | `detach_snapshot` | `cascade_remove`) +
            `data_policy` (`retain` default | `export_then_purge` |
            `trash_then_purge` 7 d `.trash/` | `purge_now` typed slug match);
            fail closed offline (`E_OFFLINE_ONE_WAY`) or stale (`E_PLAN_STALE`);
            deregister routes/blocks/omnibox; **never** touch `shared_reads`.
