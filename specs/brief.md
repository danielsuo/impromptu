---
title: Chief of Staff Brief
status: active
summary: Zero-token Brief projection, overlay actions, and narrative contract.
updated: 2026-12-28
---

# Chief of Staff Brief

`Brief` is the calm, decision-first front page over an Impromptu workspace: one
deduplicated queue (`decide`) of what waits on the viewing human (`Waiting on
me`) or needs intervention (`Needs attention`).

-   **Status at HEAD (post-W5):** The lazy `/?view=brief` primary-nav split view
    remains registered in `packages/swarm/plugin.toml`
    (`packages/swarm/ui/brief{,_detail}.ts`, `swarm_aux.ts`), and still targets
    the `/api/brief` and `/api/brief/actions` contract documented below.
    However, after W5 reduced `clients/web/` to a bare host shell, the former
    `clients/web/src/{brief_rpc,chrome_summary,sse,boot_seed}.rs` backend modules were
    removed, and `packages/store_http/src/push.rs` currently passes
    `brief: &[]`. In addition, `packages/swarm/src/brief_policy.rs` retired
    per-viewer `swarm.brief.*` `snoozed`/`dismissed` overlays
    (`MAX_BRIEF_SNOOZED_ITEMS = 0`, `MAX_BRIEF_DISMISSED_ITEMS = 0`, allowing
    only deletion or empty clearing writes) in favor of canonical
    `snoozed_until_ms` on the subject node. Direct-Store projection and
    unification with the opt-in `packages/cos` cockpit are tracked in
    [`cos.md`](cos.md) (phase `C3`).

## 1. Core Invariants

1.  **Zero-token, zero-telemetry reads:** `GET /api/brief` never invokes an
    LLM, reads `telemetry.db`, or creates sibling databases.
2.  **One mutation owner:** Existing canonical endpoints remain sole owners of
    domain mutations (`/api/inbox/{id}/respond`, `PATCH /api/tasks/{id}`,
    `/api/tasks/{id}/decide`, `/api/tasks/{id}/nudge`,
    `/api/tasks/pipeline/control`, `/api/reply`,
    `/api/nodes/{id}/{reply,waiting}`, `/api/flywheel/*`,
    `/api/views/classes/{id}/approve-staged`). `POST /api/brief/actions` mutates
    only the caller's Brief overlay state.
3.  **Composable plugin modularity:** Disabling any subset of `tasks`,
    `flywheel`, `models`, `diff`, or `views` omits that plugin's `decide` items
    cleanly while reporting enabled flags in `plugins`.
4.  **Strict isolation:** Cache entries and weak `ETag`s are keyed by
    `(store_path, store_id, viewer_principal)` plus credential scope and mode
    (`full` vs `summary`). Overlay state lives in `ProtectedWrites`-scoped
    `state:<caller>:swarm.brief.<hash(store_id, viewer_principal)>`
    (`tags: ["state"]`), classified as a viewer-only `brief` domain overlay
    (when a `human:owner`-owned overlay exceeds the 16 KiB inline event cap so
    `body_omitted` is set, revision classification falls back to `human:owner`).
    Deserialization ignores retired watermark fields on existing state nodes
    while preserving active `snoozed` and `dismissed` maps.
5.  **Zero new tag prefixes:** `packages/swarm` owns the `swarm.brief.*`
    state-key namespace (`brief_note` schema remains registered in
    `packages/swarm/src/schema.rs` for backward compatibility, unused by
    `/api/brief`).

## 2. `GET /api/brief`

Query parameters:

-   `store_id` (optional; `store` alias accepted, conflicting values -> `400`).
-   `summary` (optional boolean `0|1|false|true`): when `1`, returns the
    lightweight envelope (`ok`, `schema_version`, `store_id`,
    `viewer_principal`, `now_ms`, `head_seq`, `state_version`, `plugins`,
    `decide_count`, `decide_truncated`, `snoozed_count`, `dismissed_count`,
    `next_expiry_ms`) and omits `decide`.

