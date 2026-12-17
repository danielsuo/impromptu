# `ui` (`impromptu_ui`)

Loopback-first HTTP + SSE Store & Agent inspector and steering UI over
`impromptu_store` (`plugins/store/README.md`) and `ui/tmux`
(`ui/tmux/README.md`), implementing `impromptu::UiBackend` via `Ui`
(wired via `Ui::wire` / `Ui::run_subcommand`, registering bundled UI skills and
attaching a `Context` source bound to `CancellationToken` when backgrounded).

-   **Symmetric Peer Lifecycle (`Ui::run_subcommand` /
    `serve_with_hot_reload`)**: auto-ensures or discovers the shared
    `impromptu-store` daemon for SQLite stores and publishes per-store discovery
    metadata (`UiPeerDescriptor` at `resolve_ui_discovery_path`,
    `<store_path>.ui.json`) cleaned on graceful shutdown so independent `imp`
    and `impromptu-ui` peers converge cleanly.
-   **Loopback-first security**: binds `127.0.0.1:7700` by default, rejects
    non-loopback `--bind` without `--allow-remote`, and checks local `Origin` on
    `POST` requests.
-   **Composable `ui/tmux` + plugin widgets**: serves `ui/tmux` shell HTML + PWA
    assets at `/`, combined plugin widgets (`runtime.js` including floating
    `omni` + `store`/`models`/`skills`/`tape`/`agent` widgets) at `/widgets.js`,
    and mounts `/tmux/api/*` layout/event routes (`display-floating` /
    `close-floating` for panel-free floating overlays).

## Design Architecture

`ui` is Impromptu's live programmable workspace where the user takes the lead on
shared living state alongside agents, rather than reconstructing state from
scattered chat logs.

### 1. Store-First Primitives

-   **Shared state over bespoke tables**: UI widgets read, subscribe to, and
    act on `Store` nodes, typed node-to-node links (`edges`, including
    `depends_on` / `blocks` readiness badges in `node-detail`), plugin ORM
    tables, and external sync connectors rather than bespoke per-feature backend
    tables.
    Communication (questions, reviews, decisions) anchors onto target nodes or
    surfaces as an Inbox rather than driving a separate ungrounded chat river.
-   **Generic `tags` (`plugins/store/`)**: Lightweight canonical metadata
    (`tags` + `node_tags` + `edge_tags`) powers cross-cutting filtering,
    projections, and non-destructive merge proposals (agent proposes, human
    confirms, `superseded_by` edges), keeping directed topology (`edges`) and
    append-only runtime streams (`events`, `TraceDb`) clean.
-   **Composable layouts + programmatic/agentic widgets**: `ui/tmux` stays a
    pure in-memory tree (`Session -> Window -> SplitNode -> Pane`), while `ui/`
    bridges `.tmux` templates and active `Store` layout nodes (one `Node`
    holding the layout tree, with `edges` to scoped targets). Widgets subscribe
    to `events` via SSE and mix deterministic programmatic updates (`0` LLM)
    with scoped agentic updates—debounced/coalesced one-shot `imp run` /
    `run_single_turn_prompt` writes guarded by `NodeVersion` CAS, alongside
    `keep_alive` workers for long-running tasks.

### 2. Transitions & Navigation (`focus`, `layout`, Back stack)

Navigation holds one `(focus, layout)` pair plus a Back stack. Transitions are
strictly **user-driven** (agents surface actionable links or Inbox badges rather
than hijacking the active view) across four relationship axes:

-   **Hierarchy**: parent/child scope zoom (`All Projects` -> `Project X` ->
    `Code / Diff / Trajectory`).
-   **Lateral**: peer or lens switches at the same scope (`Workspace` · `Code` ·
    `Debug`).
-   **Causal**: graph provenance links (`caused_by`, `effects`, `blocks`).
-   **Temporal**: revision or timeline stepping (`prev` / `next` / `live`).

Three initiation affordances expose these transitions without UI clutter:

1.  **Top Focus Bar** (1 line): hierarchy breadcrumbs, lateral lens tabs, and a
    temporal stepper (`◀ Live ▶`).
2.  **Inline relationship chips & drill links**: clickable causal chips and
    child drill-downs (`↗`) inside panes.
3.  **Quick-Jump palette** (`Cmd+Shift+P` / `Ctrl+Shift+P` / `:`): jump directly
    across `#tag`, `caused_by:`, `layout:`, or `at:` time.

