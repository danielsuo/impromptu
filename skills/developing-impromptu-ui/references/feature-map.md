# Impromptu UI Feature Map Reference

Module-by-module inventory for Impromptu's UI stack (`ui/`,
`plugins/*/assets/`), kept synchronized with disk via `verifiers/doctor.sh`
(`#10f`).

## 1. SDK & Core Primitives (`ui/sdk/`, `ui/core/`)

- `ui/sdk/widget_sdk.d.ts` — Shared `WidgetMount`, `WidgetEnv`, `WidgetMountHandle`, and `SdkManifest` module declarations for `@imp/*`.
- `ui/sdk/components.ts` — `@imp/components` entry exporting pure `imp-*` custom elements and factories.
- `ui/sdk/motion.ts` — `@imp/motion` entry exporting WAAPI/FLIP/swipe/pull-to-refresh primitives.
- `ui/sdk/store.ts` — `@imp/store` entry exporting `read`, `commit`, `subscribe`, `getState`, `setState`, `onTheme`.
- `ui/sdk/doors.ts` — `@imp/doors` entry exporting `TwoWay`, `OneWay`, `propose`, `confirmOneWay`, `can`, `clampTaintedManifest`.
- `ui/core/store_client.ts` — Transport-agnostic Store client (`fetch` + SSE for 1P ESM, `IMP_WIDGET` `postMessage` for sandboxed iframes).
- `ui/core/doors.ts` — `DoorClass` (`'two-way' | 'one-way'`), `ActionDescriptor`, capability manifest & taint clamping.
- `ui/core/view_spec.ts` — Declarative zero-JS Tier-2 `ViewSpec` 12-atom
  renderer (`feed`, `list`, `table`, `board`, `kv`, `sparkline`, `chart`,
  `filter_bar`, `metric_chip`, `text`, `button`, `confirm_gate`) composing
  `@imp/{components,motion,store,doors}` with deduplicated live Store SSE
  updates.
- `ui/core/workspace/` (`index.ts`, `types.ts`, `actions.ts`, `styles.ts`,
  `layout.ts`, `chrome.ts`, `stage.ts`, `navigation.ts`, `drag.ts`) —
  Responsive workspace stage, accessible keyboard-resizable splitters, pane
  chrome/switcher, FLIP drag-and-drop & browser history navigation runtime
  (`/core/workspace/*.js`).
- `ui/core/selection_bus/` (`index.ts`) — Host Selection Bus bridge for 1P
  widgets & sandboxed `/widget_frame` embeds (`/core/selection_bus/index.js`).
- `ui/core/sse_mux/` (`index.ts`, `worker.ts`) — SharedWorker SSE multiplexer
  (`/core/sse_mux/index.js`, `/sse_mux_worker.js`) & viewer presence
  heartbeat with `resync` recovery.

## 2. Pure UI & Motion Components (`ui/components/`)

- `ui/components/index.ts` & `ui/components/registry.ts` — Pure component registry and shared `COMPONENT_CSS`.
- `ui/components/button.ts`, `ui/components/badge.ts`, `ui/components/card.ts`,
  `ui/components/field.ts`, `ui/components/icon.ts`,
  `ui/components/item_row.ts`, `ui/components/detail_kv.ts`,
  `ui/components/toolbar.ts`, `ui/components/fab.ts` — Core leaf controls.
- `ui/components/tabs.ts`, `ui/components/menu.ts`, `ui/components/popup.ts`,
  `ui/components/banner.ts`, `ui/components/toast.ts`,
  `ui/components/state.ts` — Navigation, overlays, status & KPI cards.
- `ui/components/list.ts`, `ui/components/feed.ts`,
  `ui/components/feed_composer.ts`, `ui/components/message_feed.ts`,
  `ui/components/post_markdown.ts`, `ui/components/highlight_worker.ts`,
  `ui/components/table.ts`,
  `ui/components/board.ts`, `ui/components/filter_bar.ts`,
  `ui/components/sparkline.ts`, `ui/components/timeseries_chart.ts`,
  `ui/components/stream_log.ts` — Composable data & message views (`<imp-list>`,
  `<imp-feed>`, `<imp-feed-composer>`, `<imp-message-feed>`,
  `renderPostMarkdown`/`renderPostAttachments`, `<imp-table>`, `<imp-board>`,
  `<imp-filter-bar>`, `<imp-stream>`) & single-Y-axis chart.
