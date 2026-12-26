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
-   `ui/core/host/` (`client.ts`, `platform.ts`, `store.ts`, `sse_worker.ts`,
    `sw.ts`, `webmcp_server.ts`) — Host-only `@imp/core/host/*` zone
    (`ImpClient`, `PlatformAdapter` / `ImpHost`, SharedWorker/EventSource Store
    SSE transport, Service Worker registration/purge facade over
    `ui/core/sw.ts`, and nonce-bound per-tab WebMCP server-drive bridge);
    structurally withheld from sandboxed frame importmaps, `srcUrl`, and
    wildcard CORS by path (`ui/src/frame.rs`).
-   `ui/core/transports/` (`frame.ts`, `memory.ts`, `types.d.ts`) — Frame-safe
    private `MessageChannel` `<imp-frame>` transport, fault-injectable
    `MemoryTransport`, and zero-runtime shared `SyncTransport` types.
-   `ui/core/webmcp/` (`registry.ts`, `browser.ts`) — Active-scope
    `<= 32`-tool WebMCP projection and W3C `navigator.modelContext` adapter.

## 2. Pure Light-DOM Components (`ui/components/`)

-   `ui/components/element.ts` — Shared `ImpElement` / `defineComponent` base.
-   **Layout & shell**: `ui/components/shell.ts` (`<imp-shell>`),
    `ui/components/split.ts` (`<imp-split>`), `ui/components/pane.ts`
    (`<imp-pane>`), `ui/components/stack.ts` (`<imp-stack>`),
    `ui/components/grid.ts` (`<imp-grid>`), `ui/components/scroll.ts`
    (`<imp-scroll>`), `ui/components/scroll_helpers.ts`,
    `ui/components/toolbar.ts` (`<imp-toolbar>`), `ui/components/statusbar.ts`
    (`<imp-statusbar>`), `ui/components/section.ts` (`<imp-section>`),
    `ui/components/nav_stack.ts` (`<imp-nav-stack>`).
-   **Buttons, forms & controls**: `ui/components/button.ts` (`<imp-button>`),
    `ui/components/input.ts` (`<imp-input>`), `ui/components/textarea.ts`
    (`<imp-textarea>`), `ui/components/checkbox.ts` (`<imp-checkbox>`),
    `ui/components/switch.ts` (`<imp-switch>`), `ui/components/field.ts`
    (`<imp-field>`), `ui/components/filter_box.ts` (`<imp-filter-box>`),
    `ui/components/form.ts` (`<imp-form>`), `ui/components/select.ts`
    (`<imp-select>`), `ui/components/tabs.ts` (`<imp-tabs>`).
-   **Top-Layer overlays**: `ui/components/menu.ts` (`<imp-menu>`),
    `ui/components/popover.ts` (`<imp-popover>`), `ui/components/tooltip.ts`
    (`<imp-tooltip>`), `ui/components/dialog.ts` (`<imp-dialog>`),
    `ui/components/sheet.ts` (`<imp-sheet>`), `ui/components/drawer.ts`
    (`<imp-drawer>`), `ui/components/toast.ts` (`<imp-toast>`).
-   **Content, data & safety**: `ui/components/markdown.ts` (`<imp-markdown>`),
    `ui/components/code_block.ts` (`<imp-code-block>`),
    `ui/components/diff_view.ts` (`<imp-diff-view>`), `ui/components/badge.ts`
    (`<imp-badge>`), `ui/components/chip.ts` (`<imp-chip>`),
    `ui/components/icon.ts` (`<imp-icon>`), `ui/components/dial_helpers.ts`,
    `ui/components/avatar.ts` (`<imp-avatar>`), `ui/components/kbd.ts`
    (`<imp-kbd>`),
    `ui/components/callout.ts` (`<imp-callout>`), `ui/components/state_card.ts`
    (`<imp-state-card>`), `ui/components/error_boundary.ts`
    (`<imp-error-boundary>`), `ui/components/confirm_gate.ts`
    (`<imp-confirm-gate>`), `ui/components/kpi.ts` (`<imp-kpi>`),
    `ui/components/list.ts` (`<imp-list>`), `ui/components/row.ts`
    (`<imp-row>`), `ui/components/row_helpers.ts`, `ui/components/table.ts`
    (`<imp-table>`), `ui/components/meter.ts` (`<imp-meter>`),
    `ui/components/progress.ts` (`<imp-progress>`), `ui/components/spinner.ts`
    (`<imp-spinner>`), `ui/components/skeleton.ts` (`<imp-skeleton>`),
    `ui/components/plot.ts` (`<imp-plot>`), `ui/components/sparkline.ts`
    (`<imp-sparkline>`).