**Interaction rule**: single-click previews in-place across sibling panes within
the current layout; explicit open (`Enter`, `↗`, relationship chip, breadcrumb,
or `Cmd+Shift+P` / `Ctrl+Shift+P`) executes a layout/focus transition and pushes
onto the Back stack.

### 3. Meta-Creation ("Tools Helping Tools Conform to the User")

All `.tmux` layouts, tag filters, widget specs, and agent blocks (`{ prompt,
inputs, trigger }`) are plain, declarative, inspectable primitives shared by
humans and agents so tools can reshape tools without manual config editing:

-   **Day-1 defaults**: ship working starter `.tmux` layouts and widget presets
    out of the box.
-   **Co-adapt in place**: adjust panes/filters directly in the UI or ask a
    built-in meta-agent to scaffold and hot-reload a layout, filter, or agent
    block.
-   **Usage-driven crystallization**: surface repeated habits (co-opened panes,
    recurring tag filters, repeated transforms) as 1-click *Save as Layout*,
    *Pin Filter*, or *Extract Widget* actions.

## Usage

```bash
imp --store ~/.local/state/impromptu/store.db ui --bind 127.0.0.1 --port 7700
```

Flags: `--store <PATH>`, `--bind <ADDR>`, `--port <PORT>`, `--allow-remote`,
`--no-auth` (explicit opt-in matching `[ui].allow_unauthenticated = true` to
serve non-loopback / `--allow-remote` without an auth token on trusted hosts;
conflicts with `--auth-token` / `auth_token`, while preserving same-origin
CSRF checks), `--auth-token <TOKEN>` (required with `--allow-remote` or
non-loopback bind unless `--no-auth` / `[ui].allow_unauthenticated`; also read
from `IMP_UI_TOKEN` / `IMP_UI_AUTH_TOKEN` / `[ui].auth_token`),
`--stale-secs <SECS>` (default `120`), `--hot-reload` (watches
`current_exe()` for binary self-restart and auto-discovers `ui/assets` or
`[ui].frontend_dir` to watch/recompile `.ts`/`.tsx`/assets and trigger SSE
browser auto-reload; `[ui].hot_reload` defaults to `false`). Embedded agent UI
startup is controlled by `[ui].enabled` (default `false`, parsed via
`core::config::UiConfig`) or `--ui` / `--ui-port`.

## Endpoints

-   `GET /`: `ui/tmux` + PWA index shell loading `/widgets.js`.
-   `GET /widgets.js`: Combined `ui/tmux` runtime + plugin-owned widgets
    (`projects`, `project-detail`, `agents`, `agent-manager`, `agent-detail`
    with `IMP_MODEL_PICKER`, `health`, `roadmap`, `nodes`, `node-detail`,
    `conversation`, `edges`, `events`, `models`, `model-detail`, `model-usage`,
    `model-agents`, `skills`,
    `tags`, `trajectory`,
    `pet` Swarm Companion footer pill + popover + split pane, `<imp-popup>`
    `popup`/`omni`/`feedback-modal`, normalized `I().api()` errors), inline
    `window-bar` controls inside the unified single-row header (Back, `Layouts`
    menu, Views / Presets picker, mobile Window switcher & overflow menu,
    mounted `[[stores]]` selector), `toast`, and
    `omni` (`ui/assets/command_palette/README.md`: deterministic `/`, `>`,
    `@`, `#`, `[ui.commands]`, `window.IMP_COMMANDS` API, and natural-language
    LLM fallback via `POST /api/reply`), plus 6 MECE bundled UI skills
    (`ui/skills/create-layout/SKILL.md`, `ui/skills/ui-widgets/SKILL.md` +
    `references/{tables,charts-and-svg,forms-and-trees,detail-panes}.md`,
    `ui/skills/ui-interactions/SKILL.md`, `ui/skills/web-ui-design/SKILL.md`,
    `ui/skills/ui-craft/SKILL.md`, and `ui/skills/ui-animations/SKILL.md`).
