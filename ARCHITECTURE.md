# Impromptu Architecture & Coupling Guide

Architectural reference for humans and coding agents working in Impromptu:
layered crate dependencies, frozen kernel boundaries, extension seams, and
the "If You Touch X -> Update Y" sync matrix.

Impromptu's top-level model is strictly three concepts (**Actors · Scoped State
· Protocols**; see `specs/scoped-state.md`):

-   **Actors** — humans (via the UI) and agents (priority event queues) acting
    with explicit `human:<id>` / `agent:<id>` identity and capabilities.
-   **Scoped State** — domain-free state in `state/store/` (and transported
    over HTTP/SSE by `state/http/`) bounded strictly above `core/` by
    four primitives: `scope_id` envelopes (default `default`), HMAC-signed
    `ScopeToken`s (`st1.*`, `read_scopes`/`write_scopes` + strict child
    attenuation), monotonic per-Scope `epoch` counters for instant revocation,
    and owner-protected `policy:*` nodes.
-   **Protocols** — self-contained packages under `packages/` operating through
    scoped Store handles. The Store encodes zero domain policy states; each
    package stores its own opaque, owner-only-writable slice at
    `policy:scope:<scope_id>:<pkg>` and enforces it fail-closed at its own
    actuator boundary, intersected with the host ceiling.

Arbitrary built-in, user-created, and LLM-created views share one canonical
underlying state per piece of work and decision (see
`specs/canonical-view-state.md`, zero `core/` LOC): views attach read-only
`presents` overlays (`ref` + `source_rev`, zero competing lifecycle fields) and
bind controls to canonical protocol verbs, while protocols link distinct facet
nodes with typed lifecycle edges (`inbox_for`, `awaits`, `resolves`,
`superseded_by`) and propagate transitions across them.

## 1. Acyclic Crate DAG & Kernel Boundaries (`imp = core + plugins`)

Impromptu is organized as a Kahn-verified acyclic bottom-up DAG from pure
non-LLM primitives (`Layer 0`) to composition and UI (`Layer 4`). Lower layers
never depend on higher layers; the former `host/` crate is permanently deleted.

```text
Layer 4  [imp (bin + Agent)] ◄── [ui (HTTP+SSE, AgentServices, trace_rpc)]
                  │                            │
         ┌────────┼────────────────────────────┤
         ▼        ▼                            ▼
Layer 3  [packages/services] [packages/skills] [packages/models] [packages/swarm]
                  │                            │
                  ▼                            ▼
Layer 2  [state/store (default=[])] [packages/shell] [packages/fs] [packages/automations] [packages/net] [tools/eval]
                  │               │
                  └───────┬───────┘
                          ▼
Layer 1  [packages/turn (Model, DoorClass, Turn, ExecPlugins)] [tape] [telemetry] [compaction]
                          │
                          ▼
Layer 0  [core (Context, Event, Func, Source, emit, Plugin + rpc/config/stack/child/plugin)]
```

### Crate Inventory & Direct Workspace Dependencies

- **Layer 0 (Zero workspace deps)**
    -   `core/` (`impromptu_core`, `<= 16,000` LOC): LLM-free single-lane event
        microkernel (`Context`, `Event`, `Func`, `Source`, `EventQueue`,
        `core::emit` `EmitRouter` / `SchemeRouter`, `Plugin` + `Extensions`)
        plus domain-free substrate (`core::child`, `core::config`,
        `core::contracts`, `core::plugin` + `RuntimeBridge`, `core::redact`,
        `core::rpc`, `core::stack`, `core::watch`). Zero LLM/model/tool-policy,
        store, or UI types live in `core/`.
    -   `clients/web/embedded_assets/` (`impromptu_ui_assets`): Zero-dependency leaf
        crate embedding built `clients/web/dist/` frontend assets via `include_bytes!` /
        `include_str!`.
