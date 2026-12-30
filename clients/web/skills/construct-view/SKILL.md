---
name: construct-view
description: >-
  Construct, stream, data-model, scaffold, validate, place, move, edit, fork,
  and safely delete Impromptu declarative Views (imp.view@1, imp.doc@1,
  imp.markdown@1, imp.frame@1). Call ui_construct(stage="shell") FIRST on live
  view requests to stream shell -> skeleton -> controls -> live (or error) over
  SSE, and manage View Class/Instance Store CRUD lifecycle. Pair with design-ui
  for dashboard design, layout, <imp-*> components, tokens, and motion; use
  create-package for full packages.
tags:
  - views
  - view-spec
  - view-class
  - view-instance
  - data-modeling
  - ui-construct
  - live-construction
---

# Construct View: Declarative Views, Store Lifecycle & Live `ui_construct`

Build and stream durable **Views** on one substrate: `imp.view@1`
(`clients/web/src/surface_verify.rs`) -> `imp.doc@1` (`clients/web/src/view_compiler.rs`, mounted
by `clients/web/core/mount.ts`), `imp.markdown@1` (`<imp-markdown>`), and sandboxed
`imp.frame@1` (`<imp-frame>`, `clients/web/src/frame.rs`, `window.impFrame`). Zero
parallel renderers, third-party chart/grid imports, or polling loops.

## MECE Boundary & Toolkit

- **`construct-view`** (sole bundled UI skill): 4-stage `ui_construct` SSE
  protocol (`clients/web/src/ui_construct.rs`), View schemas, 6-path Store modeling,
  validation, and **View Class** / **View Instance** CRUD.
- **`design-ui`** (`clients/web/skills/design-ui/SKILL.md`, disk-only): design brief,
  purpose blueprints, encodings, `<imp-*>`/token guides, `.layout.json`,
  density, viewports, interactions, motion, copy. **`create-package`**
  (`skills/create-package/SKILL.md`): Rung 4 packages and `[[ui.blocks]]`.
- **Refs & scripts (`clients/web/skills/construct-view/`):**
  [data-modeling.md](references/data-modeling.md),
  [grammar-and-lifecycle.md](references/grammar-and-lifecycle.md), and stdlib
  zero-network `scripts/scaffold_view.py` + `scripts/validate_view.py`.

## 1. Live 4-Stage `ui_construct` SSE Protocol

On live view requests, **never work silently**. Call
`ui_construct(stage="shell")` **first** (before heavy queries) to open a live
pane over SSE (`event: ui_construct` / `ui.construct` on `/api/events`), then
advance `shell -> skeleton -> controls -> live` (or `error`).

- **One `session_id`:** Reuse the `session_id` returned by `shell` on every
  later stage so updates morph in place with zero duplicate panes.
- **Durability & save:** Each stage persists a `kind = "ui_construction"` Store
  node (`preserveDom: true`). Valid `live` writes
  `~/.config/impromptu/ui/widgets/<id>.view.json` atomically (returning
  `saved_path`, `saved_widget_kind`; discovered by
  `clients/web/src/static_host.rs`) and mounts the `UiDocument` (`0` LLM tokens on
  SSE updates). On validation error, fix and re-call `stage: "live"`.
- **Blocker (`stage: "error"`):** On missing tool/integration/source after
  `shell`/`skeleton`, **always** emit `stage: "error"` with clear `status_text`
  — never leave an infinite shimmer.

Stages (`target: "split"` default on desktop, foreground on mobile;
`regions[].kind`: `kpi|list|table|board|chart|detail`; `controls[].door`:
`read|two_way|one_way`; `layout`: `stack|split|grid`):

```json
{"stage":"shell","title":"Mentions Feed","status_text":"Opening...","target":"split"}
{"session_id":"<id>","stage":"skeleton","status_text":"Staging...","regions":[{"id":"kpi","kind":"kpi","label":"Overview"},{"id":"feed","kind":"list","label":"Mentions"}]}
{"session_id":"<id>","stage":"controls","status_text":"Controls...","controls":[{"id":"refresh","label":"Refresh","door":"two_way"}]}
{"session_id":"<id>","stage":"live","status_text":"Live","view_spec":{"v":1,"id":"live-mentions-feed","title":"Mentions Feed","layout":"stack","sources":{"msgs":{"read":{"Nodes":{"tags":["message"],"limit":50}}}},"capabilities":["state.read:message"],"atoms":[{"kind":"metric_chip","id":"cnt","label":"Mentions","source":"msgs","agg":"count","unit":"items","explain":"Matching messages in Store","tone":"accent","empty_label":"0 items"},{"kind":"feed","id":"feed","source":"msgs","row_key":"$row.id","author":"$row.owner","timestamp":"$row.updated_at","body":"$row.body.text","chips":["$row.kind"],"empty_label":"No mentions yet"}]}}
```

