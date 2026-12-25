---
title: Chief of Staff Brief
status: active
summary: Zero-token Brief projection, overlay actions, and narrative contract.
updated: 2026-12-25
---

# Chief of Staff Brief

`Brief` is the calm, decision-first front page over an Impromptu workspace: one
deduplicated queue of what blocks on the viewing human (`decide`), a delta-only
summary of what changed since their last catch-up (`know`), and a collapsed
operational pulse (`in_motion`).

-   **Live at HEAD (Slice 1):** `GET /api/brief`, `POST /api/brief/actions`,
    per-`(store, principal)` durable overlay state, and the registered
    `brief_note` narrative node schema (`ui/src/brief_rpc.rs`,
    `ui/src/brief_rpc/{sources,collectors}.rs`, `plugins/swarm`).
-   **Queued Target (Slice 2):** Lazy `/?view=brief` primary-nav split view,
    `0 ms` inline actions, Decide-only nav badge, and omnibox reply flow.

## 1. Core Invariants

1.  **Zero-token reads:** `GET /api/brief` never invokes an LLM or creates
    sibling databases (it skips missing `telemetry.db` files). Optional agent
    synthesis attaches asynchronously via validated `brief_note` Store nodes.
2.  **One mutation owner:** Existing canonical endpoints remain sole owners of
    domain mutations (`/api/inbox/{id}/respond`, `PATCH /api/tasks/{id}`,
    `/api/tasks/{id}/decide`, `/api/tasks/{id}/nudge`,
    `/api/tasks/pipeline/control`, `/api/reply`,
    `/api/nodes/{id}/{reply,waiting}`, `/api/flywheel/*`,
    `/api/views/classes/{id}/approve-staged`). `POST /api/brief/actions` mutates
    only the caller's Brief overlay state.
3.  **Composable plugin modularity:** Disabling any subset of `tasks`,
    `flywheel`, `models`, `diff`, or `views` omits that plugin's items, links,
    and metrics cleanly (`null` when unavailable or disabled, never fake `0`).
4.  **Strict isolation:** Cache entries and weak `ETag`s are keyed by
    `(store_path, store_id, viewer_principal)` plus credential scope and mode
    (`full` vs `summary`). Overlay state lives in `ProtectedWrites`-scoped
    `state:<caller>:swarm.brief.<hash(store_id, viewer_principal)>`
    (`tags: ["state"]`), classified as a viewer-only `brief` domain overlay
    (when a `human:owner`-owned overlay exceeds the 16 KiB inline event cap so
    `body_omitted` is set, revision classification falls back to `human:owner`).
5.  **Zero new tag prefixes:** `plugins/swarm` owns `brief_note` (`NodeKind`,
    excluded from chat/post feeds) and the `swarm.brief.*` state-key namespace.

## 2. `GET /api/brief`

Query parameters:

-   `store_id` (optional; `store` alias accepted, conflicting values -> `400`).
-   `summary` (optional boolean `0|1|false|true`): when `1`, returns the
    lightweight envelope (`decide_count`, `decide_truncated`, `snoozed_count`,
    `dismissed_count`, `watermark`, `plugins`, `next_expiry_ms`) and omits
    `decide`, `know`, and `in_motion`.

Responses carry `Cache-Control: private, no-cache`,
`Vary: Accept-Encoding, Cookie, Authorization`, and a viewer/store-scoped weak
`ETag` (`304 Not Modified` on `If-None-Match`). Volatile `now_ms`, `head_seq`,
`age_ms`, and `first_visit` `since_ms` are excluded from the `ETag` digest so
`304` survives TTL expiry and unrelated heartbeats. The bounded in-memory cache
(30 s TTL, 128 entries) validates `db_file_stamp`, `telemetry_db_stamp`,
`TasksConfigStamp`, `sync_meta`, `DisabledPluginsStamp`, and `next_expiry_ms`
(so expired snoozes, defers, liveness, quota, or note TTLs bypass `304`).

Untrusted/tainted requests return `403`; unauthenticated requests return `401`;
`DeviceScope::ReadOnly` and `DeviceScope::Owner` may both read. Under
`TenancyMode::MultiUser` (enforced regardless of `rbac.enabled`), non-device
callers must supply an explicit non-bare-`human` `x-impromptu-principal` on both
`GET` and `POST`, device callers reject mismatched explicit headers, and
`human:owner` does not widen to `"human"`, proxy user headers, `human_user`, or
`USER`/`LOGNAME` (single-user mode preserves local operator handle widening).