- **Layer 1 (`core`)**
    -   `packages/turn/` (`impromptu_turn`): Turn/model/tool contracts (`Model`,
        `ModelSlot`, `DoorClass`, `TurnState`, `StatePatch`, `ToolAuthorizer`),
        `Turn` `RunDriver`, `TurnRuntimeBridge`, turn-typed `ExecPlugins`, and
        `model/complete` RPC schemas (depends strictly on `impromptu_core` among
        workspace crates).
    -   `packages/tape/` (`impromptu_tape`, `default = []`
        zero-SQLite/store-free
        core with opt-in `sqlite` feature): Append-only JSONL trajectory `Tape`,
        opt-in `TraceDb` SQLite sidecar retention, deterministic replay
        (`--rerun-plugin`), and `impromptu-tape` `core::rpc` (`tape/*`).
    - `packages/telemetry/` (`impromptu_telemetry`): Typed `Usage`,
        `CostSource`,
    `CostSnapshot`, `UsageAccumulator`, and `telemetry.jsonl` sink.
    -   `packages/compaction/` (`impromptu_compaction`): `CompactionRuntime`.
    -   `clients/web/manifest/` (`impromptu_ui_manifest`): Headless UI manifest,
        blocks, shortcuts, `arch_pages`, and `ViewSpec` validator (`core` only,
        implementing `core::pkg::UiManifestValidator`).
-   **Layer 2 (`core` / `turn` / `+ store`)**
    -   `packages/cos/` (`impromptu_cos`, package, `core` only): Opt-in
        Chief of Staff protocol (`protocol:cos@1`, `default_enabled = false`),
        bounded `cos.*` schemas, strict `policy.overlay.json`, and pure
        `cos.toml` parser + reducible-graph dominator validator.
    -   `packages/insights/` (`impromptu_insights`, package, `default = []`
        with opt-in `store` feature): `Lightbulb` idea proposals, friction
        diagnosis, dream distillation, and skill telemetry/prune-audit
        (`impromptu-insights`, `insights/*` RPCs querying `tape/*`).
    -   `packages/media/` (`impromptu_media`, package): Opt-in public-only
        external media acquisition, Store-backed clustering, two-stage
        distillation, outbound leak firewall, and human-triaged proposal filing
        (`impromptu-media`, `media/*` RPCs and `media_*` tools).
    -   `packages/acp/` (`impromptu_acp`): Universal ACP v1 peer agent runtime
        (`impromptu-acp`, `reqwest`-free, `[contracts] agent_runtime = 1`) over
        stdio JSON-RPC 2.0 with built-in presets (`agy`, `gemini`, `opencode`,
        `muse`), custom profiles, permission/elicitation bridging, and usage.
    -   `packages/codemode/` (`impromptu_codemode`): Opt-in `CodeMode` plugin
        exposing `tool_search` and bounded `boa_engine` `tool_execute`.
    -   `packages/computer/` (`impromptu_computer`): Opt-in external-only
        computer-use plugin (`Computer`, `ComputerPolicy`, `impromptu-computer`)
        providing `DisplayBackend` / `AccessibilityBackend`, direct CDP
        `browser` backend, SSRF/grant/taint policy, and rolling frame pruning.
    - `packages/automations/` (`impromptu_automations`): Scheduled `Event`
      source
        (`[[cron]]`).
    -   `packages/fs/` (`impromptu_fs`): Path-jailed `Fs` (`read_file`,
        `edit_file`, `glob`, `grep`), `SafeFs` policy, and `notify` watcher /
        `fs.changed` hot-reload.
    -   `packages/git/` (`impromptu_git`): Store-free local Git `DiffProvider`
        (`Git`, `impromptu-git`, `diff_provider/*` RPCs, isolated snapshots,
        and `exact`/`rebased_3way`/`patch_delta`/`fallback_raw` interdiffs).
    -   `packages/mcp/` (`impromptu_mcp`): Stateless MCP client plugin
        connecting
        `stdio` and Streamable-HTTP servers with output-size guards.
    -   `packages/shell/` (`impromptu_shell`): `Shell` (`run_shell_command`),
        `SafeShell`, `LoopBreaker`, declarative `[[tools]]` / `[[sources]]`,
        `remote`, `spill`, and `guard`.
    -   `packages/net/` (`impromptu_net`): `Net` (`http(s)://` and `unix://`
        `/events` + `/spawn` transport) and `SafeNet` policy.
    -   `packages/permissions/` (`impromptu_permissions`): L1-pure,
        `reqwest`-free v2 `Protocol` package (`protocol:permissions@1`) owning
        the unified `(What, Where, When)` permission policy engine,
        kernel-enforced OS shell sandbox (Linux Landlock/`bwrap` and macOS
        Seatbelt), and pure `PermissionsProtocol` (`bind` + `on`).
    -   `packages/speech2text/` (`impromptu_speech2text`): Streaming voice
        dictation plugin and pluggable `TranscribeBackend` contract.
    -   `state/store/` (`impromptu_store`, `default = []` zero-SQLite leaf
        with opt-in `sqlite` feature): Tag-native `Node`/`Edge`/`StoreEvent`
        graph, CAS, typed ORM (`store_table!`), `StoreRouter`, `StoreWatcher`,
        `ProtectedWrites`, and the domain-free Scoped State primitive
        (`scope_id`, `ScopeToken`, monotonic `epoch`, and owner-protected
        `policy:scope:*` nodes).
    -   `packages/workbench/` (`impromptu_workbench`): Canonical Workbench shell
        plugin (`/`), Omnibox, sparse Settings, and embedded shell UI assets.
    -   `packages/workspace/` (`impromptu_workspace`): Isolated workspace
        lifecycle plugin over `WorkspaceBackend` (`GitWorktree`, `TempDir`).
    -   `agent/` (`impromptu_agents`): Thin `reqwest`-free L1
        substrate
        peer-agent coordinator and pure-data `impromptu_agents::wire` contract
        (`[contracts] agent_runtime = 1` + JSON Schema export), Plugin-vs-Agent
        composition, Store session/Tape/Inbox broker, and unified `UsageBridge`.
    -   `packages/claude/` (`impromptu_claude`): Peer Claude Code agent runtime
        (`impromptu-claude`, `external-only`, `[contracts] agent_runtime = 1`)
        over PGID-isolated stdio `stream-json`, ephemeral `0600` `--mcp-config`,
        and unified `claude:sub:<account>:<window>` /
        `anthropic:api_key:<key_fp8>:<scope>` usage and 5h/7d quota tracking.
    -   `tools/eval/` (`impromptu_eval`): Isolated sparse-grid
        `tasks x candidates x trials` evaluation runner.
    -   `imp/tests/common/` (`agent_test_common`): Shared integration-test
        helpers for `imp/` tests (depends on `impromptu_core`,
        `impromptu_turn`).