Responses carry `Cache-Control: private, no-cache`,
`Vary: Accept-Encoding, Cookie, Authorization`, and a viewer/store-scoped weak
`ETag` (`304 Not Modified` on `If-None-Match`). Volatile `now_ms`, `head_seq`,
and `age_ms` are excluded from the `ETag` digest so `304` survives TTL expiry
and unrelated heartbeats. The bounded in-memory cache (30 s TTL, 128 entries)
validates `BRIEF_BASE_DOMAINS` (12 non-agent, non-quota domains), narrow
`agent_liveness_rev` (when `swarm` is enabled, ignoring `active_tool` /
`active_phase` churn), `db_file_stamp`, `TasksConfigStamp`, `sync_meta`,
`DisabledPluginsStamp`, and `next_expiry_ms` (so expired snoozes, defers,
liveness horizons, or Computer Use approval expiries bypass `304`).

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
`one_way`), `detail`, and optional structured `card` (`kind_label`,
`source_label`, `origin_title`, `requested_by`, `blocks_landing`,
`why_it_matters`, `question`, `recommendation`, `downsides`, `action_hint`;
omitted on `?summary=1`, where server projection also skips thread-root fetches
and prose extraction; text fields are sanitized and length-capped while
`approval` items preserve literal unstripped text via `escapeApprovalText`;
clients fall back to `detail.context`, `detail.decision`, `detail.gate`,
`links.channel`, `source`, and `cleanPreviewText` when `card` is absent). Every
row appends `snooze` and `dismiss` (`two_way`).

-   **Approvals:** Pending `inbox` `tool_access_request`, `elevation_request`,
    and live Computer Use `decision_request` approval triggers (`one_way` with
    `expires_at_ms` fencing; `approval:inbox:<id>`), plus active `view_class`
    nodes holding `staged_version` (`approval:view_class:<id>`, when `views`
    enabled).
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
    recent-event wait reasons). `detail.latest_message` preserves up to `8,192`
    characters so long decision messages keep trailing options and questions
    intact. Agent `store_reply` tool calls with a human `waiting_on` target
    enforce a pre-post `1,500`-char trimmed body cap
    (`MAX_HUMAN_WAIT_REPLY_CHARS`) so new human-wait asks stay scannable
    (splitting long background into `waiting_on: []` or
    `decision.technical_details`), while keeping direct `reply_in_store` writes
    and `8,192`-char `detail.latest_message` reads intact. `store_reply` accepts
    an optional structured `decision`
    (`ReplyDecision`: `question` `1..=500` chars, optional `why_blocked`
    `<= 500` chars, optional `options` `<= 6` entries of `1..=160` chars trimmed
    and deduplicated preserving first-seen order, optional `recommendation`
    `<= 500` chars; requires at least one human `waiting_on` target and is
    rejected on read-only `side_question` threads) persisted at
    `message.body.decision` for `attention:decision` classification. Structured
    sources (`task.body.decision`, pending `inbox`, or `message.body.decision`)
    emit up to `MAX_INLINE_OPTIONS = 4` direct `option:i` actions (`POST
    /api/tasks/{id}/decide`, `POST /api/inbox/{id}/respond`, or `POST
    /api/reply`), whereas prose-extracted options from unstructured messages are
    display-only (prefilling draft chips without emitting `option:i` actions).
    `reply_target` picks `(thread_id, channel)` as a matched pair from the
    latest waiting message, else an inbox item with `thread_id`, else the task's
    live discussion thread root, falling back to `PATCH /api/tasks/{id}` when
    only `activity_thread_id` exists; standalone waiting nodes and
    single-message waits without a linked task or inbox item emit `clear_wait`
    (`POST /api/nodes/{id}/waiting`). Tasks carrying only a propagated
    `tool_access*` wait for a pending approval do not emit a duplicate decision
    row.
-   **Reviews:** Human-assigned `in_review` tasks merged with directly linked
    pending `inbox` `review_request` nodes (`review:task:<id>`, routed to
    canonical `PATCH /api/tasks/{id}` with `verdict` and `expected_version`;
    exiting `in_review` resolves linked pending `review_request` inbox nodes,
    and stale or already-approved task-bound requests are omitted), standalone
    `review_request` nodes (`review:inbox:<id>`, via `/api/inbox/{id}/respond`),
    plus open viewer-targeted `diff_review` nodes (`review:diff:<change_key>`,
    when `diff` enabled, with `https://`-sanitized `external_url`).
-   **Triage:** Pending or defer-expired `flywheel_binding` items
    (`triage:binding:<id>`, when `flywheel` enabled). Full human reads enrich
    visible triage items via `get_cached_pending_triage_contexts` +
    `finalize_triage_items` (`0` extra RPCs on `?summary=1` or empty triage),
    deriving `title`/`summary` from non-empty `context.headline` /
    `context.summary` while keeping `revision` stable, computing `ETag`
    post-enrichment, and invalidating stopped-flywheel cache entries once
    `flywheel` starts. `accept` routed to an external (`kind = "external"`)
    executor and `reject` on an active external execution emit `one_way` with
    `confirm` (failing closed to `one_way` when routing or binding lookup
    fails). `accept` is omitted without `expected_revision`; `reject` falls back
    to `expected_version` or is omitted.
