# Impromptu UI Feature Map Reference

Module-by-module inventory for Impromptu's v2 UI stack (`clients/web/`, `packages/*/ui/`),
kept synchronized with disk via `tools/verify/doctor.sh` (`#10f`, `#11i`).

## 1. Theme & Core Primitives (`clients/web/theme/`, `clients/web/core/`)

-   `clients/web/theme/` (`index.ts`, `theme.ts`, `tokens.css`, `scales.css`,
    `layers.css`, `reset.css`, `base.css`,
    `themes/{default,warm-paper,terminal}.css`) — Layer 1 `@imp/theme` 44-token
    OKLCH multi-theme system (`light`/`dark`), typography, spacing, elevation,
    and runtime theme/contrast registry.
-   `clients/web/core/` (`reactive.ts`, `queue.ts`, `state.ts`, `idb.ts`, `doors.ts`,
    `dispatch.ts`, `press.ts`, `gesture.ts`, `key.ts`, `focus.ts`, `motion.ts`,
    `floating.ts`, `virtual.ts`, `layout.ts`, `mount.ts`, `widgets.ts`,
    `drivable.ts`, `format.ts`, `plot_math.ts`, `sw.ts`) — Layer 2 strictly
    headless `@imp/core` runtime (push-pull signals, 3-lane rAF scheduler, eager
    `seq` ingestion + DAG pending outbox, partitioned IndexedDB `boot_snapshot`,
    `DoorClass` + `sealConfirmHandler` + `clampTaintedManifest`, 5-trigger
    dispatcher, prefix-trie chords, 7-layer focus stack, velocity springs,
    Top-Layer positioning, layout delta engine, and `UiDocument`/`UiPatch`
    host).
-   `clients/web/core/host/` (`client.ts`, `platform.ts`, `store.ts`, `sse_worker.ts`,
    `sw.ts`) — Host-only `@imp/core/host/*` zone (`ImpClient`,
    `PlatformAdapter` / `ImpHost`, SharedWorker/EventSource Store SSE transport,
    and Service Worker registration/purge facade over `clients/web/core/sw.ts`);
    structurally withheld from sandboxed frame importmaps, `srcUrl`, and
    wildcard CORS by path (`clients/web/src/frame.rs`).
-   `clients/web/shell/` (`shell_boot.ts`, `direct_store_boot.ts`,
    `direct_store_transport.ts`, `store_http_client.ts`, `webmcp_server.ts`) —
    Host-only standalone shell modules outside `@imp/core` (static-shell loader
    `clients/web/dist/shell_boot.js`, direct-to-Store boot/transport/client, and the
    lazy nonce-bound per-tab WebMCP server-drive bridge
    `clients/web/shell/webmcp_server.ts`); likewise withheld from sandboxed frames and
    wildcard CORS by `clients/web/src/frame.rs`.
-   `clients/web/core/transports/` (`frame.ts`, `memory.ts`, `types.d.ts`) — Frame-safe
    private `MessageChannel` `<imp-frame>` transport, fault-injectable
    `MemoryTransport`, and zero-runtime shared `SyncTransport` types.
-   `clients/web/core/webmcp/` (`registry.ts`, `browser.ts`) — Active-scope
    `<= 32`-tool WebMCP projection and W3C `navigator.modelContext` adapter.

## 2. Pure Light-DOM Components (`clients/web/components/`)

-   `clients/web/components/element.ts` — Shared `ImpElement` / `defineComponent` base.
-   **Layout & shell**: `clients/web/components/shell.ts` (`<imp-shell>`),
    `clients/web/components/split.ts` (`<imp-split>`), `clients/web/components/pane.ts`
    (`<imp-pane>`), `clients/web/components/stack.ts` (`<imp-stack>`),
    `clients/web/components/grid.ts` (`<imp-grid>`), `clients/web/components/scroll.ts`
    (`<imp-scroll>` with opt-in lazy `rowSwipe`),
    `clients/web/components/scroll_helpers.ts`, `clients/web/components/swipe_helpers.ts`
    (`attachRowSwipe`, `resolveSwipeTier`; lazy `@imp/components-extra`,
    4-slot logical `start`/`end` x `short`/`long`),
    `clients/web/components/toolbar.ts` (`<imp-toolbar>`), `clients/web/components/statusbar.ts`
    (`<imp-statusbar>`), `clients/web/components/section.ts` (`<imp-section>`),
    `clients/web/components/nav_stack.ts` (`<imp-nav-stack>`).
