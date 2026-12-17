# Impromptu Architecture & Coupling Guide

Architectural reference for humans and coding agents working in Impromptu:
layered crate dependencies, frozen kernel boundaries, extension seams, and
the "If You Touch X -> Update Y" sync matrix.

## 1. Layered Crate DAG & Kernel Boundaries

Impromptu is organized as a bottom-up DAG from pure primitives (`Layer 0`) to
composition and UI (`Layer 4`). Lower layers never depend on higher layers.

```text
Layer 4  [imp (bin + Agent)] ◄── [ui (HTTP+SSE, AgentServices, trace_rpc)]
                  │                            │
         ┌────────┼────────────────────────────┤
         ▼        ▼                            ▼
Layer 3  [plugins/skills]                      │
                  │                            │
                  ▼                            │
Layer 2  [plugins/store] ◄─────────────────────┘
         [plugins/cron] [plugins/shell] [plugins/net] [eval]
                  │               │
                  └───────┬───────┘
                          ▼
Layer 1  [gemini] [tape] [telemetry] [compaction]  (under plugins/)
                          │
                          ▼
Layer 0  [core (Context, Event, Func, Source, emit, Plugin)]  [ui/tmux]
```

### Crate Inventory & Direct Workspace Dependencies

- **Layer 0 (Zero workspace deps)**
  - `core/` (`impromptu_core`): Minimal single-lane turn/step loop (`Context`,
    `Event`, `Func`, `Source`, `EventQueue`, `core::emit` `EmitRouter` /
    `SchemeRouter`, `Plugin` + `Extensions`). Zero LLM/policy/UI, config,
    process, or plugin-host types live in `core/`.
  - `host/` (`impromptu_host`, depends on `core` only): `host::config`
    (TOML/JSON/JSON5 loading, secret redaction, asset discovery),
    `host::process` (PGID-tracked subprocess runner), `host::plugin`
    (`PluginManifest`, `ExecPlugins`, `PluginHost`), `host::rpc` (JSON-RPC 2.0
    / MCP wire), `host::policy` (`ToolPolicy`), `host::turn`, and `host::input`
    (`GetInput`).
  - `ui/tmux/` (`impromptu_tmux`, `tmux-ui`): Frozen, domain-free flex-tree
    layout kernel (`Session -> Window -> SplitNode -> Pane`), priority
    `EventQueue`, verb-only `TmuxEngine`, and thin web shell.
- **Layer 1 (`core`)**
  - `plugins/gemini/` (`impromptu_gemini`): Out-of-process `impromptu-gemini`
    plugin (`plugin.toml`).
  - `plugins/tape/` (`impromptu_tape`): Append-only JSONL trajectory `Tape`,
    `TraceDb` SQLite retention, deterministic replay (`--rerun-plugin`), and
    `impromptu-tape` `core::rpc` handlers (`trace/*`).
  - `plugins/telemetry/` (`impromptu_telemetry`): Typed `Usage`, `CostSource`,
    `CostSnapshot`, `UsageAccumulator`, and `telemetry.jsonl` sink.
  - `plugins/compaction/` (`impromptu_compaction`): `CompactionRuntime`.
- **Layer 2 (`core` / `+ store`)**
  - `plugins/cron/` (`impromptu_cron`): Scheduled `Event` source (`[[cron]]`).
  - `plugins/fs/` (`impromptu_fs`): Path-jailed `FsTools` (`read_file`,
    `edit_file`, `glob`, `grep`) and `notify` watcher / `fs.changed` hot-reload.
  - `plugins/shell/` (`impromptu_shell`): `ShellTools` (`run_shell_command`),
    `LoopBreaker`, declarative `[[tools]]` / `[[sources]]`, `shell_guard`,
    and `shell_output` (`GetInput` and `ToolPolicy` live in `core/`).
  - `plugins/net/` (`impromptu_net`): `NetEvents` (`http(s)://` and
    `unix://` `/events` + `/spawn` transport).
  - `plugins/store/` (`impromptu_store`): SQLite WAL `Store`, typed ORM
    (`store_table!`), `StoreRouter`, `StoreWatcher`, `agents`, `tags`, and
    `conversation` substrate.
  - `eval/` (`impromptu_eval`): Isolated sparse-grid
    `tasks x candidates x trials`
    evaluation runner.
