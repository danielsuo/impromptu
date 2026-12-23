# Impromptu UI Feature Map Reference

Module-by-module inventory for Impromptu's v2 UI stack (`ui/`, `plugins/*/ui/`),
kept synchronized with disk via `verifiers/doctor.sh` (`#10f`, `#11i`).

## 1. Theme & Core Primitives (`ui/theme/`, `ui/core/`)

-   `ui/theme/` (`index.ts`, `theme.ts`, `tokens.css`, `scales.css`,
    `layers.css`, `reset.css`, `base.css`,
    `themes/{default,warm-paper,terminal}.css`) — Layer 1 `@imp/theme` 44-token
    OKLCH multi-theme system (`light`/`dark`), typography, spacing, elevation,
    and runtime theme/contrast registry.
-   `ui/core/` (`reactive.ts`, `queue.ts`, `state.ts`, `idb.ts`, `doors.ts`,
    `dispatch.ts`, `press.ts`, `gesture.ts`, `key.ts`, `focus.ts`, `motion.ts`,
    `floating.ts`, `virtual.ts`, `layout.ts`, `mount.ts`, `widgets.ts`,
    `drivable.ts`, `format.ts`, `plot_math.ts`, `sw.ts`) — Layer 2 strictly
    headless `@imp/core` runtime (push-pull signals, 3-lane rAF scheduler, eager
    `seq` ingestion + DAG pending outbox, partitioned IndexedDB `boot_snapshot`,
    `DoorClass` + `sealConfirmHandler` + `clampTaintedManifest`, 5-trigger
    dispatcher, prefix-trie chords, 7-layer focus stack, velocity springs,
    Top-Layer positioning, layout delta engine, and `UiDocument`/`UiPatch`
    host).
-   `ui/core/transports/` (`store.ts`, `sse_worker.ts`, `frame.ts`, `memory.ts`)
    — SharedWorker/EventSource Store SSE transport, private `MessageChannel`
    `<imp-frame>` transport, and fault-injectable `MemoryTransport`.
-   `ui/core/webmcp/` (`registry.ts`, `browser.ts`, `server.ts`) — Active-scope
    `<= 32`-tool WebMCP projection, W3C `navigator.modelContext` adapter, and
    nonce-bound per-tab server-drive bridge.

## 2. Pure Light-DOM Components (`ui/components/`)

-   `ui/components/element.ts` — Shared `ImpElement` / `defineComponent` base.
-   **Layout & shell**: `ui/components/shell.ts` (`<imp-shell>`),
    `ui/components/split.ts` (`<imp-split>`), `ui/components/pane.ts`
    (`<imp-pane>`), `ui/components/stack.ts` (`<imp-stack>`),
    `ui/components/grid.ts` (`<imp-grid>`), `ui/components/scroll.ts`
    (`<imp-scroll>`), `ui/components/scroll_helpers.ts`,
    `ui/components/toolbar.ts` (`<imp-toolbar>`),
    `ui/components/statusbar.ts` (`<imp-statusbar>`), `ui/components/section.ts`
    (`<imp-section>`), `ui/components/nav_stack.ts` (`<imp-nav-stack>`).
-   **Buttons, forms & controls**: `ui/components/button.ts` (`<imp-button>`),
    `ui/components/input.ts` (`<imp-input>`), `ui/components/textarea.ts`
    (`<imp-textarea>`), `ui/components/checkbox.ts` (`<imp-checkbox>`),
    `ui/components/switch.ts` (`<imp-switch>`), `ui/components/field.ts`
    (`<imp-field>`), `ui/components/filter_box.ts` (`<imp-filter-box>`),
    `ui/components/form.ts` (`<imp-form>`),
    `ui/components/select.ts` (`<imp-select>`), `ui/components/tabs.ts`
    (`<imp-tabs>`).
