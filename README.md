# Impromptu

Minimal, composable Rust agent harness built directly as `imp = core + plugins`:
an LLM-free event and plugin substrate (`core/`), decoupled plugins (`plugins/*`
in `base` with `[[stack]]` layer overrides), durable `Store` coordination,
replayable `Tape`s, and out-of-process UI and eval tooling.

**Agents** are who does the work, **plugins** are what they can see and do, and
**skills** are how they know to do it.

## The Bar

-   **Does what you meant:** Understands intent rather than executing literally
    and forcing constant correction.
-   **Proves it worked:** Verifies outcomes inside explicit, fail-closed
    boundaries before calling work done.
-   **Fast everywhere:** Immediate UI, instant side-effect-free inspection,
    tight inner loops, zero ceremony.
-   **Bent to your workflow:** Software adapts to you—not the other way around.
    Create, edit, or delete workflows and extensions in minutes.

## Architecture

-   **Small primitives, effortless composition:** Pure non-LLM event & plugin
    kernel (`core/`) + orthogonal `plugins/*` in an acyclic crate DAG,
    capability separate from policy (`docs/CODE_STYLE.md`,
    `docs/CONCENTRIC_TRUST_RINGS.md`).
-   **Unified `[[stack]]` customization:** Ordered `{ label, path }` layers
    (`base` -> `user` -> ...) containing `config.toml` + `plugins/<name>/` with
    one merge rule: add if absent, replace whole `<name>` unit on conflict.
-   **Durable, replayable, fail-closed:** Transactional `Store`, replayable
    `Tape`s, side-effect-free `imp inspect`, explicit capability grants,
    deterministic verification and eval gates.

## Use Cases

-   **Molds to your workflow without forking**: Drop in `SKILL.md` guides,
    declarative tools, `.layout.json` layouts, themes, or `plugin.toml` folders with
    custom event sources and sandboxed `/widget_frame` widgets, then toggle or
    reload them live from `Settings -> Plugins & Skills` without restarting
    running agents.
-   **Model discovery & resilient routing**: Auto-discover models across
    providers, probe live health and latency, monitor token/cost/quota
    headroom, and route roles or tasks across tiers with automatic fallbacks on
    rate limits or endpoint failures.
-   **Durable multi-agent coordination**: Coordinate workers, reviewers, and
    channel leads over a shared `Store` with separated user `Conversation` vs.
    debug `Tape` streams, workspace locks, and live Workbench views (`ui/`).
-   **Side-effect-free inspection & reproducible evals**: Inspect active
    plugins, hooks, schemas, config provenance, and dry-run RPC/tool/commit
    calls safely (`imp inspect`), replay recorded `Tape` trajectories, and
    benchmark prompt, model, or harness changes across isolated `tasks ×
    candidates × trials` grids (`eval/`).

## API (`imp = core + plugins`)

Impromptu exposes a two-part architecture (`core` + `plugins/*`) assembled by
thin `imp/` and `ui/` entrypoints:

1.  **Core Event & Plugin Kernel (`core/` — `impromptu_core`)**:
    -   **Six flat primitives**: `Context`, `Event` (`EventQueue`), `Func`,
        `Source`, `core::emit` (`EmitRouter`, `SchemeRouter`), and fallible
        `Plugin`.
    -   **Execution & composition**: `Context::run(&mut self) -> Result<Output,
        String>` runs C0-atomic single-event dispatch (write-before-emit +
        rollback on error) or delegates turn loops to an installed `RunDriver`,
        composing capabilities via `Context::install` / `Context::with`,
        `Extensions`, and `StateFn`.
    -   **LLM-free substrate**: `[[stack]]` config/asset loading
        (`core::config`, `core::stack`), secret redaction (`core::redact`), file
        watching (`core::watch`), PGID-tracked child execution (`core::child`),
        JSON-RPC 2.0 / MCP NDJSON wire (`core::rpc`), and manifest-driven
        `plugin.toml` supervision (`core::plugin` + `RuntimeBridge`).