-   **Buttons, forms & controls**: `clients/web/components/button.ts` (`<imp-button>`),
    `clients/web/components/input.ts` (`<imp-input>`), `clients/web/components/textarea.ts`
    (`<imp-textarea>`), `clients/web/components/checkbox.ts` (`<imp-checkbox>`),
    `clients/web/components/switch.ts` (`<imp-switch>`), `clients/web/components/field.ts`
    (`<imp-field>`), `clients/web/components/filter_box.ts` (`<imp-filter-box>`),
    `clients/web/components/form.ts` (`<imp-form>`), `clients/web/components/select.ts`
    (`<imp-select>`), `clients/web/components/tabs.ts` (`<imp-tabs>`).
-   **Top-Layer overlays**: `clients/web/components/menu.ts` (`<imp-menu>`),
    `clients/web/components/popover.ts` (`<imp-popover>`), `clients/web/components/tooltip.ts`
    (`<imp-tooltip>`), `clients/web/components/dialog.ts` (`<imp-dialog>`),
    `clients/web/components/sheet.ts` (`<imp-sheet>`), `clients/web/components/drawer.ts`
    (`<imp-drawer>`), `clients/web/components/toast.ts` (`<imp-toast>`), plus standalone
    lazy (`LAZY_UI_JS`, zero paired CSS) intake helpers
    `clients/web/components/native_intake.ts`, `clients/web/components/voice_recorder.ts`, and
    `clients/web/components/share_intake.ts`.
-   **Content, data & safety**: `clients/web/components/markdown.ts` (`<imp-markdown>`),
    `clients/web/components/code_block.ts` (`<imp-code-block>`),
    `clients/web/components/diff_view.ts` (`<imp-diff-view>`), `clients/web/components/badge.ts`
    (`<imp-badge>`), `clients/web/components/chip.ts` (`<imp-chip>`),
    `clients/web/components/icon.ts` (`<imp-icon>`), `clients/web/components/dial_helpers.ts`,
    `clients/web/components/avatar.ts` (`<imp-avatar>`), `clients/web/components/kbd.ts`
    (`<imp-kbd>`),
    `clients/web/components/callout.ts` (`<imp-callout>`), `clients/web/components/state_card.ts`
    (`<imp-state-card>`), `clients/web/components/decision_card.ts`
    (`<imp-decision-card>`, `setDecisionLine`, `renderDecisionPacket`; lazy
    `@imp/components-extra`), `clients/web/components/error_boundary.ts`
    (`<imp-error-boundary>`), `clients/web/components/confirm_gate.ts`
    (`<imp-confirm-gate>`), `clients/web/components/kpi.ts` (`<imp-kpi>`),
    `clients/web/components/list.ts` (`<imp-list>`), `clients/web/components/listening_pill.ts`,
    `clients/web/components/row.ts`
    (`<imp-row>`), `clients/web/components/row_helpers.ts`, `clients/web/components/table.ts`
    (`<imp-table>`), `clients/web/components/meter.ts` (`<imp-meter>`),
    `clients/web/components/progress.ts` (`<imp-progress>`), `clients/web/components/spinner.ts`
    (`<imp-spinner>`), `clients/web/components/skeleton.ts` (`<imp-skeleton>`),
    `clients/web/components/plot.ts` (`<imp-plot>`), `clients/web/components/sparkline.ts`
    (`<imp-sparkline>`).
-   **Chat, sandbox & media**: `clients/web/components/omnibox.ts` (`<imp-omnibox>`),
    `clients/web/components/omnibox_helpers.ts`, `clients/web/components/omnibox_markdown.ts`,
    `clients/web/components/omnibox_search.ts`, `clients/web/components/feed.ts` (`<imp-feed>`),
    `clients/web/components/message.ts` (`<imp-message>`),
    `clients/web/components/message_helpers.ts`, `clients/web/components/composer.ts`
    (`<imp-composer>`), `clients/web/components/frame.ts` (`<imp-frame>`),
    `clients/web/components/frame_helpers.ts`, `clients/web/components/frame_commit.ts`,
    `clients/web/components/decision_commit.ts`,
    `clients/web/components/canvas_annotator.ts` (`<imp-canvas-annotator>`).
