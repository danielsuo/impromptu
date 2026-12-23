---
name: ui-construct
description: >-
  Choreograph live UI construction in Impromptu using the `ui_construct` tool.
  Call `ui_construct(stage="shell")` FIRST whenever a user asks for a feed,
  dashboard, board, table, or custom view so the browser opens a live
  constructing pane via server->UI SSE (`shell -> skeleton -> controls -> live`
  or `error`).
---

# Live UI Construction (`ui_construct`)

When a user asks you to build, show, or visualize a feed, dashboard, board,
table, or custom UI view in Impromptu, **do not work silently in the
background**. Call the **`ui_construct`** tool immediately to open a live
constructing pane in every connected browser via server→UI SSE
(`event: ui_construct`) and choreograph assembly across four calm stages.

## Core Invariants (Store-First, Reuse, Durable Save)

1.  **Store-First Data Ingress (Zero Flicker):** Always ingest and persist
    external/connector data into `Store` first (`Nodes` or plugin `[[tables]]`),
    then bind `view_spec.sources` to `read: { Nodes: ... }` (or `EventsSince`).
    `@imp/core` reactive signals (`ui/core/state.ts`) subscribe to live Store SSE
    updates (`subscribe` / `read`) and deduplicate unchanged source snapshots,
    so steady-state heartbeats cause zero DOM wipes or flicker. Never build
    ephemeral client polling loops that clear and repopulate DOM on every tick.
2.  **Reuse `ViewSpec` & `@imp/components` First:** Compose `stage: "live"`
    from the closed 12-atom `ViewSpec` set (`feed`, `list`, `table`, `board`,
    `kv`, `sparkline`, `chart`, `filter_bar`, `metric_chip`, `text`, `button`,
    `confirm_gate`), backed by `@imp/components` (`<imp-feed>`, `<imp-list>`,
    `<imp-table>`, `<imp-grid>`, `<imp-row>`, `<imp-sparkline>`, `<imp-plot>`,
    `<imp-filter-box>`, `<imp-kpi>`, `<imp-button>`, `<imp-confirm-gate>`).
    -   For activity, chat, or mention streams, **always use `kind: "feed"`**
        (renders `<imp-feed>` / `createFeed` with keyed in-place updates)—never
        hand-roll bespoke HTML feeds or fall back to `kind: "list"`.
    -   Only drop down to custom Tier-3 `/widget_frame` modules (`create-layout`
        + `ui-widgets`) if the 12 `ViewSpec` atoms cannot express the UI.
3.  **Refresh Durability & Disk Persistence (`~/.config/impromptu/ui/`):**
    -   Every stage transition persists a durable `kind = "ui_construction"`
        node in `Store` (returned in `/api/state` `ui_constructions` even past
        the 500-node general cap) and binds `pane_spec.session_id`
        (`preserveDom: true`), so refreshing mid-build or post-build restores
        the session seamlessly.
    -   When `stage: "live"` validates `view_spec` (with a resolved config
        directory, `~/.config/impromptu/` by default), the server atomically
        saves `~/.config/impromptu/ui/widgets/<id>.view.json` (lazily creating
        `widgets/` and returning `saved_path` + `saved_widget_kind`, e.g.,
        `local:<id>`).
    -   Standalone assets in `~/.config/impromptu/ui/widgets/` and
        `~/.config/impromptu/ui/components/` (`*.view.json`, `.js`, `.mjs`,
        `.html`, manifests) and layouts in `~/.config/impromptu/ui/layouts/`
        (`.layout.json`, `.json`, `.jsonc`) are auto-discovered at runtime
        (`ui/src/standalone_assets.rs`), with explicit `config.toml`
        `[panes].paths` / `[windows].paths` taking precedence.
    -   Users can persist any live constructed view as a `.layout.json` spec
        under `~/.config/impromptu/ui/layouts/`.

## 4-Stage Choreography