2.  **Composable Plugins, CLI & UI (`plugins/*` + `imp/` + `ui/`)**:
    -   **Turn & service layers**: `plugins/turn/` (`impromptu_turn`: `Model`,
        `ModelSlot`, `DoorClass`, `Turn` `RunDriver`, `TurnRuntimeBridge`,
        `ExecPlugins`, `model/complete` RPC) and `plugins/services/`
        (`impromptu_services`: `PluginHost`, `AgentServices`,
        `StorePluginBridge`, `ToolPolicy`, `Rbac`, settings patcher).
    -   **Capability crates (`plugins/*`, all in `base`)**: `store` (SQLite WAL
        +   CAS `Store` & ORM), `swarm` (agent spawning & coordination),
            `models`, `skills`, `fs`, `shell`, `net`, `cron`, `mcp`,
            `knowledge`, `feedback`, `flywheel`, `compaction`, `tape`,
            `telemetry`, `speech2text`, `codemode`, `workbench`, and
            `workspace`.
    -   **Folder manifest (`plugin.toml`)**: Declares `capabilities`
        (`[plugins.<name>].allow`), `[[groups]]`, `[[skills]]`, `[[tools]]`,
        `[[callbacks]]` / `[[events]]`, `[[widgets]]`, `[[commands]]`,
        `[[layouts]]`, `[[themes]]`, `[[tables]]`, and `[[models]]`.
    -   **Thin assembly (`imp/` + `ui/`)**: Composes `core` + `plugins/*` into
        the runnable `imp` CLI and loopback-first HTTP+SSE inspector (`ui/` +
        sandboxed `/widget_frame` bridge).

## Workspace Layout

-   `core/` (`impromptu_core`): Pure non-LLM single-lane event microkernel and
    plugin/RPC/config/`[[stack]]`/child/redact/watch substrate.
-   `plugins/` (`plugins/*`): Modular capabilities & policies in `base`
    (`codemode`, `compaction`, `cron`, `feedback`, `flywheel`, `fs`,
    `knowledge`, `mcp`, `models`, `net`, `services`, `shell`, `skills`,
    `speech2text`, `store`, `swarm`, `tape`, `telemetry`, `turn`, `workbench`,
    `workspace`).
-   `imp/` (`impromptu` + `imp`): Runnable OSS runtime and thin CLI (`run`,
    `emit`, `serve`, `repl`, `ui`, `plugin`, `inspect`, `upgrade`).
-   `ui/` (`impromptu_ui`): Loopback-first HTTP+SSE Store and agent inspector
    (`imp ui` / `--ui`), `/widget_frame`, `@imp/{theme,core,components}` ESM SDK,
    and Workbench shell.
-   `eval/` (`impromptu_eval` + `eval`): Isolated `tasks × candidates × trials`
    sparse-grid evaluation runner.
-   `verifiers/`: Verification stages (`doctor.sh`, `compile.sh`,
    `test.sh`, `mutants.sh`) and pre-push OSS audit
    (`verifiers/pre_push_audit.sh`).

See `ARCHITECTURE.md` for the acyclic crate DAG and "Touch X -> Update Y" sync
matrix; `core/README.md`, `plugins/README.md`, `imp/README.md`, `ui/README.md`,
`eval/README.md`, and `verifiers/README.md` for per-crate guides;
`docs/WORKFLOWS.md` for workflow composition; `docs/APP_HOST_CONTRACT.md` for
external hosts; `docs/CODE_STYLE.md` and `docs/CONCENTRIC_TRUST_RINGS.md` for
invariants; and `TODO.md` for the roadmap.

## Quick Start

```bash
cargo build --workspace
cargo test --workspace
cargo run -p impromptu --bin imp -- --help
```

## License

[MIT](LICENSE)
