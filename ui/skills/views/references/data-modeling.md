# Views Data-Modeling Playbook & Decision Matrix

Choosing **where data lives** and **who owns it** is the highest-leverage
decision when creating or editing a View. A clean data model gives zero-flicker
Store SSE updates, offline continuity (`imp-ui-v2`), zero LLM tokens on refresh,
and zero accidental data loss when an instance or class is deleted.

--------------------------------------------------------------------------------

## 1. Three-Class Data Ownership Contract (`DataOwnershipSpec`)

Every `ViewClass` partitions all state it touches into three strictly disjoint
buckets:

1.  **`shared_reads` (`shared_read_only`):** Existing Store nodes, edges, plugin
    `[[tables]]`, or repo-checked Markdown files queried by the View (and only
    mutated, if ever, through their owning domain plugin's gated actions).
    **Never** modified, trashed, or purged when deleting a View Instance or View
    Class.
2.  **`owned_data` (`view_owned`, optional):** Store records or files created
    exclusively for this `ViewClass`—schema-validated `record_collections`
    (`view_record`), owning-plugin `owned_tables` (`[[tables]]`), view-private
    `markdown_paths` (confined relative `*.md`), and optional
    `annotations_enabled` (`view_annotation`) / `saved_filters_enabled`
    (`view_saved_filter`) / `view_rollup` nodes (linked via `owned_by_class` ->
    `view_class`). Untouched on instance deletion; governed by explicit
    `data_policy` (`retain` default) on class deletion.
3.  **`ephemeral_keys` (per-instance transient UI state):** Local sort, scroll,
    collapsed sections, and unsaved filter drafts stored in `ViewInstance` or
    `block:${instanceId}:*` IndexedDB keys. Always safe to wipe when that single
    instance closes.

**Disjointness rule:** No table, node tag, or Markdown path may appear in both
`shared_reads` and `owned_data`, and core domain tags (`task`, `message`,
`actor`, `knowledge`, `review`, `feedback`) must never be claimed as
`owned_data.record_collections`.

--------------------------------------------------------------------------------

## 2. Six-Path Sequential Decision Tree

Walk Q1–Q4 in order and stop at the **lightest** path that fits entity shape,
cardinality, concurrency, and deletion semantics:

```text
Q1: Does the canonical data ALREADY live in Store (tasks, messages, actors, knowledge, models, quota)?
 ├─ YES ─▶ Need view-private stars, triage notes, saved filters, or cached rollups?
 │          ├─ NO  ──▶ Path A: Read-Only Store Projection (0 new writes)
 │          └─ YES ──▶ Path A + Path D: Read-Only Projection + View-Owned Store Overlays
 └─ NO  ─▶ Q2: Does the data originate outside Store (external API, CI, VCS, MCP server, log file)?
            ├─ YES ──▶ Path F: Store-First Ingestion (budgeted `owns_trigger` cron/plugin sync -> Store) + SSE View
            └─ NO  ─▶ Q3: Is the artifact primarily long-form prose, runbook, lab note, or VCS-reviewed doc?
                       ├─ YES ──▶ Path E: Markdown / Workspace Files (`imp.markdown@1` + optional Store index)
                       └─ NO  ─▶ Q4: How many entity types & what relationship/query profile?
                                  ├─ 1 homogeneous entity, scalar fields, no 1:N/M:N links ──▶ Path B: Single Table / `view_record`
                                  └─ Multiple related entities, 1:N/M:N, DAGs, lifecycles, or cross-plugin links
                                      ├─ High-volume rigid relational/time-series (>5k rows, SQL ranges) ──▶ Path C1: Multi-Table (`[[tables]]`)
                                      └─ Polymorphic entities, DAGs, tags, comments, actor/task links ────▶ Path C2: Typed Graph (`Node` + `Edge`)
```

--------------------------------------------------------------------------------

## 3. Decision Matrix (Paths A–F)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Path | Mechanism | Choose When | Reject When | Ownership & Delete Behavior |
|---|---|---|---|---|
| **Path A: Read-Only Store Projection** | Bounded `StoreRead` (`Nodes`, `NodeTagEntries`, `Edges`, `TableQuery`, `TagCounts`, `EventsSince` in `plugins/store/src/backend.rs`) | Canonical entities already exist in Store (`task`, `message`, `actor`, `knowledge`, `models`, `quota_snapshots`). | Never duplicate existing Store records into a second table just to filter, sort, or aggregate them. | `shared_reads` only; `0` data touched on instance or class delete. |
| **Path B: Single Table / Flat Collection** | Ring 3a user class: one `view_record` collection (`OwnedCollectionSpec`, `<= 5,000` rows). Ring 1/2 plugin or `> 5,000` rows / SQL range scans: one plugin `[[tables]]` (`TableSchema` in `plugins/store/src/orm.rs`). | Single uniform entity with fixed scalar columns (habit/workout log, simple inventory, single metric ledger). | Repeating parent attributes across rows, hierarchical containment, or M:N links to tasks/messages/actors. | `owned_data` (`retain` default on class delete; untouched on instance delete). |
| **Path C: Multi-Table vs. Typed Graph (`Node` + `Edge`)** | **C1 Multi-table:** normalized `[[tables]]` in one owning plugin (`skills/create-plugin/SKILL.md`). **C2 Typed graph:** `TypedNode` + `TypedEdge` registered via `GraphSchemaProvider` in `GraphSchemaRegistry` (`plugins/store/src/orm.rs`, `0` new `store.commit.before` hooks) or normalized class-scoped `view_record` collections with foreign keys/edges. | `>= 2` entity types with 1:N or M:N cardinality (e.g., experiments -> runs -> metric samples; projects -> milestones -> dependencies), workflow `status:*` tags, or links to existing Store nodes. | Over-normalizing 30 flat rows into 5 tables (use Path B); jamming hundreds of child objects into one `Node.body` JSON array (CAS contention & unindexed scans). | Domain plugin tables/nodes are `shared_reads` to Views; class-scoped `view_record` collections are `owned_data`. |
| **Path D: View-Owned Store Overlays** | `view_annotation` (`annotates` -> target node), `view_saved_filter`, `view_rollup` (source query + grain + `as_of_seq` recorded in body), all linked `owned_by_class` -> `view_class` (`plugins/views/` [planned]). | Bookmarks, personal triage notes, review pins, comparison baselines, saved filter chips, or precomputed rollups layered over shared data. | Writing ad-hoc view flags (`my_dashboard_starred`) onto `task` or `message` nodes and polluting shared schemas. | `owned_data`; deleting the class never alters the annotated shared nodes. |
| **Path E: Markdown & Workspace Files** | Repo/workspace `*.md` (optional YAML frontmatter) read via `plugins/fs/` and rendered with `<imp-markdown>` (`imp.markdown@1`), optionally indexed into Store for tag/date filtering. | Runbooks, narrative weekly briefs, ADRs, literate lab notes, or artifacts edited in prose and reviewed in VCS. | High-frequency counters, concurrent multi-agent writes, mobile-offline checklists, or relational joins/rollups. | Repo/shared `*.md` -> `shared_reads` (never deleted); view-private `owned_data.markdown_paths` -> obeys `data_policy`. |
| **Path F: Store-First External Ingestion** | Budgeted `plugins/cron/` trigger (`owns_trigger` edge: `min_interval_ms`, `max_runs_per_day`, `max_tokens_per_run`) or connector plugin writes normalized Store rows (`as_of_ms`, `source_uri`, `etag`); View reads Store via SSE. Bounded `RpcSourceSpec` (`poll_ms` `1000..=3600000`) only for lightweight live-only probes. | Upstream lives in CI, issue/PR APIs, MCP tools, telemetry endpoints, or build logs. | Client-side `setInterval` fetches that wipe DOM, break offline hydration, or spend LLM tokens on idle refreshes. | Cached `view_record` rows -> `owned_data`; `owns_trigger` jobs auto-pause on soft-close and reap on delete. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Choosing C1 (Multi-Table `[[tables]]`) vs. C2 (Typed Graph `Node` + `Edge`)

-   Pick **C1 (`[[tables]]`)** when rows are dense, fixed-column, high-volume
    (`> 5,000` rows or append-heavy numeric samples), and queried by range/sort
    on typed scalar columns (`Text | Int | Real | Bool | Blob | Json`). Every
    `[[tables]]` table must have a single owning plugin
    (`skills/create-plugin/SKILL.md`); never create runtime dynamic SQL DDL from
    user JSON.
-   Pick **C2 (`Node` + `Edge` in `GraphSchemaRegistry`)** when entities carry
    tag facets (`status:*`, `priority:*`, `waiting:*`), form DAGs/trees
    (`depends_on`, `subtask_of`, `derived_from`), accept message replies or
    `annotates` overlays, or link across plugin boundaries with CAS `version`
    optimistic concurrency.
-   **Combine C1 + C2** cleanly when metadata/workflow is graph-shaped
    (`experiment` and `run` nodes + edges) while leaf measurements are dense
    tabular series (`metric_samples` table keyed by `run_id`).

--------------------------------------------------------------------------------

## 4. Dimensions, Measures & Multi-Source Composition

-   **Dimensions vs. measures:** Model grouping/filtering keys (status, owner,
    channel, date bucket, repo) as indexed tags or scalar columns; model
    quantitative fields (duration_ms, count, bytes, cost) as numeric fields with
    explicit units in field names and `unit`/`explain` disclosures.
-   **Bounded queries everywhere:** Every `Nodes`, `NodeTagEntries`,
    `EventsSince`, and `TableQuery` source MUST declare `limit` in `1..=500`
    (default `100`) and paginate via cursors; every `Edges` read MUST bound at
    least one of `src`, `dst`, or `kind`.
-   **Bounded multi-source `imp.view@1` vs. larger dashboards:** `imp.view@1`
    enforces `MAX_VIEW_SOURCES = 8` (`ui/src/surface_verify.rs`, `1..=8` when
    `sources` is declared; omit `sources` for static/glance views, and reject
    duplicate or undeclared source names). Multi-source specs (`>= 2` sources)
    require an explicit `limit` in `1..=500` on every row/RPC source and a
    concrete, non-wildcard `state.read:<scope>` in `$.capabilities` (plus
    optional per-source `capability`). Note `inline` mount mode still caps live
    Store queries at `4`. Above `8` sources (or for independent tiles):
    1.  Place multiple `ViewInstance` tiles in a grid dashboard linked by
        `follows_selection` or `link_param`,
    2.  Use `imp.doc@1` (`<= 4` `inline`, `<= 12` `widget`, `<= 24` `layout`
        bounded queries in `ui/src/view_compiler.rs`), or
    3.  Materialize a canonical `view_rollup` / plugin rollup table and bind
        tiles to it so KPIs and breakdowns never drift.

--------------------------------------------------------------------------------

## 5. Five Canonical Worked Examples

### Example 1 — Path A (Read-Only Store Projection): Blocked Tasks & Review Queue

Zero new schemas or shadow writes; queries shared `task` nodes directly:

```json
{
  "sources": {
    "tasks": {
      "read": { "Nodes": { "tags": ["task"], "exclude_tags": ["status:archived"], "limit": 100 } },
      "sort": { "path": "$row.updated_at", "dir": "desc" }
    }
  },
  "data_ownership": {
    "shared_reads": [
      { "kind": "nodes", "tags": ["task"], "description": "Canonical task graph nodes" }
    ],
    "ephemeral_keys": ["sort", "selected_task"]
  }
}
```

### Example 2 — Path B (Single View-Owned Collection): Daily Workout Log

One homogeneous entity (`<= 5,000` rows), Store-canonical across desktop,
mobile, and offline outbox (never browser-only `localStorage`):

```json
{
  "sources": {
    "entries": {
      "read": { "Nodes": { "tags": ["view_record", "collection:workout_entries"], "limit": 100 } },
      "sort": { "path": "$row.body.date", "dir": "desc" }
    }
  },
  "data_ownership": {
    "shared_reads": [],
    "owned_data": {
      "record_collections": [
        {
          "name": "workout_entries",
          "schema_version": 1,
          "max_rows": 5000,
          "fields": {
            "date": { "type": "string", "required": true },
            "activity": { "type": "string", "required": true },
            "minutes": { "type": "number", "required": true, "unit": "min" },
            "notes": { "type": "string" }
          }
        }
      ]
    }
  }
}
```

### Example 3 — Hybrid Path C + Path E: Experiment Tracker + Lab Notes

Normalized graph entities (`experiment` + `run` nodes linked by `run_of` edges),
dense `metric_samples` rows in an owning plugin `[[tables]]` table, and
repo-checked Markdown lab notes (`notes/experiments/*.md`) rendered via
`<imp-markdown>` in the detail pane—all in `shared_reads` of an `imp.doc@1`
multi-query view:

```json
{
  "queries": {
    "experiments": { "kind": "nodes", "tags": ["experiment"], "limit": 100 },
    "runs": { "kind": "nodes", "tags": ["experiment_run"], "limit": 200 },
    "samples": {
      "kind": "table",
      "table": "metric_samples",
      "orderBy": [{ "col": "step", "dir": "asc" }],
      "limit": 500
    }
  },
  "data_ownership": {
    "shared_reads": [
      { "kind": "nodes", "tags": ["experiment"] },
      { "kind": "nodes", "tags": ["experiment_run"] },
      { "kind": "edges", "edge_kind": "run_of" },
      { "kind": "table", "table": "metric_samples" },
      { "kind": "markdown", "path": "notes/experiments" }
    ],
    "owned_data": { "annotations_enabled": true, "saved_filters_enabled": true }
  }
}
```

### Example 4 — Hybrid Path A + Path D: Triage Notes & Saved Filters on Messages

Reads `message` and `task` nodes without mutating them; writes private stars and
notes to `view_annotation` (`annotates` -> message/task) and filter presets to
`view_saved_filter` (`owned_by_class` -> `vc_weekly_triage`). Deleting the class
never alters a single `message` or `task`:

```json
{
  "data_ownership": {
    "shared_reads": [
      { "kind": "nodes", "tags": ["message"] },
      { "kind": "nodes", "tags": ["task"] }
    ],
    "owned_data": {
      "annotations_enabled": true,
      "saved_filters_enabled": true
    },
    "ephemeral_keys": ["active_preset", "scroll_anchor"]
  }
}
```

### Example 5 — Path F (Store-First Ingestion): CI Runs & PR Review Latency

A budgeted `owns_trigger` cron sync writes normalized `ci_runs` records with
`as_of_ms` and `source_uri` into Store (`max_tokens_per_run: 0` deterministic
sync); the View reads Store over SSE (`0` polling flicker, works offline with
`stale-offline` completeness, auto-sleeps when detached, auto-reaps on delete):

```json
{
  "data_ownership": {
    "shared_reads": [],
    "owned_data": {
      "record_collections": [
        {
          "name": "ci_runs",
          "schema_version": 1,
          "max_rows": 2000,
          "fields": {
            "run_id": { "type": "string", "required": true },
            "status": { "type": "string", "required": true },
            "duration_ms": { "type": "number", "unit": "ms" },
            "as_of_ms": { "type": "number", "required": true },
            "source_uri": { "type": "string", "required": true }
          }
        }
      ]
    }
  },
  "triggers": [
    {
      "id": "trig_ci_runs_sync",
      "min_interval_ms": 60000,
      "max_runs_per_day": 720,
      "max_tokens_per_run": 0,
      "keep_alive_detached": false
    }
  ]
}
```

--------------------------------------------------------------------------------

## 6. Multi-Store Scoping, Schema Evolution & Anti-Patterns

-   **Multi-store scoping (`ui/src/multistore.rs`):** Pass optional `store_id`
    (matching `^[A-Za-z0-9_-]{1,64}$`, `validate_identifier`) on `sources.*` and
    matching `data_ownership` entries. When a View or dashboard federates `>= 2`
    stores, set `federated_store_badge: true` (and surface the source store chip
    on rows/tiles) so staging and primary data are never confused. Never combine
    two `store_id`s in one atomic write action.
-   **Schema evolution (zero silent drops, zero orphan tables):**
    -   *Additive* (new optional field with default): bump or keep compatible
        `schema_version`; existing `view_record` nodes stay valid.
    -   *Breaking* (rename, type change, collection split): increment
        `schema_version` AND attach a declarative `read_lens` (`field_aliases`,
        `default_if_missing`) or run an idempotent chunked Store migration.
-   **Reject on sight:** (1) shadow copies of shared Store nodes; (2) giant
    nested arrays in one `Node.body`; (3) view-specific flags written onto
    shared domain nodes; (4) unbounded `Nodes`/`TableQuery`/`Edges` reads; (5)
    canonical user data in `localStorage`/IDB only; (6) `setInterval` fetch
    loops; (7) unowned or dynamically DDL-created SQL tables.