-   **Blocked (true stops only):** Non-container, non-stopped tasks (excluding
    `blocked` tasks with terminal-done `resolution`) with no live working agent
    that are `circuit-open`, retry-capped (using the 3-failure submit threshold
    and skipping `approved` tasks with future `submit_next_retry_at_ms`),
    parked, or explicitly blocked (`external` or `owner` without an autonomous
    agent/role wait — answered `owner` holds stamped with `owner_replied_at_ms`
    stay suppressed for the 15-minute `OWNER_REPLY_GRACE_MS` window while
    tracking `next_expiry_ms`, immediately yielding to any re-opened human wait
    or `stage_entered_ms > owner_replied_at_ms` re-block and resurfacing after
    expiry with `detail.owner_replied_at_ms` and already-replied follow-up copy
    — or non-dependency `blocked` with a reason and no autonomous wait; `nudge`
    is omitted when `swarm` is disabled, uses plain-English `Ping lead` with
    `resolves: false`, strips raw `msg-*`/`node-*` IDs, surfaces active
    `nudge_cooldown_until_ms` in `detail` + `next_expiry_ms`, and resolves
    readable `origin_title` from non-internal origin roots); open
    dispatch breaker or pause (`blocked:lane:dispatch:{breaker,pause}`);
    halted/paused promote or submit trains (`blocked:lane:{promote,submit}`,
    emitting `resume_train` when paused — with `resolves: false` when a culprit
    or baseline/error halt also remains — or non-resolving `kick_train`
    (`Check for fix` / `Retry submit`, `resolves: false`) with extracted root
    error summaries, `blocks_count`, `blocked_since_ms`, `kick_requested_at_ms`,
    and `Open pipeline`, excluding below-cap merge backoff); and failing
    blocking-gate or errored/timed-out enabled health suites
    (`blocked:suite:<id>`, where non-blocking `triage`/`advisory` runner errors
    emit `priority: 2`, `kind_label: "Health check"`, `blocks_landing: false`,
    boilerplate-stripped error text, and a non-resolving `Re-run` action via
    `POST /api/flywheel/health/run` with `force: true` and `resolves: false`).
    Long-running tasks with live agents, below-cap auto-retries, auto-rebasing
    conflict peels, dependency-blocked tasks, routine `in_review`/`approved`
    tasks, and non-viewer waits never enter `decide`.

Visible items sort by `(section_rank asc, priority asc, kind_rank asc,
blocks_count desc, since_ms asc, id asc)` where `section_rank` places
`Waiting on me` (`approval`, `decision`, `review`) ahead of `Needs attention`
(`blocked`, `triage`) and `kind_rank` is
`approval < decision < blocked < review < triage`, capped at 100 returned rows
(`decide_count` is exact within upstream per-source scan caps of 200 nodes and
50 triage items; `decide_truncated` signals `decide_count > 100`). Because
`Waiting on me` sorts first, `> 100` `blocked`/`triage` rows never crowd out a
`Waiting on me` item.

## 3. `POST /api/brief/actions`

Requires a direct, untainted human caller with `DeviceScope::Owner` (when using
device auth). `TenancyMode::MultiUser` always requires an explicit `owner`,
`admin`, or `member` principal (regardless of `rbac.enabled`);
`TenancyMode::SingleUser` checks the configured owner when `rbac.enabled` is
true (`401` unauthenticated, `403` `ReadOnly` / non-human / tainted /
unauthorized).
Supports `client_op_id` (or `Idempotency-Key`) via `run_reserved_op_sync`
(`409` `E_IDEMPOTENCY_MISMATCH` on conflicting payload) and optional CAS
`expected_version` (`409` on mismatch). Unknown or retired actions
(`mark_caught_up`, `undo_caught_up`) and unknown fields return `400`.

Action      | Required fields       | Behavior
----------- | --------------------- | -------------------------------------
`snooze`    | `item_id`, `until_ms` | Hides while `now_ms < until_ms`.
`unsnooze`  | `item_id`             | Clears an active snooze.
`dismiss`   | `item_id`, `revision` | Hides only that exact `revision`.
`undismiss` | `item_id`             | Restores (`409` on `revision` clash).

Snoozed items reappear immediately at `now_ms >= until_ms` (max horizon 365
days, cap 512). Dismissed items (cap 1024) re-surface automatically when
`revision` advances; lane and `diff_review` revisions hash actionable fields
rather than poll-bumped versions. `POST` returns total stored
`snoozed_count`/`dismissed_count` map sizes, while `GET` reports the count of
currently suppressed `decide` items.