- `ui/components/confirm_gate.ts`, `ui/components/proposal_bar.ts` —
  Parent-owned `OneWay` confirmation modal and
  `[Keep][Pin][Refine][Undo][Save as Skill]` proposal bar.
- `ui/components/motion.ts`, `ui/components/pull_to_refresh.ts`,
  `ui/components/construction.ts` — Canonical motion, touch-gesture, and
  Construction Mode (`reconcileConstructionTree`, `animateConstructionStage`,
  `animateConstructionFlip`) primitives.
- `ui/components/composer.ts`, `ui/components/composer_helpers.ts`,
  `ui/components/composer_rich.ts`, `ui/components/composer_rich_md.ts`,
  `ui/components/emoji_picker.ts`, `ui/components/emoji_data.ts` — Rich
  composer & emoji picker primitives.
- `ui/components/format.ts`, `ui/components/drawer.ts`,
  `ui/components/quota_norm.ts` — Shared formatting/node-headline helpers,
  drawer host/query primitives, and capability-driven `resolveQuotaRegime`
  normalization.
- `ui/components/feedback_fab.ts` — Transitional re-export shim pointing to `plugins/feedback/assets/` (scheduled for removal once legacy callers migrate).
- `ui/components/feedback_canvas.ts`, `ui/components/feedback_modal.ts` — Feedback drawing/modal components (scheduled for `plugins/feedback/assets/` consolidation).

## 3. First-Party Pane Widgets & Plugin Assets (`ui/widgets/`, `plugins/*/assets/`)

> **Distinction:** `ui/widgets/` holds first-party ES2022 pane widgets served at
> `/widgets/<name>/*.js` and coordinated through `@imp/store` + `ui/core/`.
> Untrusted/user-authored sandboxed embeds live behind `/widget_frame` iframes
> (`ui/skills/ui-widgets/`).

- `ui/widgets/agents/` (`index.ts`, `actions.ts`, `groups.ts`, `styles.ts`,
  `types.ts`) — Agent Manager & Agent Detail ES2022 widget
  (`@imp/components`, `@imp/motion`, `@imp/doors` `OneWay`/`TwoWay`).
- `ui/widgets/bar/` (`index.ts`, `shared.ts`, `update_dialog.ts`,
  `window_bar.ts`, `header_actions.ts`, `floating.ts`, `decorators.ts`,
  `styles.ts`, `types.ts`) — Topbar actions, Update & Hot-Restart `@imp/doors`
  (`OneWay`/`TwoWay`), window tabs/pickers, floating `window-bar`, `toast`,
  `popup`, `IMP_NAV` history & pane decorators ES2022 widget
  (`@imp/components`, `@imp/motion`, `@imp/doors`).
- `ui/widgets/construction/` (`index.ts`, `live_builder.ts`) — Server→UI SSE
  live construction pane (`ui-construct` widget) choreographing
  `shell -> skeleton -> controls -> live` (`mountViewSpec`) and `error`
  recovery (`@imp/motion`).
- `ui/widgets/aux/` (`index.ts`, `types.ts`, `styles.ts`, `renderers.ts`,
  `aux_pane.ts`) — Versioned Artifacts & collapsible right-hand Aux Pane
  (`aux-pane`, `aux-toggle`, `IMP_AUX`, `aux://` & `artifact://` deep links,
  safe DOM Markdown, `<imp-timeseries-chart>` for `plot-json`, sandboxed HTML
  `<iframe sandbox="">`).
- `ui/widgets/inbox/` (`index.ts`, `types.ts`, `styles.ts`, `schema_form.ts`,
  `inbox_pane.ts`) — Track #7 (`CL-7B`) CAS-guarded human `input_request`
  Inbox drawer & dockable `input-prompt` widget (`inbox-toggle`, `IMP_INBOX`,
  JSON Schema forms, `/api/blobs` `accept_media` uploads).
- `ui/widgets/branches/` (`index.ts`, `types.ts`, `styles.ts`,
  `branch_drawer.ts`) — Track #12 (`CL-12B`) lightweight thread forking &
  branch lineage drawer + dockable `thread-branches` widget (`IMP_BRANCHES`,
  `/api/threads/{id}/fork`, `/api/threads/{id}/lineage`,
  `/api/threads/branches`, zero-duplication stitched timeline & Channel thread
  `Fork` action).