-   **Top-Layer overlays**: `ui/components/menu.ts` (`<imp-menu>`),
    `ui/components/popover.ts` (`<imp-popover>`), `ui/components/tooltip.ts`
    (`<imp-tooltip>`), `ui/components/dialog.ts` (`<imp-dialog>`),
    `ui/components/sheet.ts` (`<imp-sheet>`), `ui/components/drawer.ts`
    (`<imp-drawer>`), `ui/components/toast.ts` (`<imp-toast>`).
-   **Content, data & safety**: `ui/components/markdown.ts` (`<imp-markdown>`),
    `ui/components/code_block.ts` (`<imp-code-block>`),
    `ui/components/diff_view.ts` (`<imp-diff-view>`), `ui/components/badge.ts`
    (`<imp-badge>`), `ui/components/chip.ts` (`<imp-chip>`),
    `ui/components/icon.ts` (`<imp-icon>`), `ui/components/avatar.ts`
    (`<imp-avatar>`), `ui/components/kbd.ts` (`<imp-kbd>`),
    `ui/components/callout.ts` (`<imp-callout>`), `ui/components/state_card.ts`
    (`<imp-state-card>`), `ui/components/error_boundary.ts`
    (`<imp-error-boundary>`), `ui/components/confirm_gate.ts`
    (`<imp-confirm-gate>`), `ui/components/kpi.ts` (`<imp-kpi>`),
    `ui/components/list.ts` (`<imp-list>`), `ui/components/row.ts`
    (`<imp-row>`), `ui/components/row_helpers.ts`, `ui/components/table.ts`
    (`<imp-table>`),
    `ui/components/meter.ts` (`<imp-meter>`), `ui/components/progress.ts`
    (`<imp-progress>`), `ui/components/spinner.ts` (`<imp-spinner>`),
    `ui/components/skeleton.ts` (`<imp-skeleton>`), `ui/components/plot.ts`
    (`<imp-plot>`), `ui/components/sparkline.ts` (`<imp-sparkline>`).
-   **Chat, sandbox & media**: `ui/components/omnibox.ts` (`<imp-omnibox>`),
    `ui/components/omnibox_helpers.ts`, `ui/components/omnibox_markdown.ts`,
    `ui/components/omnibox_search.ts`,
    `ui/components/feed.ts` (`<imp-feed>`), `ui/components/message.ts`
    (`<imp-message>`), `ui/components/message_helpers.ts`,
    `ui/components/composer.ts` (`<imp-composer>`),
    `ui/components/frame.ts` (`<imp-frame>`),
    `ui/components/canvas_annotator.ts` (`<imp-canvas-annotator>`).
-   **CEM, `/llms.txt` & Component Gallery**: `ui/scripts/gen_cem.ts`
    (`ui/dist/custom-elements.json` CEM `2.1.0` & `ui/dist/llms.txt`, hooked
    into `ui/scripts/build_frontend.sh` and `verifiers/doctor.sh #10h`, served
    at `GET /custom-elements.json` & `GET /llms.txt` by `ui/src/server.rs`) and
    dev-only `ui/gallery/{harness,index}.ts` + `ui/gallery/index.html` +
    `ui/gallery/fixtures/*.fixture.ts`.

## 3. Plugin UIs (`plugins/*/ui/`)

-   `plugins/workbench/ui/` (`boot.ts`, `index.ts`, `shell.{ts,css}`,
    `topbar.{ts,css}`, `bottombar.{ts,css}`, `omnibox.{ts,css}`,
    `feedback.{ts,css}`, `settings.{ts,css}`, `layouts/default.layout.json`) —
    Canonical Workbench shell at `/`: 6-view deck (`chat`, `tasks`, `flywheel`,
    `quota`, `agents`, `settings`), collapsible `0 px` thread & task detail
    panes, topbar status slots (zero per-page search buttons), bottombar
    omnibox/back/chat/tasks/agents/flywheel/quota/feedback/settings strip
    (including `?`/`>`/`#`/`/`/`@` omnibox triggers with `workbench.omnibox.go`,
    view-scoped `workbench.omnibox.tags` with split `[data-part="tag-scopes"]`
    chips, and unified omnibox `?` page-scoped search: shortcut chips, `#tag`
    filtering, apply/clear, split-scope chips, and a `0 px`-when-inactive
    `[data-part="active-filters"]` pill strip),
    secret-masked feedback capture, and rolled-up TOML/provenance Settings.
