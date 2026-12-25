---
name: ui-construct
description: >-
  Choreograph live UI construction in Impromptu using the `ui_construct` tool.
  Call `ui_construct(stage="shell")` FIRST on live view requests to animate
  `shell -> skeleton -> controls -> live` (or `error`) over SSE; load `views`
  for data modeling, dashboard design, validation, and class/instance lifecycle.
tags:
  - ui-construct
  - live-construction
---

# Live UI Construction Choreography (`ui_construct`)

When a user asks you to build or visualize a feed, dashboard, board, table, or
custom view live in Impromptu, **do not work silently in the background**. Call
**`ui_construct`** immediately to open a live constructing pane across connected
browsers via server-to-UI SSE (`event: ui_construct`) and progress calmly
through `shell -> skeleton -> controls -> live` (or `error`).

## MECE Boundary

-   **Use `ui-construct` (this skill):** Strictly the 4-stage live SSE
    construction protocol, session continuity, reload durability, and error
    unwinding for `ui_construct` (`ui/src/ui_construct.rs`).
-   **Pair with `views` (`ui/skills/views/SKILL.md`):** Dashboard UX and
    encoding selection, the 6-path data-modeling decision framework and
    `DataOwnershipSpec`, `ViewSpec` / `UiDocument` / `<imp-markdown>` /
    `<imp-frame>` grammar, deterministic `scaffold_view.py` + `validate_view.py`
    checks, and adding, moving, updating, forking, or deleting View Instances
    and View Classes.
-   **Delegate custom layout/widget code:** `.layout.json` files ->
    `ui/skills/create-layout/SKILL.md`; custom sandboxed `<imp-frame>` ESM
    modules (`window.impFrame`) -> `ui/skills/ui-widgets/SKILL.md`.

## Session & Persistence Invariants

1.  **One `session_id` end-to-end:** Call `stage: "shell"` first, capture the
    returned `session_id`, and pass that exact `session_id` to `skeleton`,
    `controls`, and `live` (or `error`) so transitions morph in place with zero
    duplicate panes or flicker.
2.  **Reload durability & atomic disk save:** Every transition persists a
    `kind = "ui_construction"` Store node (`preserveDom: true`) and emits
    `ui.construct` over `/api/events`. When `stage: "live"` passes
    `ui/src/surface_verify.rs`, the server atomically writes
    `~/.config/impromptu/ui/widgets/<id>.view.json` (returning `saved_path` and
    `saved_widget_kind`, auto-discovered by `ui/src/standalone_assets.rs`) and
    mounts the compiled `UiDocument` via `ui/core/mount.ts` (`0` LLM tokens on
    steady-state Store SSE updates).
3.  **Store-first & canonical atoms:** Bind `view_spec.sources` to bounded Store
    reads (`limit` `1..=500`), require `unit`/`explain`/`empty_label` on KPIs
    and charts, use `kind: "feed"` (`<imp-feed>`) for message/activity streams,
    and validate non-trivial specs with
    `ui/skills/views/scripts/validate_view.py` (see `ui/skills/views/SKILL.md`).

## 4-Stage Choreography

1.  **`stage: "shell"` (Call FIRST — before heavy queries or analysis):**

    -   Opens and focuses a live blueprint pane (`target: "split"` default on
        desktop, foreground on mobile) with a dashed accent outline, title, and
        live progress stepper.
    -   Save the returned `session_id` and pass it on every subsequent stage so
        all updates animate inside the **exact same pane**.

    ```json
    {
      "stage": "shell",
      "title": "Active Tasks Pulse",
      "status_text": "Opening blueprint frame…",
      "target": "split"
    }
    ```

2.  **`stage: "skeleton"` (As you plan the layout & query Store):**

    -   Declare structural `regions` (`kpi`, `list`, `table`, `board`, `chart`,
        `detail`) so staggered shimmer placeholders preview the exact shape of
        the view while data is gathered.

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

3.  **`stage: "controls"` (As interactive actions & filters lock in):**

    -   Affix toolbar `controls` with explicit safety doors (`door: "two_way"`
        for reversible filters/refresh, `door: "one_way"` for
        destructive/irreversible actions).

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

4.  **`stage: "live"` (Morph into real Store-SSE-bound declarative
    `ViewSpec`):**

    -   Pass a Tier-2 declarative `view_spec` (`v: 1`, `id`, `title`, `layout`:
        `"stack" | "split" | "grid"`, `sources` with Store read filters like
        `Nodes` / `EventsSince`, `capabilities` like `["store.read:nodes"]`, and
        `atoms` from the closed 12-atom vocabulary: `feed`, `list`, `table`,
        `board`, `kv`, `sparkline`, `chart`, `filter_bar`, `metric_chip`,
        `text`, `button`, `confirm_gate`).
    -   For message/mention/activity feeds, prefer `kind: "feed"` (`source`,
        `row_key`, `author`, `body`, `empty_label`, plus optional `avatar_text`,
        `timestamp`, `role`, `chips`, `unread`, `select_as`), which mounts
        `<imp-feed>` (`createFeed`) with keyed zero-flicker updates.
    -   The server validates `view_spec` through `surface_verify` before
        broadcasting and atomically saves
        `~/.config/impromptu/ui/widgets/<id>.view.json` (when a config dir is
        active); if validation reports an error, fix the schema and re-call
        `stage: "live"`.
    -   Once accepted, the blueprint frame dissolves cleanly into the live,
        Store-SSE-connected widget (`0` extra LLM tokens for live updates!).
    -   Before reporting completion, run the mandatory 3-part verification gate
        in `ui/skills/views/SKILL.md` step 4: `validate_view.py` + HTTP `200`
        `/api/views/render` (for saved/graduated View Classes), headless browser
        screenshots visually inspected at `1440x900` and `443x862` (empty and
        populated, `0` errors/blank bindings/`0 px` overflow), and interactive
        clicks on every filter, tab, link, and button (using temporary
        mock/fixture rows and mocked action handlers when data is empty or
        external, cleaned up afterward).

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