- **Layer 3 (`Store`-coupled plugins & shared runtime services)**
  - `plugins/models/` (`impromptu_models`): Store catalog/quota ORM (`models`,
    `quota_buckets` / `quota_samples`), typed `CatalogDelta` applier, and
    minimal OOP `[models].cmd`/echo `impromptu-models` server.
  - `plugins/services/` (`impromptu_services`): Shared headless startup
    bootstrap (`AgentServices`, `StartupDiagnostic`) and Store-backed OOP plugin
    bridge (`StorePluginBridge`, `PluginRecord`, `oop_widgets`, `oop_layouts`)
    used by both `imp/` and `ui/`.
  - `plugins/skills/` (`impromptu_skills`): `SKILL.md` discovery, prefix-stable
    `Skills` sync (`turn.start` coalesced deltas), `BundledSkills`, UI widget.
- **Layer 4 (Composition, UI & CLI)**
  - `ui/` (`impromptu_ui`, deps: `tmux`, `core`, `models`, `services`, `skills`,
    `store`, `telemetry`; dev-dep
    `tape` for integration tests only): Loopback-first `axum` HTTP+SSE
    inspector (`Ui` implements `UiBackend`), `AgentServices`, `trace_rpc`
    queries to `impromptu-tape`, `/widget_frame`, `/tmux/api/*`, and TypeScript
    frontend (`ui/assets/*.ts -> dist/*.js`).
  - `imp/` (`impromptu` lib + thin `imp` binary, deps: `core`, `host`, `store`,
    `services`, `swarm`, `turn`): Composes `Agent` (`core` + `plugins`),
    `lifecycle`, and thin CLI entrypoint (`imp/src/bin/imp.rs`, `<= 30` LOC
    cap).

### Frozen `ui/tmux/` Kernel & Core Size Caps

- **`ui/tmux/` (`<= 1,500` src LOC)**: Layout-math kernel only. Must keep
  zero workspace or SQLite dependencies, zero domain or PTY tokens
  (`StoreBackend`, `SqliteBackend`, `TraceDb`, `ToolCall`, `AgentCli`,
  `SkillRecord`, `portable_pty`, `termios`, `pty`), `<= 450` lines in
  `ui/tmux/assets/index.html`, and private `TmuxEngine.state` mutated strictly
  via `TmuxCmd` verbs.
- **Protected roots**: `core/`, `host/`, `imp/`, `ui/tmux/` (plus
  any downstream internal adapter root) are guarded by `doctor.sh` and
  require explicit owner approval (`IMPROMPTU_OWNER_APPROVED_CORE=1`).
- **Enforced thin-shell caps**: `core/src/lib.rs <= 820` LOC,
  `imp/src/lib.rs <= 465` LOC, `imp/src/bin/imp.rs <= 30` LOC, and
  zero `impl Model/NativePlugin/Func/Source` or `.on/.observe/.source/.tool`
  in `imp/src/{lib,wiring}.rs` or `imp/src/` (and zero
  `NativePlugin` definitions anywhere).

### Active Decoupling Boundaries to Preserve

- Do not add new `ui -> impromptu` coupling; keep `AgentServices` /
  widget registration injectable so `ui/` can shed transitive plugin deps.
- Keep `impromptu_core::plugin` subprocess supervision out of
  `impromptu_store` library modules (the `store_cli` shutdown helper uses
  `tokio::signal`).
- Keep plugin-specific UI views and telemetry rollups moving toward their
  owning plugins rather than growing `ui/src/` and `ui/assets/`.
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
  `plugins/<name>/`, wire into `imp/`, and update `Cargo.toml` +
  `plugins/README.md`.
- **Host / Downstream Adapter**: Implement `ModelBackend`, `StoreBackend`, or a
  plain `register(&mut Context)` helper in an external crate and compose onto
  `Agent::default().hook(...)` outside `core/`.

## 3. "If You Touch X -> Update Y" Coupling Matrix