-   **Chat, sandbox & media**: `ui/components/omnibox.ts` (`<imp-omnibox>`),
    `ui/components/omnibox_helpers.ts`, `ui/components/omnibox_markdown.ts`,
    `ui/components/omnibox_search.ts`, `ui/components/feed.ts` (`<imp-feed>`),
    `ui/components/message.ts` (`<imp-message>`),
    `ui/components/message_helpers.ts`, `ui/components/composer.ts`
    (`<imp-composer>`), `ui/components/frame.ts` (`<imp-frame>`),
    `ui/components/canvas_annotator.ts` (`<imp-canvas-annotator>`).
-   **CEM, `/llms.txt` & Component Gallery**: `ui/scripts/gen_cem.ts`
    (`ui/dist/custom-elements.json` CEM `2.1.0` & `ui/dist/llms.txt`, hooked
    into `ui/scripts/build_frontend.sh` and `verifiers/doctor.sh #10h`, served
    at `GET /custom-elements.json` & `GET /llms.txt` by `ui/src/server.rs`) and
    dev-only `ui/gallery/{harness,index}.ts` + `ui/gallery/index.html` +
    `ui/gallery/fixtures/*.fixture.ts`.

## 3. Plugin UIs (`plugins/*/ui/`)

-   `plugins/workbench/ui/` (`boot.ts`, `index.ts`, `pages.ts`, `frame_host.ts`,
    `shell.{ts,css}`, `topbar.{ts,css}`, `bottombar.{ts,css}`,
    `omnibox.{ts,css}`, `drafts.ts`, `feedback.{ts,css}`, `settings.{ts,css}`,
    `provider_onboarding.ts`, `layouts/default.layout.json`) — Canonical
    Workbench shell at `/`: owns only
    shell chrome and the fallback `settings` pane in `default.layout.json`,
    mounting enabled peer-plugin `[[ui.pages]]` dynamically (Ring 1
    `mode = "module"` and Ring 2 sandboxed `mode = "frame"` via `<imp-frame>`,
    with shared `.imp-wb-page-split` collapsible `0 px` detail side panes for
    `layout = "split"` and unified layered `Escape` unwind), responsive
    `#pane-rail` (expanded `192 px` with labels by default at `>= 1024 px`,
    compact icon-only default at `600..1023 px`, persisted `#imp-wb-rail-toggle`
    / `workbench.nav.toggle_rail` / `/layout rail`, icon-only bottom grid at
    `< 600 px`), topbar status/action slots (zero per-page search buttons),
    dynamic `[[ui.pages]]` nav + shell-owned `back`/`feedback`/`settings` and
    lazy primary `drafts` (`nav_order = 22`, `icon = "edit"`, live page-hook
    saved-draft count badge, no topbar trigger), plus
    omnibox strip (centered floating pass-through omnibox capsule at `> 768 px`
    backed by live `<imp-shell>` `--imp-reserve-bottom` overlap clearance,
    docked safe-area/VK bar at `<= 768 px`; including `?`/`>`/`#`/`/`/`@`
    omnibox triggers with `workbench.omnibox.go`, view-scoped
    `workbench.omnibox.tags` with split `[data-part="tag-scopes"]` chips, and
    unified omnibox `?` page-scoped search: shortcut chips, `#tag` filtering,
    apply/clear, split-scope chips, and a `0 px`-when-inactive
    `[data-part="active-filters"]` pill strip), secret-masked feedback capture,
    and rolled-up TOML/provenance Settings (with unified plugin-grouped
    Keyboard Shortcuts editor over the single `shell.ts` `KeyEngine` and
    `plugins/*/plugin.toml` `[[ui.shortcuts]]`, plus lazy dual-track CLI-login
    + API-key provider onboarding, `credential_mode`, and per-track verify).