- `ui/widgets/friction/` (`index.ts`, `types.ts`, `styles.ts`,
  `friction_pane.ts`) — Track #17 (`CL-17B`) non-noisy proactive learning &
  friction-diagnosis drawer + dockable `friction-insights` widget
  (`friction-toggle`, `GET /api/friction`, `POST /api/friction/dismiss`,
  `POST /api/friction/crystallize`, backed by OOP `tape/diagnose_friction`).
- `ui/widgets/onboarding/` (`index.ts`, `types.ts`, `styles.ts`,
  `onboarding_pane.ts`) — Getting Started tour & interactive 4-step checklist
  drawer + dockable `getting-started` widget (`GET/POST /api/onboarding`,
  non-blocking desktop first-run pill `#impOnboardingPill`, `/onboarding`
  palette command, Info & Settings launch triggers).
- `ui/widgets/impromptu/` (`index.ts`, `nodes_views.ts`, `catalog_views.ts`,
  `styles.ts`, `types.ts`) — Impromptu Nodes, Node Detail, Health, Roadmap &
  Conversation decorators ES2022 widget (`@imp/components`,
  `@imp/doors`).
- `ui/widgets/models/` (`obs_types.ts`, `obs_styles.ts`, `obs_data.ts`,
  `obs_query.ts`, `obs_sparkline.ts`, `obs_advisor.ts`, `obs_explorer.ts`,
  `obs_detail.ts`, `obs_widget.ts`, `model_picker.ts`) — Models catalog &
  observatory (`models`, `model-agents`, `window.IMP_MODEL_PICKER`) ES2022
  widget (`@imp/components`).
- `ui/widgets/usage/` (`index.ts`, `types.ts`, `styles.ts`, `regime.ts`,
  `guardrail_view.ts`, `slot_telemetry_section.ts`, `slot_pool_view.ts`,
  `pool_views.ts`, `usage_explorer.ts`, `quota_panel.ts`) — Usage & Quota
  Explorer (`Explore Usage | Quota Pools | Slot Pools & Guardrails`), slot pool
  detail view, guardrail telemetry & quota panel ES2022 widget
  (`@imp/components`).
- `ui/widgets/store/` (`index.ts`, `types.ts`, `store_widgets.ts`,
  `tags_widget.ts`) — Core Store & Tags widgets (`nodes`, `node-detail`,
  `conversation` using `<imp-feed>`, `edges`, `events`, `tags`) behind thin
  bridges `ui/assets/store_widgets.ts` & `ui/assets/tags_widget.ts`.
- `ui/widgets/palette/` (`index.ts`, `registry.ts`, `builtin_commands.ts`,
  `llm_fallback.ts`, `palette.ts`, `shortcuts.ts`, `styles.ts`, `types.ts`) —
  Command Palette core/providers/LLM fallback (`omni`), global keyboard
  shortcuts (`IMP_SHORTCUTS`), and `omni-btn` launcher ES2022 widget
  (`@imp/components`, `@imp/motion`).
- `ui/widgets/gallery/` (`index.ts`, `sections_core.ts`, `sections_data.ts`,
  `styles.ts`) — Live `@imp/components` Component Gallery mounted at
  `GET /components` and via `ui/layouts/components.tmux` (`preset:components`,
  `component-gallery` pane, `ui/assets/gallery_widget.ts` bridge) inspecting all
  33 `imp-*` primitives in light/dark, focus, hover, empty, and loading states.
- `ui/widgets/pet/` (`index.ts`, `styles.ts`, `types.ts`) — Swarm Companion
  (`pet` pane, topbar `pet-pill` capsule, popover & mood derivation) ES2022
  widget (`ui/assets/pet_widget.ts` loader bridge).
- `ui/widgets/plugin_graph/` (`index.ts`, `layout.ts`, `inspector.ts`,
  `styles.ts`, `types.ts`) — Plugin dependency SVG graph & blast-radius
  inspector ES2022 widget (`@imp/components`, `@imp/doors`).