-   `plugins/flywheel/ui/` (`index.ts`, `flywheel_render.ts`,
    `flywheel_health_render.ts`, `flywheel.css`, `tests/flywheel.test.ts`,
    `tests/flywheel_health.test.ts`, `tests/flywheel_cdp.test.ts`) — Flywheel
    bottom-nav/rail slot (`order: 35`, `icon: 'pinwheel'`) and
    `flywheel.dashboard` (`/?view=flywheel`): async fetch/SSE controller
    (`index.ts`) paired with pure synchronous keyed DOM renderers
    (`flywheel_render.ts`, `flywheel_health_render.ts`), backed by SWR hot-path
    handlers `ui/src/api_flywheel_hot.rs` and
    `ui/src/api_flywheel_health_hot.rs`, plus background indexer
    `ui/src/flywheel_index.rs` + `ui/src/flywheel_snapshot.rs` (5-stage Pipeline
    Status, executor/source/window filters, synced `<imp-plot>` queueing
    pressure & landing throughput charts, stage dwell funnel, Project Health
    Scorecard `/api/flywheel/health` & `/api/flywheel/health/run`, lane health,
    and queue items; pending human triage bindings stay backed by
    `plugins/flywheel/src/triage.rs` / `plugins/flywheel/src/triage_hot.rs` and
    surface in `Tasks` `Needs You -> Triage`).
-   `plugins/tasks/ui/` (`index.ts`) — Tasks bottom-nav/rail slot (`order: 30`,
    `icon: 'target'`), `[plugins.tasks.badge]` 6-preset (`needs_decision` /
    `attention` / `active` / `open` / `custom` / `none`) numeric
    `ChromeIndicator.count` + `cap` watcher consuming `GET /api/tasks/summary`
    (`TaskBadgeSummary`, `?store_id=`-aware) with graceful `404` pre-M1.4
    fallback, plus opt-in `tasks.omnibox.go` (`>`) slices and top-level
    container workstreams.
-   `plugins/models/ui/` (`index.ts`, `quota.{ts,css}`, `quota_drawer.ts`,
    `quota_guardrails.ts`, `quota_model.ts`, `quota_pill.ts`, `quota_query.ts`,
    `quota_schema.ts`, `quota_slots.ts`) — Model catalog, live quota buckets,
    bucket health/guardrails drawer, and topbar `quota` status slot.
-   `plugins/speech2text/ui/` (`index.ts`, `dictation.ts`, `speech2text.css`) —
    Shared streaming voice dictation controller, mic toggle (Omnibox and
    registered dictation targets such as Feedback), and `/api/transcribe`
    fallback.
-   `plugins/swarm/ui/` (`index.ts`, `agents.{ts,css}`, `agent_detail.ts`,
    `agent_detail_rows.ts`,
    `agents_pet.{ts,css}`, `bus.ts`, `feed.{ts,css}`, `graph.ts`,
    `message_body.ts`, `mood.ts`, `thread.{ts,css}`, `tokens.ts`) —
    Channels/threads feed (`>`-prefixed channel drawer and opt-in
    `swarm.omnibox.go` channel/agent targets), live agent roster, deep-linkable
    Agent Detail page,
    companion pet status pill, and interactive SVG plugin dependency graph.

## 4. Static PWA Assets & Runtime Skills (`ui/static/`, `ui/skills/`)

