# UI Server, `plugin_graph` Contracts, Lightbulb UI & CDP Reference

Progressive-disclosure reference for `ui/src/`, `ui/core/`, `ui/widgets/*`,
frozen `ui/tmux/`, plugin dependency-web and contract checks, entity
`core::Plugin` group toggles, Lightbulb `idea` triage, and frontend build/CDP
verification.
Pair with [`../../developing-impromptu-ui/SKILL.md`](../../developing-impromptu-ui/SKILL.md)
and [`../../developing-impromptu-ui/references/feature-map.md`](../../developing-impromptu-ui/references/feature-map.md)
for the 5-module `@imp/*` SDK, component catalog, tokens, layouts, presets, and
`ui/skills/`. Code is the source of truth; every section is tagged
**`[Live at HEAD]`**, **`[In-Flight]`**, or **`[Queued Target]`** and must be
updated in the same change when contracts move.

--------------------------------------------------------------------------------

## 1. UI Stack Boundaries (`ui/tmux/`, `ui/src/`, `ui/core/`, `ui/widgets/*`) `[Live at HEAD]`

-   **Frozen layout kernel (`ui/tmux/`, `impromptu_tmux`)**: Protected root
    (`ui/tmux/src/ <= 1,500` LOC, `ui/tmux/assets/index.html <= 450` lines) with
    zero workspace, Store, SQLite, or PTY dependencies and private
    `TmuxEngine.state` mutated strictly through `TmuxCmd` verbs.
-   **Rust HTTP + SSE host (`ui/src/`, `impromptu_ui`)**: Loopback-first `axum`
    server with zero `rusqlite` dependency and zero `ui -> impromptu` coupling:
    -   Core routing & streaming: `ui/src/{server,api,sse,rpc,auth,config,services,multistore,tmux_ui}.rs`.
    -   Domain & ops endpoints: `ui/src/{api_ops,api_config,api_inspect,api_friction,api_feed,api_threads,api_inbox,api_tags,api_artifacts,api_blobs,api_feedback,api_observatory,api_onboarding,api_presence,api_skills,api_windows}.rs`
        (`ui/src/api_inspect.rs` invokes scratch simulation strictly through
        `Store::simulate_scratch*`).
    -   Plugin registry, graph, widgets & runtime assets:
        `ui/src/{plugins,plugin_graph,trace_rpc,ui_construct,standalone_assets,hot_reload,upgrade}.rs`.
-   **5-module `@imp/*` ES2022 SDK, runtime core & isolated 1P widgets
    (`ui/sdk/`, `ui/components/`, `ui/core/`, `ui/widgets/*`,
    `plugins/*/assets/`)**:
    -   Runtime/shell substrate under `ui/core/` (`doors.ts`, `store_client.ts`,
        `view_spec.ts`, `workspace/`, `selection_bus/`, `sse_mux/`) and 1P pane
        widgets under `ui/widgets/` (`agents`, `aux`, `bar`, `branches`,
        `channels`, `construction`, `feedback`, `friction`, `impromptu`,
        `inbox`, `models`, `onboarding`, `palette`, `pet`, `plugin_graph`,
        `projects`, `settings`) compose `@imp/{components,motion,store,doors}`
        and `ui/assets/tokens.css` (`ui/sdk/widget_sdk.d.ts`).
    -   Zero cross-widget imports between `ui/widgets/<a/>` and
        `ui/widgets/<b/>`, zero `window.__IMP_*` globals in components/widgets,
        zero `: any`, zero raw `#hex` outside token files, zero `!important`,
        and zero hand-authored `.js` (only `tsc`-generated `dist/*.js`).
    -   **Graceful disablement (`ui/src/plugins.rs`, `ui/widgets/*`)**: When
        any optional plugin, `[[groups]]` entry, or widget is disabled or
        omitted, hide its controls/tabs/palette commands or render a clean empty
        state with zero `404`/`500` console errors or broken
        `ui/layouts/*.tmux` panes.

--------------------------------------------------------------------------------

## 2. `plugin_graph` Dependency Web, Contract Checks & Group Toggles

### Manifest Dependency Web & Disable-Impact Analysis `[Live at HEAD]`