## 2. Data Path & Ownership

Pick decision, grain, and surface (`inline|split|pane|grid|page|glance`), then
the lightest path ([data-modeling.md](references/data-modeling.md)):

- **A — Read-only:** Existing Store entities (`task`, `message`, `actor`,
  `knowledge`, `models`, `quota_snapshots`) -> bounded `StoreRead`
  (`shared_reads`, zero shadow copies).
- **B — Single collection:** Uniform scalar entity -> `view_record` (`<= 5,000`
  rows, `owned_data.record_collections`) or one `[[tables]]`.
- **C — Multi-table / graph:** Dense 1:N -> plugin `[[tables]]`;
  polymorphic/DAG -> typed `Node` + `Edge` in `GraphSchemaRegistry` (`0` new
  `store.commit.before` hooks; no entity arrays in one `Node.body`).
- **D — Overlays:** `view_annotation` (`annotates`), `view_saved_filter`,
  `view_rollup` (`owned_by_class`).
- **E — Markdown:** `imp.markdown@1` (`shared_reads` for repo docs;
  `owned_data.markdown_paths` for view-private).
- **F — Store-first ingestion:** Budgeted `owns_trigger` cron/plugin sync writes
  normalized rows (`as_of_ms`, `source_uri`); View reads SSE (`0` tokens/tick).
  `RpcSourceSpec` (`poll_ms` `1000..=3600000`) only for live probes.

Keep `shared_reads`, `owned_data`, `ephemeral_keys` disjoint; set
`federated_store_badge: true` on multi-store views; no cross-store write txns.

## 3. Rungs, Wire Rules & Safety Doors

- **Ladder:** **R1** `imp.view@1` (default, `0` JS, `<= 32 KiB`,
  `MAX_VIEW_SOURCES = 8`, per-source `state.read:<scope>`, `limit <= 500`, Ring
  1–3b/glance; **15 atoms**: `feed`, `list`, `table`, `board`, `kv`,
  `sparkline`, `chart`, `filter_bar`, `metric_chip`, `text`, `button`,
  `confirm_gate`, `section`, `tabs`, `action_bar`) -> **R2** `imp.doc@1` (safe
  `@imp/components`, `<= 4/12/24` queries on `inline/widget/layout`, depth-3
  `BindingExpr`, `0` JS, Ring 1–3b) -> **R3** `imp.frame@1` (`<= 64 KiB` strict
  TS, `connect-src 'none'`, `window.impFrame`, untainted Ring 1/2/3a) -> **R4**
  Package (`create-package`).
- **`aux_views`:** `[[ui.pages.aux_views]]` (`hover|glance|inline`, `max_rows`
  `1..=5`, `size_slot` `sm|md`, `<= 20rem` `[data-imp-aux]`, "—" missing). Ring
  2/3/tainted: read-only `imp.view@1`/`imp.doc@1` `spec_ref` in `<pkg>/ui/` or
  `assets/` (not `dist/`, `Capability::Widgets`); `imp.module@1` is Ring-1-only;
  `views.host` embeds `glance`/`inline` non-recursively.
- **`imp.doc@1` wire rules:** `params`: `{"default":"<str>","url"?:bool}` (no
  bare scalars; `type`/`enum` in `params_schema`); `form`: `{"default":<val>}`.
  Bind only `{"$ref":"<scope>.<path>"}` or `{"$fn":"<fn>","args":[]}` (no
  `$op`/`$query`/`$param`/`$item`/`len`; use `count`). `query.<name>` is an
  array (not `.rows`/`.items`); list every queried tag/table in `capabilities`
  and `capabilities.reads`. `each`: `{source, key?:"<str>", template}` (no
  `as`/object `key`; `item.*` only in `template`). Use kebab `aria-*` (not
  `ariaLabel`), `imp-state-card` `title` (not `heading`), `imp-markdown`
  `markdown` (not `content`/`src`), `imp-badge` `text`/`label`, `imp-button`
  `label` + `on["imp-action"]` (not `imp-click`), and `*-filter` IDs on
  param-bound `<imp-select>`s for `Escape` reset.
- **Honesty & states:** Require `label`, `unit`, `explain`, `empty_label` on
  `metric_chip`, `sparkline`, `chart`; `numeric: true` on numeric `imp.view@1`
  `table` columns; missing = "—" (never `0`). Use `kind: "feed"` (`<imp-feed>`)
  for message/activity streams. Cover `loading` (`<imp-skeleton>`), `empty`
  (`<imp-state-card kind="empty">`), `error` (`<imp-error-boundary>` + LKG),
  `offline/stale` (`completeness` or `<imp-state-card kind="offline">`), and
  `populated` (never `loading` + `error`). `<= 6` KPIs/strip, `<= 5` regions,
  `<= 7` series, `--imp-*` tokens only.
