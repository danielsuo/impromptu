# UI Server, `plugin_graph` Contracts, Lightbulb UI & CDP Reference

Progressive-disclosure reference for `clients/web/src/`, `clients/web/theme/`, `clients/web/core/`,
`clients/web/components/`, `packages/*/ui/`, plugin dependency-web and contract checks,
entity `core::Plugin` group toggles, Lightbulb `idea` triage, and frontend
build/CDP verification. Pair with [`ui-architecture.md`](ui-architecture.md) and
[`ui-feature-map.md`](ui-feature-map.md) for the 3-folder
`@imp/{theme,core,components}` ES2022 stack, component catalog, tokens,
`packages/*/ui/`, and `clients/web/skills/`. Code is the source of truth; every section is
tagged **`[Live at HEAD]`**, **`[In-Flight]`**, or **`[Queued Target]`** and
must be updated in the same change when contracts move.

--------------------------------------------------------------------------------

## 1. UI Stack Boundaries (`clients/web/src/`, `clients/web/theme/`, `clients/web/core/`, `clients/web/components/`, `packages/*/ui/`) `[Live at HEAD]`

-   **Rust HTTP + SSE host (`clients/web/src/`, `impromptu_ui`)**: Loopback-first `axum`
    server with zero `rusqlite` dependency and zero `ui -> impromptu` coupling:
    -   Core routing & streaming:
        `clients/web/src/{server,api,sse,rpc,auth,config,services,multistore}.rs`.
    -   Domain & ops endpoints:
        `clients/web/src/{api_ops,api_config,api_feed,api_threads,api_inbox,api_blobs,api_feedback,api_observatory,api_presence,api_skills,api_ui_drive}.rs`.
    -   Plugin registry, graph, frame & runtime assets:
        `clients/web/src/{plugins,plugin_graph,frame,trace_rpc,ui_construct,standalone_assets,hot_reload,upgrade,asset_pack,mvp_pages,mvp_blocks,api_settings,shortcuts}.rs`
        (sharing the strict `[[ui.pages]]` manifest parser in
        `packages/services/src/contracts/arch_pages.rs`).
-   **Built-in canonical Workbench plugin (`packages/workbench/`, `Workbench`)
    `[Live at HEAD]`**: Mounted as the sole canonical shell at `/` (with
    `/guardrails` redirecting to `/?view=guardrails` and stale `?layout=mvp`
    bookmarks stripped via `replaceState`) under strict per-request 128-bit
    nonced CSP, `@imp/*` importmap, authenticated immutable
    `/plugin-assets/<plugin>/<sha16>/ui/*` bundles, and inline
    `#imp-mvp-plugins` + `GET /api/mvp/plugins` declarative `[[ui.pages]]` /
    `[[ui.blocks]]` discovery (`registerWidgets` / `registerWorkbenchPlugin` /
    `registerPage`, zero cross-plugin imports; `specs/workbench.md` §7). Ships
    `packages/workbench/ui/layouts/default.layout.json` (owning only shell chrome
    and the fallback `settings` pane), passive `workbench.topbar`, unified
    `workbench.rail` + `workbench.bottombar` (shell-owned `back`, `feedback`,
    `settings`, plus dynamic `[[ui.pages]]` nav slots; collapsible vertical rail
    at `>= 600 px`, expanded by default at `>= 1024 px`, icon-only safe-area
    bottom grid at `< 600 px` with VK hide), context-targeted
    `workbench.omnibox` with per-target drafts & FIFO outbox (command-only when
    no plugin supplies a `composer`), silent secret-masked `workbench.feedback`
    with lazy `<imp-canvas-annotator>`, rolled-up sparse `workbench.settings`
    over `GET/PATCH /api/settings` and `GET /api/settings/raw`, and the strict
    three-shortcut default keymap (`Mod+Shift+f`, `Mod+Shift+p`, `Mod+p`) with
    live `[ui.shortcuts].bindings` reload. First-party Ring 1 plugins may mount
    `mode = "module"` pages; Ring 2 OOP/asset plugins require
    `allow = ["widgets"]` and mount sandboxed `mode = "frame"` pages via
    `<imp-frame>`. Enforced by G8 (`ui_manifest_drift = 0`) and
    `tools/verify/doctor.sh` (`workbench-page-isolation`).
