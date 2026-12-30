# Views Visual/Data/Logic Grammar & Class/Instance Lifecycle

Canonical schema, capability/door, trust/offline, and symmetric **View Class vs.
View Instance** lifecycle recipes aligned with `specs/blocks.md`,
`specs/workbench.md`, `specs/store.md`, `specs/offline.md`,
`specs/concentric-trust-rings.md`, and
`clients/web/src/{surface_verify,view_compiler,ui_construct,frame,mvp_pages}.rs`.

--------------------------------------------------------------------------------

## 1. Three-Layer View Grammar

### 1.1 Rung 1 — Declarative `imp.view@1` (`ViewSpec`, Default)

Top-level shape (`clients/web/src/surface_verify.rs`, strict `deny_unknown_fields`;
`MAX_VIEW_SPEC_BYTES = 32 KiB`, `MAX_VIEW_ATOMS = 64` recursive,
`MAX_VIEW_DEPTH = 5`, `MAX_VIEW_SOURCES = 8`, `MAX_VIEW_QUERY_LIMIT = 500`,
`MAX_VIEW_TABS = 8`, `MAX_ACTION_BAR_ITEMS = 12`,
`MAX_SECTION_NESTING_DEPTH = 2`):

```json
{
  "v": 1,
  "id": "blocked-tasks",
  "title": "Blocked Tasks",
  "layout": "split",
  "sources": {
    "tasks": {
      "read": { "Nodes": { "tags": ["task", "status:blocked"], "limit": 100 } },
      "where": [{ "path": "$row.body.title", "op": "contains", "value": "$params.q" }],
      "sort": { "path": "$row.updated_at", "dir": "desc" }
    }
  },
  "params": { "q": { "type": "string", "default": "" } },
  "actions": {},
  "capabilities": ["state.read:task"],
  "atoms": [
    { "kind": "filter_bar", "id": "fb", "region": "main", "search_param": "q", "placeholder": "Filter blocked tasks" },
    {
      "kind": "metric_chip", "id": "blocked_cnt", "region": "main",
      "label": "Blocked", "source": "tasks", "agg": "count",
      "unit": "tasks", "explain": "Active tasks tagged status:blocked (up to 100 most recent)",
      "tone": "warn", "empty_label": "0 tasks"
    },
    {
      "kind": "list", "id": "task_list", "region": "main", "source": "tasks",
      "row_key": "$row.id", "primary": "$row.body.title", "secondary": "$row.owner",
      "badge": "$row.body.priority", "select_as": "selected", "empty_label": "No blocked tasks"
    },
    {
      "kind": "kv", "id": "detail", "region": "detail", "bind": "$selected",
      "title": "Task Detail", "empty_label": "Select a task to inspect",
      "fields": [
        { "label": "ID", "path": "$selected.id", "empty_label": "\u2014" },
        { "label": "Owner", "path": "$selected.owner", "empty_label": "\u2014" },
        { "label": "Updated", "path": "$selected.updated_at", "format": "time_pt", "empty_label": "\u2014" }
      ]
    }
  ]
}
```

Closed 15-atom vocabulary (optional `id`, `region: "nav" | "main" | "detail"` on
all atoms):

<!-- mdformat off(reason: standard GFM table rendering) -->