-   Default 6-Window workspace (`ui/layouts/default.tmux`): `Projects`
    (`projects` + `project-detail`), `Impromptu`
    (unified 5-pane overview layout: `nodes` + `node-detail` + `conversation`
    + `health` + `roadmap`), `Project Work` (3-pane active execution layout:
    `nodes` `scope="outstanding"` + `node-detail` + `conversation`),
    `Agents` (`agent-manager` with `Needs Attention` / `Working` / `Waiting /
    Idle` / `Offline / Stopped` grouping + `agent-detail` + `trajectory`),
    `Models` (`models` + `model-detail` + `model-usage` + `model-agents`,
    synchronized via `model_id` selection), and `Channels` (`channels` +
    `channel-feed` + `thread`, default landing window), plus `preset:impromptu`,
    `preset:project-work`, `preset:models`, and `preset:channels` in
    `/api/windows`.
-   `/tmux/api/{state,cmd,event,events}`: `ui/tmux` workspace layout & priority
    `EventQueue` routes (including bidirectional `Agents <-> Nodes` selection
    sync on `pane.select`).
-   `GET /api/state`: Snapshot `{store_path, active_store_id, mounted_stores,
    available_stores, ui_version, swarm_online, live_agents, stale_after_secs,
    server_now_ms, agents, models, skills, role_skills, agent_skills, tags,
    node_tags, edge_tags, nodes, ui_constructions, edges, events, conversation,
    windows}` (pass `?stores=all` or `?stores=a,b` to merge records across
    mounted `[[stores]]` tagged with `store_id`; `ui_constructions` carries
    durable `ui_construct` snapshots independent of the 500-node general cap).
-   `GET /api/stores`: List `active_store_id` and `mounted_stores` metadata.
-   `GET /api/windows` / `POST /api/windows` / `POST /api/windows/activate` /
    `DELETE /api/windows` (`/{id}`): List built-in `.tmux`, `oop_layouts`,
    and explicitly configured standalone `[windows].paths` (`.tmux` / `.json`
    using the `WindowUpsertReq` schema) presets alongside Store-backed Windows
    (`kind = "window"` nodes with `panes`, `floating`, `stores`, `workflows`),
    persist/CAS-update/delete Windows routed by `store_id`, and push Window
    layouts into `ui/tmux`.
-   `POST /api/reply`: Post replies (`ReplyReq`) via `impromptu_store` cleanly
    separated from `TraceDb` trajectories.
-   `GET /api/models` / `POST /api/models/refresh`: Injected active model
    catalog / emit `models.refresh` event.
-   `GET /api/skill_content`: Read bounded skill file content (or stored ORM
    fallback) for dashboard inspection.
-   `GET|POST|DELETE /api/skills/paths` & `POST /api/skills/paths/toggle`:
    Validate `SKILL.md` directories/files and add, toggle, or remove dynamic
    skill paths in `Store` (`skill_paths` table) while updating `skills`.
-   `GET|POST /api/plugins`, `POST /api/plugins/{name}/toggle`,
    `POST /api/plugins/{name}/restart`, & `DELETE /api/plugins/{name}`: Validate
    `plugin.toml` folders, persist desired state in `Store` (`plugins` table),
    wake `PluginHost` (`impromptu_core::plugin`) to start/stop/restart
    subprocesses, and return merged `runtime` status (`state`, `pid`,
    `started_at_ms`, `restarts`, `last_error`, `lock_held`) alongside
    manifest `details`, `impact` ("what goes dark if disabled"), and the full
    `graph` (`nodes`, `edges`, `stats`) powering the interactive `Plugins`
    Dependency Graph & Inspector view (`assets/plugin_graph.ts`,
    `assets/settings_widget.ts`).
-   `POST /api/agents/<id>/skills` / `DELETE /api/agents/<id>/skills`: Update
    or reset per-agent skill overrides in `agent_skills`.
-   `GET /api/tags` / `POST /api/tags/apply` / `POST /api/tags/merge` /
    `GET /api/tags/similar`: Query tags/nodes, idempotently attach/remove
    normalized tags, run tag-alias or CAS-guarded node merges, and inspect
    similar tags/nodes.
-   `GET /api/events`: SSE stream (`ready`, `plugin_status`, `store_event`,
    `store_changed`, `trace_delta`, `trace_reset`, `frontend_reload`,
    `update_available`, `upgrade_log`, `upgrade_done`, `upgrade_failed`,
    `refresh`; honors `?since`, `Last-Event-ID`, `?handles=`, `?agent=`,
    `?stores=all|a,b` and tags forwarded `store_event` / `refresh` frames with
    `store_id`).