- **Layer 3 (`Store`-coupled plugins & shared runtime services)**
    -   `packages/diff/` (`impromptu_diff`): Provider-agnostic Diff Mode core
        (`patch:`/`jj:` adapters, 100%-coverage `ChangeTour`, review/reanchor
        Store projection, `DiffGraphSchemas`, and idempotent comment-to-task
        RPCs).
    -   `packages/codex/` (`impromptu_codex`): Opt-in `reqwest`-free OpenAI
        Codex
        peer agent runtime (`[contracts] agent_runtime = 1`, `impromptu-codex`)
        over pooled `codex app-server` JSON-RPC 2.0 stdio (start/resume/fork,
        rollback, mid-turn steer, interrupt, approvals, `rateLimits` quota, and
        declarative `[setup]`).
    -   `packages/feedback/` (`impromptu_feedback`): UI feedback persistence,
        `UiBlob` validation, and idempotent task promotion/back-sync.
    -   `packages/flywheel/` (`impromptu_flywheel`): Declarative `[flywheel]`
        config, fail-closed `LandingGate` (`store.commit.before`), automatic and
        on-demand `WorkspaceCleaner` (`store.commit.after`, `flywheel_cleanup`
        tool, `flywheel/cleanup` RPC), and unified bundled
        `packages/flywheel/skills/flywheel/` development skill.
    -   `packages/github/` (`impromptu_github`): Opt-in incremental Store-backed
        GitHub Issues/comment sync, commit landing checks, and leak guards.
    -   `state/postgres/` (`impromptu_postgres_store`): Opt-in
        pure-Rust PostgreSQL `StoreBackend` plugin (`[contracts] store = 1`)
        with multi-tenant `scope` isolation, atomic CAS, `JSONB`+GIN graph &
        ORM storage, advisory-locked migrations, and `LISTEN`/`NOTIFY` push.
    -   `packages/slack/` (`impromptu_slack`): Opt-in Slack AI App and bot
        bridge (Socket Mode, optional HMAC-SHA256 Events API webhook, AI
        Agent/Assistant panel, DMs, channel `@mention` Store thread sync, and
        Markdown-to-`mrkdwn` chunking).
    -   `packages/gemini/` (`impromptu_gemini`): Peer Gemini Developer API model
        provider plugin (`gemini/*` completions, `gemini_discover`, and typed
        `impromptu_models::wire::CatalogDelta` emission).
    -   `packages/grok/` (`impromptu_grok`): Peer Grok (xAI) API model provider
        plugin (`grok/*` OpenAI-compatible completions, `grok_discover`, and
        typed `CatalogDelta` emission).
    -   `packages/knowledge/` (`impromptu_knowledge`): Store-backed versioned
        artifacts, hybrid fuzzy search, and shared-decision memory helpers.
    -   `packages/models/` (`impromptu_models`): L1 substrate (`wire` quota,
        usage, and catalog schemas, zero `reqwest`), Store catalog/quota tables
        (`models`, `quota_profiles` / `quota_snapshots`), typed `CatalogDelta`
        applier, and provider-neutral `impromptu-models` OOP server.
    -   `packages/services/` (`impromptu_services`): Shared headless startup
        bootstrap (`AgentServices`, `StartupDiagnostic`), `PluginHost`,
        `plugin_config`, `ToolPolicy`, `Rbac`, `settings_patch`, and
        Store-backed OOP plugin bridge (`StorePluginBridge`, `PluginRecord`)
        used by both `imp/` and `clients/web/`.
    -   `packages/skills/` (`impromptu_skills`): `SKILL.md` discovery,
        prefix-stable `Skills` sync (`turn.start` coalesced deltas), and
        `SkillGuards`.
    -   `state/http/` (`impromptu_store_http`): Opt-in external-only,
        domain-free versioned HTTP/SSE Store server and outbound client
        (`StoreHttpServer`, `HttpStoreBackend`, `AuthBackend`, signed
        `ScopeToken` HTTP/SSE transport and owner Scope control endpoints,
        6-part weak `ETag`s, fenced leases, content-addressed blobs, and
        bounded ACL-filtered `SseEventRing`) over `impromptu_core` and
        `impromptu_store` with zero SQLite or domain deps.
    -   `packages/swarm/` (`impromptu_swarm`, `default = []` store-free `Spawn`
        +
        opt-in `store` feature): Agent spawning, `ActorBridge`, and Store-scope
        coordination plugins.
    -   `packages/tasks/` (`impromptu_tasks`): Standalone Store-backed task
        hierarchy & DAG (`TaskStatus`, `task_dag`, `task_*` tools, grouping, and
        freshness sweeps).
    -   `packages/views/` (`impromptu_views`): Standalone first-party Views
        registry & lifecycle (`Views`, `ViewsSchemaProvider`, CAS-versioned
        `view_class`/`view_revision`/`view_instance`/`view_record` CRUD,
        `PerTierLayoutDeltas` move, atomic `.view.json` mirror sync, and 3-phase
        crash-safe deletion with `.trash/` journal recovery).