| `kind` | Required Fields | Optional Fields | Compiled `@imp/components` |
|---|---|---|---|
| `metric_chip` | `label`, `source`, `agg` (`count\|sum\|avg\|min\|max\|pct`), `unit`, `explain`, `empty_label` (`value_path` required when `agg != "count"`) | `value_path`, `tone` | `<imp-kpi>` |
| `sparkline` | `source`, `value_path`, `label`, `unit`, `explain`, `empty_label` | `tone`, `fill`, `show_min_max` | `<imp-sparkline>` |
| `chart` | `source`, `label`, `unit`, `explain`, `x_path`, `empty_label`, plus `y_path` or non-empty `series[]` (`{key,label,value_path,tone?}`, `<= 7`) | `chart_type` (`line\|area\|bar`), `series_path`, `y_scale` (`linear\|log`) | `<imp-plot>` |
| `table` | `source`, `row_key`, non-empty `columns[]` (`{key,label,path,format?,numeric?,empty_label?}`), `empty_label` | `select_as` (`format`: `compact\|duration\|time_pt\|pct`; set `numeric: true` on numeric columns) | `<imp-table>` |
| `feed` | `source`, `row_key`, `author`, `body`, `empty_label` | `avatar_text`, `timestamp`, `role`, `chips[]`, `unread`, `select_as` | `<imp-feed>` + `<imp-message>` |
| `list` | `source`, `row_key`, `primary`, `empty_label` | `secondary`, `badge`, `select_as`, `row_actions[]` | `<imp-list>` + `<imp-row>` |
| `board` | `source`, `row_key`, `lane_path`, non-empty `lanes[]` (`{id,label,tone?}`), `card_title` | `card_meta`, `move_action` (must be `two_way`), `select_as`, `empty_lane_label` (always set) | `<imp-grid>` + `<imp-section>` + `<imp-list>` |
| `kv` | `source` or `bind`, `fields[]` (`{label,path,format?,empty_label?}`) | `title`, `empty_label` (always set) | `<imp-section>` + `<imp-row>` |
| `text` | `variant` (`heading\|body\|muted\|banner`), `template` | `title`, `tone`, paired `source` + `value_path` (binds row `0` with `template` fallback) | `<imp-markdown>` / `<imp-callout>` |
| `filter_bar` | *(at least one search/filter/sort control)* | `source`, `search_param`, `placeholder`, `filters[]` (`{param,label,options?,source?,from_source_field?}`), `sort_param`, `sort_options[]` | `<imp-filter-box>`, `<imp-toolbar>`, `<imp-select>`, `<imp-chip>` |
| `button` | `label`, `action_id` (`read` or `two_way` only) | `args`, `variant` (`primary\|secondary\|outline\|ghost\|danger`), `icon` | `<imp-button>` |
| `confirm_gate` | `action_id` (must be `one_way`), `trigger_label`, `title`, `summary`, `blast_radius`, `confirm_label` | `cancel_label`, `tone` (`warn\|danger`) | `<imp-button>` -> host-sealed `<imp-confirm-gate>` |
| `section` | `title`, non-empty `atoms[]` | `open` (default `true`), `layout` (`stack\|grid`), `columns` (`1..=6`); nesting depth `<= 2` | `<imp-section>` + `<imp-stack>` / `<imp-grid>` |
| `tabs` | non-empty `tabs[]` (`{id,label,atoms[]}`, `1..=8`, unique `id`) | `param` (bound to declared `params`), `default_tab` | `<imp-tabs>` + `[data-panel]` `<imp-stack>` |
| `action_bar` | non-empty `items[]` (`{action_id,label?,args?,variant?,icon?,confirm?}`, `1..=12`) | `label`; `one_way` items require `ConfirmSpec` (on action or item override) | `<imp-stack role="group">` + door-gated `<imp-button>`s |

<!-- mdformat on -->

-   **Binding paths:** Dotted `$row.*`, `$params.*`, `$selected` /
    `$selected.*`, `$arg.*`, `$prev.*` (`[A-Za-z0-9_.-]+`, zero prototype keys,
    zero JS expressions).
-   **Sources (`StoreReadFilter`, `1..=8` when declared; omit for static
    views):** XOR `read` (`Node`, `Nodes`, `TagCounts`, `NodeTagEntries`,
    `Edges`, `EventsSince`, `Snapshot`, `TableGet`, `TableQuery` with explicit
    `limit: 1..=500` on row queries) vs. `rpc` (clean same-origin `/api/...`
    `endpoint` XOR `plugin`+`kind`+`action`, optional `rows_path`, `limit:
    1..=500` required on multi-source specs, `poll_ms: 1000..=3600000`), plus
    optional `capability` (concrete `state.read:<scope>`), `store_id`, `where[]`
    (`eq|neq|in|contains`), and `sort` (`asc|desc`). Duplicate source keys and
    explicit empty `sources: {}` fail closed; multi-source specs (`>= 2`) must
    list every source's `state.read:<scope>` in `$.capabilities`. `ParamDef`
    accepts optional `url: bool`.