- `ui/widgets/projects/` (`index.ts`, `data.ts`, `navigation.ts`,
  `styles.ts`, `types.ts`) — Projects catalog, Project Detail & workspace
  layout switcher ES2022 widget (`@imp/components`, `@imp/doors`).
- `ui/widgets/settings/` (`index.ts`, `plugins_tab.ts`, `graph_tab.ts`,
  `tree.ts`, `toml.ts`, `styles.ts`, `types.ts`) — Settings, Plugins &
  Dependency Graph ES2022 widget (`@imp/components`, `@imp/motion`,
  `@imp/doors`).
- `ui/widgets/channels/` (`index.ts`, `channel_views.ts`, `channel_store.ts`,
  `channel_markdown.ts`, `channels_index.ts`, `channel_live.ts`, `types.ts`) —
  Channel View: `channels` (`<imp-list>` + `createItemRow`), `channel-feed` &
  `thread` (`<imp-message-feed>` + `<imp-feed>` + `renderPostMarkdown` +
  `channel_store.ts` shared Store/SSE/optimistic/pagination/read-receipt
  adapter) ES2022 widgets (`@imp/components`, `@imp/motion`, `@imp/doors`).
- `plugins/feedback/assets/` (`index.ts`, `feedback_host.ts`, `feedback_fab.ts`,
  `feedback_triage.ts`, `styles.ts`, `types.ts`) — Self-hosted feedback
  modal/inline host, draggable FAB, and Store-backed triage workspace ES2022
  widget (`@imp/components`, `@imp/doors`, `@imp/motion`) feeding
  `plugins/feedback`.
- `plugins/skills/assets/widget.ts` — Skills catalog & paths widget (`skills`).
- `ui/assets/store_widgets.ts` & `ui/assets/tags_widget.ts` — Thin lazy loader bridges to `ui/widgets/store/`.
- `plugins/tape/assets/widget.ts` — Tape trajectory stream widget (`trajectory`).

### Registered Widget Kinds (`W[kind]` / `registerWidget`)

- **Workspace, Bar & Overlays**: `window-bar`, `window-tabs`,
  `layout-picker`, `store-picker`, `nav-trail`, `header-actions`,
  `plugin-controls`, `pet-pill`, `omni-btn`, `chat-btn`, `quota-btn`,
  `theme-toggle`, `refresh`, `info-btn`, `settings-btn`, `mobile-feedback`,
  `update-pill`, `tmux-cmd`,
  `toast`, `popup`, `omni`, `feedback`, `feedback-triage`, `feedback-fab`,
  `settings`
- **Impromptu, Tasks, Store, Tape & Skills**: `nodes`, `node-detail`, `conversation`, `edges`, `events`, `tags`, `health`, `roadmap`, `skills`, `trajectory`, `pet`
- **Agents & Projects**: `agents`, `agent-manager`, `agent-detail`, `projects`, `project-detail`
- **Models & Usage**: `models`, `model-agents`, `usage-quota`
- **Channels**: `channels`, `channel-feed`, `thread`
- **Generic / Sandboxed**: `html-widget`, `sandbox-widget`, `view`, `view-spec`

## 4. Layout Kernel, Layouts, Legacy Assets & Runtime Skills

- `ui/tmux/src/lib.rs` & `ui/tmux/assets/index.html` — Protected spatial layout kernel (`Session -> Window -> SplitNode -> Pane`).
- `ui/layouts/` — Declarative `.tmux` window presets (`agents.tmux`, `channels.tmux`, `default.tmux`, `models.tmux`, `settings.tmux`, `usage.tmux`).
- `ui/presets/` — Declarative Tier-2 `ViewSpec` JSON presets
  (`tasks_board.view.json`, `store_explorer.view.json`,
  `activity_pulse.view.json`) served at `GET /presets/{name}` after
  `surface_verify` validation.
- `ui/assets/tokens.css` — Canonical `--imp-*` CSS tokens and light/dark theme variables.
- `ui/assets/` — Main shell scripts (`runtime.ts`, `models_*.ts`,
  `tokens_runtime.ts`, `model_picker.ts`,
  `model_detail_widget.ts`, `sw.ts`, thin ES2022 loader shims
  `agent_manager.ts`, `bar_widgets.ts`, `channel_views.ts`,
  `feedback_widget.ts`, `impromptu_views.ts`, `pane_drag.ts`, `pane_ux.ts`,
  `plugin_graph.ts`, `project_views.ts`, `settings_widget.ts`,
  `usage_quota_widget.ts`, `command_palette/`) being decomposed onto `@imp/*`,
  `ui/core/`, and `ui/widgets/`.