### 2.1 `decide` Sources, Deduplication & Ranking

Each `DecideItem` has `id`, `revision` (`r1:<16-hex>`), `kind`
(`approval | decision | blocked | review | triage`), `source`, `priority`
(`0..=4`), `blocks_count`, `since_ms`, `age_ms`, `title`, `summary`, optional
`options` / `default_option`, `route`, `links`, optional `reply_target`,
door-classed `actions` (`read | two_way | one_way`, with `confirm` on
`one_way`), and `detail`. Every row appends `snooze` and `dismiss` (`two_way`).

-   **Approvals:** Pending `inbox` `tool_access_request` and
    `elevation_request` (`approval:inbox:<id>`), plus active `view_class` nodes
    holding `staged_version` (`approval:view_class:<id>`, when `views` enabled).
-   **Decisions:** Viewer-directed `waiting:*` messages/threads, tasks
    (non-container `needs_decision`, own open `decision` not addressed to
    another `decider`, or viewer wait; rolled-up container `needs_decision` is
    excluded), pending `inbox` `decision_request` / `input_request`, and other
    non-terminal waiting nodes. Linked artifacts (including `origin_message_id`,
    `origins`, `derived_from`, `discussion_thread_id`, `decision.message_id`,
    and walked `linked_message_ids`, skipping isolated `branch` nodes) collapse
    into one row (`decision:task:<id>`, else `decision:thread:<id>`,
    `decision:node:<id>`, or `decision:inbox:<id>`) merging unique `options`,
    `default_option`, `reply_target`, linked IDs, and contributing versions plus
    durable `wait_target@since_ms` signatures into `revision` (never bounded
    recent-event wait reasons). `reply_target` picks `(thread_id, channel)` as a
    matched pair from the latest waiting message, else an inbox item with
    `thread_id`, else the task's live discussion thread root, falling back to
    `PATCH /api/tasks/{id}` when only `activity_thread_id` exists. Tasks
    carrying only a propagated `tool_access*` wait for a pending approval do not
    emit a duplicate decision row.
-   **Reviews:** Human-assigned `in_review` tasks merged with directly linked
    pending `inbox` `review_request` nodes (`review:task:<id>`, routed to
    canonical `PATCH /api/tasks/{id}` with `verdict` and `expected_version`;
    exiting `in_review` resolves linked pending `review_request` inbox nodes,
    and stale or already-approved task-bound requests are omitted), standalone
    `review_request` nodes (`review:inbox:<id>`, via `/api/inbox/{id}/respond`),
    plus open viewer-targeted `diff_review` nodes (`review:diff:<change_key>`,
    when `diff` enabled, with `https://`-sanitized `external_url`).
-   **Triage:** Pending or defer-expired `flywheel_binding` items
    (`triage:binding:<id>`, when `flywheel` enabled). `accept` routed to an
    external (`kind = "external"`) executor and `reject` on an active external
    execution emit `one_way` with `confirm` (failing closed to `one_way` when
    routing or binding lookup fails). `accept` is omitted without
    `expected_revision`; `reject` falls back to `expected_version` or is
    omitted.
-   **Blocked (true stops only):** Non-container, non-stopped tasks (excluding
    `blocked` tasks with terminal-done `resolution`) with no live working agent
    that are `circuit-open`, retry-capped (using the 3-failure submit threshold
    and skipping `approved` tasks with future `submit_next_retry_at_ms`),
    parked, or explicitly blocked (`external`, `owner` without autonomous wait,
    or non-dependency `blocked` with a reason and no autonomous wait; `nudge` is
    omitted when `swarm` is disabled); open dispatch breaker or pause
    (`blocked:lane:dispatch:{breaker,pause}`); halted/paused promote or submit
    trains (`blocked:lane:{promote,submit}`, emitting `resume_train` when
    paused and excluding below-cap merge backoff); and blocking-gate failing or
    errored/timed-out enabled health suites (`blocked:suite:<id>`).
    Long-running tasks with live agents, below-cap auto-retries, auto-rebasing
    conflict peels, dependency-blocked tasks, routine `in_review`/`approved`
    tasks, and non-viewer waits never enter `decide`.

Visible items sort by `(priority asc, kind_rank asc, blocks_count desc,
since_ms asc, id asc)` where `kind_rank` is
`approval < decision < blocked < review < triage`, capped at 100 returned rows
(`decide_count` is exact within upstream per-source scan caps of 200 nodes and
50 triage items; `decide_truncated` signals `decide_count > 100`).

