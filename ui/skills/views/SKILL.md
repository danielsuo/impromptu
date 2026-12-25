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

Build durable, zero-flicker **Views** on one UI substrate: `imp.view@1`
(`ui/src/surface_verify.rs`) -> `imp.doc@1` (`UiDocument`,
`ui/src/view_compiler.rs`), mounted by `ui/core/mount.ts` over `@imp/components`
and 44 `--imp-*` tokens (`ui/theme/tokens.css`), plus `imp.markdown@1`
(`<imp-markdown>`) and sandboxed `imp.frame@1` (`<imp-frame>`,
`ui/src/frame.rs`, `window.impFrame`). No parallel renderers, third-party
chart/grid imports, or polling loops.

## MECE Skill Routing & Bundled Toolkit

-   **Use `views`** for **View Class** / **View Instance** CRUD, modeling,
    placement, moves, forks, and reverts.
-   **Delegate:** `ui-construct` (4-stage SSE
    `shell -> skeleton -> controls -> live` / `error`); `create-layout`
    (`.layout.json`, panes); `ui-widgets` (custom DOM/TS, Rung 3 `<imp-frame>`,
    `ui/dist/llms.txt`, `ui/dist/custom-elements.json`); `ui-interactions`
    (input, PTR, optimistic actions, focus); `web-ui-design`, `ui-craft`,
    `ui-animations` (a11y, OKLCH, `<300ms` motion); `create-plugin`
    (`skills/create-plugin/SKILL.md`, Rung 4, `[[ui.pages.aux_views]]`).
-   **Refs & scripts (`ui/skills/views/`):**
    [dashboard-design.md](references/dashboard-design.md) (encodings, density,
    WCAG AA), [data-modeling.md](references/data-modeling.md)
    (`DataOwnershipSpec`, Paths A–F),
    [grammar-and-lifecycle.md](references/grammar-and-lifecycle.md) (grammar,
    `imp.doc@1` example, lifecycle, gate), plus stdlib zero-network
    `scripts/scaffold_view.py` and `scripts/validate_view.py`.

## End-to-End 5-Step Authoring Workflow

1.  **Clarify question, grain & open live chrome:** Pick decision, entity grain,
    and surface (`inline|split|pane|grid|page|glance`). On interactive asks,
    call `ui_construct(stage="shell")` first (`ui-construct`).
2.  **Pick the lightest data path & declare ownership**
    ([data-modeling.md](references/data-modeling.md)):
    -   **A — Read-only projection:** Existing Store entities (`task`,
        `message`, `actor`, `knowledge`, `models`, `quota_snapshots`) -> bounded
        `StoreRead`, zero shadow copies (`shared_reads`).
    -   **B — Single collection:** Uniform scalar entity -> `view_record`
        (`<= 5,000` rows, `owned_data.record_collections`) or one `[[tables]]`.
    -   **C — Multi-table vs. graph:** Dense 1:N -> plugin `[[tables]]`;
        polymorphic/DAG/lifecycle -> typed `Node` + `Edge` in
        `GraphSchemaRegistry` (`0` new `store.commit.before` hooks; no entity
        arrays in one `Node.body`).
    -   **D — Overlays:** `view_annotation` (`annotates`), `view_saved_filter`,
        `view_rollup` (`owned_by_class`).
    -   **E — Markdown:** `<imp-markdown>` (`imp.markdown@1`; `shared_reads` for
        repo docs, `owned_data.markdown_paths` for view-private).
    -   **F — Store-first ingestion:** Budgeted `owns_trigger` cron/plugin sync
        writes normalized Store rows (`as_of_ms`, `source_uri`); View reads SSE
        (`0` tokens/tick). Reserve `RpcSourceSpec` (`poll_ms` `1000..=3600000`)
        for live-only probes.
    -   Keep `shared_reads`, `owned_data`, and `ephemeral_keys` disjoint; set
        `federated_store_badge: true` on multi-store views; no cross-store write
        transactions.