-   **Backend contract & graph builder**:
    `check_plugin_contracts_with_producers` (`host/src/plugin/discovery/mod.rs`,
    `ContractCheckReport`) validates cross-plugin event and table contracts,
    while `build_enriched_plugins_and_graph` (`ui/src/plugin_graph.rs`) joins
    discovered `PluginSpec`s (`plugin.toml` `[[tools]]`, `[[callbacks]]`,
    `[[tables]]`, `[[widgets]]`, `[[layouts]]`, `[[models]]`, `skills`,
    `[capabilities]`, `[[groups]]`) with Store `"plugins"` `PluginRecord` rows
    (`plugins/store/src/plugin_bridge.rs`) into `PluginGraphPayload`
    (`PluginDetails`, `PluginImpact`, `GraphNode`, `GraphEdge`, `GraphStats`).
-   **HTTP endpoints (`ui/src/api.rs`, `ui/src/api_ops.rs`)**:
    `GET /api/plugins`, `POST /api/plugins` (add),
    `POST /api/plugins/{name}/toggle`, `POST /api/plugins/{name}/restart`,
    `DELETE /api/plugins/{name}`, and sandboxed plugin widget routes under
    `/api/plugins/widgets/{plugin}/{kind}/{tables,store,action}`.
-   **Frontend surfaces**: `ui/widgets/plugin_graph/{index,inspector,layout,styles,types}.ts`
    renders the interactive SVG dependency graph, neighbor highlighting, and
    detail/impact inspector; `ui/widgets/settings/{plugins_tab,graph_tab,inspector_tab,inspector_scratch}.ts`
    embeds plugin management, graph inspection, and scratch dry-runs inside
    Settings.

### Unified `ContractGraph` & Atomic/Cascade `Plugin` Group Toggles `[In-Flight]`

Extends dependency checking and toggling from bundle-level `plugin.toml` to
every Agent-scope and Store-scope `core::Plugin` group and `core::Func`:

-   **Single `ContractGraph` (`[planned: host/src/plugin/contracts.rs]`)**:
    Unifies live in-proc `Context` metadata (`ctx.installed_plugins()` +
    `Func.meta` stamped by `impromptu_host::annotate_contract`: `on`, `emits`,
    `state_keys.{reads,writes}`, `requires`) with multi-group `plugin.toml`
    (`[[groups]]` `PluginGroupDecl`: `scope`, `kind`, `default_enabled`,
    `pinned`, `requires`, `on`, `emits`, `lifecycle_emits`, `state_reads`,
    `state_writes`, `tools`, `config_schema`). Partitions nodes by
    `EntityScope::{Agent, Store}`, connects scopes via explicit
    `CrossScopeRelay` edges (`Store` `wake.deliver` -> `Agent` `store.event`;
    `Agent` `spawn.before` -> `Store` `store.commit.before`), and replaces
    duplicate producer allowlists with canonical `KERNEL_EVENT_TOPICS`.
-   **Six deterministic checks** (preventing dangling rules and incomplete
    sets; default OSS solo, OSS swarm, and downstream configs must pass
    `--strict` with 0 errors and 0 warnings):
    1.  `duplicate_owner` (`Error`): duplicate tool, table, or emit scheme in
        the same scope.
    2.  `missing_requires` (`Error`): required `Plugin` or `<scheme>://` missing
        or disabled.
    3.  `dangling_on` (`Warning`; `Error` under `--strict`): `Func.on` pattern
        with no active producer (consumer callbacks never count as producers).
    4.  `orphan_emit` (`Warning`; `Error` under `--strict`): domain `emits`
        topic with no active consumer (distinct from observational
        `lifecycle_emits`).
    5.  `dangling_state_key` / `orphan_state_key` / `incomplete_state_pair`
        (`Warning`; `Error` under `--strict`): non-graph `state_keys` read with
        no writer, written with no reader, or split across half-disabled groups.
    6.  `simulate_group_toggle(scope, group, enabled) -> ToggleImpact`: computes
        broken edges and the minimal fixed-point `connected_group` required to
        keep contracts whole.
-   **Atomic group toggle & config HTTP API (`ui/src/api_ops.rs`,
    `ui/src/plugin_graph.rs`)**:
    -   `GET /api/plugins?scope=all|agent|store` filters graph and details by
        entity scope.
    -   `POST /api/plugins/{name}/toggle` (`{ enabled, scope?, dry_run?,
        cascade?, force? }`) replaces blanket built-in rejection with
        `pinned`-only `403 Forbidden`, returns
        `409 Conflict { impact, connected_group }` on an unforced incomplete
        disable, and on `cascade: true` applies a single atomic
        `ProtectedWrites`-guarded `Store::commit` plus zero-restart
        `config/reload` on `PluginHost` and `StoreHooks` (with optional
        `config.toml` sync).
    -   `PATCH /api/plugins/{name}/config` validates parameter updates against
        the group's `config_schema`
        (`impromptu_host::rpc::validate_json_schema`) under authenticated
        `human:*` authorization and hot-reloads in place.
