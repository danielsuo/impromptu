# Impromptu

Minimal, composable Rust agent harness built on a pure event kernel (`core/`),
layered host contracts (`host/`), decoupled plugins (`plugins/*`), durable
`Store` coordination, replayable `Tape`s, and out-of-process UI and eval
tooling.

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

-   **Small primitives, effortless composition:** Minimal event kernel
    (`core/`) + runtime contracts (`host/`) + orthogonal `plugins/*`,
    inward-only dependencies, capability separate from policy
    (`docs/CODE_STYLE.md`, `docs/CONCENTRIC_TRUST_RINGS.md`).
-   **Durable, replayable, fail-closed:** Transactional `Store`, replayable
    `Tape`s, side-effect-free `imp inspect`, explicit capability grants,
    deterministic verification and eval gates.

## Use Cases

-   **Molds to your workflow without forking**: Drop in `SKILL.md` guides,
    declarative tools, `.tmux` layouts, themes, or `plugin.toml` folders with
    custom event sources and sandboxed `/widget_frame` widgets, then toggle or
    reload them live from `Settings -> Plugins & Skills` without restarting
    running agents.
-   **Model discovery & resilient routing**: Auto-discover models across
    providers, probe live health and latency, monitor token/cost/quota
    headroom, and route roles or tasks across tiers with automatic fallbacks on
    rate limits or endpoint failures.
-   **Durable multi-agent coordination**: Coordinate workers, reviewers, and
    channel leads over a shared `Store` with separated user `Conversation` vs.
    debug `Tape` streams, workspace locks, and live tmux-style views (`ui/`).
-   **Side-effect-free inspection & reproducible evals**: Inspect active
    plugins, hooks, schemas, config provenance, and dry-run RPC/tool/commit
    calls safely (`imp inspect`), replay recorded `Tape` trajectories, and
    benchmark prompt, model, or harness changes across isolated `tasks ×
    candidates × trials` grids (`eval/`).

## API (3 Layers)

Impromptu exposes a three-layer architecture:

1.  **Core Event Kernel (`core/` — `impromptu_core`)**:
    -   **Six flat primitives**: `Context`, `Event` (`EventQueue`), `Func`,
        `Source`, `core::emit` (`EmitRouter`, `SchemeRouter`), and fallible
        `Plugin`.
    -   **Execution & composition**: `Context::run(&mut self) -> Result<Output,
        String>` runs C0-atomic single-event dispatch (write-before-emit +
        rollback on error) or delegates turn loops to an installed `RunDriver`,
        composing capabilities via `Context::install` / `Context::with`,
        `Extensions`, and `StateFn`.
2.  **Host & External Plugin Contract (`host/` — `impromptu_host`)**:
    -   **Contracts & supervision**: Turn/model/tool/policy types (`Model`,
        `ModelSlot`, `TurnDirective`, `ToolPolicy`, `GetInput`), layered config
        watching (`host::config`), PGID-tracked child execution
        (`host::process`), and JSON-RPC 2.0 / MCP NDJSON wire (`host::rpc`,
        exportable via `imp plugin schema`).
    -   **Folder manifest (`plugin.toml`)**: Declares `capabilities`
        (`[plugins.<name>].allow`), `[[skills]]`, `[[tools]]`, `[[callbacks]]` /
        `[[events]]`, `[[widgets]]`, `[[commands]]`, `[[layouts]]`,
        `[[themes]]`, `[[tables]]`, and `[[models]]`.
    -   **Widget bridge (`/widget_frame`)**: Sandboxed iframe bridge exposing
        `IMP_WIDGET.{action,emit,store,table,onUpdate}` under strict CSP.
3.  **Composable Plugins, CLI & UI (`plugins/*` + `imp/` + `ui/`)**:
    -   **Capability crates (`plugins/*`)**: `store` (SQLite WAL + CAS `Store`
        & ORM), `swarm` (agent spawning & coordination), `services` (shared
        bootstrap & plugin bridge), `turn` (`Turn` loop `RunDriver`), `models`,
        `skills`, `fs`, `shell`, `net`, `cron`, `mcp`, `gemini`, `knowledge`,
        `feedback`, `compaction`, `tape`, `telemetry`, and `workspace`.
    -   **Thin assembly (`imp/` + `ui/`)**: Composes `core` + `host` +
        `plugins/*` into the runnable `imp` CLI and loopback-first HTTP+SSE
        inspector (`ui/`).

## Workspace Layout

-   `core/` (`impromptu_core`): Pure non-LLM single-lane event microkernel.
-   `host/` (`impromptu_host`): Agent contracts, config/process/policy
    substrate, JSON-RPC 2.0 wire, and `plugin.toml` supervision.
-   `plugins/` (`plugins/*`): Modular capabilities (`compaction`, `cron`,
    `feedback`, `fs`, `gemini`, `knowledge`, `mcp`, `models`, `net`, `services`,
    `shell`, `skills`, `store`, `swarm`, `tape`, `telemetry`, `turn`,
    `workspace`).
-   `imp/` (`impromptu` + `imp`): Runnable OSS runtime and thin CLI (`run`,
    `emit`, `serve`, `repl`, `ui`, `plugin`, `inspect`, `upgrade`).
-   `ui/` (`impromptu_ui`): Loopback-first HTTP+SSE Store and agent inspector
    (`imp ui` / `--ui`), `/widget_frame`, and TypeScript widgets (`ui/tmux/`
    hosts the domain-free `impromptu_tmux` layout kernel).
-   `eval/` (`impromptu_eval` + `eval`): Isolated `tasks × candidates × trials`
    sparse-grid evaluation runner.
-   `verifiers/`: Verification stages (`doctor.sh`, `compile.sh`,
    `test.sh`, `mutants.sh`) and pre-push OSS audit
    (`verifiers/pre_push_audit.sh`).

See `ARCHITECTURE.md` for the layered crate DAG and "Touch X -> Update Y" sync
matrix; `core/README.md`, `host/README.md`, `plugins/README.md`,
`imp/README.md`, `ui/README.md`, `ui/tmux/README.md`, `eval/README.md`, and
`verifiers/README.md` for per-crate guides; `docs/WORKFLOWS.md` for workflow
composition; `docs/APP_HOST_CONTRACT.md` for external hosts;
`docs/CODE_STYLE.md` and `docs/CONCENTRIC_TRUST_RINGS.md` for invariants; and
`TODO.md` for the roadmap.

## Quick Start

```bash
cargo build --workspace
cargo test --workspace
cargo run -p impromptu --bin imp -- --help
```

## License

[MIT](LICENSE)