-   **Plugin-shipped declarative Views (`[[ui.views]]`):** Declare
    `id`, `spec_ref` (confined `*.json` in the plugin asset tree), optional
    `paradigm` (`imp.view@1` default or `imp.doc@1`), `page` (binds onto an
    existing `[[ui.pages]]` entry, preserving `Open view` & URL params),
    `title`, `description`, `icon`, `surfaces`, and `default_size_slot` in
    `plugin.toml` (strict `deny_unknown_fields`). Exposed as `origin = "plugin"`
    (immutable, `E_VIEW_CLASS_BUILTIN` on save/delete, omitted when the plugin
    is disabled, live-rendered via `compile_view_spec_with_options` ->
    `mountDocument`, and 1-click forkable via `view_class_fork` into a Ring 3a
    `vc_<new_slug>` copy).

### 1.2 Rung 2 (`imp.doc@1`), Markdown (`imp.markdown@1`) & Rungs 3–4

-   **`imp.doc@1` (`UiDocument`, `clients/web/src/view_compiler.rs` &
    `clients/web/core/mount.ts`):** `{ schemaVersion: 1, id, title?, capabilities?,
    queries?, form?, params?, commands?, root, nodes? }`.
    -   `MountMode` budgets: `inline` (`32 KiB`, `64` nodes, depth `8`, `4`
        queries; denies `imp-shell`, `imp-pane`, `imp-split`, `imp-grid`,
        `imp-frame`, `imp-confirm-gate`); `widget` (`96 KiB`, `256` nodes, depth
        `12`, `12` queries; denies `imp-shell`, `imp-pane`, `imp-frame`,
        `imp-confirm-gate`); `layout` (`256 KiB`, `1024` nodes, depth `16`, `24`
        queries; denies `imp-frame`, `imp-confirm-gate`).
    -   `BindingExpr` (`max depth 3`, strict keys):
        `{ "$ref": "<scope>.<path>", fallback?, format?, unit?, tz? }` across
        `query | node | item | form | param | local | args | event | sync`, or
        `{ "$fn": "eq|ne|gt|gte|lt|lte|in|and|or|not|if|coalesce|count|get",
        "args": [...] }`. Any other `$*` key (e.g. `$op`, `$query`, `$param`,
        `$item`), nested `$ref`/`$fn` inside literal props, or literal
        `when`/`each.source` fails closed (`E_INVALID_BINDING`). Use `count`
        (not `len`).
    -   **Strict `imp.doc@1` wire shapes** (enforced by `validate_view.py`,
        `packages/views/src/validate/doc.rs`, and `clients/web/src/view_compiler.rs`, with
        structural `params`/`form`/`each`/`when`/`$ref`/`$fn`/`canRead` checks
        also enforced in component-agnostic `clients/web/core/mount.ts`):
        -   `params`: `{ "<key>": { "default": "<string>", "url"?: bool } }`
            (`UiParamField`; never a bare string like `"all"`, and never `type`
            or `enum` — keep those in `ViewClass.params_schema`). Every
            `param.<k>` reference must name a declared key.
        -   `form`: `{ "<key>": { "default": <json>, "schema"?: {...} } }`
            (never a bare scalar).
        -   `queries`: `kind: "nodes"` (`owner?`, `tags?`, `anyTags?`,
            `excludeTags?`, `orderBy?: { field: "updated_at"|"id"|"body.<p>",
            dir: "asc"|"desc" }`, `limit: 1..=500`, `storeId?`) or
            `kind: "table"` (`table`, `filters?`, `orderBy?: [{ col, dir }]`,
            `limit: 1..=500`, `storeId?`). `query.<name>` resolves directly to
            the items **array** (never `query.<name>.rows` or `.items`; use a
            numeric index like `query.<name>.0.id` for one row). Grant every
            queried tag/table (or `*` when untagged) in both
            `capabilities.capabilities` (`state.read:<scope>` or `state.read`)
            and `capabilities.reads`.
        -   `each`: `{ "source": <BindingExpr>, "key"?: "<dotted-path>",
            "template": <UiNode> }` — **no `as` alias** and **no binding object
            in `key`** (use `"key": "id"`). `template` (including nested
            `template.children`) always binds the current element as `item.*`;
            `item.*` outside `each.template` is rejected.
        -   `bind`: `{ "scope": "form"|"param"|"local", "key": "<dotted>",
            "default"?: <json>, "debounceMs"?: <uint> }`. `mountDocument`
            updates `when`, dynamic `props`, and `each` in place on
            `imp-change` (preserving focus/DOM identity; tainted mounts keep
            `param` changes in memory without writing `url`/`persisted` state).
            Name param-bound filter `<imp-select>` IDs `*-filter` (or
            `*-filter-<n>`) so `Escape` resets them to their default.
        -   `props` & `on`: scalar props map via `setAttribute`, so use
            kebab-case `aria-*` (never `ariaLabel`). Use `imp-state-card`
            `title` (not `heading`), `imp-markdown` `markdown` (not `content`
            or URL-checked `src`), `imp-badge` `text`/`label`, `imp-callout`
            `text`, `imp-row` `badge`, `imp-list` `empty-label`, and
            `imp-button` `label` + `on: { "imp-action": { "command", "args"? }
            }` (never `imp-click` or `click`).
    -   `commands[]`: dotted lowercase `id` (`ns.verb`), strict kebab-case
        `door` (`"read" | "two-way" | "one-way"`), scoped `capabilities[]`
        (`ui.read`, `ui.navigate`, `ui.select`, `state.read[:scope]`,
        `state.write[:scope]`, `plugin.action:<method>`), `op` (`op.call` must
        be `{ "method": "plugin.kind.action", "args"?: {...} }` matching
        `plugin.action:<method>`), and mandatory `confirm`
        (`{ title, summary, target?, actionLabel?, tone? }`) on `"one-way"`.
        `views_host.ts` routes commands through the host-sealed dispatcher so
        `"one-way"` buttons open `<imp-confirm-gate>`.

    Minimal verified `imp.doc@1` filtered list over `view_record` rows:

    ```json
    {
      "schemaVersion": 1,
      "id": "review-queue",
      "title": "Review Queue",
      "params": { "relation": { "default": "all", "url": true } },
      "queries": {
        "items": {
          "kind": "nodes",
          "tags": ["view_record", "view:collection:reviews"],
          "orderBy": { "field": "updated_at", "dir": "desc" },
          "limit": 100
        }
      },
      "capabilities": {
        "capabilities": [
          "ui.read",
          "state.read:view_record",
          "state.read:view:collection:reviews"
        ],
        "reads": ["view_record", "view:collection:reviews"],
        "writes": []
      },
      "root": {
        "id": "root",
        "tag": "imp-stack",
        "props": { "direction": "column", "gap": "3" },
        "children": [
          {
            "id": "scope-filter",
            "tag": "imp-select",
            "bind": { "scope": "param", "key": "relation" },
            "props": {
              "aria-label": "Filter reviews",
              "options": [
                { "value": "all", "label": "All" },
                { "value": "incoming", "label": "Incoming" }
              ]
            }
          },
          {
            "id": "total-badge",
            "tag": "imp-badge",
            "props": {
              "text": { "$fn": "count", "args": [{ "$ref": "query.items" }] }
            }
          },
          {
            "id": "empty-state",
            "tag": "imp-state-card",
            "when": {
              "$fn": "eq",
              "args": [
                { "$fn": "count", "args": [{ "$ref": "query.items" }] },
                0
              ]
            },
            "props": {
              "kind": "empty",
              "title": "Queue clear",
              "description": "No pending items."
            }
          },
          {
            "id": "item-list",
            "tag": "imp-stack",
            "each": {
              "source": { "$ref": "query.items" },
              "key": "id",
              "template": {
                "id": "item-row",
                "tag": "imp-stack",
                "props": { "direction": "row", "gap": "2", "wrap": true },
                "when": {
                  "$fn": "or",
                  "args": [
                    {
                      "$fn": "eq",
                      "args": [{ "$ref": "param.relation" }, "all"]
                    },
                    {
                      "$fn": "eq",
                      "args": [
                        { "$ref": "param.relation" },
                        { "$ref": "item.body.data.relation" }
                      ]
                    }
                  ]
                },
                "children": [
                  {
                    "id": "item-link",
                    "tag": "imp-markdown",
                    "props": {
                      "markdown": { "$ref": "item.body.data.link_md" }
                    }
                  },
                  {
                    "id": "item-status",
                    "tag": "imp-badge",
                    "props": { "text": { "$ref": "item.body.data.label" } }
                  }
                ]
              }
            }
          }
        ]
      }
    }
    ```