## 4. Primary-Nav Split UI (`/?view=brief`)

`packages/swarm/plugin.toml` declares `[[ui.pages]]` `id = "brief"`
(`title = "Brief"`, `icon = "inbox"`, `nav = "primary"`, `nav_order = 21`,
`default_priority = 21`, `layout = "split"`, `detail_param = "item"`,
`params = ["item", "q"]`, `filter_params = ["q"]`, `unwind_params = ["item"]`,
`slash = "brief"`, `omnibox = true`, `focus = true`, `search.enabled = true`,
and `[[ui.pages.aux_views]]` `id = "digest"`). `chat` (`default_priority = 10`)
remains the default `/` view; `tasks` and `flywheel` stay pinned in primary nav.

-   **Lazy loading & zero cold-boot reads:** `ui/dist/brief.js` and
    `ui/dist/brief_detail.js` stay outside `packages/swarm/ui/dist/index.js`'s
    static closure and attach `@layer widgets` CSS lazily via
    `adoptedStyleSheets` (`+0 B` cold `/` CSS). The Decide-only nav badge
    (hidden at `0`, capped at `99+`) reads `chrome_summary.brief_decide` (and
    generic `page_badges.brief` before `swarm` loads) with zero cold `/`
    `GET /api/brief` calls, switching to the live optimistic controller count
    while `Brief` is active.
-   **SWR, SSE & wipe:** `Brief` hydrates on frame 0 from `snap:swarm_brief` via
    `peekPage`, revalidates with weak `ETag`/`304`, schedules refreshes on
    relevant Store deltas (`wait`/`flywheel`/`task`/`review`/`plugin`, ignoring
    `quota.*`), `brief_decide` changes, and `next_expiry_ms` using keyed DOM
    reuse (`preserveDom`), and wipes snapshots, thread context, overlays, and
    the nav badge on `401`, sign-out/purge, or store/principal switch.
    `parseBriefResponse` requires `ok`, `schema_version === 1`, `decide_count`,
    `now_ms`, `head_seq`, `plugins`, and `decide` (rejecting `?summary=1` and
    tolerating absent or present legacy `watermark`/`know`/`in_motion` fields).
-   **Two-section decision cards, `<imp-scroll>` swipe & 1-step `0 ms`
    actions:** Mounts the list on `<imp-scroll>` (preserving
    `attachStickySections`, `overflow-y: auto` / `overflow-x: hidden`,
    `scroll-padding-block-start`, `data-part="scroll"`, and latched
    pull-to-refresh wired to `ctl.refresh({ invalidate: true })`) and composes
    lazy `@imp/components/decision_card` (`<imp-decision-card>`,
    `setDecisionLine`, `renderDecisionPacket`, packed into
    `@imp/components-extra` with `+0 B` cold `/` cost), lazy
    `@imp/components/swipe_helpers` (`attachRowSwipe`), `<imp-section>`,
    `<imp-badge>`, `<imp-button>`, `<imp-menu>`, `<imp-state-card>`,
    `<imp-confirm-gate>`, `<imp-markdown>`, and `createWorkingToasts` with no
    status bar, `Know`, or `In motion` sections: (1) `Waiting on me (N)`
    (`approval`, `decision`, `review`), then (2) `Needs attention (N)`
    (`blocked`, `triage`), preserving server rank within each section so direct
    waits and decisions always render ahead of `blocked`/`triage`. Both
    collapsible sections default to open and hide individually when empty; the
    calm `"Nothing needs you"` zero state renders only when both are empty
    (unfiltered), and a concise truncation note renders only when
    `decide_truncated` (`decide_count > decide.length`). Each row wraps
    `<imp-decision-card>` (clickable `.imp-decision-card-main` showing
    `kind_label` badge — `warn` for non-blocking `Health check` suites, `danger`
    only when blocking — priority/impact, `source_label`, `requested_by`, age,
    1–2 line cleaned title with unstripped `escapeApprovalText` for `approval`
    items, and an aligned two-column `.imp-decision-card-fields` grid leading
    with the emphasized `Decide:`/`Fix:` line followed by `Why:`,
    `Options:`/`Recommended:`/`Trade-off:` — placing a matching
    `recommendation`/`default_option` first in `Options:` marked `(rec)` while
    preserving original option order in detail chips — and `From:`, omitting
    empty or duplicate text and clamping `[data-clamp='2']` to 2 lines via
    `@scope`-level `@media (max-width: 768px)` and `@container`) in a
    zero-padding `data-key`-synced `.sb-sw` swipe wrapper paired with a
    consistent `<= 3` icon-and-label `.imp-decision-card-actions` bar (compact
    `32px` painted `padding-box` controls inside `>= 44x44px` non-overlapping
    coarse hit boxes gated on `forced-colors: none`, zero unlabeled icon-only
    `Snooze`/`Hide` buttons). Structured `option:i` decisions keep `Accept
    default` as primary and open an inline `Options` `<imp-menu>` listing all
    `option:i` choices (marking `(rec)`) plus `Reply in detail…` (symmetric
    open/close, inner-icon re-tap, outside tap, `Escape`, focus restore, and
    cleanup on row removal or SSE slot repurpose); prose-only decisions never
    auto-send scraped prose — `Reply` and short-right swipe open detail and
    prefill `default_option`/`recommendation` into the inline reply draft only
    when empty (preserving any existing user draft). Touch/pen 4-slot logical
    swipes (LTR; mirrored in RTL via `inlineDx`, allowing drags on
    `button.imp-decision-card-main` while blocking nested action buttons and
    open menus, with reduced-motion reveal banner and `0` `translate3d`) map
    `start.short` to primary `option:i` / `Reply` / `Accept` / approval primary
    (excluding `deny`/`reject`) / `Retry` (or primary) / `Open` (falling back to
    `Open` on read-only/`GET` actions), `start.long` to `Clear wait` (with
    `Undo`) or distinct `Reply`/`Open`, `end.short` to 1-step `Snooze`
    (`Tomorrow` via `buildSnoozePresets`, with `Undo`), and `end.long` to
    `Reject` / explicit approval `Deny` or `Reject` (`id` `deny`/`reject` only,
    never a secondary grant such as `allow_session`) / `Hide` (`dismiss`, with
    `Undo`); every `one_way` action remains gated behind
    `<imp-confirm-gate>` (fail-closed offline), resolving `two_way` actions
    route through `0 ms` optimistic `BriefController` removal with `Undo` and
    rollback on `403`/`409`/`500`/offline, and non-resolving actions
    (`resolves: false`, plus legacy fallback for `nudge`/`run`/non-override
    `kick_train`) stay in place on the card with immediate in-flight / queued /
    cooldown button state (`Pinging lead…` -> `Pinged`, `Checking…` ->
    `Check queued`, `Re-running…`), descriptive settled toasts, and zero bogus
    optimistic hide/advance/resurface loops. `buildBriefAuxSnapshot` orders its
    `<= 5` auxiliary rows `Waiting on me` then `Needs attention` with concise
    `waiting`/`attention` counts.