-   `plugins/diff/ui/` (`index.ts`, `diff_api.ts`, `diff_app.ts`,
    `diff_types.ts`, `diff_model.ts`, `diff_dom.ts`, `diff_render.ts`,
    `diff_media_render.ts`, `diff_panes_render.ts`, `diff_review_render.ts`,
    `diff.css`, `tests/diff.test.ts`, `tests/diff_cdp.test.ts`) — Lazy Diff Mode
    view `diff.view` (`/?view=diff`,
    `nav = "none"`, zero primary-nav slots): bare change picker, physical
    `Files` and 100%-coverage conceptual `Tour` lenses over lazy
    `<imp-diff-view>`, revision/interdiff/stack/scope switchers, shared
    `diff_progress`, multi-party review roster/threads, and local
    comment-to-task loop backed by `ui/src/diff_rpc.rs` (`/api/diff/*`).
-   `plugins/views/ui/` (`index.ts`, `views_types.ts`, `views_model.ts`,
    `views_api.ts`, `views_dom.ts`, `views_dialogs.ts`, `views_host.ts`,
    `views_dashboard.ts`, `views_catalog.ts`, `views.css`,
    `tests/views.test.ts`, `tests/views_cdp.test.ts`) — Lazy Views plugin
    (`views.catalog`, `views.host`, `views.dashboard`; `/?view=views`,
    `nav = "primary"`, `nav_order = 45`, `icon = "eye"`, `slash = "views"`,
    `layout = "split"`, `detail_param = "view_id"`): View Class catalog, runtime
    host (`imp.view@1`/`imp.doc@1` via `mountDocument`, `imp.frame@1` via
    `<imp-frame>`, `imp.markdown@1` via `<imp-markdown>`), multi-instance
    dashboard (`MAX_VIEW_SOURCES = 8` per view, isolated `PerTierLayoutDeltas`
    move/resize/reorder), instance param/filter editor, class inspector
    (edit/fork/LKG revert), soft-close removal + Undo, `<imp-confirm-gate>`
    3-phase class deletion, offline IDB hydration (`E_OFFLINE_ONE_WAY`), backed
    by `ui/src/views_rpc.rs` (`/api/views/*`).
-   `plugins/flywheel/ui/` (`index.ts`, `flywheel_render.ts`,
    `flywheel_health_render.ts`, `flywheel_glance_render.ts`,
    `flywheel_offline.ts`, `glance.view.json`, `views/flywheel.view.json`,
    `flywheel.css`, `tests/flywheel.test.ts`, `tests/flywheel_health.test.ts`,
    `tests/flywheel_cdp.test.ts`) — Flywheel bottom-nav/rail slot (`order: 35`,
    `icon: 'pinwheel'`) and `flywheel.dashboard` (`/?view=flywheel`, plus
    `[[ui.views]]` declarative `imp.view@1` `views/flywheel.view.json` and
    `glance.view.json`): async fetch/SSE controller (`index.ts`)
    paired with pure synchronous keyed DOM renderers (`flywheel_render.ts`,
    `flywheel_health_render.ts`, `flywheel_glance_render.ts`), backed by SWR
    hot-path handlers `ui/src/api_flywheel_hot.rs` and
    `ui/src/api_flywheel_health_hot.rs`, plus background indexer
    `ui/src/flywheel_index.rs` + `ui/src/flywheel_snapshot.rs`. Refocused
    strictly on managing Impromptu: calm verdict header + Triaging (pending
    intake with `0 ms` optimistic accept/snooze/dismiss/reopen + `Undo`,
    source/executor attribution, snoozed/dismissed history, backed by
    `plugins/flywheel/src/triage.rs` / `plugins/flywheel/src/triage_hot.rs`),
    compact Sources & Executors disclosure (`[[stack]]` `stack_layer`
    provenance `<imp-badge>`, triage policy, target executor, pending/active
    counts, source/executor filters), Auto-Fixing (linking to
    `/?view=tasks&task=<id>` and diff changes), and Project Health (suites,
    ratchets, findings, `/api/flywheel/health`, `/api/flywheel/health/run`,
    `/api/flywheel/health/findings`). Legacy pipeline/lane/items/trends deep
    links forward to `/?view=tasks&tab=pipeline` (with graceful fallback when
    `tasks` is unregistered).