-   **3-folder `@imp/*` ES2022 stack & isolated plugin UIs (`clients/web/theme/`,
    `clients/web/core/`, `clients/web/components/`, `packages/*/ui/`)**:
    -   Strict DAG: `clients/web/theme/` (`@imp/theme`) -> `clients/web/core/` (`@imp/core`,
        `clients/web/core/transports/*`, `clients/web/core/webmcp/*`) -> `clients/web/components/`
        (`@imp/components`) -> `packages/*/ui/` (`workbench`, `swarm`, `tasks`,
        `flywheel`, `models`, `diff`, `views`, `agents`, `speech2text`).
    -   Zero cross-plugin imports between `plugins/<a/>/ui/` and
        `plugins/<b/>/ui/`, zero `window.__IMP_*` globals in pure
        theme/components, zero `: any`, zero raw `#hex` outside token files,
        zero `!important`, and zero hand-authored `.js` (only `tsc`-generated
        `dist/*.js`).
    -   **Graceful disablement (`clients/web/src/static_host/plugin_assets.rs`,
        `packages/*/ui/`)**: When any optional plugin, `[[groups]]` entry, or
        view is disabled or omitted,
        hide its controls/tabs/palette commands or render a clean empty state
        with zero `404`/`500` console errors.
    -   **Instant (`0 ms`) optimistic actions & toast contract**
        (`clients/web/skills/design-ui/references/interactions-and-motion.md` §2,
        `specs/visual-style.md` §5.4):
        -   *Reversible (`two-way`)*: Apply visually on the click frame (`0 ms`)
            via non-destructive, per-item token-keyed, generation-fenced
            overlays (never mutate/bump cached `version` in L1/IDB before `200`,
            never use one global busy lock, preserve sibling DOM via
            `preserveDom`, hand focus to the adjacent item on list removal, and
            dedupe double-taps single-flight). Cue one working `<imp-toast>` via
            `createWorkingToasts` (`@imp/components/toast`, `tone: 'info'`,
            `durationMs: 0`, passing `description` for secondary copy rather
            than both `title` and `message`) and morph it in place on settle
            (`ok`/`neutral` + `Undo` where applicable; `(queued)` for
            outbox-backed offline writes). On `400`/`403`/`5xx`/network failure,
            drop the overlay to restore from the latest server base (keeping
            newer SSE updates and drafts intact) and morph to `danger` (+
            `Retry` when retryable); on `409`, restore, morph to `warn`, and
            re-sync; on `404`, keep hidden and reload; on `401`, scope switch,
            or unmount, clear overlays and dismiss persistent working toasts.
        -   *Irreversible (`one-way`) & server-computed*: Gate `one-way` actions
            upfront with `<imp-confirm-gate>`, shift immediately on confirm to
            an explicit in-progress/dismissed state + working feedback, never
            fake completion, and fail closed offline (`E_OFFLINE_ONE_WAY`).
            Server-computed or secret-gated actions show immediate `0 ms`
            busy/working feedback without faking completion.
    -   **High-density UI & vertical-budget contract**
        (`specs/visual-style.md` §4.2,
        `clients/web/skills/design-ui/references/layout-and-craft.md` §2,
        `clients/web/skills/design-ui/references/components/`):
        -   *Rows, chrome & badges*: Repeating list/suite/table rows stay 1 line
            (`<= 40px`) on desktop (`1440x900`) and max 2 lines (`<= 56px`) on
            mobile (`375x812`/`443x862`) with details on demand (inline
            disclosure, `<imp-drawer>`, or `<imp-sheet>`; never 3–4 stacked
            metadata rows, kickers/eyebrows, or nested cards). Single-row pinned
            top/section/drawer chrome leaves `>= 65%` mobile and `>= 75%`
            desktop height for primary content; read-only badges/chips stay
            `20-24px` (`<= 24px`); passing/idle/secondary sections collapse by
            default; skeleton/reserve heights match row heights (`CLS <= 0.01`).
        -   *Touch, a11y & scaling*: Meet `>= 44x44px` coarse-pointer hit
            targets via whole-row tap, `::after` hit-slop, or
            `forced-colors: none`-gated transparent-border
            `background-clip: padding-box` (never inflated visual row padding or
            unconditional desktop `--imp-touch-min` on rows; zero overlapping
            sibling hit boxes, unclipped `:focus-visible`). Preserve `>= 11px`
            (`--imp-fs-2xs`), WCAG AA contrast, `0px` horizontal overflow, and
            proportional scaling with numeric `--imp-density`
            (`DENSITY_PRESETS` in `clients/web/theme/theme.ts`: `0.85`/`1`/`1.15`,
            clamped `0.8..1.25`; never `[data-density]` CSS selectors) and
            `--imp-text-scale` (`0.85..2.0`).
        -   *Executable gates*: `tools/verify/doctor.sh` (`#10d-density`,
            `--ui-only`), `clients/web/skills/construct-view/scripts/validate_view.py`,
            `clients/web/tests/density_audit.ts` (+ `clients/web/tests/density_audit.test.ts`),
            and `packages/workbench/ui/tests/layout_density_cdp.test.ts`
            (`IMP_REQUIRE_CDP=1`).
    -   **UI Interaction Completeness contract**
        (`clients/web/skills/design-ui/references/interactions-and-motion.md` §3,
        blocking `P1` in
        `skills/review/SKILL.md` §2.8.1):
        -   *(a) Symmetric open/close & dismiss*: 2nd tap/click on a trigger
            (including an inner `<imp-icon>`) closes and 3rd reopens; sibling
            triggers switch in 1 tap, or dismiss on 1st outside tap and open on
            2nd for click-swallowing `<imp-menu>` (1-step programmatic/keyboard
            retarget). Close via outside/scrim tap, `Escape`, `×`/Cancel, mobile
            swipe/Back, `Tab`, and item select; sync `aria-expanded` after
            open/close, restore focus, and leave `0` stuck `inert`,
            `pointer-events: none`, scroll-lock, or scrims. Imperative
            `<imp-menu>`/`<imp-popover>` `.show(anchor)` callers set
            `trigger="manual"` with `.toggle()` or an `.open` + hide/close
            guard.
        -   *(b) Modality parity*: Mouse (hover/right-click), coarse touch at
            `375x812`/`443x862` (`>= 44px` hit boxes), keyboard (`Enter`/
            `Space`, arrows, `Escape`, `Tab`, IME/modifier safety; bind
            `<imp-button>` triggers to `imp-action`, not `click` alone), and
            drag+keyboard parity.
        -   *(c) Action lifecycle*: `0 ms` optimistic row/count update + working
            toast + dedup, `Undo`/`<imp-confirm-gate>`, offline/error/`409`
            rollback + draft safety, SSE `preserveDom`, all 5 states
            (loading/empty/error/offline/ready), and cleanup on delete.
        -   *(d) Navigation & context*: URL deep-link/reload/Back, layered
            `Escape` filter/detail unwind, omnibox, LTR/RTL, themes, and
            density/text scaling.
        -   *Executable gates*: `tools/verify/doctor.sh`
            (`ui-interaction-contract`, hard-fail in full and `--ui-only`),
            `clients/web/tests/interaction_roundtrip.ts` (+
            `clients/web/tests/interaction_roundtrip.test.ts`,
            `clients/web/tests/interaction_roundtrip_cdp.test.ts`), and
            `packages/workbench/ui/tests/ui_consistency_all_views_cdp.test.ts`
            (`IMP_REQUIRE_CDP=1`).