- **Layer 4 (Composition, UI & CLI)**
    -   `clients/web/` (`impromptu_ui`): Loopback-first `axum` HTTP+SSE inspector,
        `AgentServices`, `trace_rpc` queries to `impromptu-tape`, `<imp-frame>`
        (`/api/frame`), and 3-folder `@imp/{theme,core,components}` ES2022
        frontend. Also serves as the canonical installable PWA for desktop and
        Android (100% Web/PWA feature parity, zero WebView skew; a TWA Play
        Store wrapper is an optional future path), while the standalone native
        iOS companion lives outside the Cargo workspace in
        `clients/mobile/ios/`.
    -   `imp/` (`impromptu` lib + thin `imp` binary): Composes `Agent` (`core` +
        `packages/*`) with all 1P plugins in `base` (`[[stack]]` labeled
        directory layers) and thin CLI entrypoint (`imp/src/bin/imp.rs`, `<= 30`
        LOC cap).

### Enforced Core Size Caps & Protected Roots

-   **Protected roots**: `core/` and `imp/` (plus any downstream internal
    adapter root) are guarded by `tools/verify/doctor.sh` and require explicit
    owner approval (`IMPROMPTU_OWNER_APPROVED_CORE=1`). `host/` is permanently
    deleted and forbidden by `doctor.sh`, `doctor_google.sh`, and
    `architecture_test.rs`.