-   **`imp.markdown@1`:** Sanitized GFM via `<imp-markdown>` (`path` to confined
    relative `*.md` or inline `content`, zero `<script>`/`javascript:`).
-   **Rung 3 — `imp.frame@1` (`<imp-frame>`):** Verified strict-TS `@imp/*` ESM
    module (`clients/web/src/surface_verify.rs` `verify_widget_spec`, `<= 64 KiB`),
    mounted via `POST /api/frame` -> single-use `GET /api/frame/{cap}`
    (`clients/web/src/frame.rs`, `connect-src 'none'`, private `MessageChannel`
    `window.impFrame` in `clients/web/src/widget_sandbox.d.ts`). Permitted only in
    `ring1a | ring1b | ring2 | ring3a` when untainted; forbidden in `ring3b` or
    tainted views (`0` JS). Never nest `<imp-frame>` inside `<imp-frame>`.
-   **Rung 4 — Full Package:** Use `skills/create-package/SKILL.md` for custom
    backend RPCs, `[[tables]]`, `[[ui.blocks]]`, and `[[ui.pages]]`.

### 1.3 Linking, Reactivity & Door-Gated Action Template

-   **Linking scopes:** (1) *Intra-view:* `filter_bar` / `TwoWayBinding` ->
    `params`, `select_as` -> `$selected` `kv`, `<imp-plot sync-key>` shared
    hover/brush; (2) *Inter-view selection:* `follows_selection` edge consuming
    principal-scoped `selection[principal]` (multi-user safe); (3) *Inter-view
    parameters:* typed `link_bindings`
    (`{ from_instance, source_key, target_instance, target_param }`), validated
    as a strict DAG (`E_VIEW_LINK_CYCLE` on any loop).