--------------------------------------------------------------------------------

## 2. `plugin_graph` Dependency Web, Contract Checks & Group Toggles

### Manifest Dependency Web & Disable-Impact Analysis `[Live at HEAD]`

-   **Backend contract & graph builder**:
    `check_plugin_contracts_with_producers` (`core/src/plugin/discovery.rs`,
    `ContractCheckReport`) validates cross-plugin event and table contracts,
    while `build_enriched_plugins_and_graph` (`packages/services/src/contracts/`)
    joins discovered `PluginSpec`s (`plugin.toml` `[[tools]]`, `[[callbacks]]`,
    `[[tables]]`, `[[widgets]]`, `[[layouts]]`, `[[models]]`, `skills`,
    `[capabilities]`, `[[groups]]`) with Store `"plugins"` `PluginRecord` rows
    (`packages/store/src/plugin_bridge.rs`) into `PluginGraphPayload`
    (`PluginDetails`, `PluginImpact`, `GraphNode`, `GraphEdge`, `GraphStats`).
-   **HTTP endpoints (`packages/store_http/src/server.rs`)**:
    `GET /api/plugins`, `POST /api/plugins` (add),
    `POST /api/plugins/{name}/toggle`, `POST /api/plugins/{name}/restart`,
    `DELETE /api/plugins/{name}`, and sandboxed plugin widget routes under
    `/api/plugins/widgets/{plugin}/{kind}/{tables,store,action}`.