- **Linking & doors:** Explicit `limit` (`1..=500`, default `100`); bounded
  `Edges`. Link via `params` (`filter_bar`, `select_as` -> `kv`,
  `<imp-plot sync-key>`), `follows_selection`, acyclic `link_param`
  (`E_VIEW_LINK_CYCLE`). Doors (`read|two_way|one_way` in `ViewSpec`;
  `read|two-way|one-way` in `UiDocument`): `two_way` uses CAS/undo/outbox;
  `one_way` needs `confirm` + `confirm_gate`/`action_bar` (host-sealed
  `<imp-confirm-gate>`, never raw in `UiDocument`), fails closed offline
  (`E_OFFLINE_ONE_WAY`). Ring 3b/tainted: `read`-only (`E_TAINT_BLOCKED`).
  Plugins ship forkable `origin = "plugin"` Views (`E_VIEW_CLASS_BUILTIN`) via
  `[[ui.views]]`.

## 4. Scaffold, Validate & 3-Part Gate

Never stop at `view_class_save`
([grammar-and-lifecycle.md](references/grammar-and-lifecycle.md) §4):

1. **Static + render:** Pass `validate_view.py` (exit `0`), save, and confirm
   HTTP `200` on `GET /api/views/render?class_id=<id>&mode=widget`
   (`layout`/`inline`).

   ```bash
   python3 clients/web/skills/construct-view/scripts/scaffold_view.py \
     --template kpi-dashboard --slug task-pulse --title "Task Pulse" \
     --source-tag task --out /tmp/task-pulse.view-class.json
   python3 clients/web/skills/construct-view/scripts/validate_view.py \
     /tmp/task-pulse.view-class.json
   ```

   Templates: `kpi-dashboard`, `worklist-detail`, `feed-pulse`,
   `table-explorer`, `board-kanban`, `ops-console`, `markdown-brief`
   (`--format view-class|view-spec|view-bundle`).
2. **Screenshots:** Open `/?view=views&view_id=<id>&tab=catalog` (and
   `v_<slug>`) at `443x862`, `851x785`, and `1440x900` (empty + populated);
   inspect PNGs (`read_file`) for `0` error cards, broken bindings,
   console/page/HTTP `>= 400` errors, and `0 px` horizontal overflow.
3. **Interactive:** Seed temp mock rows if empty/external (isolated temp Store)
   and mock/dry-run RPCs (CDP `Fetch.enable`). Click every `<imp-select>`
   (`+ Escape` reset), tab, link, and button (incl. `<imp-confirm-gate>`
   cancel + confirm). Delete temp rows and confirm original count/state.

## 5. Class vs. Instance Lifecycle

`ViewClass` (`vc_<slug>`): versioned spec, LKG `view_revision`s,
`params_schema`, `capabilities`, `data_ownership`. `ViewInstance`
(`vi_<uuidv7>`): isolated `param_values`, `filter_state`, per-tier layout
(`packages/views/` owns `view_*` tools;
[grammar-and-lifecycle.md](references/grammar-and-lifecycle.md)).

- **Add:** `view_class_save`, `view_instance_create`, clone instance (same
  class), or `view_class_fork` (new `slug` + `derived_from`).
- **Move:** `view_instance_move` (`inline <-> split <-> pane/grid <-> page`),
  keeping ID/params/filters, per-tier layout (`clients/web/core/layout.ts`), and
  `<= 32`-char `v_<page_key>` (`nav = "none"` default, non-reserved in
  `clients/web/src/static_host/plugin_assets.rs`).
- **Update:** `view_instance_update` (`two_way`, sibling-isolated).
  `view_class_save` swaps compatible edits live, runs `param_migrations` or
  LKG-pins breaking instances, holds capability widening in `staged_version`
  until `<imp-confirm-gate>`; revert via `view_class_revert`.
- **Delete Instance** (`view_instance_delete`, `two_way`): 30 s soft-close +
  undo; drops only its edges, `block:${instanceId}:*`, instance triggers, and
  sole-owned dynamic page; **never** class, siblings, `owned_data`, or
  `shared_reads`.
- **Delete Class** (`view_class_delete_plan` `read` -> `view_class_delete`
  `one_way`; builtins: `E_VIEW_CLASS_BUILTIN`): audit instances, triggers,
  `owned_data`, `shared_reads`, routes, `plan_hash`; confirm `instance_policy`
  (`block_if_active` default | `detach_snapshot` | `cascade_remove`) +
  `data_policy` (`retain` default | `export_then_purge` | `trash_then_purge` 7 d
  `.trash/` | `purge_now` typed slug); fail closed offline (`E_OFFLINE_ONE_WAY`)
  or stale (`E_PLAN_STALE`); deregister routes/blocks/omnibox; **never** touch
  `shared_reads`.