- `ui/skills/` — Bundled runtime agent UI skills (`create-layout/`, `ui-animations/`, `ui-construct/`, `ui-craft/`, `ui-interactions/`, `ui-widgets/`, `web-ui-design/`).

## 5. Rust UI Server (`ui/src/`)

- `ui/src/server.rs`, `ui/src/lib.rs`, `ui/src/auth.rs`, `ui/src/sse.rs`,
  `ui/src/ui_construct.rs` — Axum HTTP/SSE server, auth, agent-callable
  `ui_construct` tool + `ui_construct` SSE broadcast, and hardened
  `/widget_frame` sandbox host (`WIDGET_FRAME_CSP_TEMPLATE`, per-request CSP
  nonce, `@imp/*` `blob:` `importmap`, locked `URL.createObjectURL`).
- `ui/src/surface_verify.rs` & `ui/src/widget_sandbox.d.ts` — Pre-mount Tier-2
  `ViewSpec` schema validator and Tier-3 `WidgetSpec` v2 static + bounded
  `tsc --strict` validator with capability/taint clamping.
- `ui/src/api.rs`, `ui/src/api_ops.rs`, `ui/src/api_windows.rs`,
  `ui/src/api_feed.rs`, `ui/src/api_observatory.rs`, `ui/src/api_skills.rs`,
  `ui/src/api_config.rs`, `ui/src/api_feedback.rs`, `ui/src/api_blobs.rs`,
  `ui/src/api_artifacts.rs`, `ui/src/api_friction.rs`, `ui/src/api_inbox.rs`,
  `ui/src/api_onboarding.rs`, `ui/src/api_threads.rs`,
  `ui/src/api_presence.rs` (`POST/GET /api/presence`, `send_dedupe`),
  `ui/core/sse_mux/` (`index.ts`, `worker.ts` — `/sse_mux_worker.js`
  SharedWorker SSE mux & `resync` recovery),
  `ui/core/selection_bus/index.ts` (host Selection Bus bridge for 1P &
  `/widget_frame`),
  `ui/src/api_tags.rs` — UI HTTP endpoints.
- `ui/src/standalone_assets.rs`, `ui/src/hot_reload.rs`, `ui/src/plugins.rs`,
  `ui/src/tmux_ui/` (`mod.rs`, `assets.rs`, `layouts.rs`, `sync.rs`) —
  Asset/pane/window discovery, hot reload, layout presets, and tmux
  bridge (with telemetry ingestion, query AST, rollups, and usage aggregation
  consolidated in `plugins/telemetry/src/{backfill,query,rollups,views}.rs`).

## 6. End-to-End Talking & Responding Contract

Channel & thread conversations (`ui/widgets/channels/channel_views.ts`,
`ui/widgets/channels/channel_store.ts`, `ui/widgets/channels/channel_live.ts`,
`ui/widgets/channels/channels_index.ts`)
rely on end-to-end coordination across UI, Store, and agent lifecycle:

1. **Targeted Wake Routing**: Posts sent via `ui/src/api.rs` target `role:lead`
   by default or explicit `@mention` handles (`role:chat`, `agent:<id>`), and
   `plugins/store/src/watcher.rs` wakes only matching role subscribers.
2. **Live Working Feedback (`active_turn`)**: While an agent executes,
   `ui/widgets/channels/channel_live.ts` renders live thinking/tool progress
   from `agent.meta.active_turn` and trajectory SSE streams.
3. **Guaranteed Visible Resolution (No Thinking-Then-Silent)**: Every human
   post/thread turn resolves visibly in-thread via
   `plugins/swarm/src/conversation.rs` (`reply_in_store`) — either as the
   agent's response or, on failure/denial, as an explicit in-thread error notice
   emitted by `plugins/swarm/src/actor_bridge/escalation.rs` alongside
   `agent.meta.last_turn_error`. Verified by E2E tests in
   `plugins/swarm/tests/lifecycle_test.rs`.