-   **Frontend surfaces**: `packages/swarm/ui/graph.ts` renders the interactive
    SVG dependency graph, and `packages/workbench/ui/settings.ts` renders
    rolled-up core and plugin configuration over `GET/PATCH /api/settings`.

### Unified `ContractGraph` & Atomic/Cascade `Plugin` Group Toggles `[In-Flight]`

Extends dependency checking and toggling from bundle-level `plugin.toml` to
every Agent-scope and Store-scope `core::Plugin` group and `core::Func`:

-   **Single `ContractGraph` (`packages/services/src/contracts/`)**: Unifies live
    in-proc `Context` metadata (`ctx.installed_plugins()` + `Func.meta` stamped
    by `impromptu_core::annotate_contract`: `on`, `emits`,
    `state_keys.{reads,writes}`, `requires`) with multi-group `plugin.toml`
    (`[[groups]]` `PluginGroupDecl`: `scope`, `kind`, `default_enabled`,
    `pinned`, `requires`, `on`, `emits`, `lifecycle_emits`, `state_reads`,
    `state_writes`, `tools`, `config_schema`). Partitions nodes by
    `EntityScope::{Agent, Store}`, connects scopes via explicit
    `CrossScopeRelay` edges (`Store` `wake.deliver` -> `Agent` `store.event`;
    `Agent` `spawn.before` -> `Store` `store.commit.before`), and replaces
    duplicate producer allowlists with canonical `KERNEL_EVENT_TOPICS`.
-   **Six deterministic checks** (preventing dangling rules and incomplete sets;
    default OSS solo, OSS swarm, and downstream configs must pass `--strict`
    with 0 errors and 0 warnings):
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
-   **Atomic group toggle & config HTTP API (`packages/store_http/src/server.rs`,
    `packages/services/src/contracts/`)**:
    -   `GET /api/plugins?scope=all|agent|store` filters graph and details by
        entity scope.
    -   `POST /api/plugins/{name}/toggle`
        (`{ enabled, scope?, dry_run?, cascade?, force? }`) replaces blanket
        built-in rejection with `pinned`-only `403 Forbidden`, returns
        `409 Conflict { impact, connected_group }` on an unforced incomplete
        disable, and on `cascade: true` applies a single atomic
        `ProtectedWrites`-guarded `Store::commit` plus zero-restart
        `config/reload` on `PluginHost` and `StoreHooks` (with optional
        `config.toml` sync).
    -   `PATCH /api/plugins/{name}/config` validates parameter updates against
        the group's `config_schema`
        (`impromptu_core::rpc::validate_json_schema`) under authenticated
        `human:*` authorization and hot-reloads in place.
-   **Graph & inspector UI (`packages/swarm/ui/graph.ts`,
    `packages/workbench/ui/settings.ts`)**: Renders `All | Agent | Store` scope
    tabs, `All | Capabilities | Policies | Issues` filters, expandable
    `plugin -> func` group nodes, typed `event` / `state_key` / `requires` /
    `relay` edges with warning/error badges, `@imp/core` confirmation for `409`
    cascade disables, and a `config_schema`-driven parameter editor.

--------------------------------------------------------------------------------

## 3. Lightbulb Idea Lifecycle & Actor Surfaces `[Live at HEAD]`

-   **Lightbulb `idea` Store nodes (via `/api/read` & `/api/commit`)**:
    -   Agent-scope `Lightbulb` (`packages/insights/src/lightbulb.rs`, capped by
        Store `AttentionCap`) commits silent `idea` `Node`s
        (`id = "idea_<key>"`, `tags = ["idea", "status:open" | "status:promoted"
        | "status:dismissed", "scope:<scope>"]`), alongside async OOP
        `insights/diagnose_friction` (zero separate dismissal table; legacy
        `/api/friction*` routes are retired).
    -   Dismissal transitions an `idea` `Node` between `status:dismissed` and
        `status:open`, and promotion commits a `decision` `Node`
        (`status:promoted` + `promoted_to` `Edge`), freeing its open
        `AttentionCap` slot.