-   `ui/static/` (`manifest.webmanifest`) — PWA manifest template; favicon and
    multi-resolution app icons (`/favicon.svg`, `/icon.svg`, `/icon-192.png`,
    `/icon-512.png`, `/icon-512-maskable.png`, `/apple-touch-icon.png`,
    `/favicon.ico`) are rendered dynamically by `ui/src/logo.rs` from
    `[ui].logo_fg` and `[ui].logo_bg`.
-   `ui/skills/` — Bundled runtime agent UI skills (`create-layout/`,
    `ui-animations/`, `ui-construct/`, `ui-craft/`, `ui-interactions/`,
    `ui-widgets/`, `web-ui-design/`) registered in `ui/src/api_skills.rs`.

## 5. Rust UI Server (`ui/src/`)

-   `ui/src/server.rs`, `ui/src/lib.rs`, `ui/src/auth.rs`, `ui/src/sse.rs`,
    `ui/src/asset_pack.rs`, `ui/src/frame.rs`, `ui/src/ui_construct.rs` — Axum
    HTTP/SSE server, content-hashed `/assets/<sha16>/ui/*` &
    `/plugin-assets/<plugin>/<sha16>/ui/*` asset packing, strict CSP, auth,
    `ui_construct` tool + SSE broadcast, and hardened `/widget_frame` sandbox
    host.
-   `ui/src/surface_verify.rs` & `ui/src/widget_sandbox.d.ts` — Pre-mount Tier-2
    `ViewSpec` schema validator and Tier-3 `WidgetSpec` v2 static + bounded
    `tsc --strict` validator with capability/taint clamping.
-   `ui/src/api.rs`, `ui/src/api_ops.rs`, `ui/src/api_feed.rs`,
    `ui/src/api_observatory.rs`, `ui/src/api_skills.rs`, `ui/src/api_config.rs`,
    `ui/src/api_settings.rs`, `ui/src/api_feedback.rs`, `ui/src/api_blobs.rs`,
    `ui/src/api_artifacts.rs`, `ui/src/api_friction.rs`, `ui/src/api_inbox.rs`,
    `ui/src/api_onboarding.rs`, `ui/src/api_threads.rs`,
    `ui/src/api_presence.rs`, `ui/src/api_tags.rs`, `ui/src/api_ui_drive.rs` —
    UI HTTP endpoints.
-   `ui/src/standalone_assets.rs`, `ui/src/hot_reload.rs`, `ui/src/plugins.rs`,
    `ui/src/plugin_graph.rs`, `ui/src/shortcuts.rs`, `ui/src/upgrade.rs` —
    Plugin/userland asset discovery, hot reload, plugin graph, shortcuts, and
    upgrade endpoints.

## 6. End-to-End Talking & Responding Contract

Channel & thread conversations (`plugins/swarm/ui/feed.ts`,
`plugins/swarm/ui/thread.ts`, `plugins/workbench/ui/omnibox.ts`) rely on
end-to-end coordination across UI, Store, and agent lifecycle:

1.  **Targeted Wake Routing**: Posts sent via `ui/src/api.rs` target `role:lead`
    by default or explicit `@mention` handles (`role:chat`, `agent:<id>`), and
    `plugins/store/src/watcher.rs` wakes only matching role subscribers.
2.  **Live Working Feedback (`active_turn`)**: While an agent executes,
    `plugins/swarm/ui/agents.ts` and `plugins/swarm/ui/feed.ts` render live
    thinking/tool progress from `agent.meta.active_turn` and trajectory SSE
    streams.
3.  **Guaranteed Visible Resolution (No Thinking-Then-Silent)**: Every human
    post/thread turn resolves visibly in-thread via
    `plugins/swarm/src/conversation.rs` (`reply_in_store`) — either as the
    agent's response or, on failure/denial, as an explicit in-thread error
    notice emitted by `plugins/swarm/src/actor_bridge/escalation.rs` alongside
    `agent.meta.last_turn_error`. Verified by E2E tests in
    `plugins/swarm/tests/lifecycle_test.rs`.