1. **`stage: "shell"` (Call FIRST — before heavy queries or analysis):**
   - Opens and focuses a live blueprint pane (`target: "split"` default on
     desktop, foreground on mobile) with a dashed accent outline, title, and
     live progress stepper.
   - Save the returned `session_id` and pass it on every subsequent stage so
     all updates animate inside the **exact same pane**.
   ```json
   {
     "stage": "shell",
     "title": "Active Tasks Pulse",
     "status_text": "Opening blueprint frame…",
     "target": "split"
   }
   ```

2. **`stage: "skeleton"` (As you plan the layout & query Store):**
   - Declare structural `regions` (`kpi`, `list`, `table`, `board`, `chart`,
     `detail`) so staggered shimmer placeholders preview the exact shape of the
     view while data is gathered.
   ```json
   {
     "session_id": "<session_id>",
     "stage": "skeleton",
     "status_text": "Staging KPI & live task feed…",
     "regions": [
       { "id": "kpi", "kind": "kpi", "label": "Overview" },
       { "id": "tasks", "kind": "list", "label": "Tasks" }
     ]
   }
   ```

3. **`stage: "controls"` (As interactive actions & filters lock in):**
   - Affix toolbar `controls` with explicit safety doors (`door: "two_way"` for
     reversible filters/refresh, `door: "one_way"` for destructive/irreversible
     actions).
   ```json
   {
     "session_id": "<session_id>",
     "stage": "controls",
     "status_text": "Affixing toolbar controls…",
     "controls": [
       { "id": "refresh", "label": "Refresh", "door": "two_way" }
     ]
   }
   ```

4. **`stage: "live"` (Morph into real Store-SSE-bound declarative `ViewSpec`):**
   - Pass a Tier-2 declarative `view_spec` (`v: 1`, `id`, `title`, `layout`:
     `"stack" | "split" | "grid"`, `sources` with Store read filters like
     `Nodes` / `EventsSince`, `capabilities` like `["store.read:nodes"]`, and
     `atoms` from the closed 12-atom vocabulary: `feed`, `list`, `table`,
     `board`, `kv`, `sparkline`, `chart`, `filter_bar`, `metric_chip`, `text`,
     `button`, `confirm_gate`).
   - For message/mention/activity feeds, prefer `kind: "feed"` (`source`,
     `row_key`, `author`, `body`, `empty_label`, plus optional `avatar_text`,
     `timestamp`, `role`, `chips`, `unread`, `select_as`), which mounts
     `<imp-feed>` (`createFeed`) with keyed zero-flicker updates.
   - The server validates `view_spec` through `surface_verify` before
     broadcasting and atomically saves
     `~/.config/impromptu/ui/widgets/<id>.view.json` (when a config dir is
     active); if validation reports an error, fix the schema and re-call
     `stage: "live"`.
   - Once accepted, the blueprint frame dissolves cleanly into the live,
     Store-SSE-connected widget (`0` extra LLM tokens for live updates!).
   ```json
   {
     "session_id": "<session_id>",
     "stage": "live",
     "status_text": "Live — bound to Store SSE",
     "view_spec": {
       "v": 1,
       "id": "live-mentions-feed",
       "title": "Mentions Feed",
       "layout": "stack",
       "sources": {
         "msgs": { "read": { "Nodes": { "tags": ["message"], "limit": 50 } } }
       },
       "capabilities": ["store.read:nodes"],
       "atoms": [
         {
           "kind": "metric_chip",
           "id": "cnt",
           "label": "Mentions",
           "source": "msgs",
           "agg": "count",
           "unit": "items",
           "explain": "Matching messages in Store",
           "tone": "accent",
           "empty_label": "0 items"
         },
         {
           "kind": "feed",
           "id": "feed",
           "source": "msgs",
           "row_key": "$row.id",
           "author": "$row.owner",
           "timestamp": "$row.updated_at",
           "body": "$row.body.text",
           "chips": ["$row.kind"],
           "empty_label": "No mentions yet"
         }
       ]
     }
   }
   ```

## Blocker Recovery (`stage: "error"`)

If you discover a missing integration, missing tool, or empty upstream source
after opening `shell` or `skeleton`, **always call `ui_construct` with
`stage: "error"`** and a clear `status_text` explaining the blocker so the user
never stares at an infinite shimmer.