-   `GET /widgets/plugins/{plugin}/{file}` & `POST /api/tmux/layout`: Serve
    path-confined plugin widgets and explicitly configured standalone
    `[panes].paths` (`local:<kind>`) (`<kind>.js` native module or `<kind>.json`
    for `<iframe sandbox="allow-scripts">` `/widget_frame`) and apply confined
    `.tmux`/`.json` layouts (`id: "<plugin>:<name>"`, `"local:<name>"`, or
    `"default"`).
-   `GET /api/plugins/widgets/{plugin}/{kind}/tables`,
    `POST /api/plugins/widgets/{plugin}/{kind}/store`, &
    `POST /api/plugins/widgets/{plugin}/{kind}/action`: Query/mutate permitted
    owned or third-party/core `Store` tables (fail-closed `403` when
    unpermitted) and dispatch `widget_action` through the live
    `PluginHost`-supervised child.
-   `GET /sdk/{name}`, `GET /core/{name}`, `GET /core/{module}/{name}`,
    `GET /widgets/{widget}/{name}`:
    Serve the pure ES2022 5-module `@imp/*` SDK (`@imp/tokens.css`,
    `@imp/components`, `@imp/motion`, `@imp/store`, `@imp/doors` mapped via
    `<script type="importmap">` in `src/tmux_ui/assets.rs`) plus `ui/core/`
    (`doors`, `store_client`, `view_spec`, `workspace`, `selection_bus`,
    `sse_mux`) and 1P `ui/widgets/*` modules.
-   `GET /widget_frame`: Strict-CSP sandboxed HTML widget host
    (`default-src 'none'`, `connect-src 'none'`, `frame-ancestors 'self'`),
    mounted inside `<iframe sandbox="allow-scripts">` by `runtime.js` with
    `ev.source`/`ev.origin === 'null'` `postMessage` validation and
    `window.IMP_WIDGET.{action,emit,store,table,onUpdate}` bridge.
-   `POST /api/auth/login` / `POST /api/auth/logout` / `GET /api/auth/status`:
    `HttpOnly; SameSite=Lax` cookie login (`Authorization: Bearer` and
    `/?token=` bootstrap redirect also supported when `--auth-token` /
    `[ui].auth_token` is active); `/api/events` recovers from
    `EventSource.CLOSED` via `/api/auth/status` reload on `401` or bounded
    exponential backoff.
-   `POST /api/update/check` / `POST /api/upgrade`: Trigger single-flight
    upstream update check (`UpstreamUpdateChecker` / `[upgrade].check_cmd`) and
    opt-in upgrade + restart (`[upgrade].enabled = true`, loopback/remote
    guard, `409` concurrency lock, fail-closed on non-zero apply exit).
-   `GET /api/agents/<id>/trajectory`: SSE stream tailing `traces.db` (`?since`,
    `?limit`).
-   `POST /api/store`: Switch active existing `.db` (`{path}`) and notify SSE
    clients.
-   `POST /api/commit` / `POST /api/read`: Atomic `StoreBackend::commit` (`409`
    on precondition failure) / typed `StoreRead`.
-   `POST /api/node`, `DELETE /api/nodes/<id>`, `POST /api/nodes/<id>/reply`:
    Create/CAS-update, soft-delete, or reply to a Store node.
-   `POST /api/edge`, `DELETE /api/edge`: Add/remove `(src, dst)` handle edges.
-   `POST /api/event` / `POST /api/steer`: Emit Store event / post steer note +
    `steer` wake.
-   `POST /api/workers`, `POST /api/agents/<id>/{start,stop}`,
    `DELETE /api/agents/<id>`: Emit `agent.*` supervisor control events
    (`agent.spawn`, `agent.start`, `agent.stop`, `agent.delete`) targeted at
    `supervisor:<parent_principal>` (resolved from `meta.parent_agent_id` or
    live lead/root, falling back to `supervisor:role:lead` when offline).
-   `POST/GET /api/feedback` & `POST /api/feedback/{id}/status`: Validate
    feedback title/body/images, persist feedback reports in `Store` (`kind =
    "feedback"`) with content-addressed `UiBlob` screenshots (`/api/blobs/{id}`)
    and CAS status triage (`open | triaged | resolved | archived`), plus
    optional outbound `[ui.feedback].script` delivery with temporary PNG paths.