-   **Graph & inspector UI (`ui/widgets/plugin_graph/`,
    `ui/widgets/settings/`)**: Adds `All | Agent | Store` scope tabs,
    `All | Capabilities | Policies | Issues` filters, expandable
    `plugin -> func` group nodes, typed `event` / `state_key` / `requires` /
    `relay` edges with warning/error badges, `@imp/doors` confirmation for `409`
    cascade disables, and a `config_schema`-driven parameter editor.

--------------------------------------------------------------------------------

## 3. Lightbulb Idea Lifecycle & Actor Surfaces `[Live at HEAD]`

-   **Lightbulb HTTP API (`ui/src/api_friction.rs`)**:
    -   `GET /api/friction` merges silent `idea` `Node`s (`id = "idea_<key>"`,
        `tags = ["idea", "status:open" | "status:promoted" |
        "status:dismissed", "scope:<scope>"]`) committed by Agent-scope
        `Lightbulb` (`plugins/tape/src/lightbulb.rs`, capped by Store-scope
        `AttentionCap`) with async OOP `tape/diagnose_friction` insights
        (degrading cleanly to an empty report when `tape` is disabled; zero
        separate dismissal table).
    -   `POST /api/friction/dismiss` transitions an `idea` `Node` between
        `status:dismissed` and `status:open` and writes/removes a
        `dismissed_by` `Edge`.
    -   `POST /api/friction/crystallize` promotes an `idea` `Node` to a
        `decision` `Node` (`status:promoted` + `promoted_to` `Edge`), freeing
        its open `AttentionCap` slot.
-   **Lightbulb & Actor panes (`ui/widgets/friction/`, `ui/widgets/agents/`,
    `ui/widgets/channels/`, `ui/widgets/inbox/`)**:
    `ui/widgets/friction/{index,friction_pane,styles,types}.ts` renders the
    store-scoped idea triage surface (dismiss, reopen, promote/crystallize)
    using `@imp/components` and `@imp/motion`; actor/conversation views project
    symmetric `human:*` and `agent:*` Actor `Node`s and gate destructive or
    policy actions through `@imp/doors` (`TwoWay` undo, `OneWay` `ConfirmGate`,
    `clampTaintedManifest`).

--------------------------------------------------------------------------------

## 4. Queued UI Boundaries `[Queued Target]`

-   **`ui://` `EmitRouter` scheme**: Registered directly on `core::EmitRouter`
    in `ui/` (`register_ui_emit_handler` / `ui_emit_func`), routing plain
    `ui://<surface-or-human>` endpoint URIs (`references/swarm.md` §7).
-   **UI-owned widget/layout table schemas**: Own `oop_widgets` and
    `oop_layouts` table definitions between `plugins/services/` and `ui/` as
    `plugins/store/` drops UI-specific schemas and helpers
    (`references/store.md` §6).

--------------------------------------------------------------------------------

## 5. Frontend Build & Fail-Closed Chrome CDP Verification `[Live at HEAD]`

1.  **Compile TypeScript & sync inventories**:
    ```bash
    ./ui/scripts/build_frontend.sh          # compile ui/ & plugins/*/assets/ .ts -> dist/*.js
    ./ui/scripts/build_frontend.sh --check  # verify dist/*.js matches sources (zero drift)
    ./verifiers/doctor.sh --strict       # #10a-#10h UI/CSP/token/CDP + #11h-#11i skill sync
    ```
    Keep `ui/sdk/widget_sdk.d.ts`, `ui/skills/` (`ui/src/api_skills.rs`), and
    `skills/developing-impromptu-ui/references/feature-map.md` in lockstep with
    any added/removed component, layout, preset, widget kind, or feature slice.
2.  **Run fail-closed headless Chrome CDP tests**:
    ```bash
    ./verifiers/test.sh --ui             # feature-scoped CDP suites (IMP_REQUIRE_CDP=1)
    ./verifiers/test.sh --full-ui        # full_ui_cdp_sweep_test + all impromptu_ui CDP targets
    ```
    Never mock or skip CDP assertions; for UI and plugin/group toggle changes,
    verify both enabled and disabled paths, desktop and narrow mobile viewports,
    and `light` and `dark` themes (`ui/tests/plugin_disable_modularity_test.rs`,
    `ui/tests/full_ui_cdp_sweep_test.rs`).