-   **0-token reactivity:** Steady-state updates flow
    `Store commit -> /api/events SSE -> clients/web/core/state.ts -> keyed DOM diff` (`0`
    LLM tokens). Scheduled sync triggers (`owns_trigger`) must declare
    `min_interval_ms >= 1000`, `max_runs_per_day >= 1`,
    `max_tokens_per_run >= 0`, and auto-sleep when detached.
-   **`DoorClass` & `one_way` confirmation (`ViewSpec` example):**

```json
{
  "actions": {
    "purge_run": {
      "label": "Delete Run",
      "door": "one_way",
      "capability": "plugin.action:runs.delete",
      "target": "rpc:runs:runs_view:delete",
      "confirm": {
        "title": "Delete run record?",
        "summary": "Permanently removes the selected run and its owned artifacts.",
        "blast_radius": "1 run record ($selected.id); shared benchmarks untouched.",
        "confirm_label": "Delete Run",
        "tone": "danger"
      }
    }
  },
  "atoms": [
    {
      "kind": "confirm_gate",
      "id": "purge_gate",
      "action_id": "purge_run",
      "trigger_label": "Delete Run",
      "title": "Delete run record?",
      "summary": "Permanently removes the selected run and its owned artifacts.",
      "blast_radius": "1 run record ($selected.id); shared benchmarks untouched.",
      "confirm_label": "Delete Run",
      "tone": "danger"
    }
  ]
}
```

--------------------------------------------------------------------------------

## 2. View Class vs. View Instance & Trust/Offline Rules

-   **`ViewClass` (`NodeKind = "view_class"`, `id: "vc_<slug>"` or
    `"<plugin>.<slug>"`):** `slug` (`^[a-z][a-z0-9_-]{0,47}$`), `title`,
    `description`, `icon`, `origin`
    (`builtin | plugin | user | workspace_repo`), `paradigm`,
    `class_version >= 1`, `lkg_version`, optional `prev_version` &
    `staged_version`, `spec`, `spec_sha256`, optional confined
    `disk_mirror_path` (`<ui_dir>/widgets/<slug>.view.json`), `params_schema`,
    optional `param_migrations[]`, `capabilities`, server/human-only
    `granted_manifest`, `data_ownership`, `supported_surfaces`,
    `default_size_slot` (`sm | md | lg`), server-stamped `ring`
    (`ring1a | ring1b | ring2 | ring3a | ring3b`) & `trust`
    (`first-party | sandboxed`), monotone `tainted`, and `lifecycle`
    (`active | deprecated | trashed | deleted`). Each save writes an immutable
    `view_revision` (`revision_of`, latest `20` + `lkg_version` + live pinned).