## Files

-   `assets/`, `components/`, `core/`, `sdk/`, `widgets/`, `types/`, &
    `static/`: Strict TypeScript sources
    (`assets/runtime.ts`, `assets/pane_ux.ts`, `assets/feedback_widget.ts`,
    `assets/channel_views.ts`, `assets/sw.ts`,
    `components/*.ts`, `core/{doors,store_client,view_spec}.ts`,
    `core/{workspace,selection_bus,sse_mux}/*.ts`,
    `sdk/{components,motion,store,doors}.ts`, `sdk/widget_sdk.d.ts`,
    `widgets/{agents,bar,channels,feedback,impromptu,models,palette,plugin_graph,projects,settings}/*.ts`,
    `types/impromptu.d.ts`) compiled via `ui/scripts/build_frontend.sh` into
    `*/dist/*.js`, alongside `manifest.webmanifest`, PWA icons, pane-scoped
    feedback via the compact inline `.pane-hdr-actions` bug icon on
    desktop/split `.pane-hdr` (and `⋮` `pane-switcher-more` on mobile/fold
    1-pane view) while mobile Channel View uses the single
    topbar `mobile-feedback` viewport button (zero duplicate inline
    `.w-slack-fb-btn` in mobile Channel View headers; while the floating
    draggable `<imp-feedback-fab>`
    commits drop position synchronously with `transition: none` before removing
    `.dragging` so it stays at the exact dropped coordinates without jumping,
    captures full-viewport feedback, serializes live CSSOM `@media` rules +
    container scroll offsets for high-DPI mobile captures, preserves portrait
    canvas aspect ratio, supports 2-finger pinch-zoom/pan + wheel/Space-drag pan
    + `.w-fb-zoom-hud` reset, and transitions the instant-dismiss `"Sending
    feedback..."` toast in-place to semantic `--ok` green or `--bad` red on
    `POST /api/feedback` completion), single-line `<= 48px` unified header
    (`runtime.ts`, `bar_widgets.ts`, `pet_widget.ts`, `widgets/pet/`,
    `tokens.css`: docks `#impPetBtn` companion
    status pill into `header-actions`, hides `.app > footer` while
    `data-imp-conn="live"` without error, hides `.brand`, `#sessionSelect`,
    `#newSessionBtn`, `#layoutSelect` when `window-bar` is mounted, hides
    single-store `store-picker`, hides single-window `window-tabs` on mobile
    mobile `.w-win-mobile-switcher` dropdown with a non-interactive
    `.w-win-mobile-label` (Omni handles mobile window switching), restores
    direct 1-tap mobile `theme-toggle` & `refresh` header buttons (`48px`
    mobile header with transparent ghost `>= 40x44` at `<= 420px`, `>= 44x44`
    at `421..768px` hitboxes and `32x32` centered `::before` hover pills,
    compact `30px` `#impPetBtn` capsule with `44px` `::after` touch extension,
    flush `--imp-surface-base` mobile Channel View sub-header with borderless
    accent `.w-slack-back`), places `mobile-feedback` in the
    rightmost `header-actions` top-right corner across all desktop & mobile
    viewports (`bug` icon + `"Feedback"` label on `> 1100px`, icon-only on
    narrow/mobile, opening the Feedback modal directly without mounting a
    floating bottom-right FAB), inlines `#impHeaderWinBar`, softens to tonal
    accent-container surfaces), `38px`
    (`44px` `--imp-surface-base` on mobile) underline `.pane-switcher` with
    `⋯` overflow menu (`Zoom`/`Stack`/`Feedback`), compact inline
    `.pane-hdr-actions` icon buttons (`Split horizontal`, `Split vertical`,
    `Maximize/Restore`, `Send feedback on pane`, `Close pane`) directly in
    `.pane-hdr` (replacing the `.pane-hdr` `⋮` `pane-more-menu`),
    single-pane `.pane-hdr` suppression (`has-single-pane-win` / unzoomed
    `.phone-pane-slot.is-single`), and full-height + touch-draggable
    `.phone-stack-gutter` resizing on `.is-phone-stack` (`pane_ux.ts`),
    bottom-anchored channel & thread feeds with eager upward history
    paging and floating jump-to-latest controls (`components/message_feed.ts`
    + `widgets/channels/channel_store.ts`),
    shared Pull-to-Refresh component (`components/pull_to_refresh.ts`:
    `<imp-pull-to-refresh>`, `createPullToRefresh`, `createPullToRefreshStatus`,
    `attachPullToRefresh` on `/components.js` / `IMP_COMPONENTS`) wired into
    `<imp-message-feed>` (`Channels`) and
    `assets/agent_manager.ts` (`Agents` with touch/mouse/wheel PTR +
    `[data-am-refresh-status]` live updated timestamp) for built-in and
    agent/OOP widgets (non-blocking refresh, latched `Refreshing` + spinner
    state machine with wheel-inertia cooldown, diff-guarded `<svg>` icon
    updates across re-renders, animated spinner honoring
    `prefers-reduced-motion`, and top-clearance padding preventing pill
    overlap), and unified `<select>` /
    `.row-model-sel` dropdown styling (`28px` height, SVG chevron, `data-theme`
    color tokens, mobile `12px` sizing) embedded by `src/lib.rs` and
    `src/tmux_ui/`, alongside canonical OKLCH design tokens
    (`assets/tokens.css`, served auth-exempt at `GET /tokens.css` and inlined
    into `/widget_frame` keeping strict `connect-src 'none'` CSP) with CSS
    cascade layers (`@layer kernel, tokens, base, components, widgets,
    overrides`), `light-dark()` semantic tokens & M3 container/scrim/outline
    roles, 7-tier `--imp-z-*` scale, `14px` base typography (`--imp-measure:
    68ch`), 5-tier tonal surface hierarchy
    (`--imp-surface-{canvas,low,base,high,highest}` calibrated for visible
    OKLCH tonal separation in both light and dark modes with crisp `#ffffff`
    primary cards in light mode, `--imp-hairline`,
    `--imp-state-{hover,press,selected}`, `--imp-ring-active`, borderless
    tonal widget surfaces, and edge-to-edge borderless pane shells (`main`
    `padding: 0`, `0px` pane borders/radii/shadows, `2px` `--imp-surface-canvas`
    split gutters & `.is-phone-stack` seams, borderless tonal `.pane-hdr` with
    `2px` multi-pane active top accent hairline, and active/inactive tonal
    pane differentiation), shared
    hover/focus/tap pane chrome reveal (`.imp-reveal-chrome` &
    `.pane.is-chrome-revealed`), smooth split collapse/expand motion with
    keyboard `inert` parity (`assets/pane_ux.ts`), full-height edge-to-bottom
    stages (`html, body, .app` `height: 100%; min-height: 100%` with opaque
    `var(--imp-surface-canvas, var(--bg))` on `html`/`.app`, `.app`
    `padding-bottom: 0` so `<main>`/`.pane` reach 100% of screen height without
    `100dvh` rounding gaps or transparent bottom black strips (`html, body`
    `overflow: hidden` + `.app` viewport-pinned `position: fixed; inset: 0;`),
    mirrored in `components/feedback_canvas.ts` `captureViewportPng()`,
    single-pane `is-single` without `.is-phone-stack` bottom padding,
    `.app > footer` hidden when `data-imp-conn="live"` without error and floated
    at `bottom: 8px` only during connect/reconnect/error, reclaimed
    `--imp-bottom-chrome-h: env(safe-area-inset-bottom, 0px)` on both
    non-Channel `.pane-body` and `.imp-feed-composer-dock` in
    `components/registry.ts` (replacing the legacy `38px` dock clearance)),
    unclipped mobile `<= 768px`
    single-row header controls (`+` new session, `←` back, `Views…` / store
    pickers, `>= 44px` mobile `<= 768px` & coarse-pointer touch targets,
    `<= 768px` / coarse `.w-shortcut-kbd` suppression, and `min-width` floors
    preventing 1-char select crushes), separated `select` vs
    `@supports (appearance: base-select)` `::picker(select)` `color-scheme`
    rules so Light-mode `<select>` and `.pane-split-select` never fall back to
    dark surfaces, unified Usage & Quota telemetry in `Models`
    (`widgets/models/obs_*.ts` via lazy `assets/models_widget.ts` bridge:
    high-level `Usage` column on desktop/mobile) and
    `Model Detail` (`widgets/models/obs_detail.ts`: aligned side-by-side
    `Mine` vs `All Users` columns, `Totals Over Time` + `By-Agent Over Time`
    metric/agent filters via `components/timeseries_chart.ts`, and
    `Quota Utilization` via `widgets/usage/quota_panel.ts`) retiring the
    standalone `Usage` window
    (`layouts/default.tmux` 6 windows), and footer Feedback FAB clearance
    (`--imp-fab-clearance` & `footerRectIfDocked` in
    `components/feedback_fab.ts`), plus `assets/tokens_runtime.ts` (exposing
    `IMP.{fmtNumber,fmtCompact,fmtPct,fmtDateTime,fmtRelTime,setTheme,getTheme,resolvedTheme,cycleTheme}`
    with `Intl.*` formatters, `localStorage['imp_theme']` persistence, paired
    light/dark `theme-color` meta sync, `W['theme-toggle']`, and live
    `widget.theme` `postMessage` synchronization into sandboxed `/widget_frame`
    iframes). On viewports `<= 768px`, `Channels` workspaces (`channels`,
    `channel-feed`, `thread`) switch to single-view navigational drill-down
    (`Channels ↔ Channel Feed ↔ Thread`) with in-pane and header Back
    navigation and a single-row horizontally-scrollable unified header; Channel
    View author headers, reply-preview authors, `@mention` chips/pills route to
    `agent-detail` (with `popup` fallback when no `Agents` window is open),
    while post body and reply-preview text taps drill into `thread` (preserving
    non-empty text selections).
-   `src/lib.rs`, `src/hot_reload.rs`: Config, `Ui::run_subcommand`,
    `Ui::wire` / `Ui::register_bundled_skills` / `UiBackend` child-process
    headless guard (`spawn_id`, `IMP_PARENT_AGENT_ID`, `IMP_SPAWN_DEPTH > 0`
    unless explicit `ui_port`), shared startup services (`AgentServices::init` +
    `init_ui_store` + `IMP_STORE_SOCKET` forwarding via
    `UiWireOpts::store_socket` / `ServerConfig::store_socket` + `diagnostics[]`
    in `/api/state`, `/api/config`), read-only state
    snapshot (`impromptu_store::agent_row_to_ui_json` surfacing
    `parent_agent_id` / `depth`), embedded assets, and unified `--hot-reload`
    watchers.
-   `src/server.rs`, `src/auth.rs`, `src/sse.rs`: `axum` server setup,
    bind/`Origin`/cookie auth middleware, SSE event & trajectory streams, and
    sandboxed `/widget_frame`.
-   `src/api.rs`, `src/api_feed.rs`, `src/api_feedback.rs`,
    `src/api_observatory.rs`,
    `src/api_skills.rs`, `src/api_tags.rs`, `src/api_ops.rs`: Core
    Store/node/agent JSON routes, cursor-paginated channel & thread history
    endpoint (`GET /api/feed`, using `impromptu_store::is_non_post_kind`),
    feedback submission, thin observatory projection & SWR cache (delegating
    usage ingestion, query AST, rollups, and usage aggregation to
    `impromptu_telemetry::{backfill,query,rollups,views}`), skill
    content/usage/override routes, tag apply/query/merge/similarity routes, and
    plugin widget/layout/lifecycle + upgrade handlers.
-   `src/upgrade.rs`: Generic `[upgrade]` adapter over
    `impromptu_services::auto_update` (`UpdateDetector` -> `Updater` ->
    `Autoreloader`), exposing `UpstreamUpdateChecker` and
    `PipelineUpdateChecker`.
-   `src/plugins.rs`, `src/plugin_graph.rs`, `src/standalone_assets.rs`:
    Direct `impromptu_core::plugin::PluginHost` integration
    (`UiDesiredPluginSource`, `UiPluginEmitSink`, `UiPluginBridge`),
    `plugin.toml` + `layouts/*.tmux` discovery, enriched manifest/contract
    graph & disable-impact analysis (`build_enriched_plugins_and_graph`,
    preserving built-in grants via `load_spec_from_path_with_default_grant`,
    `config_disabled` parity, `consumes` + `core::*` topology,
    `sync_plugin_skills_to_store`, `UiPluginBridge::invalidate_schemas`,
    widget `etag` cache busting, and `sse_mux` `SharedWorker` watchdog
    fallback),
    standalone `[panes].paths` and `[windows].paths` discovery plus automatic
    user-local `<config_dir>/ui/{widgets,components,layouts}` discovery
    (explicit config entries take precedence; `ui_construct` `stage="live"`
    atomically saves verified `ViewSpec` files to
    `<config_dir>/ui/widgets/<id>.view.json`) delegated to
    `impromptu_core::config::assets` (`parse_pane_decl_file`,
    `dedup_pane_decls`, `is_pane_*`, `is_window_asset_file`) with
    `fold_lex_path` + `canonical_root_check` confinement, and plugin Store RPCs.
-   `tests/` (`:ui_test` / `:store_ui_test`, `:impromptu_ui_test`,
    `:models_widget_test`, `:model_detail_widget_test`,
    `:models_reconciliation_cdp_test`, `:agent_manager_test`,
    `:settings_widget_test`, `:components_wave1c_test`, `:wave1b_ui_test`,
    `:sdk_esm_test`, `:full_ui_cdp_sweep_test`, `:ui_unit_test`): `common.rs`
    (minimal Store/UI server and fail-closed `IMP_REQUIRE_CDP=1` Chrome CDP
    helpers shared across all integration test crates),
    `full_ui_cdp_sweep_test.rs` (end-to-end headless Chrome CDP sweep across
    all UI surfaces, Dark/Light themes, and desktop/mobile viewports),
    `store_ui_test.rs` (wrapping `common.rs` with `ui_test`-scoped `SseConn` and
    HTML/JSON assertions), `feedback_test.rs`, `feedback_modal_test.rs`,
    `feedback_pane_test.rs`, `mobile_topbar_forehead_test.rs`,
    `routes_test.rs`, `select_styles_test.rs`,
    `channels_mobile_test.rs`, `components_wave1c_test.rs`, `wave1b_ui_test.rs`,
    `impromptu_ui_test.rs` (crate root for `:impromptu_ui_test`, split across
    `impromptu_ui_common.rs`, `project_work_cdp_test.rs`,
    `tmux_ui_smoke_test.rs`, `tmux_ui_hooks_test.rs`,
    `tmux_ui_cdp_nav_test.rs`, `tmux_ui_cdp_drag_layout_test.rs`,
    `tmux_ui_cdp_touch_stack_test.rs`, and
    `tmux_ui_cdp_collapse_settings_test.rs`), plus hot-reload unit tests in
    `src/hot_reload.rs`.

-   `ui/src/trace_rpc.rs`, `ui/src/services.rs`, `ui/src/multistore.rs`,
    `ui/src/config.rs`, `ui/src/models_widget.rs`,
    `ui/assets/models_widget.ts`, `ui/widgets/models/obs_*.ts`:
    `PluginHost::call_rpc` trace queries (with `(store_path, max_rows,
    TraceFilesStamp)` snapshot caching in `trace_rpc.rs`), `AgentServices`
    (`RpcStoreOpener` store-first initialization), `MountedStore`
    (`open_another` multiplexing), `[store]`/`[store.<plugin>]` schema
    validation, and bundled `agent`/`models` widgets (with omnibar `provider:`
    / `by:provider` filtering and multi-lane `<provider>:<lane>` (including
    composite `<laneA>+<laneB>`) sparklines, `low`/`exhausted` status tones &
    filtering,
    and collapsible `Status & Endpoints` drawers with copyable URLs + config
    provenance links across `widgets/models/obs_{data,query,explorer,advisor}.ts`,
    `widgets/models/obs_detail.ts` (integrated `Quota Utilization` `% Used`
    chart, scope toggle, agent-to-bucket mapping, and clickable monitoring /
    config / endpoint / local `source_links`), shared
    `components/timeseries_chart.ts` (`<imp-timeseries-chart>`) +
    `widgets/usage/quota_panel.ts` (`renderQuotaUtilizationPanel`,
    `renderMultiSeriesSvg`, `resolveAgentBuckets`, `buildQuotaBucketViews`,
    `renderSourceLinks`), `impromptu_telemetry::rollups`
    (`build_slot_and_endpoint_rollups_with_buckets`, disjoint 429/5xx split,
    `errors_429_tracked`, `surface_totals`, and `source_links` propagation
    onto `slot_rollups` / `endpoint_rollups` / `mine_usage_summary`), and
    `api_observatory.rs` (sharing
    `impromptu_store::compute_burn_pct_per_hr_1h`), zero direct deps on
    `impromptu`, `impromptu_models`, or `impromptu_tape`).