-   **Enforced thin-shell & substrate caps**: `core/src/ <= 16,000` LOC
    (`core/src/lib.rs <= 650` LOC, zero LLM/Model/Token/Prompt/Completion/
    DoorClass/DoorVerdict symbols), `imp/src/lib.rs <= 465` LOC,
    `imp/src/bin/imp.rs <= 30` LOC, and zero
    `impl Model/NativePlugin/Func/Source` or `.on/.observe/.source/.tool` in
    `imp/src/{lib,wiring}.rs` or `imp/src/bin/` (and zero `NativePlugin` or
    `pub struct *Plugin` definitions anywhere).

### Active Decoupling Boundaries to Preserve

- Do not add new `ui -> impromptu` coupling; keep `AgentServices` /
  widget registration injectable so `clients/web/` can shed transitive plugin deps.
- Keep `impromptu_core::plugin` subprocess supervision out of
  `impromptu_store` library modules (the `store_cli` shutdown helper uses
  `tokio::signal`).
- Keep plugin-specific UI views and telemetry rollups moving toward their
  owning plugins rather than growing `clients/web/src/` and `clients/web/components/`.
- Define typed constants on owning plugins for cross-crate `Event::kind` and
  `plugin_state` keys rather than adding new raw string literals.

## 2. Extension Decision Guide ("What Am I Adding?")

Prefer declarative zero-Rust extensions before adding in-process Rust code:

- **Agent Skill** (zero Rust): Place `SKILL.md` in a folder and register via
  `[skills].paths` in `config.toml` (or `skills/` inside a plugin folder).
- **UI Pane / Widget** (zero Rust): Place `panes/<name>/pane.json` +
  `.js`/`.html` (or a single `.js`/`.html`) and register via `[panes].paths` in
  `config.toml` (or `panes/` inside a plugin folder).
- **UI Window / Layout** (zero Rust): Place `windows/<name>.tmux` / `.json` /
  `.jsonc` and register via `[windows].paths` in `config.toml` (or `windows/`
  inside a plugin folder).
- **Declarative Tool** (zero Rust): Place `tools/<name>.toml` (`ToolConfig`, no
  `sources`/`stream`) and register via `[tools].paths` in `config.toml` (or
  `[[tools]]` inside `plugin.toml`).
- **OOP Plugin** (zero Rust host edits): Place `plugin.toml` + optional `cmd`
  + `skills/` / `panes/` / `windows/` in a folder and register via
  `[plugins].paths` or `[plugins].roots` in `config.toml`.
- **In-Process Engine Seam**: Add a `register(self, &mut Context)` method in
  `packages/<name>/`, wire into `imp/`, and update `Cargo.toml` +
  `packages/README.md`.
- **Host / Downstream Adapter**: Implement `ModelBackend`, `StoreBackend`, or a
  plain `register(&mut Context)` helper in an external crate and compose onto
  `Agent::default().hook(...)` outside `core/`.

## 3. "If You Touch X -> Update Y" Coupling Matrix