-   **Lightbulb & Actor panes (`packages/swarm/ui/`, `packages/workbench/ui/`)**:
    Renders store-scoped idea/triage, actor/conversation (`human:*` and
    `agent:*` Actor `Node`s), and omnibox/feedback surfaces using `@imp/core`
    and `@imp/components`, gating destructive or policy actions through
    `confirmGate` and `clampTaintedManifest`.

--------------------------------------------------------------------------------

## 4. Queued UI Boundaries `[Queued Target]`

-   **`ui://` `EmitRouter` scheme**: Registered directly on `core::EmitRouter`
    in `clients/web/` (`register_ui_emit_handler` / `ui_emit_func`), routing plain
    `ui://<surface-or-human>` endpoint URIs (`references/swarm.md` §7).
-   **UI-owned widget/layout table schemas**: Own `oop_widgets` and
    `oop_layouts` table definitions between `packages/services/` and `clients/web/` as
    `packages/store/` drops UI-specific schemas and helpers
    (`references/store.md` §6).

--------------------------------------------------------------------------------

## 5. Frontend Build & Fail-Closed Chrome CDP Verification `[Live at HEAD]`

1.  **Compile TypeScript & sync inventories**:

    ```bash
    ./clients/web/scripts/build_frontend.sh          # compile ui/ & packages/*/ui/ .ts -> dist/*.js
    ./clients/web/scripts/build_frontend.sh --check  # verify dist/*.js matches sources (zero drift)
    ./tools/verify/doctor.sh --strict          # #10a-#10h UI/CSP/token/CDP + #11h-#11i skill sync
    ```

    Keep `clients/web/src/widget_sandbox.d.ts`, `clients/web/skills/`
    (`clients/web/src/bundled_skills.rs`), and
    `packages/flywheel/skills/flywheel/references/ui-feature-map.md` in
    lockstep with any added/removed component, plugin UI module, or feature
    slice.
2.  **Run fail-closed headless Chrome CDP tests**:

    ```bash
    ./tools/verify/test.sh --ui             # feature-scoped CDP suites (IMP_REQUIRE_CDP=1)
    ./tools/verify/test.sh --full-ui        # ui_cdp_{core,feedback,layout}_test + all impromptu_ui CDP targets
    ```

    Never mock or skip CDP assertions; for UI and plugin/group toggle changes,
    verify both enabled and disabled paths, desktop and narrow mobile viewports,
    and `light` and `dark` themes (`clients/web/tests/plugin_disable_modularity_test.rs`,
    `clients/web/tests/ui_cdp_core_test.rs`).
3.  **Write-protected deterministic UI invariant suite**:

    -   `clients/web/tests/invariants.test.ts` (`<1s`, zero LLM) dynamically scans
        `clients/web/**` and `packages/*/ui/**` (plus built `dist/` outputs) and runs
        unconditionally alongside
        `tools/verify/doctor.sh --ui-only --skip-build-fe --strict` on every
        diff
        touching `clients/web/**` or `packages/*/ui/**` (including plugin-only CSS/TS and
        mixed Rust+UI diffs) in `tools/verify/pre_push_audit.sh`,
        `tools/verify/test.sh`, and stage checks.
    -   `clients/web/tests/invariants_cdp.test.ts` runs targeted `[INV-*]`
        headless-Chrome CDP subtests (`--enable-features=ElasticOverscroll`) via
        `--test-name-pattern` whenever matching UI surfaces change; it skips
        cleanly only when no Chrome binary exists and `IMP_REQUIRE_CDP != 1`.
    -   **Write-protection**: Edit `clients/web/tests/invariants*.test.ts` only when
        explicitly changing the feature or appending a new invariant without
        weakening existing ones. Set both `IMPROMPTU_UI_INVARIANT_CHANGE=1` and
        `IMPROMPTU_UI_INVARIANT_REASON="<justification>"`; edits are excluded
        from review auto-fast-track and always require `1/1` review.