-   **CEM, `/llms.txt` & Component Gallery**: `clients/web/scripts/gen_cem.ts`
    (`clients/web/dist/custom-elements.json` CEM `2.1.0` & `clients/web/dist/llms.txt`, hooked
    into `clients/web/scripts/build_frontend.sh` and `tools/verify/doctor.sh #10h`,
    served
    at `GET /custom-elements.json` & `GET /llms.txt` by `clients/web/src/static_host.rs`)
    and dev-only `clients/web/gallery/{harness,index}.ts` + `clients/web/gallery/index.html` +
    `clients/web/gallery/fixtures/*.fixture.ts`.

## 3. Plugin UIs (`packages/*/ui/`)

-   `packages/workbench/ui/` (`boot.ts`, `index.ts`, `pages.ts`, `frame_host.ts`,
    `offline_cache.ts`, `direct_store.ts`, `sync_engine.ts`, `push_client.ts`,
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
    lazy secondary `drafts` (`nav = "none"`, `nav_order = 22`, `icon = "edit"`,
    user-pinnable, live page-hook saved-draft count badge when pinned, no
    topbar trigger), plus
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
    `packages/*/plugin.toml` `[[ui.shortcuts]]`, plus lazy dual-track CLI-login
    + API-key provider onboarding, `credential_mode`, and per-track verify).
-   `packages/computer/ui/` (`watch.ts`, `watch_app.ts`, `watch.css`,
    `tests/watch.test.ts`, `tests/watch_cdp.test.ts`) — Lazy Ring-2
    `imp.frame@1` Computer Use live watch & human takeover view `computer.watch`
    (`/?view=computer`, `nav = "none"`, `slash = "computer"`, default-off):
    session selector, live `private, no-store` capability-scoped frame with
    cursor and last-action markers, backend/scope/taint badges, `0 ms`
    Pause / Take over and Resume, host-sealed `<imp-confirm-gate>` Stop and
    `safety_decision` approval banner, zero-leak pointer/scroll/key takeover
    forwarding (`browser`/`desktop`) + physical-HID handoff (`host`),
    collapsed-by-default action-log/`@eN` inspector drawer, and plugin-owned
    `[[ui.shortcuts]]` backed by `packages/computer/src/` via Direct-Store.
-   `packages/diff/ui/` (`index.ts`, `diff_api.ts`, `diff_app.ts`,
    `diff_types.ts`, `diff_model.ts`, `diff_dom.ts`, `diff_render.ts`,
    `diff_media_render.ts`, `diff_panes_render.ts`, `diff_review_render.ts`,
    `diff.css`, `tests/diff.test.ts`, `tests/diff_cdp.test.ts`) — Lazy Diff Mode
    view `diff.view` (`/?view=diff`,
    `nav = "none"`, zero primary-nav slots): bare change picker, physical
    `Files` and 100%-coverage conceptual `Tour` lenses over lazy
    `<imp-diff-view>`, revision/interdiff/stack/scope switchers, shared
    `diff_progress`, multi-party review roster/threads, and local
    comment-to-task loop backed by `packages/diff/src/` via Direct-Store.
-   `packages/views/ui/` (`index.ts`, `views_types.ts`, `views_model.ts`,
    `views_api.ts`, `views_dom.ts`, `views_dialogs.ts`, `views_host.ts`,
    `views_dashboard.ts`, `views_catalog.ts`, `views.css`,
    `tests/views.test.ts`, `tests/views_cdp.test.ts`) — Lazy Views plugin
    (`views.catalog`, `views.host`, `views.dashboard`; `/?view=views`,
    `nav = "none"`, `nav_order = 45`, `icon = "eye"`, `slash = "views"`,
    user-pinnable, `layout = "split"`, `detail_param = "view_id"`): View Class
    catalog, runtime
    host (`imp.view@1`/`imp.doc@1` via `mountDocument`, `imp.frame@1` via
    `<imp-frame>`, `imp.markdown@1` via `<imp-markdown>`), multi-instance
    dashboard (`MAX_VIEW_SOURCES = 8` per view, isolated `PerTierLayoutDeltas`
    move/resize/reorder), instance param/filter editor, class inspector
    (edit/fork/LKG revert), soft-close removal + Undo, `<imp-confirm-gate>`
    3-phase class deletion, offline IDB hydration (`E_OFFLINE_ONE_WAY`), backed
    by `packages/views/src/` via Direct-Store.
