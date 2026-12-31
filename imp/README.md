# Impromptu CLI & Runtime (`imp/` — `impromptu`)

Open-source runnable agent runtime (`impromptu` in `imp/src/lib.rs`) and thin
CLI binary (`[[bin]] name = "imp"` in `imp/src/bin/imp.rs`) composing `core` +
config-loaded `packages/*` (`plugin.toml` and v2 `package.toml`) +
`impromptu_ui`.

-   **Core engine (`core/`)**: See `../core/README.md` (`impromptu_core`,
    including `core::config`, `core::emit`, `core::plugin`, `core::child`, and
    the pure `core::{agent,pkg,protocol,state,tool}` contracts).
-   **Packages (`packages/`)**: See `../packages/README.md`
    (`imp/src/default_config.rs` provides the default OSS `plugin.toml` bundle
    and zero-config defaults when no explicit `--config` is passed).
-   **CLI Surface (`imp/src/cli/`)**: Pure `clap` CLI definitions (`AgentCli`,
    `AgentCliWith`, `EngineCommand`, `GlobalOpts`, `RunOpts`, `EngineOpts`,
    `PkgCommand`, `InspectArgs`, `OutputFormat`, `is_headless`) exposing four
    visible global flags (`--config`, `--json`, `--agent`, `-v`/`--verbose`)
    and 13 top-level commands in three `imp --help` groups:
    -   **Lifecycle:** `imp up` (clean `(re)start` of the supervised `state`,
        `ui`, and live `lead` agent triad; auto-configures on first run;
        `--detach`, `--service`, `--tailscale`, `--no-tailscale`, `--pair`,
        `--setup`), `imp down` (stop while preserving data;
        `--uninstall-service`, `--tailscale-off`), `imp status` (running
        processes, URLs, version, commit link, and health; `--check`,
        `--strict`, `--pkg`), `imp upgrade` (`--check`, `--rollback`,
        `--status`, `--version`, `--force`, `--dry-run`), and `imp version`
        (detailed build metadata and commit link; `--short`, `--commit`,
        `--commit-url`).
    -   **Services:** `imp state` (run the State server over `--http`,
        `--listen`, or stdio, plus `seed`, `mirror`, `migrate`, `backup`, and
        `scope` subcommands), `imp ui` (run the web UI server with embedded
        `--state` or remote `--endpoint`, plus `state`, `tools`, `call`,
        `schema`, `check`, and `init-widget` subcommands), `imp agent` (run
        an outbound-only agent peer against State servers; `state`, `ui`, and
        `agent` each accept `--service` to install/start a dedicated OS user
        background service), and `imp mcp` (top-level alias for `imp agent mcp`:
        serve the external-agent MCP server with dynamic per-session-UUID agent
        actors, `--static-agent` for principal-bound HTTP State endpoints,
        `--session-idle-ttl-secs`, `--stdio`, and `config`).
    -   **Configure:** `imp pair` (prints a scannable terminal QR code by
        default; `--no-qr`, `--native-qr`, `--list`, `--revoke`, `--revoke-all`,
        `--read-only`, `--ttl`, `--label`, `--url`, `--open`), `imp secret
        {set,list,delete}` (OS keychain or `0600` AEAD vault; hidden prompt or
        `--stdin`, scoped via `--pkg` or `--global`), `imp pkg
        {install,uninstall,list,enable,disable,init,setup,check,codegen,pack,
        test,schema,sync-manifest,compat}`, and `imp automation
        {create,list,get,update,pause,resume,delete,run-now,runs}` (manage and
        run Store-backed automations via the `cron` package; `run` aliases
        `run-now`).
    -   **Hidden diagnostic & compatibility commands:** `imp run` (alias
        `spawn`, single-turn or `--keep-alive` loop), `imp inspect`
        (`plugins`, `hooks`, `tools`, `methods`, `config`, `stack`, `graph`,
        `arch`, `efficiency`, `graph-schema`, `tables`, `trace`, `rpc`, `tool`,
        `commit`), and the 1-release `imp serve` compatibility shim (for
        existing `serve {state,ui,agent}` units and legacy `--http`/`--unix`
        net dispatch). Flywheel CLI helpers (`diff-stat`, `ui-fast`) run
        directly via `impromptu-flywheel` (`packages/flywheel/`).
-   **Composition, Supervision & Lifecycle**: `imp/src/lib.rs` (`Agent`,
    `AgentCli`, `EngineCommand`), `imp/src/supervise.rs` and
    `imp/src/supervise/` (`imp up` triad supervisor, `supervise.sock` IPC, and
    atomic LKG slot/WAL management), `imp/src/cli/lifecycle.rs` (`up`/`down`/
    `status` and `--service` orchestration), `imp/src/store_server.rs` (neutral
    6-primitive HTTP/SSE State server wiring; `[ui].device_auth` defaults to
    `true` on loopback so `imp pair` works out of the box),
    `imp/src/swarm_store_host.rs` and
    `packages/swarm/src/actor_bridge/store_wiring.rs`
    (`wire_store_agent_lifecycle` and shared Store daemon wiring via
    `ensure_store_daemon_for_target` for `--state-listen`, replacing the former
    `imp/src/lifecycle.rs`), `imp/src/runtime/` (host I/O, child spawner,
    `ExecPlugins`, `[[stack]]`, watch, and inbox adapters),
    `imp/src/agent_cli.rs` (`imp agent`), `imp/src/event_router.rs` (thin
    `EmitRouter` transport bridge; `packages/net` owns `emit_event` when
    mounted), `imp/src/widgets.rs` and `imp/src/ui_bridge.rs` (`UiBackend`
    wiring and `<store>.ui.json` peer discovery), and `imp/src/wiring.rs`
    (including periodic 30s `agent:<principal>` heartbeats in
    `imp/src/wiring/store_swarm.rs` for unwatched store-wired single-shot
    `run -p` turns, drained before `app.shutdown` marks the actor offline).
-   **Web UI (`imp ui` / `--ui` / `[ui].enabled`)**: See `../clients/web/README.md`
    (`impromptu_ui`, `UiBackend`, and `is_ui_enabled` in `imp/src/widgets.rs` /
    `clients/web/src/settings.rs` defaulting `[ui].enabled` to `false`).
-   **Updates (`imp upgrade`)**: `imp/src/cli/upgrade.rs` and
    `imp/src/supervise/updater.rs` (with `impromptu_services::auto_update` for
    `[upgrade]` in `config.toml`) handle `--check`, slot-staged apply + live
    triad reload, `--status`, and `--rollback` (`slots/current -> slots/lkg`).