Rules enforced by automated checks are tagged `[enforced: ...]`; operational
or structural rules without a dedicated gate today are tagged `[convention]`.

1. **Touch any `.ts` / `.tsx` under `ui/` or `plugins/*/assets/`**
   `[enforced: doctor.sh, pre_push_audit.sh]`
   -> Run `./ui/scripts/build_frontend.sh` to regenerate `dist/*.js` (must keep
   the `Code generated by tsc` header; `--hot-reload` auto-builds in dev).
   Hand-authored `.js`/`.mjs`/`.cjs`/`.jsx` outside `dist/` is forbidden.
2. **Touch crate dependencies, `.rs` file lists, or `include_str!` assets**
   `[enforced: indirect via workspace build/test; no parity check]`
   -> Update `Cargo.toml` and any sibling build manifest together so Cargo
   and downstream builds stay in sync.
3. **Add/rename/delete a plugin dir, README-linked `.rs` path, or listed
   symbol** (`ShellTools`, `Cron`, `NetEvents`, `CatalogApplyStats`,
   `CompactingModel`, `LoopBreaker`, `Skills`, `Console`, `Telemetry`,
   `Tracing`, `Tape`) `[enforced: doctor.sh]`
   -> Update `plugins/README.md` (or `plugins/<name>/README.md` when modifying
   inside a plugin that has its own README), keeping `<= 80` cols, strict OSS
   purity, and zero dead `.rs` path references.
4. **Touch protected roots (`core/**`, `host/**`, `imp/**`,
   `ui/tmux/**`, or downstream internal dirs)**
   `[enforced: doctor.sh, imp/tests/architecture_test.rs]`
   -> Obtain explicit owner approval (`IMPROMPTU_OWNER_APPROVED_CORE=1`), pass
   `architecture_test`, and update the owning directory `README.md`.
5. **Touch `ui/tmux/src/**` or `ui/tmux/assets/index.html`**
   `[enforced: doctor.sh tmux-minimality]`
   -> Stay `<= 1,500` total Rust src LOC (`<= 450` LOC in `index.html`), keep
   zero workspace/SQLite deps and zero domain/PTY tokens, keep
   `TmuxEngine.state` private, and update `ui/tmux/README.md`.
6. **Touch any directory with an owning `README.md`** (`core/`, `imp/`,
   `eval/`, `ui/`, `ui/tmux/`, `plugins/<name>/`, or root `Cargo.toml`)
   `[enforced: doctor.sh]`
   -> Update the corresponding `README.md` in the same change.
7. **Touch `Store` ORM tables (`store_table!`) or schema** `[convention]`
   -> Update `ensure_*_tables` in the owning plugin,
   `AgentServices::ensure_store_tables` (`plugins/services/src/lib.rs`),
   `ui/` initialization, and `host::plugin` table allowlists if exposed to
   OOP widgets.
8. **Touch `Event::kind`, `plugin_state` keys, or `trusted` keys**
   `[convention]`
   -> Search and update all cross-crate producers and subscribers (for
   example `"models.refresh"`, `"quota.updated"`, `"model_hint"`,
   `"skills.state"`, `"config_path"`).
9. **Touch `[panes]`, `[windows]`, `[tools]`, `[skills]`, or `[plugins]`
   config sections** `[convention]`
   -> Check `ui/src/config.rs` (`build_config_schema` /
   `validate_combined_config`), `host/src/config/assets.rs`,
   `plugins/skills/src/lib.rs`, and `host/src/plugin/discovery.rs`.
10. **Touch any OSS path (`core/`, `host/`, `imp/`, `eval/`, `ui/`, `plugins/`,
    `verifiers/`, root docs)** `[enforced: verifiers/pre_push_audit.sh]`
    -> Keep zero internal paths, hosts, handles, or secrets anywhere in OSS
    files and verify with `./verifiers/pre_push_audit.sh`.
11. **Land changes affecting installed agent or UI binaries** `[convention]`
    -> Rebuild local binaries (`imp` and host binaries), restart any running
    local UI service, and verify live HTTP health before reporting done.