### 2.2 `know` (Delta Since Watermark)

On first visit (`caught_up_at_ms == null`), `watermark.first_visit` is `true`
and `since_ms` defaults to `now_ms - 24h`.

-   `shipped` (plus exact `shipped_count`): completed tasks since `since_ms`
    grouped under their parent goal/container (`shipped:goal:<id>`) or
    standalone (`shipped:task:<id>`), deduplicated landed `diff_review` changes
    (`shipped:change:<change_key>`), and resolved viewer decision threads from
    recent `wait.resolved` events (`shipped:thread:<id>`).
-   `heads_up`: threshold alerts only — visible tight quota profiles (`warn`,
    `danger`, `exhausted`, `blocked`, excluding hidden or disabled providers)
    when `models` is enabled, warning or non-blocking failing health suites and
    recurring (`>= 2`) `shift_left` incidents when `flywheel` is enabled.
-   `staged`: outbound `diff_comment` drafts (`local_draft`, `remote_draft`,
    `publish_failed`; never `local_only` or `published`) when `diff` is enabled,
    filtering human-authored drafts by `author.principal` (else `author.id`).
-   `narrative` (omitted when absent/invalid/stale): newest valid `brief_note`
    node (preferring viewer-scoped over shared) with `schema_version == 1` (if
    set), non-empty `summary` (`<= 1200` chars), optional `highlights` (`<= 8`
    strings, `<= 280` chars each), no taint marker, matching optional non-empty
    string `store_id` and `principal` (non-strings rejected),
    `as_of_ms > since_ms`, `as_of_seq > since_seq` (when both present, and
    `<= head_seq`), `since_ms >= watermark.since_ms`,
    `since_seq >= watermark.since_seq`, and `now_ms < expires_at_ms` (if set).
    `author` reports immutable `node.owner` (falling back to `body.author` only
    when `node.owner` is empty).

### 2.3 `in_motion`

-   `counts`: `active`, `running`, `in_review`, `queued`, `approved`, `blocked`
    (`null` when `tasks` disabled), plus `agents_working` and `agents_online`
    (`null` when `swarm` disabled/unavailable).
-   `goals`: active container task rollups (`done`, `active`, `total`, `route`).
-   `health`: `{ status, total, passing, warning, failing, pending }` or `null`.
-   `quota`: tightest profile `{ bucket_key, label, used_pct, remaining_pct,
    window, health, tight_count }` or `null`.
-   `links`: enabled drill-through views (`tasks`, `flywheel`, `diff`, `agents`,
    `quota`, `views`).

## 3. `POST /api/brief/actions`

Requires a direct, untainted human caller with `DeviceScope::Owner` (when using
device auth). `TenancyMode::MultiUser` always requires an explicit `owner`,
`admin`, or `member` principal (regardless of `rbac.enabled`);
`TenancyMode::SingleUser` checks the configured owner when `rbac.enabled` is
true (`401` unauthenticated, `403` `ReadOnly` / non-human / tainted /
unauthorized).
Supports `client_op_id` (or `Idempotency-Key`) via `run_reserved_op_sync`
(`409` `E_IDEMPOTENCY_MISMATCH` on conflicting payload) and optional CAS
`expected_version` (`409` on mismatch). Unknown fields return `400`.

Action           | Required fields       | Behavior
---------------- | --------------------- | -------------------------------------
`mark_caught_up` | none                  | Saves prior watermark, advances it.
`undo_caught_up` | none                  | Restores prior (`409` if none).
`snooze`         | `item_id`, `until_ms` | Hides while `now_ms < until_ms`.
`unsnooze`       | `item_id`             | Clears an active snooze.
`dismiss`        | `item_id`, `revision` | Hides only that exact `revision`.
`undismiss`      | `item_id`             | Restores (`409` on `revision` clash).

`mark_caught_up` accepts optional `at_ms` (`0 < at_ms <= now_ms`) and `at_seq`
(`<= head_seq`), setting the watermark to that point (including explicit
rewinds, while saving the prior watermark for undo), and never clears or hides
open `decide` items. Snoozed items reappear immediately at
`now_ms >= until_ms` (max horizon 365 days, cap 512). Dismissed items (cap
1024) re-surface automatically when `revision` advances; lane, `diff_review`,
and quota revisions hash actionable fields rather than poll-bumped versions.
`POST` returns total stored `snoozed_count`/`dismissed_count` map sizes, while
`GET` reports the count of currently suppressed `decide` items.
