# Impromptu CLI & Runtime (`imp/` — `impromptu`)

Open-source runnable agent runtime (`impromptu` in `imp/src/lib.rs`) and thin
CLI binary (`[[bin]] name = "imp"` in `imp/src/bin/imp.rs`) composing `core` +
config-loaded `plugin.toml` plugins + `impromptu_ui`.

-   **Core engine (`core/`)**: See `../core/README.md` (`impromptu_core`,
    including `core::config`, `core::emit`, `core::plugin`, `core::process`).
-   **Plugins (`packages/`)**: See `../packages/README.md`
    (`imp/src/default_config.rs` provides the default OSS `plugin.toml` bundle
    when no explicit `--config` is passed).
-   **CLI Surface (`imp/src/cli/`)**: Pure `clap` CLI definitions (`AgentCli`,
    `EngineCommand`, `EngineOpts`, `PluginCommand`, `InspectArgs`,
    `OutputFormat`, `is_headless`) and non-agent subcommands (`imp plugin
    {add,remove,update,list,sync,init,test,schema,check,sync-manifest,share,
    registry,compat}` and `imp inspect
    [plugins|hooks|tools|methods|config|tables|trace|rpc|tool|commit] [--live]
    [--json]`) kept cleanly separated from `Agent` runtime orchestration:
    -   `imp inspect trace [--limit N] [--since-seq S] [--kind PATTERN]`:
        read-only inspection of Store coordination `events` plus live turn
        traces from `traces.db` (`turn.*`, `model.*`, `tool.*`).
    -   `imp inspect rpc <method> [params] [--simulate-read]`: JSON-RPC 2.0
        `MethodSpec` dry-run validator (and isolated `*scratch*` read
        evaluation for `store/read` via `--simulate-read`).
    -   `imp inspect tool <name> [args]` & `imp inspect commit`:
        side-effect-free schema/policy dry-run and rolled-back `*scratch*` Store
        commit explorer.
    -   `imp flywheel {diff-stat,ui-fast}`: zero-policy CLI pass-through
        forwarded via `imp/src/builtins.rs` to `impromptu_flywheel::ui_fast`.
-   **Composition & Lifecycle**: `imp/src/lib.rs` (`Agent`, `AgentCli`,
    `EngineCommand`), `imp/src/lifecycle.rs` (`wire_store_agent_lifecycle`
    ensuring a parent-bound shared `impromptu-store` peer via
    `ensure_store_daemon` / `IMP_STORE_SOCKET` when `--store-listen` or
    `--ui`/`--ui-port` runs, sharing one Store daemon across agents, OOP
    plugins, and `impromptu-ui`), `imp/src/lifecycle/{config,escalation,node_watch}.rs`
    including deterministic `turn: false` `NodeWatch` CAS dependency unblocking
    (`"blocked"` -> `"todo"` + single-owner `node.unblocked` wake, defaulting on
    for live-watching `lead` and configurable via `[roles.<role>].node_watch` /
    `[store].node_watch`), `imp/src/supervisor.rs` (`AgentSupervisor`),
    `packages/models/` (`EchoModel`, `wire_oss_models`),
    `imp/src/event_router.rs` (thin `EmitRouter` transport bridge;
    `packages/net` owns `emit_event` when mounted), `imp/src/widgets.rs`
    (detached `ensure_ui_daemon` probing `<store>.ui.json` + `/healthz`), and
    `imp/src/wiring.rs` (including periodic 30s `agent:<principal>` heartbeats
    in `imp/src/wiring/store_swarm.rs` for unwatched store-wired single-shot
    `run -p` turns, drained before `app.shutdown` marks the actor offline).
-   **Web UI (`imp ui` / `--ui` / `[ui].enabled`)**: See `../ui/README.md`
    (`impromptu_ui`, `AgentServices`, `UiBackend`, and
    `core::config::is_ui_enabled` defaulting `[ui].enabled` to `false`).
-   **Auto-Update (`imp upgrade {check,sync,rollback}`)**: Thin CLI over
    `impromptu_services::auto_update` (`imp/src/cli/upgrade.rs`) running
    `UpdateDetector` -> `Updater` -> `Autoreloader` from `[upgrade]` in
    `config.toml`.