-   `packages/flywheel/ui/` (`index.ts`, `flywheel_render.ts`,
    `flywheel_health_render.ts`, `flywheel_glance_render.ts`,
    `flywheel_offline.ts`, `glance.view.json`, `views/flywheel.view.json`,
    `flywheel.css`, `tests/flywheel.test.ts`, `tests/flywheel_health.test.ts`,
    `tests/flywheel_cdp.test.ts`) — Flywheel bottom-nav/rail slot (`order: 35`,
    `icon: 'pinwheel'`) and `flywheel.dashboard` (`/?view=flywheel`, plus
    `[[ui.views]]` declarative `imp.view@1` `views/flywheel.view.json` and
    `glance.view.json`): async fetch/SSE controller (`index.ts`)
    paired with pure synchronous keyed DOM renderers (`flywheel_render.ts`,
    `flywheel_health_render.ts`, `flywheel_glance_render.ts`), backed by SWR
    Direct-Store handlers in `packages/flywheel/src/` (including
    `packages/flywheel/src/triage_hot.rs`). Refocused
    strictly on managing Impromptu: calm verdict header + Triaging (pending
    intake with `0 ms` optimistic accept/snooze/dismiss/reopen + `Undo`,
    source/executor attribution, snoozed/dismissed history, backed by
    `packages/flywheel/src/triage.rs` / `packages/flywheel/src/triage_hot.rs`),
    compact Sources & Executors disclosure (`[[stack]]` `stack_layer`
    provenance `<imp-badge>`, triage policy, target executor, pending/active
    counts, source/executor filters), Auto-Fixing (linking to
    `/?view=tasks&task=<id>` and diff changes), and Project Health (suites,
    ratchets, findings, `/api/flywheel/health`, `/api/flywheel/health/run`,
    `/api/flywheel/health/findings`). Legacy pipeline/lane/items/trends deep
    links forward to `/?view=tasks&tab=pipeline` (with graceful fallback when
    `tasks` is unregistered).
-   `packages/tasks/ui/` (`index.ts`, `tasks_explore.ts`, `tasks_pipeline.ts`) —
    Tasks bottom-nav/rail slot (`order: 30`, `icon: 'target'`),
    `[plugins.tasks.badge]` 6-preset (`needs_decision` / `attention` /
    `active` / `open` / `custom` / `none`) numeric `ChromeIndicator.count` +
    `cap` watcher consuming `GET /api/tasks/summary` (`TaskBadgeSummary`,
    `?store_id=`-aware) with graceful `404` pre-M1.4 fallback, lazy-loaded
    Explore tab (`/?view=tasks&tab=explore`: 3-lens `Map | Flow | Asks`
    `<imp-tabs>` + `Now | 24h | 7d | All` horizon popover + `Task Compass`
    hourglass on `focus=<task_id>` + detail `Neighborhood` strip via
    `/api/tasks?view=explore&fields=summary`; `Map` product-surface territories
    with `N/N` coverage, same-store `file_scopes` collision radar, and
    deduplicated promote gate banner; `Flow` vertical dependency rail with `0`
    cut open edges and `0 ms` read-only domino simulation; `Asks` read-time
    `<= 20m` feedback-walk storyboard with route breadcrumbs and sized `?w=320`
    safe-raster thumbs, true-channel `#main`/feedback threads, initiatives, solo
    asks, and `24h` shipped receipts; unified `?` search facets), lazy-loaded
    Pipeline tab
    (`/?view=tasks&tab=pipeline`: 5-stage pipeline, 1:1 lanes & controls,
    Pipeline Items, and Trends & Dwell via `/api/tasks/pipeline`), plus opt-in
    `tasks.omnibox.go` (`>`) slices and top-level container workstreams.