-   **`ViewInstance` (`NodeKind = "view_instance"`, `id: "vi_<uuidv7>"`):**
    `class_id` (`instance_of`), optional `block_id`, `title_override`,
    `upgrade_policy` (`follow_latest | pin_version`), `pinned_class_version`,
    `surface` (`inline | split | pane | grid | page | glance`), `placement`
    (`workbench_id`, `workbench_scope?` `personal | shared`, `container_id?`,
    `page_slug?`, `page_nav?`, `order`, `grid?`, `split_ratio?` `0.20..=0.80`,
    `size_slot`, `pinned`),
    `param_values`, `filter_state`, `link_bindings?`, `detached_snapshot?`
    (read-only `UiDocument`, `0` mutating commands), and `lifecycle`
    (`constructing | active | soft_closed | closed`).
-   **Registered graph kinds (`packages/views/` [planned], `GraphSchemaRegistry`,
    `0` new `store.commit.before` hooks):** Nodes `view_class`, `view_revision`,
    `view_instance`, `view_record`, `view_annotation`, `view_saved_filter`,
    `view_rollup`, `view_deletion_journal`; edges `instance_of`, `revision_of`,
    `owned_by_class`, `placed_in`, `follows_selection`, `owns_trigger`,
    `annotates`, `derived_from`. Non-human callers can never mutate `ring`,
    `trust`, `granted_manifest`, or clear `tainted`.
-   **Trust rings & taint (`packages/services/src/blocks.rs`):** Ring 1a/1b =
    `first-party`; Ring 2 (OOP/MCP) & Ring 3a (user/config) = `sandboxed` (no
    `imp.module@1`, no `shell`/`agent.spawn`/bare `plugin.action`/`:*`); Ring 3b
    (`workspace_repo`) & any `tainted: true` view = strict `read`-only (`0` JS,
    `imp.frame@1` stripped, `clamp_tainted_manifest` keeps only `ui.read` and
    `state.read[:scope]`, all writes fail with `E_TAINT_BLOCKED`).
-   **Offline & multi-user:** Cached Store reads keep rendering with
    `stale-offline` cues; `two_way` edits queue in `clients/web/core/state.ts` outbox;
    `one_way` actions fail closed (`E_OFFLINE_ONE_WAY`). In `MultiUser` /
    `DeviceScope::ReadOnly`, personal instances stay principal-isolated and
    unauthorized write actions are stripped server-side (`StageAFilter`).

--------------------------------------------------------------------------------

## 3. Lifecycle Recipes: Add, Move, Manipulate & Delete

> **Substrate note:** On `@HEAD` today, live authoring uses `ui_construct`
> (`clients/web/src/ui_construct.rs` -> atomic `<ui_dir>/widgets/<id>.view.json`
> auto-discovered by `clients/web/src/static_host.rs`) and `.layout.json` files.
> The typed `view_*` tools below land with `packages/views/` [planned] and follow
> the exact schemas enforced today by `validate_view.py` and `scaffold_view.py`.

1.  **Add (Create Class, Instantiate, Clone):**
    -   *New class:* Run `ui_construct`
        (`shell -> skeleton -> controls -> live`) / `view_construct` with a
        `validate_view.py`-clean spec + `data_ownership` (`two_way`; elevates to
        `one_way` human confirm if requesting write/external capabilities).
    -   *New instance:*
        `view_instance_create(class_id, surface, placement, param_values)`
        validates `param_values` against `params_schema`, creates `vi_<uuidv7>`
        with isolated `block:${instanceId}:*` storage, and attaches
        `instance_of`
        +   `placed_in`.
    -   *Clone vs. fork:* Clone creates a second `ViewInstance` on the same
        `class_id` (inherits future class updates); `view_class_fork` creates a
        new `ViewClass` (`derived_from`, fresh `v1` + new `slug`) so edits never
        affect other instances.