3.  **Compose visual, data & logic on the highest rung that fits:**
    -   *Ladder:* **Rung 1** `imp.view@1` (default, 15 atoms incl. `section`,
        `tabs`, `action_bar`; `0` JS, `<= 32 KiB`, `MAX_VIEW_SOURCES = 8`,
        per-source `state.read:<scope>`, `limit <= 500`, Ring 1–3b/glance) ->
        **Rung 2** `imp.doc@1` (safe `@imp/components`, `<= 4/12/24` queries on
        `inline/widget/layout`, depth-3 `BindingExpr`, `0` JS, Ring 1–3b) ->
        **Rung 3** `imp.frame@1` (`<imp-frame>`, `<= 64 KiB` strict TS,
        `connect-src 'none'`, `window.impFrame`, untainted Ring 1/2/3a) ->
        **Rung 4** Plugin (`create-plugin`).
    -   *Reusable `aux_views`:* Pages declare `[[ui.pages.aux_views]]`
        (`hover|glance|inline`, `max_rows` `1..=5`, `size_slot` `sm|md`,
        `<= 20rem` `[data-imp-aux]` header/hairline rows/footer, "—" missing).
        Ring 2/3/tainted use verified `imp.view@1`/`imp.doc@1` `spec_ref` in
        `ui/` or `assets/` (not `dist/`, read-only, `Capability::Widgets`);
        `imp.module@1` is Ring-1-only. `views.host` embeds `glance`/`inline`
        non-recursively.
    -   *`imp.doc@1` wire rules:* `params` maps to
        `{"default": "<str>", "url"?: bool}` (never bare scalars; `type`/`enum`
        go in `params_schema`); `form` maps to `{"default": <val>}`. Bind only
        `{"$ref": "<scope>.<path>"}` or `{"$fn": "<fn>", "args": []}` (never
        `$op`/`$query`/`$param`/`$item` or `len`; use `count`). `query.<name>`
        is an array (never `.rows`/`.items`); list every queried tag/table in
        `capabilities` and `capabilities.reads`. `each` is
        `{source, key?: "<str>", template}` (no `as`/object `key`; `item.*` only
        in `template`). Use kebab `aria-*` (not `ariaLabel`), `imp-state-card`
        `title` (not `heading`), `imp-markdown` `markdown` (not
        `content`/`src`), `imp-badge` `text`/`label`, `imp-button` `label` +
        `on["imp-action"]` (not `imp-click`), and `*-filter` IDs on param-bound
        `<imp-select>`s for `Escape` reset.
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
        row queries; bounded `Edges`. Link via typed `params` (`filter_bar`,
        `select_as` -> `kv`, `<imp-plot sync-key>`), principal-scoped
        `follows_selection`, acyclic `link_param` (`E_VIEW_LINK_CYCLE`). Doors
        (`read | two_way | one_way` in `ViewSpec`; `read | two-way | one-way` in
        `UiDocument`): `two_way` uses CAS, undo, offline outbox; `one_way` needs
        `confirm` + `confirm_gate`/`action_bar` (host-sealed
        `<imp-confirm-gate>`, never raw in `UiDocument`), fail-closed offline
        (`E_OFFLINE_ONE_WAY`). Ring 3b/tainted: `read`-only (`0` JS,
        `E_TAINT_BLOCKED`). Plugins ship forkable `origin = "plugin"` Views
        (`E_VIEW_CLASS_BUILTIN`) via `[[ui.views]]` in `plugin.toml`.
4.  **Scaffold, validate & pass the 3-part gate** (never stop at
    `view_class_save`; see
    [grammar-and-lifecycle.md](references/grammar-and-lifecycle.md) §4):
    -   *(a) Static + server render:* Run `validate_view.py` (exit `0`), save,
        and confirm HTTP `200` from
        `GET /api/views/render?class_id=<id>&mode=widget` (`layout`/`inline`).

        ```bash
        python3 ui/skills/views/scripts/scaffold_view.py \
          --template kpi-dashboard --slug task-pulse --title "Task Pulse" \
          --source-tag task --out /tmp/task-pulse.view-class.json
        python3 ui/skills/views/scripts/validate_view.py \
          /tmp/task-pulse.view-class.json
        ```

        Templates: `kpi-dashboard`, `worklist-detail`, `feed-pulse`,
        `table-explorer`, `board-kanban`, `ops-console`, `markdown-brief`
        (`--format view-class | view-spec | view-bundle`).
    -   *(b) Headless render + screenshots:* Open
        `/?view=views&view_id=<id>&tab=catalog` (and placed `v_<slug>`) at
        `1440x900` and `443x862` for **both** empty and populated states;
        inspect PNGs (`read_file`) for `0` error cards, blank/broken bindings,
        console/page/HTTP `>= 400` errors, and `0 px` horizontal overflow.
    -   *(c) Interactive & mock test:* Seed temp mock rows when live data is
        empty/external (prefer isolated temp Store) and mock/dry-run action RPCs
        (CDP `Fetch.enable`). Exercise every `<imp-select>` filter (`+ Escape`
        reset), tab, link (`href`), and button (incl. `one-way`
        `<imp-confirm-gate>` cancel + confirm). Delete temp mock rows afterward;
        confirm original row count/empty state.
5.  **Operate Class vs. Instance lifecycle symmetrically**
    ([grammar-and-lifecycle.md](references/grammar-and-lifecycle.md)):
    -   **Identity:** `ViewClass` (`vc_<slug>`) holds versioned spec, LKG
        `view_revision`s, `params_schema`, `capabilities`, `data_ownership`;
        `ViewInstance` (`vi_<uuidv7>`) places it with isolated `param_values`,
        `filter_state`, and per-tier layout (`plugins/views/` owns `view_*`
        tools; `ui_construct(stage="live")` saves
        `<ui_dir>/widgets/<id>.view.json`).
    -   **Add:** `view_class_save`, `view_instance_create`, *clone instance*
        (new placement/filters, same class), or *fork class* (`view_class_fork`,
        new `slug` + `derived_from`).
    -   **Move:** `view_instance_move` across
        `inline <-> split <-> pane/grid <-> page`, keeping ID/params/filters,
        per-tier layout (`ui/core/layout.ts`), and `<= 32`-char `v_<page_key>`
        slugs (`nav = "none"` default, non-reserved in `ui/src/mvp_pages.rs`).
    -   **Manipulate:** `view_instance_update` (`two_way`, sibling-isolated).
        `view_class_save` swaps compatible edits live, runs `param_migrations`
        or LKG-pins breaking instances at `vN`, and holds capability widening in
        `staged_version` until human `<imp-confirm-gate>`; revert via
        `view_class_revert`.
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