-   `packages/models/ui/` (`index.ts`, `quota.{ts,css}`, `quota_drawer.ts`,
    `quota_guardrails.ts`, `quota_model.ts`, `quota_pill.ts`, `quota_query.ts`,
    `quota_schema.ts`, `quota_slots.ts`) — Shared-slot-only Quota view
    (compact 5-metric slot cards + lazy historical `<imp-plot>` via
    `/api/usage/series?slots_only=1`), docked slot detail side pane
    (`models.quota_detail`, standalone drawer fallback), `/model` omnibox, and
    topbar `quota` status slot.
-   `packages/cos/ui/` (`plugin.toml`, `cos.view.json`, `index.ts`,
    `cos_model.ts`, `cos_api.ts`, `cos_cockpit.ts`, `cos.css`,
    `types.gen.d.ts`) — Opt-in Chief of Staff 5-band direct-Store cockpit
    (`cos.cockpit`, Tier-1 `imp.view@1` fallback + lazy `imp.module@1`),
    consuming shared `clients/web/components/listening_pill.ts` and `cos/control`.
-   `packages/automations/ui/` (`index.ts`, `automations_model.ts`,
    `automations_api.ts`, `automations_app.ts`, `automations_drawer.ts`,
    `automations.css`) — Lazy-loaded direct-Store Automations view
    (`automations.automations`, `/?view=automations`, `nav = "none"`) with
    Program/Agent `when` and `do` rule CRUD over `/stores/default/api/v1/*`,
    `0 ms` optimistic pause/resume, `<imp-confirm-gate>` tombstone delete,
    `automation.run_now` dispatch, edge-backed `automation_run` history with
    nested `CallTraceEntry` trees, and live Store SSE sync.
-   `packages/permissions/ui/` (`plugin.toml`, `index.ts`, `policy.ts`,
    `decision_card.ts`, `settings_panel.ts`, `permissions.css`,
    `types.gen.d.ts`) — On-demand `[slots.ui]` contribution for `permissions@1`
    (zero primary-nav slots, `permissions.scope` + `permissions.settings`):
    registers the Document-scoped `PermissionsUiProvider` for the compact
    inline Decision Card `(What, Where, When)` scope picker, CAS-guarded
    `policy:tool_access.rules` commit builder, and lazy Settings → Permissions
    default-autonomy + rule-manager panel.
-   `packages/speech2text/ui/` (`index.ts`, `dictation.ts`, `speech2text.css`) —
    Shared streaming voice dictation controller, mic toggle (Omnibox and
    registered dictation targets such as Feedback), and `/api/transcribe`
    fallback.
-   `packages/swarm/ui/` (`index.ts`, `agents.{ts,css}`, `agent_detail.ts`,
    `agent_detail_rows.ts`, `agent_pane.ts`, `agents_pet.{ts,css}`, `brief.ts`,
    `brief_detail.ts`, `bus.ts`, `feed.{ts,css}`, `graph.ts`,
    `message_body.ts`, `mood.ts`, `swarm_aux.ts`, `thread.{ts,css}`,
    `tokens.ts`) — Channels/threads feed (`>`-prefixed channel drawer and opt-in
    `swarm.omnibox.go` channel/agent targets), lazy primary Chief of Staff
    `brief` split view (`/?view=brief`, `nav_order = 21`, `icon = "inbox"`,
    `detail_param = "item"`, `swarm.brief` + `swarm.brief_detail`, Decide-only
    nav badge, strictly `Waiting on me` and `Needs attention` sections using
    lazy `@imp/components/decision_card` with labeled `0 ms` inline actions,
    detail packet + inline reply above `<imp-markdown>` thread context,
    `imp-workbench-detail` title breadcrumb, `swarm.brief.reply` omnibox reply,
    `digest` aux view), live agent
    roster, deep-linkable Agent & human profile detail side pane
    (`swarm.agent_detail`), companion pet status pill, and interactive SVG
    plugin dependency graph.
-   `agent/ui/` (thin `index.ts`, `agents_model.ts`, lazy
    `agents_panel.ts`, `agents.css`) — Peer agent runtime & model picker
    (`?view=runtimes`), lazy dual-track CLI-login/device-code/logout +
    write-only Secret Vault + `credential_mode` + per-track verify drawer,
    inline permission / question / MCP elicitation cards, file-level
    checkpoints & revert, and unified `effective_bucket_key` quota pills with
    `reset_at_ms` auto-resume.