2.  **Move (Reorder, Resize, Promote/Demote):**
    -   `view_instance_move` (`two_way`) updates
        `placement.{order, grid, split_ratio, container_id}` or transitions
        `surface` across `inline <-> split <-> pane/grid <-> page` while
        preserving `id`, `param_values`, `filter_state`, and selection.
    -   Mobile/compact reflow uses `PerTierLayoutDeltas` (`clients/web/core/layout.ts`)
        and `>= 44x44px` menu actions (`Move up/down`, `Move to…`, `Resize`,
        `Remove`) without mutating desktop spans.
    -   *Promote to page:* `page_slug = "v_<page_key>"` (`<= 30`-char suffix so
        total length `<= 32` = `MAX_PAGE_ID_LEN`, non-reserved in
        `clients/web/src/static_host/plugin_assets.rs`), `page_nav = "none"` by default
        until the user pins it. *Demote:* atomically deregisters the dynamic
        page and re-docks
        the instance.
3.  **Manipulate (Configure, Evolve Class, Revert):**
    -   *Instance-only:* `view_instance_update` (`two_way`, undoable) updates
        `param_values`, `filter_state`, `title_override`, or `upgrade_policy`.
    -   *Class update (`view_class_save`):* (a) compatible & non-widening ->
        bump `class_version` + `lkg_version`, zero-blank swap on `follow_latest`
        instances; (b) breaking param schema -> apply lossless declarative
        `param_migrations` or keep existing instances LKG-pinned
        (`upgrade_policy: "pin_version"`, `pinned_class_version: vN`) with a
        review banner; (c) capability widening (new `state.write*`,
        `plugin.action*`, `one_way` action, `imp.frame@1`, or external source)
        -> hold in `staged_version` until human `<imp-confirm-gate>` approval.
    -   *Fault recovery:* `<imp-error-boundary>` preserves LKG and offers retry
        or `view_class_revert` to `prev_version` / `lkg_version`.
4.  **Delete Instance (`view_instance_delete`, `two_way`):**
    -   Transitions `active -> soft_closed` (30 s default TTL, `<= 300 s`),
        pauses triggers, and stashes `view:instance:<id>` tags, sibling
        `link_bindings` / `follows_selection`, and overlay `instance_id` refs in
        `view_deletion_journal` for lossless undo. On expiry/`force_close`: sets
        `closed`, strips `view:*` index & `view:instance:<id>` tags, prunes
        sibling links/edges, reaps triggers, clears `block:<instanceId>:*` keys,
        and deregisters sole `v_<page_key>` pages (`0` impact on class/shared).
5.  **Delete Class (3-Phase `one_way` Protocol; Builtins
    `E_VIEW_CLASS_BUILTIN`):**
    -   *Phase 1 (`view_class_delete_plan`, `read`):* Enumerate
        `live_instances[]`, `owned_triggers[]`, `owned_data_summary`,
        `cross_app_impact` (`view:<slug>`, `view:slug:<slug>`,
        `view:class:<id>`, `view:instance:<id>`, `view:v_<page>`, sibling links,
        overlays), `shared_reads_untouched[]`, `registered_surfaces[]` (block
        IDs, `v_<page_key>` routes, `/slash`, omnibox), and CAS `plan_hash`
        (stale on new refs -> `E_PLAN_STALE`).
    -   *Phase 2 (Human-confirmed `view_class_delete`, `one_way`):* Choose both
        axes explicitly (audit JSON via `validate_view.py --kind delete-plan`;
        fails closed offline with `E_OFFLINE_ONE_WAY` and on mismatch with
        `E_PLAN_STALE`):
        -   `instance_policy`: `block_if_active` *(default, fails with
            `E_VIEW_CLASS_IN_USE` when live instances exist)* |
            `detach_snapshot` *(freezes read-only `UiDocument` with `0` write
            commands and unlinks `instance_of`)* | `cascade_remove` *(closes
            authorized instances; cross-principal pinned instances require
            `owner`/`admin` + `include_other_principals: true`)*.
        -   `data_policy` *(strictly `owned_data` only; `shared_reads` never
            touched)*: `retain` *(default; tags
            `view_data_orphaned:<class_id>`)* | `export_then_purge` *(writes
            `<ui_dir>/exports/<slug>-<ts>/` then trashes)* | `trash_then_purge`
            *(7-day `trash_expires_ms` + atomic move to confined
            `<ui_dir>/.trash/<slug>-<ts>/`, symlink-checked)* | `purge_now`
            *(immediate delete after journal commit; requires
            `confirm.require_match == <slug>` in `<imp-confirm-gate>`)*.
    -   *Phase 3 (Symmetric crash-safe cleanup):* Single CAS tx writes
        `view_deletion_journal`, updates class/instances/triggers/`owned_data`,
        strips cross-app `view:*` tags (reversible on trash +
        `view_class_restore`, permanent on `purge_now` / expired `view_recover`
        with `0` stale `/api/tags` residue; shared node bodies/non-`view:` tags
        untouched; `retain` keeps `view_data_orphaned:<id>`), prunes sibling
        links/edges, refreshes `[[ui.pages]]`/nav pins across tabs (redirecting
        removed `v_<slug>` to `views` or default, purging `block:<inst>:*` /
        `view:<class>:*` / `{block,widget}:views.<slug>:*` /
        `views:page_defaults:*` while keeping drafts), moves files, completes.

