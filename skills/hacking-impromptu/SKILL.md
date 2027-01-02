---
name: hacking-impromptu
description: >-
  Inspect, customize, and extend a running Impromptu workspace live without
  breaking kernel boundaries—tying together `imp inspect` (*scratch* dry-runs,
  hooks, tools, schemas, trace), Command Palette (`Cmd+Shift+P`) LLM hacking,
  declarative extensions (SKILL.md, tools/*.toml, windows, ViewSpec /
  ui_construct), sandboxed <imp-frame> widgets, and out-of-process plugin.toml
  bundles.
tags:
  - impromptu
  - hacking
  - inspect
  - plugins
  - widgets
  - workflows
---

# Hacking & Extending Impromptu

Use this skill when a user (from chat, CLI, or Command Palette `Cmd+Shift+P` /
`Ctrl+Shift+P`) asks to inspect, customize, debug, or extend Impromptu (`imp`)
—adding tools, skills, automated workflows, out-of-process plugins, Store views,
or custom UI panes/windows.

For full external host boundary specs, read `specs/app-host-contract.md` and
`specs/packages.md`. Once you pick a seam and want to build a distributable or
multi-slot package (`package.toml`, `imp pkg`, `imp install`), hand off to
`skills/create-package/SKILL.md` (see also `specs/plugin-setup.md` and
`specs/agent-runtimes.md`). For crate DAG rules and protected-path locks, read
`ARCHITECTURE.md` and `packages/flywheel/skills/flywheel/SKILL.md`.

--------------------------------------------------------------------------------

## 1. Inspect First (Side-Effect-Free Ground Truth)

Never guess which plugins, tools, hooks, config layers, or Store tables are
active. Inspect live state with zero side effects before writing anything:

```bash
# Discover active plugins, capabilities, hooks in priority order, and tools/RPCs
imp inspect plugins
imp inspect hooks turn.start
imp inspect tools --schema
imp inspect methods --schema
imp inspect config
imp inspect tables
imp inspect trace --limit 40

# Dry-run RPCs, tools, and Store commits against an isolated *scratch* fork
imp inspect rpc store/read '{"Node":{"id":"node-1"}}' --simulate-read
imp inspect tool shell '{"command":"echo ok"}'
imp inspect commit --ops '[{"PutNode":{"owner":"user","body":{"text":"test"}}}]'
```

-   Use `--json` for machine-readable output and `--live` to spawn enabled
    out-of-process plugins in an isolated sandbox for live `tools/list` +
    `rpc/methods` inspection.
-   In the web UI, open **Inspector** (`GET /api/inspect`,
    `POST /api/inspect/dry-run`, `POST /api/inspect/scratch`) or press
    `Cmd+Shift+P` / `Ctrl+Shift+P` for deterministic commands and
    UI-context-seeded requests (`packages/workbench/ui/omnibox.ts`).

--------------------------------------------------------------------------------

## 2. Choose the Lightest Extension Seam

Always pick the lowest-ceremony seam that satisfies the goal—prefer
declarative zero-Rust extensions before adding Rust crates:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Need | Extension Seam | Where It Lives / Registers |
|---|---|---|
| Reusable prompt checklist / procedure | `SKILL.md` | `[skills].paths` or `skills/` inside a plugin (`packages/skills/`) |
| Scriptable CLI / HTTP tool | `ToolConfig` TOML (`[[tools]]`) | `[tools].paths` or `[[tools]]` in `plugin.toml` |
| Scheduled background trigger | `[[cron]]` | `config.toml` (`packages/automations/`) |
| Multi-step gated workflow / DAG | External script calling `imp spawn` / `impromptu::spawn` | Outside `impromptu/` wrapped in a thin `SKILL.md` (`specs/workflows.md`) |
| Live Store dashboard / feed / board | `ui_construct` + Tier-2 declarative `ViewSpec` | `POST /api/ui/construct` + `~/.config/impromptu/ui/widgets/` (`clients/web/skills/construct-view/SKILL.md`) |
| Custom window / split layout | `.layout.json` / `.json` layout or `ui_construct` | `[windows].paths` or `~/.config/impromptu/ui/layouts/` (`clients/web/skills/design-ui/SKILL.md`) |
| Custom interactive pane (zero UI rebuild) | Tier-3 `[[ui.blocks]]` (`imp.frame@1` `<imp-frame>` / `/api/frame`, or 1P `imp.module@1`) | `[panes].paths`, `~/.config/impromptu/ui/{widgets,components}/`, or `plugin.toml` (`window.impFrame` / `@imp/*`) |
| Stateful daemon / custom model / custom Store table | Six-slot `package.toml` (`[slots.protocol]`, `[slots.tool]`, `[slots.state]`) or out-of-process `plugin.toml` (`core::rpc` v1 + `[setup]`) | `~/.config/impromptu/packages/<name>/` or `packages/<name>/` (`skills/create-package/SKILL.md`, `specs/packages.md`) |
| Peer external coding agent runtime (CLI REPL + session/approval/MCP/quota bridge) | `[[slots.agent]]` (`role = "runtime"`, `default_enabled = false`) or `plugin.toml` declaring `[contracts] agent_runtime = 1` + `[setup]` + internal `[config_schema]` | `~/.config/impromptu/packages/<name>/` or `packages/<name>/` (`specs/agent-runtimes.md`, `skills/create-package/SKILL.md`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 3. Common Hacking Recipes

### A. Build a Live Dashboard or View Right Now (`ui_construct` + `ViewSpec`)

1.  Read `clients/web/skills/construct-view/SKILL.md` and call `ui_construct` across all
    four calm stages (`shell -> skeleton -> controls -> live`) so the browser
    updates live in a split blueprint pane via server->UI SSE (and survives
    refresh via `Store` `ui_construction` hydration).
2.  **Store-first ingress:** Persist external/connector data into `Store` first
    (`Nodes` or plugin `[[tables]]`), and drive views from `read` + `subscribe`
    (never ephemeral polling loops that wipe DOM).
3.  In `stage: "live"`, supply a zero-JS Tier-2 `view_spec`
    (`clients/web/src/surface_verify.rs`) composed strictly from the closed 12-atom set
    (`feed`, `list`, `table`, `board`, `kv`, `sparkline`, `chart`, `filter_bar`,
    `metric_chip`, `text`, `button`, `confirm_gate` — use `kind: "feed"` for
    `<imp-feed>` streams) with explicit `DoorClass` (`two-way` vs `one-way`)
    and `capabilities` (tainted turns clamp automatically to `store.read*`).
    Validated live views save atomically to
    `~/.config/impromptu/ui/widgets/<id>.view.json` and can be persisted in
    `~/.config/impromptu/ui/layouts/` as `.layout.json` specs.

### B. Add a Custom Pane or External Plugin Block (`plugin.toml` + `<imp-frame>`)

1.  Scaffold a new package directory with `imp pkg init <name> --slots ui
    --ui-tier frame` (see `skills/create-package/SKILL.md` for `package.toml`,
    six-slot composition, `imp pkg codegen`, and the mandatory `tests/` +
    `<dir>/verifiers/verify.sh` layout), or declare `[[ui.blocks]]`
    (`specs/blocks.md` §7.1; legacy `[[widgets]]` is still adapted read-only as
    sandboxed `imp.frame@1` and checked by `imp serve ui check`) inside an
    existing `plugin.toml`.
2.  For sandboxed `imp.frame@1` blocks (`<imp-frame>`, `POST /api/frame` ->
    single-use `GET /api/frame/{cap}` with cap-scoped CORS assets), build
    compiled ES2022 modules using `clients/web/theme/tokens.css` variables (no fixed hex
    colors) and frozen `window.impFrame` (`clients/web/src/frame.rs`,
    `clients/web/src/widget_sandbox.d.ts`):
    -   Await `window.impFrame.ready`, subscribe to live updates and theme
        changes via `onSync(fn)` and `onTheme(fn)`, and call `notifyReady()`.
    -   Use `state(method, payload)` (`read`, `commit`, `local`, `probeOp`,
        `sub`, `unsub`) for capability-scoped Store/local access,
        `dispatch(command, args)` for host-mediated commands (including
        `one-way` confirmation — guests never invoke confirmation directly),
        `setSelection(selection)` / `open(intent)` to coordinate with the host,
        and `registerTools(decls, state)` for frame-scoped tools.
    -   Grant `allow = ["widgets"]` explicitly under `[plugins.<name>]`, and
        declare explicit block capabilities (or `tables = [...]` on legacy
        `[[widgets]]`; unlisted tables fail closed with `403`).
3.  For first-party `imp.module@1` UIs (`trust === "first-party"` only), author
    strict TypeScript under `packages/*/ui/*.ts` using
    `@imp/{theme,core,components}`, compile via
    `./clients/web/scripts/build_frontend.sh`, and never commit plain `.js` sources
    outside `dist/`.

### C. Register, Set Up, Validate & Share a Package or Plugin

```bash
# Package workflow (skills/create-package/SKILL.md, specs/packages.md):
imp pkg codegen ./my-pkg && imp pkg validate ./my-pkg --strict --live
./my-pkg/verifiers/verify.sh
imp pkg pack ./my-pkg --reproducible -o my-pkg-1.0.0.tar.gz
imp install ./my-pkg-1.0.0.tar.gz   # alias `imp pkg install` (or `--link ./my-pkg`)
imp uninstall my-pkg                # atomic single-dir removal (`imp pkg uninstall`)

# Legacy plugin workflow + [setup] onboarding (specs/plugin-setup.md):
imp plugin add ./path/to/my-plugin
imp plugin test my-plugin
imp plugin check ./path/to/my-plugin --strict --live
imp plugin compat ./path/to/my-plugin --live
imp secret set MY_API_KEY       # silent TTY prompt or --stdin (never --value)
imp secret list                 # metadata only (keychain / 0600 vault / env)
imp pkg setup my-plugin         # install/auth + verification
imp status --check --pkg my-plugin  # 6-state PluginSetupState readiness table
imp status --check              # runtime, package [setup], and vault health
```

-   Every package or plugin must ship behavioral `tests/` and an executable
    `<dir>/verifiers/verify.sh` (canonical contract in
    `skills/create-package/SKILL.md` and `skills/verify/SKILL.md`).
-   Declare external CLIs, OAuth/auth probes, and API keys in `plugin.toml
    [setup]` (`[[setup.requires_binaries]]`, `[setup.auth]`,
    `[[setup.secrets]]`; `specs/plugin-setup.md`): `plugin enable`/`add` never
    auto-executes install recipes, secrets never enter `config.toml`, `Store`,
    logs, or `argv`, and unready plugins surface a proactive Setup Banner plus
    an auto-clearing `Inbox` setup card.
-   Never modify `core/` or `imp/` unless you have explicit owner
    approval (`IMPROMPTU_OWNER_APPROVED_CORE=1`); prefer external `plugin.toml`
    or `packages/<name>/` modules (`ARCHITECTURE.md`).
-   Never declare reserved core Store tables (`nodes`, `edges`, `events`,
    `agents`, `windows`, `models`, `blobs`, etc.) inside a plugin's
    `[[tables]]`; use `table_access` + `[plugins.<name>]` grants instead.

--------------------------------------------------------------------------------

## 4. Verification Before Finishing

Scale checks to what you touched (see `skills/verify/SKILL.md` and
`packages/flywheel/skills/flywheel/SKILL.md`):

```bash
# Always after docs, skills, or plugin manifests:
./tools/verify/doctor.sh --strict
./tools/verify/pre_push_audit.sh --skip-tests --allow-monorepo-layout

# After any .ts/.tsx UI edit:
./clients/web/scripts/build_frontend.sh
./tools/verify/test.sh --ui

# After Rust or plugin code changes (run the plugin verifier when editing a plugin):
./packages/<name>/verifiers/verify.sh
./tools/verify/compile.sh
./tools/verify/test.sh <target>
```
