---
title: "ADR 0002: Keep Out-of-Process Execution; Retire `oop` Naming"
status: active
summary: Keep out-of-process execution; retire legacy `oop` naming.
updated: 2027-01-01
---

# ADR 0002: Keep Out-of-Process Execution; Retire `oop` Naming

-   **Status:** Active -- supersedes the initial 2027-01-01 runtime-removal
    revision (Phase 1 specs, skills, and README prose cleanup complete; Phase 2
    runtime rename pending)
-   **Date:** 2027-01-01
-   **Supersedes:** Initial 2027-01-01 revision of ADR 0002 (*"Remove
    Out-of-Process (OOP) Plugins"*), before any runtime deletion landed. This
    file stays at `specs/adr/0002-remove-oop-plugins.md` to preserve ADR
    numbering and existing links.
-   **Owner ruling:** `post-171699` (2027-01-01): *"I'm not saying remove OOP
    the idea, just the naming"*; execution approved in `post-172210`
    (2027-01-01).
-   **Scope:** Naming-only (`0` runtime behavior changes, `0` deleted binaries,
    `0` removed transports). Placed under `specs/adr/` matching
    `^specs/adr/[a-z0-9][a-z0-9_-]*\.md$` (`tools/verify/doctor.sh:10304`) and
    indexed in `specs/README.md:172` outside the top-level `## Index` bijection.
-   **Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` follow RFC 2119.
    Every `file:line` citation and count is verified against OSS repository
    `HEAD` as of 2027-01-01 (excluding `dist/`, `target/`, `node_modules/`, and
    downstream vendor overlays).

Impromptu **keeps 100% of out-of-process execution and RPC isolation intact** as
permanent architecture. This ADR supersedes the earlier plan to delete
out-of-process plugins, standalone `impromptu-*` binaries, and stdio NDJSON RPC,
and scopes ADR 0002 strictly to retiring the legacy `oop` / `OOP` / `Oop`
acronym across documentation, specs, skills, comments, and (in a dedicated
Phase 2 runtime rename) files, symbols, and `oop.*` / `oop_*` identifiers.

--------------------------------------------------------------------------------

## 1. Context & Supersession

The initial 2027-01-01 revision of ADR 0002 proposed deleting child-process
plugin spawning, stdio NDJSON plugin servers, standalone `impromptu-*` plugin
binaries, `plugin.toml` executable fields, and standalone Store/PostgreSQL stdio
servers. In `post-171699`, the owner clarified the intent before any
implementation change landed:

> "I'm not saying remove OOP the idea, just the naming"

Implementation of the removal plan was halted immediately; zero binaries,
transports, or out-of-process capabilities were removed. The owner then approved
proceeding with the naming-only revision and prose cleanup (`post-172210`).

Retiring the `oop` / `OOP` / `Oop` acronym solves two concrete readability
problems without altering runtime architecture:

1.  **Ambiguous jargon:** In general software engineering, `OOP` reads as
    "object-oriented programming", not "out-of-process". Readers and package
    authors have to learn an unnecessary local abbreviation.
2.  **Misleading transport labels:** Impromptu runs the same `core::rpc` plugin
    contract both in-process (`InprocFactory` over `tokio::io::duplex`) and
    out-of-process (child executables over stdio NDJSON). Legacy names such as
    `imp/src/wiring/oop.rs`, `packages/models/src/oop_bin.rs`, `OopModelRouter`,
    `AgentOopPluginsState`, `load_oop_store_plugins`, `oop.tape`, and `oop.turn`
    label shared or transport-agnostic plugin machinery as `oop` even when a
    plugin runs in-process.

Any separate structural cleanup noted in the superseded draft (for example,
deduplicating binary-locator helpers or retiring unused descriptor tables) is
**not** authorized by this ADR and requires its own scoped proposal.

--------------------------------------------------------------------------------

## 2. Decision: Keep 100% of Out-of-Process Execution Intact

Out-of-process, subprocess, and isolated-process execution is **permanent
architecture, NOT deprecated** (`post-171699`). Changes implementing ADR 0002
`MUST NOT` remove, disable, or weaken any capability listed below.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Retained Capability | Representative OSS Locations | ADR 0002 Disposition |
|---|---|---|
| Child-process plugin spawning & manifests | `ChildProcessGroup::spawn` (`core/src/plugin/supervisor.rs:1125`), `plugin.toml` `cmd`/`args`/`cwd`/`handshake*` (46 OSS `plugin.toml` files), binary-locator helpers, `IMP_*` locator env vars, one-shot command hooks | **KEEP 100% intact** |
| Stdio NDJSON `core::rpc` transport | `RpcPeer::stdio` (`core/src/rpc/transport/mod.rs:115`), `RpcPeer::serve_stdio` (`core/src/rpc/transport/mod.rs:279`), `PluginBuilder::serve_stdio` (`core/src/plugin/builder.rs:451`), `run_*_stdio*` entrypoints | **KEEP 100% intact** |
| In-process `core::rpc` transport | `InprocFactory` (`core/src/plugin/inproc.rs:14`), `tokio::io::duplex(INPROC_DUPLEX_BUFFER_BYTES)` (`core/src/plugin/supervisor.rs:1184`), `PluginBuilder::serve_io` (`core/src/plugin/builder.rs:455`), `imp/src/builtins.rs`, `clients/mobile/rust/src/runtime.rs` | **KEEP 100% intact** |
| Standalone & dual-purpose plugin binaries | All `impromptu-*` binaries (including `packages/flywheel/src/bin/impromptu_flywheel.rs`, `state/store/src/bin/impromptu_store.rs`, `state/postgres/src/bin/postgres_store.rs`), `*_host_bin` test binaries, and shell RPC stubs | **KEEP 100% intact** |
| Store & PostgreSQL stdio/subprocess surfaces | `state/store/src/rpc_server/runners.rs`, `state/store/src/rpc_backend.rs`, `state/postgres/src/rpc_stdio.rs`, `state/postgres/src/oop_driver.rs` | **KEEP 100% intact** (rename `oop_driver` / `OopPgDriver` only in Phase 2) |
| Adjacent isolation & transports | `imp state --listen` Unix-socket daemon, Store HTTP/SSE, MCP/ACP and external CLI harnesses, shell/browser tools, OS sandbox, strict-CSP `<imp-frame>` | **KEEP 100% intact** |
| Out-of-process parity & contract tests | All `tests/oop_*.rs`, `rpc_contract_test.rs`, and sibling subprocess/CDP suites | **KEEP 100% intact** (rename `oop`-named files/symbols only in Phase 2) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 3. Canonical Replacement Terminology

New docs, specs, skills, comments, and identifiers `MUST NOT` introduce `oop`,
`OOP`, or `Oop` (outside the compatibility exceptions in Section 5). Choose the
replacement that matches the actual boundary:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Meaning / Context | Canonical Prose Term | Canonical Code Pattern | Examples |
|---|---|---|---|
| Transport-agnostic plugin or package (in-process or out-of-process) | **plugin** / **package** (drop `oop`) | Drop `oop_` / `Oop`, or use `plugin` / `Plugin` | `OopModelRouter` -> `PluginModelRouter`, `AgentOopPluginsState` -> `AgentPluginsState`, `load_oop_store_plugins` -> `load_store_plugins`, `oop_toml` -> `config_toml`, `oop.<name>` -> `plugin.<name>` |
| Execution across an OS process boundary (general prose) | **out-of-process** | Prefer `subprocess` or `external` in identifiers | "out-of-process plugin", "out-of-process execution", "out-of-process RPC" |
| Spawned child process, driver, or child lifecycle | **subprocess** | `subprocess` / `Subprocess` | `OopPgDriver` -> `SubprocessPgDriver`, `oop_driver.rs` -> `subprocess_driver.rs`, `oop_driver_fallback` -> `subprocess_driver_fallback`, "subprocess restart" |
| Third-party, drop-in, or non-compiled-in component | **external** | `external` / `External` | "external plugin", "external `store/*` backend", `ResolvedStoreBackend::Oop` -> `ResolvedStoreBackend::External` (or `Subprocess`) |
| Fault, memory, or security isolation emphasis | **isolated process** | N/A (prose) | "isolated process", "isolated out-of-process coordinator" |
| Wire or protocol boundary specifically | **RPC** / **stdio RPC** | `rpc` / `RPC` / `stdio` | `MAX_OOP_COMMAND_TIMEOUT_SECS` -> `MAX_RPC_COMMAND_TIMEOUT_SECS`, `OOP_COALESCE_INTERVAL` -> `RPC_COALESCE_INTERVAL` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Additional naming rules:

-   **Keep accurate `stdio` and child-process names:** Identifiers such as
    `packages/tape/src/stdio_plugin.rs`, `state/postgres/src/rpc_stdio.rs`,
    `serve_stdio`, `run_stdio_plugin*`, and `PluginChildHandle` do not contain
    `oop` and accurately describe retained execution; do not rename them under
    ADR 0002.
-   **Preserve `core::Plugin` struct naming:** Per `AGENTS.md` Section 1,
    `core::Plugin` structs keep bare domain nouns (never `*Plugin`).
-   **Do not falsify live identifiers in docs:** Until Phase 2 renames a live
    symbol, file, table, or wire key, documentation `MUST` continue to cite the
    exact live identifier in backticks while removing surrounding prose `OOP`
    jargon.
-   **Unrelated substrings:** Words such as `loop`, `noop`, and `coop` are
    unrelated. For Chromium's out-of-process iframe acronym (`OOPIF`), prefer
    "out-of-process iframe" in prose.

--------------------------------------------------------------------------------

## 4. Live-HEAD `oop` Identifier Inventory (OSS Workspace)

All counts below were collected against OSS repository `HEAD` (2027-01-01) with
the case-sensitive token pattern (excluding `loop`, `noop`, `coop`, and
`OOPIF`):

```text
(?:^|(?<=[^A-Za-z]))(?:oop|OOP|Oop)(?=[^A-Za-z]|$)|(?:^|(?<=[^A-Za-z]))Oop(?=[A-Z])|(?<=[a-z])(?:Oop|OOP)(?=[^a-z]|$)
```

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| OSS Surface | Files | Hit Lines | Notes |
|---|---|---|---|
| `oop`-named Rust files | 10 | 16,388 LOC total | 5 under `src/`, 5 under `tests/` (Section 4.2); excludes this ADR's filename |
| `src/**/*.rs` with code hits | 76 | 574 (621 tokens) | Includes inline `#[cfg(test)]` blocks and 2 `src/*_tests.rs` files (Appendix A) |
| `src/**/*.rs` comment-only hits | 79 | 129 | Additional files with `oop`/`OOP`/`Oop` only in comments |
| Production TS/JS/Swift | 2 | 2 | `frame_commit.ts:51`, `message_status.ts:56` (Section 4.4) |
| `Cargo.toml`, `BUILD`, `specs/feature-map.toml` | 16 | 30 code, 6 comment | `0` hits in all 46 OSS `plugin.toml` files (Section 4.4) |
| Verifier scripts (`tools/verify/`) | 2 | 30 code, 1 comment | `doctor.sh` and `_path_guards.py` (Section 4.4) |
| Rust test files (`**/tests/**/*.rs`) | 125 | 1770 | Code + comments, including the 5 `tests/oop_*.rs` files |
| TS/JS test files | 14 | 289 | Code + comments |
| Phase 1 in-fence Markdown (post-cleanup) | 15 | 25 | `0` prose hits; 18 live, 3 ADR 0002 filename/index, 4 historical literals (Section 4.5) |
| Out-of-fence OSS Markdown (deferred) | 12 | 42 | Plus 1 historical hit in `specs/adr/0001-unified-actors-and-tenancy.md:1118` (Section 4.6) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.1 Live Wire, Hook, State, Table, Config & Message Strings

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Identifier / Literal | Kind | Live OSS Location(s) | Proposed Phase 2 Action |
|---|---|---|---|
| `"oop.widgets"`, `"oop.layouts"`, `"oop.plugins"` | `Context` state-array keys | `core/src/plugin/exec.rs:40-42` (used at `:839-841`) | Rename to `"plugin.{widgets,layouts,plugins}"` |
| `"oop.reap"` | `app.shutdown` `Func` name | `core/src/plugin/exec.rs:703` | Rename to `"plugin.reap"` |
| `"oop.config_error"` | `turn.start` `Func` name | `core/src/plugin/exec.rs:733` | Rename to `"plugin.config_error"` |
| `"oop.{plugin_name}"` / `"oop.{}"` | Dynamic callback `Func` name & rerun prefix | `core/src/plugin/exec.rs:48`, `packages/turn/src/plugin/runtime/callback_reg.rs:387`, `state/store/src/plugin_bridge.rs:1300` | Rename to `"plugin.{name}"` (see Section 5 for rerun/replay compat) |
| `"oop.{}.skills"` | Dynamic `turn.start` skill `Func` name | `packages/turn/src/plugin/runtime/stream.rs:195` | Rename to `"plugin.{name}.skills"` |
| `"oop.tape"` | Hardcoded `Func` name check | `packages/swarm/src/spawn/inproc.rs:644`, `packages/tape/src/lib.rs:125,762`, `packages/tape/src/replay.rs:303` | Rename to `"plugin.tape"`; keep `"oop.tape"` read-only in `replay.rs:303` (Section 5) |
| `"oop.turn"` | Hardcoded `Func` name check | `packages/turn/src/lib.rs:328` | Rename to `"plugin.turn"` |
| `"oop_widgets"`, `"oop_layouts"` | Store ORM tables & reserved denylists | `packages/services/src/plugin_bridge.rs:196,222` (published via `:585,593,623,1012`); denylists at `core/src/plugin/validate.rs:32-33`, `core/src/state/approval.rs:95-96`, `imp/src/store_seed.rs:178-179,258`, `clients/web/components/frame_commit.ts:51` | Rename active tables to `"plugin_widgets"` / `"plugin_layouts"` (with migration if kept); **retain** old names in denylists (Section 5) |
| `"idx_oop_widgets_plugin"`, `"idx_oop_layouts_plugin"` | Store ORM index names | `packages/services/src/plugin_bridge.rs:210,232` | Rename to `"idx_plugin_{widgets,layouts}_plugin"` with table rename |
| `"persist_oop_plugins"` | `Context::trusted()` boolean key | `packages/services/src/plugin_host/mod.rs:599`, `packages/turn/src/plugin/bridge.rs:148` | Rename to `"persist_plugins"` (in lockstep with downstream overlays) |
| `"oop_plugins"` | `StartupDiagnostic.source` | `packages/services/src/services.rs:319,821,1018` (asserted at `imp/tests/services_test.rs:112`) | Rename to `"plugins"` |
| `TipCategory::OopPlugin` (`"oop_plugin"`) | `serde(rename_all = "snake_case")` + `JsonSchema` enum variant | `packages/insights/src/friction.rs:72,709,711` | Rename to `PluginTool` (or `ExternalPlugin`); add `#[serde(alias = "oop_plugin")]` if persisted JSON exists |
| `"oop_driver_fallback"` | `Debug` struct field label | `state/postgres/src/server.rs:99` | Rename to `"subprocess_driver_fallback"` |
| `"oop"` / `[plugins.oop]` / `[stores.<alias>.plugins.oop]` | Legacy config rejection guards | `core/src/plugin/manifest.rs:30,35,52,92,94`, `imp/src/cli/plugin_toml.rs:41,43,57,60`, `packages/services/src/plugin_config.rs:23,25` | **Keep** fail-closed rejection (Section 5) |
| `"no OOP model provider matched"` | Error string (paired with UI regex) | `packages/models/src/plugin_model.rs:399`; `MISSING_MODEL_RE` at `packages/swarm/ui/message_status.ts:56` | Change to `"no plugin model provider matched"` or `"no model provider matched"` (sync `MISSING_MODEL_RE`) |
| Other production error/tip strings | User-facing diagnostics | `imp/src/store_server.rs:1517,1541`, `packages/insights/src/friction.rs:712-713`, `packages/models/src/advisor.rs:1072`, `packages/models/src/oop_bin.rs:1598` | Replace `OOP` / `OopModelRouter` with canonical wording |
| `IMP_TEST_OOP_PDEATHSIG_CFG` | Test-only env var | `packages/turn/tests/process_test.rs:179` | Rename to `IMP_TEST_SUBPROCESS_PDEATHSIG_CFG` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Notes on absent literals verified at `HEAD`:

-   `oop.rbac` has `0` hardcoded occurrences in OSS; when the `rbac` plugin is
    loaded, its callback name is produced dynamically by `"oop.{}"` above.
-   There are `0` `oop` keys or values in any of the 46 OSS `plugin.toml`
    manifests, `0` `--*oop*` CLI flags, and `0` production `IMP_*OOP*`
    environment variables.
-   `packages/models/src/oop_bin.rs:2714` also carries the `#[path =
    "oop_bin_tests.rs"]` attribute, which updates alongside the file rename in
    Section 4.2.

### 4.2 All 10 `oop`-Named OSS Rust Files

All proposed target paths below were verified free (no collision) at `HEAD`.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Current Path | LOC | Proposed Phase 2 Path | Notes |
|---|---|---|---|
| `imp/src/wiring/oop.rs` | 705 | `imp/src/wiring/plugins.rs` | Protected root (`imp/`) |
| `packages/gemini/src/oop_bin.rs` | 422 | `packages/gemini/src/plugin_server.rs` | `packages/gemini/src/plugin.rs` already exists |
| `packages/models/src/oop_bin.rs` | 2,715 | `packages/models/src/plugin.rs` | Update `tools/verify/doctor.sh:2339` |
| `packages/models/src/oop_bin_tests.rs` | 1,872 | `packages/models/src/plugin_tests.rs` | Update `#[path]` at `oop_bin.rs:2714` |
| `state/postgres/src/oop_driver.rs` | 1,476 | `state/postgres/src/subprocess_driver.rs` | Keep subprocess driver behavior intact |
| `agent/tests/oop_bridge_test.rs` | 1,235 | `agent/tests/plugin_bridge_test.rs` | Update `agent/Cargo.toml` and `agent/BUILD` |
| `packages/swarm/tests/oop_bridge_test.rs` | 325 | `packages/swarm/tests/plugin_bridge_test.rs` | Update `packages/swarm/Cargo.toml` and `BUILD` |
| `packages/swarm/tests/oop_parity_test.rs` | 2,566 | `packages/swarm/tests/plugin_parity_test.rs` | Update `packages/swarm/Cargo.toml`, `BUILD`, and root `BUILD:92` |
| `packages/tape/tests/oop_tape_test.rs` | 2,815 | `packages/tape/tests/tape_plugin_test.rs` | Update `packages/tape/BUILD:140` and `specs/feature-map.toml:554` |
| `packages/tasks/tests/oop_parity_test.rs` | 2,257 | `packages/tasks/tests/plugin_parity_test.rs` | Update `packages/tasks/Cargo.toml`, `BUILD`, `specs/feature-map.toml:569`, and `packages/tasks/src/tools.rs:2334` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.3 Public & Cross-Module Rust Symbols

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Current Symbol | Location (and Re-exports) | Proposed Phase 2 Replacement |
|---|---|---|
| `PluginSpec::is_agent_oop_eligible` | `core/src/plugin/manifest.rs:805` | `is_agent_eligible` |
| `PluginSpec::is_store_oop_eligible` | `core/src/plugin/manifest.rs:812` | `is_store_eligible` |
| `RuntimeBridge::persist_oop_plugins` | `core/src/plugin/mod.rs:116` (impl `packages/turn/src/plugin/bridge.rs:147`) | `persist_plugins` |
| `resolve_effective_oop_specs` | `imp/src/wiring/oop.rs:276` (`imp/src/wiring.rs:9`, `imp/src/lib.rs:492`) | `resolve_effective_plugin_specs` |
| `ResolvedStoreBackend::Oop` / `is_oop` | `imp/src/store_server.rs:381,399` | `ResolvedStoreBackend::External` (or `Subprocess`) / `is_external` (or `is_subprocess`) |
| `postgres_backend_entry(oop_driver_fallback)` | `imp/src/store_server.rs:311` (also `StoreBackendDriver::Postgres` `:240`) | `subprocess_driver_fallback` |
| `impromptu_gemini::oop_bin` | `packages/gemini/src/lib.rs:9,21` | `plugin_server` |
| `TipCategory::OopPlugin` | `packages/insights/src/friction.rs:72` | `PluginTool` (or `ExternalPlugin`) |
| `impromptu_models::oop_bin` | `packages/models/src/lib.rs:14,97` | `plugin` |
| `OopModelRouter` | `packages/models/src/plugin_model.rs:293` (`packages/models/src/lib.rs:25`) | `PluginModelRouter` |
| `ToollessJudgeHandles::oop_router` | `packages/models/src/auto_mode_judge.rs:20` | `plugin_router` |
| `oop_widgets_table_decl` / `oop_layouts_table_decl` | `packages/services/src/plugin_bridge.rs:194,220` | `plugin_widgets_table_decl` / `plugin_layouts_table_decl` |
| `DefaultPluginEntry::oop_toml` | `packages/services/src/plugin_config.rs:294` | `config_toml` |
| `build_rbac_oop_plugin` | `packages/services/src/rbac.rs:2094` | `build_rbac_plugin` |
| `AgentOopPluginsState` / `AgentServices::oop_plugins` | `packages/services/src/services.rs:284,302` (`imp/src/lib.rs:107`) | `AgentPluginsState` / `plugins` |
| `build_oop_store_plugin{,_with_host}` | `packages/swarm/src/lib.rs:1181,1196` | `build_store_plugin{,_with_host}` |
| `attach_oop_swarm_domain_tools{,_with_host}` | `packages/swarm/src/tools.rs:1080,1088` | `attach_swarm_domain_tools{,_with_host}` |
| `OopPluginHandle` | `packages/turn/src/plugin/bridge.rs:319` (`packages/turn/src/plugin/mod.rs:33`) | `PluginHandle` |
| `oop_driver` / `OopPgDriver` | `state/postgres/src/lib.rs:18,76`, `state/postgres/src/oop_driver.rs:731` | `subprocess_driver` / `SubprocessPgDriver` |
| `PostgresStoreOptions::oop_driver_fallback` / `with_oop_driver_fallback` | `state/postgres/src/server.rs:77,156` | `subprocess_driver_fallback` / `with_subprocess_driver_fallback` |
| `StoreHooks::reload_oop_configs` | `state/store/src/hooks.rs:662` | `reload_plugin_configs` |
| `StoreHooks::load_oop_store_plugins` | `state/store/src/hooks.rs:701` | `load_store_plugins` |
| `StoreHooks::install_oop_plugins` | `state/store/src/hooks.rs:739` | `install_plugins` |
| `StoreHooks::shutdown_oop_plugins` | `state/store/src/hooks.rs:846` | `shutdown_plugins` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Private and `pub(crate)` items (such as `OopPluginWireOpts`, `OopWireState`,
`OopStoreOpener`, `GeminiOopState`, `GrokOopState`, `OopIoHooks`,
`OopVirtualInFlight`, `OopRuntime`, `OopState`, `OopSwarmToolCtx`,
`OopPartition{Slot,Config,Manager}`, `OopPg{Tx,Listener}`, `OopToolState`,
`MAX_OOP_COMMAND_TIMEOUT_SECS`, `OOP_COALESCE_{INTERVAL,MAX_BYTES}`, and
`OOP_{WIDGETS,LAYOUTS,PLUGINS}_KEY`) are covered by the full 76-file
index in Appendix A.

### 4.4 TypeScript, Manifests, `BUILD`, and Verifier References

-   **Production TypeScript (2 files):**
    -   `clients/web/components/frame_commit.ts:51` (`CORE_TBL` reserves
        `oop_widgets` and `oop_layouts`; rebuild its compiled bundle when
        editing).
    -   `packages/swarm/ui/message_status.ts:56` (`MISSING_MODEL_RE` matches
        `\bno (?:oop )?model\b...`).
-   **Verifier scripts (2 files):**
    -   `tools/verify/doctor.sh`: 29 code lines and 1
        comment line (listed in the table below). Key gates tied to live symbol
        names are `:2339` (`impromptu_models::oop_bin`), `:8544` (`oop_toml:`),
        and `:12123,12873,13062` (`load_oop_store_plugins`).
    -   `tools/verify/_path_guards.py:1862` (diagnostic message string).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Manifest / Build / Verifier File | Code Lines | Comment Lines |
|---|---|---|
| `BUILD` | 92 | -- |
| `agent/BUILD` | 112, 114, 115 | -- |
| `agent/Cargo.toml` | 53, 54 | -- |
| `imp/BUILD` | 135 | -- |
| `packages/gemini/BUILD` | 23 | 32 |
| `packages/grok/BUILD` | -- | 27 |
| `packages/models/BUILD` | 48, 49, 197, 198 | 35 |
| `packages/services/BUILD` | -- | 21, 22 |
| `packages/swarm/BUILD` | 183, 186, 191, 306, 308, 309 | -- |
| `packages/swarm/Cargo.toml` | 61, 65, 66 | -- |
| `packages/tape/BUILD` | 140 | -- |
| `packages/tasks/BUILD` | 136, 138, 139 | -- |
| `packages/tasks/Cargo.toml` | 17, 18 | -- |
| `packages/turn/BUILD` | -- | 19 |
| `specs/feature-map.toml` | 554, 569 | -- |
| `state/postgres/BUILD` | 34 | -- |
| `tools/verify/_path_guards.py` | 1862 | -- |
| `tools/verify/doctor.sh` | 2339, 8544, 12122, 12123, 12126, 12503, 12506, 12751, 12753, 12755, 12768, 12774, 12872, 12873, 12874, 12927, 12928, 12930, 12936, 12937, 12938, 12939, 13062, 13067, 13068, 13111, 13112, 13162, 13163 | 12017 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.5 Retained Backticked Literals in Phase 1 Docs

After Phase 1 cleanup, `README.md`, `skills/**/*.md`, `packages/*/README.md`,
and `specs/**/*.md` (excluding `specs/adr/0001*` and this ADR; no separate
top-level documentation directory exists) contain **`0` prose `OOP`/`oop`
hits**. Exactly 25 lines
across 15 files retain verbatim backticked tokens (plus the Markdown link target
for this ADR in `specs/README.md:172`):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Line(s) | Retained Token(s) | Category |
|---|---|---|---|
| `packages/models/README.md` | 38 | `src/oop_bin.rs` | Live file path (update in Phase 2b) |
| `packages/services/README.md` | 34 | `"oop_widgets"`, `"oop_layouts"` | Live Store tables (update in Phase 2b) |
| `packages/tape/README.md` | 77 | `tests/oop_tape_test.rs` | Live test path (update in Phase 2b) |
| `packages/turn/README.md` | 10 | `oop.turn` | Live `Func` name (update in Phase 2d) |
| `specs/agent-types.md` | 102 | `oop_widgets`, `oop_layouts` | Live Store tables (update in Phase 2b) |
| `specs/blocks.md` | 303 | `oop_widgets`, `oop_layouts` | Live reserved tables (update in Phase 2b/2d) |
| `specs/computer-use.md` | 154, 169, 609, 634, 869 | `imp/src/wiring/oop.rs` | Live file path (update in Phase 2d) |
| `specs/meta-muse.md` | 139 | `OopModelRouter` | Live Rust struct (update in Phase 2b) |
| `specs/service-topology.md` | 1179 | `load_oop_store_plugins` | Live Rust fn (update in Phase 2c) |
| `specs/store.md` | 330, 452, 477 | `with_oop_driver_fallback`, `load_oop_store_plugins`, `OopPgDriver` | Live Rust symbols (update in Phase 2c) |
| `specs/tool-access.md` | 255, 287 | `oop_widgets`, `oop_layouts` | Live Store tables (update in Phase 2b) |
| `specs/README.md` | 172 | `adr/0002-remove-oop-plugins.md`, `oop` | ADR 0002 index row & link target |
| `specs/adr/0003-ui-feature-map-100-coverage.md` | 136, 1834 | `specs/adr/0002-remove-oop-plugins.md` | ADR 0002 filename reference |
| `specs/packages.md` | 2541 | `oop` | Historical removed `scaffold.py` flavor |
| `specs/service-topology.md` | 1985 | `/themes/oop/{plugin}/{file}` | Historical 2026-12-25 route migration row |
| `specs/workbench.md` | 3010, 3042 | `oop`, `scaffold.py --flavor {asset,oop,inproc}` | Historical removed `scaffold.py` flag |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.6 Deferred Out-of-Fence OSS Markdown Files

These 12 OSS Markdown files (42 hit lines) sit outside the Phase 1 file fence
and are scheduled for Phase 2a, alongside 1 historical hit retained in ADR 0001:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hit Lines | Line Numbers | Disposition |
|---|---|---|---|
| `ARCHITECTURE.md` | 4 | 198, 202, 282, 329 | Clean in Phase 2a |
| `packages/README.md` | 17 | 87, 122, 133, 140, 150, 164, 169, 175, 190, 195, 207, 214, 234, 245, 252, 267, 288 | Clean in Phase 2a |
| `clients/web/SPEC.md` | 2 | 85, 1592 | Clean in Phase 2a |
| `clients/web/skills/construct-view/references/grammar-and-lifecycle.md` | 1 | 390 | Clean in Phase 2a |
| `packages/flywheel/skills/flywheel/references/kernel.md` | 3 | 197, 237, 250 | Clean in Phase 2a |
| `packages/flywheel/skills/flywheel/references/store.md` | 6 | 34, 148, 192, 197, 201, 227 | Clean in Phase 2a |
| `packages/flywheel/skills/flywheel/references/swarm.md` | 1 | 17 | Clean in Phase 2a |
| `packages/flywheel/skills/flywheel/references/ui-architecture.md` | 1 | 53 | Clean in Phase 2a |
| `packages/flywheel/skills/flywheel/references/ui.md` | 4 | 48, 246, 266, 267 | Clean in Phase 2a |
| `state/README.md` | 1 | 16 | Clean in Phase 2a |
| `state/postgres/README.md` | 1 | 100 | Clean in Phase 2a |
| `state/store/skills/store/SKILL.md` | 1 | 53 | Clean in Phase 2a |
| `specs/adr/0001-unified-actors-and-tenancy.md` | 1 | 1118 | Keep (historical ADR record) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 5. Compatibility & Migration Invariants (Phase 2)

1.  **Reserved Store table denylists:** When renaming `"oop_widgets"` and
    `"oop_layouts"` (or migrating existing rows), Phase 2 `MUST` keep both
    legacy names in the reserved/protected-table denylists
    (`core/src/plugin/validate.rs:32-33`, `core/src/state/approval.rs:95-96`,
    `imp/src/store_seed.rs:178-179,258`, and
    `clients/web/components/frame_commit.ts:51`) alongside the new names so
    untrusted plugins or `<imp-frame>` guests cannot claim leftover tables in
    existing `store.db` files.
2.  **Historical tape JSONL replay & rerun targets:** When renaming live hook
    names from `oop.<name>` to `plugin.<name>`, Phase 2 `MUST` keep `"oop.tape"`
    as a read-only skip filter alongside `"plugin.tape"` in
    `packages/tape/src/replay.rs:303` so existing `.jsonl` tapes still replay,
    and `SHOULD` verify whether `matches_rerun_target`
    (`core/src/plugin/exec.rs:48`) needs a read-only fallback for recorded
    `oop.<name>` targets.
3.  **Legacy `[plugins.oop]` rejection guards:** Phase 2 `MUST` keep the
    fail-closed rejections of `[plugins.oop]` and
    `[stores.<alias>.plugins.oop]`
    (`core/src/plugin/manifest.rs:30,35,52,92,94`,
    `imp/src/cli/plugin_toml.rs:41,43,57,60`,
    `packages/services/src/plugin_config.rs:23,25`) so stale configs fail with
    an actionable message instead of silently configuring a plugin named `oop`.
4.  **Serialized enum & UI error matching:** Before renaming
    `TipCategory::OopPlugin` (`packages/insights/src/friction.rs:72`), check for
    persisted `"oop_plugin"` JSON and add `#[serde(alias = "oop_plugin")]` if
    any exists. When changing `"no OOP model provider matched"`
    (`packages/models/src/plugin_model.rs:399`), keep
    `MISSING_MODEL_RE` (`packages/swarm/ui/message_status.ts:56`) matching both
    the new string and any previously persisted error strings (if switching to
    `"no plugin model provider matched"`, extend the regex accordingly).
5.  **Downstream overlays & protected roots:** Public symbol renames,
    `persist_oop_plugins`, and `oop.*` hook-name changes `MUST` land in lockstep
    with external Cargo consumers and downstream vendor overlays. Edits to
    `core/` and `imp/` require explicit owner sign-off
    (`IMPROMPTU_OWNER_APPROVED_CORE=1` / `IMPROMPTU_OWNER_APPROVED_IMP=1`).
6.  **Verifier & feature-map lockstep:** Update `tools/verify/doctor.sh`
    (`:2339`, `:8544`, `:12123`, `:12873`, `:13062`) and
    `specs/feature-map.toml` (`:554`, `:569`) in the same change as the symbols
    and test files they reference, and update the matching backticked doc lines
    in Section 4.5.

--------------------------------------------------------------------------------

## 6. Phased Execution Plan

-   **Phase 1 -- ADR supersession & in-fence prose cleanup (complete):**
    -   Rewrite `specs/adr/0002-remove-oop-plugins.md` to naming-only per
        `post-171699` and `post-172210`.
    -   Clean prose `OOP`/`oop` jargon across 30 `specs/**/*.md` files
        (excluding `specs/adr/0001*`; syncing `specs/README.md` summaries for
        `web.md`, `computer-use.md`, and ADR 0002, and updating ADR 0002
        references in `specs/adr/0003-ui-feature-map-100-coverage.md`), 2
        `skills/**/*.md` files, and 13 `packages/*/README.md` files
        (`README.md` already had `0` hits; `specs/meta-muse.md` and
        `packages/tape/README.md` contain only live backticked identifiers).
    -   Zero edits to Rust, TypeScript, `BUILD`, `Cargo.toml`, `plugin.toml`, or
        verifier scripts.
-   **Phase 2 -- Dedicated runtime & remaining-doc renames (pending, zero
    behavior change):**
    -   **Phase 2a (remaining docs):** Clean prose `OOP`/`oop` across the 12
        deferred OSS Markdown files in Section 4.6 (preserving live identifiers
        until renamed).
    -   **Phase 2b (`packages/*` and `agent/`):** Rename `oop_bin*.rs`, the 5
        `tests/oop_*.rs` files, package-level `Oop*`/`oop_*` symbols and
        comments, `TipCategory::OopPlugin`, `oop_widgets`/`oop_layouts` (adding
        the new table names to all 4 Section 5 reserved-table denylists before
        or in the same change, never after), `Cargo.toml`/`BUILD` entries,
        `specs/feature-map.toml`,
        `tools/verify/doctor.sh:2339,8544`, `tools/verify/_path_guards.py:1862`,
        and matching Section 4.5 doc references.
    -   **Phase 2c (`state/store/` and `state/postgres/`):** Rename
        `state/postgres/src/oop_driver.rs` -> `subprocess_driver.rs`,
        `OopPgDriver` -> `SubprocessPgDriver`, `oop_driver_fallback` ->
        `subprocess_driver_fallback`, `StoreHooks::*_oop_*`,
        `tools/verify/doctor.sh:12123,12873,13062`, and matching Section 4.5 doc
        references.
    -   **Phase 2d (`core/`, `imp/`, wire keys & ratchet):** With owner
        protected-root sign-off, rename `imp/src/wiring/oop.rs` ->
        `plugins.rs`, `resolve_effective_oop_specs`,
        `ResolvedStoreBackend::Oop`/`is_oop`,
        `PluginSpec::is_{agent,store}_oop_eligible`,
        `RuntimeBridge::persist_oop_plugins`, `oop.*` -> `plugin.*` hook/state
        keys, `clients/mobile/rust/src/runtime.rs` callers,
        `clients/web/components/frame_commit.ts` (if not already updated ahead
        of the `oop_widgets`/`oop_layouts` rename; keeping legacy reserved
        names), `packages/swarm/ui/message_status.ts`,
        remaining test/comment hits, downstream overlays, and matching Section
        4.5 doc references. Add a `doctor.sh` `no-oop-naming` ratchet
        allowlisting only Section 5 compatibility guards, `specs/adr/0001*`,
        this ADR, and the 4 historical doc literals in Section 4.5.

--------------------------------------------------------------------------------

## 7. Non-Goals

-   Removing, disabling, or deprecating out-of-process execution, subprocess
    spawning, stdio NDJSON RPC, `core::rpc`, standalone `impromptu-*` binaries,
    `plugin.toml` `cmd`/`args`/`cwd`/`handshake*`,
    `state/postgres/src/rpc_stdio.rs`, or the PostgreSQL subprocess driver.
-   Renaming `stdio`, `rpc`, or `PluginChildHandle` identifiers that do not
    contain `oop` and accurately describe retained transports.
-   Deduplicating binary-locator helpers, changing `plugin.toml` schemas, or
    dropping `publish_plugin_descriptors` behavior (out of scope; separate
    decision if pursued).
-   Renaming `specs/adr/0002-remove-oop-plugins.md` itself or rewriting
    historical `specs/adr/0001-unified-actors-and-tenancy.md`.

--------------------------------------------------------------------------------

## Appendix A: OSS `src/**/*.rs` Files Containing `oop` Code Hits

All 76 OSS `src/**/*.rs` files (574 code lines,
621 tokens, including inline `#[cfg(test)]` blocks and `src/*_tests.rs`)
matching the Section 4 token pattern outside comments:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Code Hit Lines | Line Numbers |
|---|---|---|
| `clients/mobile/rust/src/runtime.rs` | 4 | 197, 210, 265, 271 |
| `core/src/plugin/builder.rs` | 4 | 374, 447, 517, 523 |
| `core/src/plugin/discovery.rs` | 2 | 284, 290 |
| `core/src/plugin/exec.rs` | 14 | 40, 41, 42, 48, 159, 163, 692, 703, 713, 733, 839, 840, 841, 842 |
| `core/src/plugin/manifest.rs` | 10 | 27, 30, 33, 35, 50, 52, 92, 94, 805, 812 |
| `core/src/plugin/mod.rs` | 1 | 116 |
| `core/src/plugin/validate.rs` | 2 | 32, 33 |
| `core/src/state/approval.rs` | 2 | 95, 96 |
| `imp/src/builtins.rs` | 6 | 340, 349, 372, 522, 529, 534 |
| `imp/src/cli/inspect.rs` | 1 | 405 |
| `imp/src/cli/inspect/collect.rs` | 9 | 255, 256, 257, 269, 275, 335, 336, 449, 450 |
| `imp/src/cli/plugin/scaffold.rs` | 7 | 54, 57, 61, 62, 63, 66, 70 |
| `imp/src/cli/plugin_check.rs` | 4 | 182, 183, 184, 188 |
| `imp/src/cli/plugin_toml.rs` | 4 | 41, 43, 57, 60 |
| `imp/src/default_config.rs` | 30 | 146, 152, 158, 164, 170, 176, 182, 188, 194, 200, 206, 212, 218, 224, 230, 236, 242, 248, 254, 260, 266, 272, 278, 283, 289, 295, 301, 307, 313, 319 |
| `imp/src/lib.rs` | 8 | 107, 492, 956, 1004, 1030, 1281, 1284, 1285 |
| `imp/src/runtime/plugin_fs.rs` | 2 | 1033, 1039 |
| `imp/src/store_seed.rs` | 3 | 178, 179, 258 |
| `imp/src/store_server.rs` | 28 | 240, 311, 316, 381, 388, 399, 400, 498, 500, 578, 593, 600, 985, 989, 1143, 1148, 1199, 1200, 1444, 1445, 1511, 1517, 1522, 1541, 1860, 1863, 1923, 1932 |
| `imp/src/wiring.rs` | 8 | 3, 9, 11, 18, 224, 233, 236, 238 |
| `imp/src/wiring/oop.rs` | 40 | 3, 11, 220, 227, 232, 249, 276, 282, 284, 287, 390, 408, 413, 414, 415, 425, 436, 450, 508, 515, 516, 517, 518, 519, 520, 521, 522, 523, 528, 574, 578, 620, 622, 636, 669, 673, 681, 686, 695, 698 |
| `imp/src/wiring/setup.rs` | 12 | 1, 2, 3, 6, 9, 286, 309, 314, 322, 334, 341, 344 |
| `imp/src/wiring/store_swarm.rs` | 1 | 42 |
| `packages/codemode/src/lib.rs` | 10 | 83, 151, 275, 281, 290, 305, 333, 347, 383, 387 |
| `packages/computer/src/lib.rs` | 9 | 475, 483, 594, 996, 1012, 1090, 1130, 1155, 1167 |
| `packages/fs/src/host_io.rs` | 1 | 824 |
| `packages/fs/src/runtime.rs` | 2 | 594, 598 |
| `packages/gemini/src/lib.rs` | 2 | 9, 21 |
| `packages/gemini/src/oop_bin.rs` | 9 | 31, 42, 58, 79, 83, 87, 108, 185, 411 |
| `packages/git/src/lib.rs` | 4 | 358, 370, 397, 406 |
| `packages/grok/src/plugin.rs` | 7 | 439, 446, 458, 479, 483, 487, 552 |
| `packages/insights/src/friction.rs` | 5 | 72, 709, 711, 712, 713 |
| `packages/insights/src/lightbulb.rs` | 1 | 1354 |
| `packages/insights/src/tape_io.rs` | 4 | 1582, 1590, 1613, 1618 |
| `packages/models/src/advisor.rs` | 11 | 869, 874, 882, 889, 891, 892, 893, 990, 1068, 1069, 1072 |
| `packages/models/src/auto_mode_judge.rs` | 10 | 6, 20, 30, 32, 38, 41, 95, 96, 97, 98 |
| `packages/models/src/bin/impromptu_models.rs` | 1 | 3 |
| `packages/models/src/lib.rs` | 3 | 14, 25, 97 |
| `packages/models/src/oop_bin.rs` | 23 | 166, 171, 436, 515, 673, 1126, 1134, 1409, 1413, 1493, 1499, 1503, 1517, 1523, 1598, 1664, 1665, 1666, 1675, 1676, 1901, 1947, 2714 |
| `packages/models/src/oop_bin_tests.rs` | 23 | 53, 104, 115, 165, 296, 384, 403, 460, 539, 550, 553, 562, 572, 583, 592, 599, 618, 629, 635, 636, 846, 1270, 1561 |
| `packages/models/src/plugin_model.rs` | 15 | 293, 303, 399, 437, 520, 523, 533, 553, 588, 610, 642, 664, 670, 673, 716 |
| `packages/models/src/policy_tests.rs` | 14 | 17, 144, 173, 187, 190, 214, 228, 231, 232, 386, 400, 408, 416, 418 |
| `packages/services/src/bin/impromptu_rbac.rs` | 1 | 14 |
| `packages/services/src/local_io/mod.rs` | 1 | 487 |
| `packages/services/src/local_io/plugin_fs.rs` | 1 | 777 |
| `packages/services/src/plugin_bridge.rs` | 27 | 188, 194, 196, 200, 201, 202, 203, 204, 205, 206, 207, 210, 220, 222, 226, 227, 228, 229, 232, 593, 623, 1494, 1498, 1717, 1720, 1731, 1746 |
| `packages/services/src/plugin_config.rs` | 7 | 23, 25, 294, 505, 506, 508, 532 |
| `packages/services/src/plugin_host/mod.rs` | 2 | 599, 771 |
| `packages/services/src/rbac.rs` | 4 | 2060, 2094, 2131, 2142 |
| `packages/services/src/services.rs` | 7 | 284, 302, 319, 821, 1018, 1339, 1368 |
| `packages/shell/src/lib.rs` | 1 | 79 |
| `packages/shell/src/runtime.rs` | 8 | 230, 236, 627, 851, 921, 1341, 1342, 1343 |
| `packages/swarm/src/bin/impromptu_swarm.rs` | 3 | 7, 47, 54 |
| `packages/swarm/src/lib.rs` | 6 | 515, 1181, 1191, 1196, 1287, 1291 |
| `packages/swarm/src/spawn/inproc.rs` | 1 | 644 |
| `packages/swarm/src/tools.rs` | 42 | 703, 727, 756, 757, 782, 791, 801, 802, 819, 876, 935, 936, 952, 986, 1025, 1031, 1062, 1080, 1083, 1088, 1092, 1095, 1110, 1171, 1240, 1410, 1428, 1433, 1459, 1475, 1490, 1511, 1545, 1558, 1570, 1575, 1595, 1821, 1823, 1839, 1863, 1885 |
| `packages/tape/src/branch_state.rs` | 10 | 1023, 1031, 1055, 1056, 1059, 1063, 1064, 1127, 1147, 1435 |
| `packages/tape/src/lib.rs` | 2 | 125, 762 |
| `packages/tape/src/replay.rs` | 1 | 303 |
| `packages/tape/src/stdio_plugin.rs` | 3 | 4, 479, 593 |
| `packages/tasks/src/tools.rs` | 1 | 2334 |
| `packages/turn/src/lib.rs` | 1 | 328 |
| `packages/turn/src/plugin/bridge.rs` | 12 | 147, 148, 319, 325, 344, 346, 363, 364, 371, 372, 378, 379 |
| `packages/turn/src/plugin/builder.rs` | 4 | 414, 553, 633, 644 |
| `packages/turn/src/plugin/mod.rs` | 1 | 33 |
| `packages/turn/src/plugin/runtime/callback_reg.rs` | 3 | 387, 396, 562 |
| `packages/turn/src/plugin/runtime/stream.rs` | 11 | 16, 17, 32, 76, 81, 93, 96, 101, 105, 109, 195 |
| `packages/workspace/src/lib.rs` | 6 | 674, 682, 741, 754, 778, 796 |
| `state/postgres/src/lib.rs` | 2 | 18, 76 |
| `state/postgres/src/oop_driver.rs` | 11 | 731, 738, 838, 879, 910, 942, 949, 1029, 1038, 1045, 1055 |
| `state/postgres/src/server.rs` | 7 | 77, 99, 156, 157, 211, 579, 593 |
| `state/store/src/hooks.rs` | 15 | 199, 200, 273, 274, 632, 662, 664, 701, 707, 729, 739, 746, 846, 852, 2465 |
| `state/store/src/hooks/after_loop.rs` | 1 | 1468 |
| `state/store/src/plugin_bridge.rs` | 4 | 1300, 1780, 1874, 1877 |
| `state/store/src/rpc_backend.rs` | 2 | 2200, 2202 |
| `state/store/src/rpc_server.rs` | 10 | 270, 1288, 1316, 1329, 1624, 1625, 1676, 1691, 2519, 2526 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->