-   **Split detail, inline reply, omnibox & keyboard:** Selecting a card opens
    `/?view=brief&item=<id>` (`swarm.brief_detail`), emits a deduped
    `imp-workbench-detail` breadcrumb with the readable title instead of the raw
    item ID (clearing on close), and shows the full wrapped title, provenance,
    `Open in <View>` gated directly by `snap.plugins`
    (`chat`/`brief`/`agents` -> `swarm`, `tasks`, `flywheel`, `diff`, `views`,
    `quota` -> `models`), the untruncated `renderDecisionPacket` packet, and the
    action zone above `Thread context` (clickable structured `option:i` buttons,
    width-clamped draft-fill-only option chips with full `title` tooltip when
    `options` lacks `option:i`, remaining actions including `Snooze`/`Hide`, an
    IME-safe per-item-draft inline reply form routing through `replyToItem` when
    `reply_target` is set, and `action_hint`/reply hint). `Thread context`
    renders via `<imp-markdown>` (plain text for `approval`) and marks waiting
    messages from `links.message_ids`; stale or missing `?item=` links render a
    clean unavailable state unwound by `Escape`/Back. The `brief` page hook
    registers `detailReplyCommandId = "swarm.brief.reply"` and `canReplyDetail`
    matching `Decide` IDs only, keeping separate per-item drafts and forwarding
    `source_view = "brief"` (`view:brief`); bare `/?view=brief` posts to `main`.
    View-scoped `[[ui.shortcuts]]` `swarm.brief.next` (`j`) and
    `swarm.brief.prev` (`k`) in `packages/swarm/plugin.toml` dispatch over the
    shared Workbench `KeyEngine` across rendered `[...waiting, ...attention]`
    order outside editable inputs, overlays, `data-focus-capture`, and IME
    composition; resolving, snoozing, hiding, or replying to the open item
    auto-advances along visible `[...waiting, ...attention]` order (or clears
    `item` on the last). `registerPageSearch` wires `?` search (including
    `card` fields), `#` filter chips (`#waiting`, `#attention`, `#approval`,
    `#decision`, `#review`, `#blocked`, `#triage`), and `Escape` filter clear.