## 4. Static PWA Assets & Runtime Skills (`clients/web/static/`, `clients/web/skills/`)

-   `clients/web/static/` (`manifest.webmanifest`) — PWA manifest template; favicon and
    multi-resolution app icons (`/favicon.svg`, `/icon.svg`, `/icon-192.png`,
    `/icon-512.png`, `/icon-512-maskable.png`, `/apple-touch-icon.png`,
    `/favicon.ico`) are rendered dynamically by `clients/web/src/logo.rs` from
    `[ui].logo_fg` and `[ui].logo_bg`.
-   `clients/web/skills/` — Two MECE UI skills: `construct-view/` (sole runtime-bundled
    skill registered in `clients/web/src/bundled_skills.rs`, with `references/` and
    `scripts/`) and `design-ui/` (disk-discovered authoring & craft skill with
    `references/`).

## 5. Rust UI Server (`clients/web/src/`)

-   `clients/web/src/static_host.rs`, `clients/web/src/static_host/plugin_assets.rs`,
    `clients/web/src/lib.rs`, `clients/web/src/auth.rs`, `clients/web/src/asset_pack.rs`,
    `clients/web/src/frame.rs`, `clients/web/src/ui_construct.rs` — Axum HTTP/SSE server,
    content-hashed `/assets/<sha16>/ui/*` &
    `/plugin-assets/<plugin>/<sha16>/ui/*` asset packing, `[[ui.pages]]` /
    `[[ui.blocks]]` provenance filtering and collision resolution (over
    `packages/services/src/contracts/arch_pages.rs`), strict CSP, auth,
    `ui_construct` tool + SSE broadcast, and hardened `<imp-frame>`
    (`POST /api/frame` -> single-use `GET /api/frame/{cap}`) sandbox host.
-   `clients/web/src/surface_verify.rs` & `clients/web/src/widget_sandbox.d.ts` — Pre-mount Tier-2
    `ViewSpec` schema validator and Tier-3 `WidgetSpec` v2 static + bounded
    `tsc --strict` validator with capability/taint clamping.
-   `state/http/src/server.rs` & `clients/web/src/bundled_skills.rs` —
    Direct-Store `/api/v1/*`, `/api/auth/*`, `/api/push/*`, SSE, and relay
    HTTP endpoints (proxied under `/stores/{store_id}` by
    `clients/web/src/static_host/proxy.rs`), plus bundled UI skill registration.
-   `clients/web/src/shortcuts.rs`, `clients/web/src/settings.rs`,
    `packages/services/src/contracts/`, `packages/services/src/auto_update.rs` —
    UI settings, plugin
    graph, plugin-owned `[[ui.shortcuts]]` discovery + sparse
    `[ui.shortcuts.plugins.<plugin>]` validation (via
    `packages/services/src/shortcuts.rs`, G8, and `tools/verify/doctor.sh`
    `ui-shortcut-ownership`), and upgrade endpoints.

## 6. End-to-End Talking & Responding Contract

Channel & thread conversations (`packages/swarm/ui/feed.ts`,
`packages/swarm/ui/thread.ts`, `packages/workbench/ui/omnibox.ts`) rely on
end-to-end coordination across UI, Store, and agent lifecycle:

1.  **Targeted Wake Routing**: Posts sent via `state/http/src/server.rs`
    target `role:lead` by default or explicit `@mention` handles (`role:chat`,
    `agent:<id>`), and
    `state/store/src/watcher.rs` wakes only matching role subscribers.
2.  **Live Working Feedback (`active_turn`)**: While an agent executes,
    `packages/swarm/ui/agents.ts` and `packages/swarm/ui/feed.ts` render live
    thinking/tool progress from `agent.meta.active_turn` and trajectory SSE
    streams.
3.  **Guaranteed Visible Resolution (No Thinking-Then-Silent)**: Every human
    post/thread turn resolves visibly in-thread via
    `packages/swarm/src/conversation.rs` (`reply_in_store`) — either as the
    agent's response or, on failure/denial, as an explicit in-thread error
    notice emitted by `packages/swarm/src/actor_bridge/escalation.rs` alongside
    `agent.meta.last_turn_error`. Verified by E2E tests in
    `packages/swarm/tests/lifecycle_test.rs`.