## 4. Mandatory Pre-Completion Verification Gate & CLI Reference

Run all three stages before telling a user a created or edited view is ready:

1.  **Static schema + server render check:** Run `validate_view.py` (exit `0`)
    on the spec or `ViewClass` JSON, save via `view_class_save` (or
    `ui_construct(stage="live")`), and verify
    `GET /api/views/render?class_id=<id>&mode=widget` (or `layout`/`inline`)
    returns HTTP `200` with a valid `ui_document` (never `400`).
2.  **Headless browser render + visual screenshot inspection:** Navigate to
    `/?view=views&view_id=<id>&tab=catalog` (plus any placed dashboard tile or
    `/?view=v_<slug>`) in headless Chrome at **desktop (`1440x900`)** and
    **mobile (`443x862`)** in both **empty** and **populated** states. Assert
    `[data-part="view-surface"][data-state="live"]`, `0` console/page errors,
    `0` HTTP `>= 400` responses, and `scrollWidth <= innerWidth` (`0 px`
    horizontal overflow). Capture PNGs (`Page.captureScreenshot`) and inspect
    each image directly (`read_file`) to catch error cards, blank
    badges/buttons/rows, missing titles, unrendered Markdown, or clipping.
3.  **Interactive control testing with mocks & cleanup:** When live data is
    empty, external, or unsafe to mutate, seed temporary fixture/mock records
    (prefer an isolated temporary Store, or `view_record_save` with distinct
    `vrec_mock_*` IDs) and intercept action RPCs
    (`/api/views/action`, `/api/plugins/widgets/<plugin>/<kind>/action`, or
    `/api/commit`) via CDP
    `Fetch.enable` or dry-run handlers. Exercise every control:
    -   Every `<imp-select>` / `<imp-filter-box>` filter option (confirm visible
        rows/counts change in place and `Escape` resets `*-filter` selects).
    -   Every tab (`Preview` / `Configure` / `Inspect` and in-view
        `<imp-tabs>`) and link (verify rendered `<a>` text and safe `href`,
        preventing external navigation during the click check).
    -   Every `<imp-button>` action: confirm `read`/`two-way` dispatches the
        expected mocked payload (including live `param.*` args), and `one-way`
        opens `<imp-confirm-gate>` (`Cancel` sends `0` calls; `Confirm` sends
        `1` mocked call).
    -   **Cleanup:** Delete every temporary mock record (`view_record_delete` or
        temp-Store teardown) and verify the empty state or original row count is
        restored before finishing.

```bash
# List starter templates (kpi-dashboard, worklist-detail, feed-pulse, table-explorer, board-kanban, ops-console, markdown-brief)
python3 clients/web/skills/construct-view/scripts/scaffold_view.py --list-templates

# Scaffold a ViewClass, standalone ViewSpec (.view.json), or class+instance ViewBundle
python3 clients/web/skills/construct-view/scripts/scaffold_view.py --template worklist-detail \
  --slug review-queue --title "Review Queue" --data-path view-owned \
  --source-tag task --format view-bundle --out /tmp/review-queue.bundle.json

# Validate ViewSpec, UiDocument, ViewClass, ViewBundle, or ClassDeletionPlan JSON
python3 clients/web/skills/construct-view/scripts/validate_view.py --json /tmp/review-queue.bundle.json
python3 clients/web/skills/construct-view/scripts/validate_view.py --kind ui-doc --mode widget /tmp/doc.json
python3 clients/web/skills/construct-view/scripts/validate_view.py --tainted /tmp/untrusted.view.json
python3 clients/web/skills/construct-view/scripts/validate_view.py --kind delete-plan /tmp/delete-plan.json
```