-   `plugins/tasks/ui/` (`index.ts`, `tasks_pipeline.ts`) — Tasks
    bottom-nav/rail slot (`order: 30`, `icon: 'target'`),
    `[plugins.tasks.badge]` 6-preset (`needs_decision` / `attention` /
    `active` / `open` / `custom` / `none`) numeric `ChromeIndicator.count` +
    `cap` watcher consuming `GET /api/tasks/summary` (`TaskBadgeSummary`,
    `?store_id=`-aware) with graceful `404` pre-M1.4 fallback, lazy-loaded
    Pipeline tab (`/?view=tasks&tab=pipeline`: 5-stage pipeline, 1:1 lanes &
    controls, Pipeline Items, and Trends & Dwell via `/api/tasks/pipeline`),
    plus opt-in `tasks.omnibox.go` (`>`) slices and top-level container
    workstreams.
-   `plugins/models/ui/` (`index.ts`, `quota.{ts,css}`, `quota_drawer.ts`,
    `quota_guardrails.ts`, `quota_model.ts`, `quota_pill.ts`, `quota_query.ts`,
    `quota_schema.ts`, `quota_slots.ts`) — Shared-slot-only Quota view
    (compact 5-metric slot cards + lazy historical `<imp-plot>` via
    `/api/usage/series?slots_only=1`), docked slot detail side pane
    (`models.quota_detail`, standalone drawer fallback), `/model` omnibox, and
    topbar `quota` status slot.
-   `plugins/speech2text/ui/` (`index.ts`, `dictation.ts`, `speech2text.css`) —
    Shared streaming voice dictation controller, mic toggle (Omnibox and
    registered dictation targets such as Feedback), and `/api/transcribe`
    fallback.
-   `plugins/swarm/ui/` (`index.ts`, `agents.{ts,css}`, `agent_detail.ts`,
    `agent_detail_rows.ts`, `agent_pane.ts`, `agents_pet.{ts,css}`, `bus.ts`,
    `feed.{ts,css}`, `graph.ts`, `message_body.ts`, `mood.ts`,
    `thread.{ts,css}`, `tokens.ts`) — Channels/threads feed (`>`-prefixed
    channel drawer and opt-in `swarm.omnibox.go` channel/agent targets), live
    agent roster, deep-linkable Agent & human profile detail side pane
    (`swarm.agent_detail`),
    companion pet status pill, and interactive SVG plugin dependency graph.
-   `plugins/agents/ui/` (thin `index.ts`, `agents_model.ts`, lazy
    `agents_panel.ts`, `agents.css`) — Peer agent runtime & model picker
    (`?view=runtimes`), lazy dual-track CLI-login/device-code/logout +
    write-only Secret Vault + `credential_mode` + per-track verify drawer,
    inline permission / question / MCP elicitation cards, file-level
    checkpoints & revert, and unified `effective_bucket_key` quota pills with
    `reset_at_ms` auto-resume.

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
    `ui/src/asset_pack.rs`, `ui/src/mvp_pages.rs`, `ui/src/mvp_blocks.rs`,
    `ui/src/frame.rs`, `ui/src/ui_construct.rs` — Axum HTTP/SSE server,
    content-hashed `/assets/<sha16>/ui/*` &
    `/plugin-assets/<plugin>/<sha16>/ui/*` asset packing, `[[ui.pages]]` /
    `[[ui.blocks]]` provenance filtering and collision resolution (over
    `plugins/services/src/contracts/arch_pages.rs`), strict CSP, auth,
    `ui_construct` tool + SSE broadcast, and hardened `<imp-frame>`
    (`POST /api/frame` -> single-use `GET /api/frame/{cap}`) sandbox host.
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
    `ui/src/plugin_graph.rs`, `ui/src/shortcuts.rs`, `ui/src/mvp_shortcuts.rs`,
    `ui/src/upgrade.rs` — Plugin/userland asset discovery, hot reload, plugin
    graph, plugin-owned `[[ui.shortcuts]]` discovery + sparse
    `[ui.shortcuts.plugins.<plugin>]` validation (via
    `plugins/services/src/shortcuts.rs`, G8, and `verifiers/doctor.sh`
    `ui-shortcut-ownership`), and upgrade endpoints.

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