Rules enforced by automated checks are tagged `[enforced: ...]`; operational
or structural rules without a dedicated gate today are tagged `[convention]`.

1. **Touch any `.ts` / `.tsx` under `clients/web/` or `packages/*/ui/`**
   `[enforced: doctor.sh, pre_push_audit.sh]`
   -> Run `./clients/web/scripts/build_frontend.sh` to regenerate `dist/*.js` (must keep
   the `Code generated by tsc` header; a dev server on `IMP_UI_ASSETS_ROOT` reloads open pages after it).
   Hand-authored `.js`/`.mjs`/`.cjs`/`.jsx` outside `dist/` is forbidden.
2. **Touch crate dependencies, `.rs` file lists, or `include_str!` assets**
   `[enforced: doctor.sh dep-budget + workspace build/test]`
   -> Update `Cargo.toml` and any sibling build manifest together; keep zero
   `package.json`/npm deps and stay within the audited external-crate ceiling in
   `tools/verify/doctor.sh`.
3. **Add/rename/delete a workspace crate, plugin dir, or listed symbol**
   (`Shell`, `Fs`, `Turn`, `Cron`, `NetEvents`, `CompactionRuntime`,
   `LoopBreaker`, `Skills`, `Console`, `Telemetry`, `Tracing`, `Tape`)
   `[enforced: doctor.sh]`
   -> Update `ARCHITECTURE.md` §1 and `packages/README.md` §4 (1:1 crate
   inventory), keeping `<= 80` cols, strict OSS purity, and zero dead in-repo
   path references.
4.  **Touch protected roots (`core/**`, `imp/**`, or downstream internal dirs)**
    `[enforced: doctor.sh, imp/tests/architecture_test.rs]` -> Obtain explicit
    owner approval (`IMPROMPTU_OWNER_APPROVED_CORE=1`, enforced in both `.git`
    and `.jj` workspaces) and pass `architecture_test`.
5.  **Add or edit Markdown docs, specs, or skills** `[enforced: doctor.sh]` ->
    Stay inside the deterministic `.md` path allowlist (root canonical docs,
    `specs/*.md`, `specs/adr/`, package `README.md`/`SPEC.md`,
    `agent/profiles/**/AGENT.md`, `**/SKILL.md` + `references/`), keep
    `specs/README.md`
    and `skills/README.md` synced 1:1, and keep generated-doc counts/tags and
    in-repo links/paths valid (routine code edits do not require boilerplate
    `README.md` churn).
6.  **Touch `Store` ORM tables (`store_table!`) or schema** `[convention]` ->
    Update `ensure_*_tables` in the owning plugin,
    `AgentServices::ensure_store_tables` (`packages/services/src/lib.rs`), `clients/web/`
    initialization, and `core::plugin` table allowlists if exposed to OOP
    widgets.
7.  **Touch `Event::kind`, `plugin_state` keys, or `trusted` keys**
    `[convention]` -> Search and update all cross-crate producers and
    subscribers (for example `"models.refresh"`, `"quota.updated"`,
    `"model_hint"`, `"skills.state"`, `"config_path"`).
8.  **Touch `[[stack]]` or `[plugins]` config sections** `[convention]` -> Check
    `clients/web/src/config.rs` (`build_config_schema` / `validate_combined_config`),
    `core/src/stack.rs`, `packages/skills/src/lib.rs`, and
    `core/src/plugin/discovery.rs`.
9.  **Touch any OSS path (`core/`, `imp/`, `tools/eval/`, `clients/web/`, `packages/`,
    `skills/`, `specs/`, `tools/verify/`, root docs)**
    `[enforced: tools/verify/pre_push_audit.sh]` -> Keep
    zero internal paths, hosts, handles, or secrets anywhere in OSS files and
    verify with `./tools/verify/pre_push_audit.sh`.
10. **Land changes affecting installed agent or UI binaries** `[convention]` ->
    Rebuild local binaries (`imp` and downstream binaries), verify on isolated
    `dev` first, and confirm live HTTP health before promotion.
