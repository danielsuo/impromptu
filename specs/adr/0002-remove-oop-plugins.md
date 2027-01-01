---
title: "ADR 0002: Remove Out-of-Process (OOP) Plugins"
status: active
summary: Remove out-of-process (OOP) plugin runtime, binaries, and stdio RPC.
updated: 2027-01-01
---

# ADR 0002: Remove Out-of-Process (OOP) Plugins

-   **Status:** Accepted (Phase 0 specification; implementation pending in
    Phases 1--3)
-   **Date:** 2027-01-01
-   **Amends:** OOP plugin execution, `plugin.toml` `cmd`/`handshake`, and
    standalone plugin binary sections of `ARCHITECTURE.md`,
    `packages/README.md`, `specs/packages.md`, `specs/service-topology.md`,
    `specs/store.md`, `specs/computer-use.md`, `specs/web.md`, and sibling docs
    listed in Appendix A.8 (synced in Phase 3)
-   **Scope:** Specification only (`0` runtime code edits). Placed under
    `specs/adr/` matching `^specs/adr/[a-z0-9][a-z0-9_-]*\.md$`
    (`tools/verify/doctor.sh:10304`) and indexed in `specs/README.md:172`
    outside the top-level `## Index` bijection.
-   **Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` follow RFC 2119.
    Every `file:line` citation and count is verified against repository `HEAD`
    as of 2027-01-01.

Impromptu removes all out-of-process (OOP) plugin machinery: child-process
plugin spawning, stdio NDJSON plugin servers, one-shot plugin command hooks,
35 standalone `impromptu-*` plugin binaries (plus stdio modes on 2 retained
non-OOP binaries), 6 test-only `*_host_bin` binaries, 3 shell RPC stubs,
duplicated binary-locator helpers, `plugin.toml` executable fields,
standalone store stdio servers, OOP-only tests and verifier gates, and
residual `oop`/`Oop` naming. In-process `core::rpc` over `tokio::io::duplex`,
the shared-state `imp state --listen` Unix-socket daemon, Store HTTP/SSE,
MCP/ACP and external CLI harnesses, shell/browser tools, the OS sandbox, and
strict-CSP `<imp-frame>` UI overlays all remain intact.

--------------------------------------------------------------------------------

## 1. Context & Problem Statement

Impromptu originally hosted plugins as standalone child executables speaking
JSON-RPC 2.0 over stdio NDJSON. It has since moved to a single-binary model:
`install.sh:2086`, `.github/workflows/release.yml:1048`, and
`.github/workflows/release-cache-warm.yml:394` build and ship **only**
`cargo build ... -p impromptu --features ui --bin imp`. Zero `impromptu-*`
plugin binaries are packaged in OSS releases or cloud systemd units
(`tools/deploy/cloud/systemd/impromptu-backup.service:15` invokes
`imp serve state backup`).

Despite that shift, auditing live `HEAD` reveals a large, dead-or-duplicate
OOP plugin layer still compiled, tested, and maintained across the workspace:

1.  **37 OOP or dual-purpose `[[bin]]` targets (2,783 LOC):** 28 pure
    stdio-RPC wrappers (999 LOC) and 9 dual-purpose binaries (1,784 LOC), plus
    6 test-only `*_host_bin` `[[example]]` / `rust_binary` targets (146 LOC)
    and 3 POSIX shell `core::rpc` stubs (307 LOC). `imp/src/builtins.rs:28-89`
    already links 30 first-party plugins in-process; the other 7 already
    expose `run_plugin_io*` / `serve_io` entrypoints (Section 4.2).
2.  **Copy-pasted binary resolvers and one-shot runners:** 13 copies of
    `resolve_bare_plugin_exe` (~105 LOC each), 10 copies of
    `find_builtin_plugin_bin`, 13 `find_<pkg>_bin` functions (including
    68--101 LOC inline resolvers in `feedback`, `github`, and `tasks`), 3
    copies of `run_oneshot_command`, and 19 named OOP locator environment
    variables (plus dynamic `IMP_<NAME>_STORE_BIN`).
3.  **Zero live one-shot commands or `[runtime]`/`[rpc]` tables:** Across all
    45 OSS `plugin.toml` files, `0` declare `[[tools]].command`, `0` declare
    `[[callbacks]].command`, and `0` declare `[runtime]`, `[rpc]`,
    `[process]`, or `[exec]` tables. Yet 39 declare top-level `cmd = [...]`,
    40 declare `handshake = true`, and 37 declare
    `handshake_timeout_ms = 15000` solely to satisfy
    `BuiltinEntry::matches_cmd` (`core/src/plugin/inproc.rs:87-95`) and
    `tools/verify/doctor.sh:8525-8531`.
4.  **Duplicated standalone Store server and driver bridge:**
    `state/postgres/src/rpc_stdio.rs` (2,819 LOC) re-implements a standalone
    `contract:store@1` JSON-RPC server with its own `ProtectedWrites` and
    multi-user auth checks (accounting for 27 tenancy hits in
    `specs/adr/0001-unified-actors-and-tenancy.md:1991`, `:2088`, and
    `:2232`), even though in-process `imp` routes `PostgresStoreOpener`
    through `impromptu_store::rpc_server` (`imp/src/builtins.rs:464-477`).
    `state/postgres/src/oop_driver.rs` (1,476 LOC) adds a raw NDJSON
    `PgDriver` subprocess bridge unused by default Cargo builds
    (Section 4.3).
5.  **Write-only tables and fail-closed standalone CLIs:**
    `oop_widgets` and `oop_layouts`
    (`packages/services/src/plugin_bridge.rs:194-238`) are written by
    `publish_plugin_descriptors`
    (`packages/services/src/plugin_bridge.rs:585-655`) and have `0`
    production readers. Standalone `impromptu-swarm migrate`
    (`packages/swarm/src/migrate.rs:1800-1808`) and `impromptu-tasks migrate`
    (`packages/tasks/src/tools.rs:2119-2120`,
    `packages/tasks/tests/tasks_test.rs:5940-5949`) pass `host = None` and
    already fail closed on real stores.
6.  **Stale `oop` naming on live in-process code:** 544 `oop`/`Oop`
    identifier tokens across 79 OSS `src/**/*.rs` files (509 lines,
    Appendix A.7) and 485 hit lines across 94 Markdown files (Appendix A.8)
    describe live in-process code as "OOP" (for example `imp/src/wiring/oop.rs`,
    `packages/models/src/oop_bin.rs`, `packages/gemini/src/oop_bin.rs`,
    `packages/tape/src/stdio_plugin.rs`, and `OopModelRouter`).
7.  **Already-removed skill:** `skills/create-plugin/` does not exist at
    `HEAD` (superseded by `skills/create-package/SKILL.md`); only stale
    mentions remain in 3 specs and 3 test-fixture strings (Section 6.3).

--------------------------------------------------------------------------------

## 2. Decision & Keep-vs-Delete Boundary

### 2.1 Two-Layer Split (Why `core::rpc` Is Not Deleted Wholesale)

Auditing `core/src/plugin/inproc.rs:1` and
`core/src/plugin/supervisor.rs:1112-1214` shows that "OOP" and `core::rpc` are
**two distinct layers** at `HEAD`:

-   **Layer A -- Out-of-process plugin execution (DELETE in ADR 0002):**
    Spawning plugin child processes (`ChildProcessGroup::spawn` at
    `core/src/plugin/supervisor.rs:1125`), binding `RpcPeer` to process
    `stdin`/`stdout` (`RpcPeer::stdio`, `RpcPeer::serve_stdio`,
    `serve_stdio*`, `run_*stdio*`), one-shot `ToolDecl.command` /
    `CallbackDecl.command` execution, standalone plugin binaries,
    `plugin.toml` `cmd`/`args`/`cwd`/`handshake*`, binary-locator helpers and
    env vars, sibling-plugin subprocess fallbacks, `state/store` stdio
    client/server, `state/postgres/src/rpc_stdio.rs`,
    `state/postgres/src/oop_driver.rs` (gated, Section 4.3), and all `oop`
    naming.
-   **Layer B -- In-process `core::rpc` bus & shared wire types (KEEP in
    ADR 0002):** All 30 built-ins in `imp/src/builtins.rs:108` and all 16
    built-ins in `clients/mobile/rust/src/runtime.rs` currently execute
    **in-process** via `InprocFactory` (`core/src/plugin/inproc.rs:14-15`)
    over `tokio::io::duplex(INPROC_DUPLEX_BUFFER_BYTES)`
    (`core/src/plugin/supervisor.rs:1184`) and `PluginBuilder::serve_io`
    (`core/src/plugin/builder.rs:455`). `core::rpc` types (`RpcId`,
    `RpcError`, `RpcErrorCode`, `JSONRPC_VERSION`, `MethodSpec`,
    `validate_json_schema`, `validate_schema_definition`) are also consumed by
    `state/http`, `packages/acp`, `packages/codex`, `packages/claude`,
    `packages/mcp`, and `clients/web/src/rpc.rs`. The shared-state Unix-socket
    daemon (`imp state --listen <sock>`, `imp/src/builtins.rs:921-926`) also
    uses `RpcPeer::serve` and `RpcStoreBackend::connect_unix`.

Deleting Layer B inside this ADR would require rewriting all 37 plugin crates'
`PluginBuilder` handlers, `PluginModel`, `StorePluginBridge`, and the
`imp state --listen` daemon in one pass. ADR 0002 therefore deletes **100% of
Layer A** cleanly in 3 revertible phases and defers retiring Layer B's
`tokio::io::duplex` JSON-RPC framing to a separate follow-up ADR (Section 8).

### 2.2 Explicit KEEP Boundary (Zero Collateral Breakage)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Surface | Representative Location | Why KEPT |
|---|---|---|
| Store HTTP/SSE server & client | `state/http/src/server.rs`, `state/http/src/client.rs` | Primary network Store protocol (uses `core::rpc::{RpcError, RpcErrorCode}` at `state/http/src/config.rs:7`, `state/http/src/query_sync.rs:23`, `state/http/src/sse.rs:27`). |
| Shared-state Unix-socket daemon | `imp/src/builtins.rs:921-926`, `state/store/src/rpc_server/runners.rs:340`, `state/store/src/rpc_backend.rs:1015` | Multi-process `imp state --listen <sock>` daemon (`IMP_STORE_SOCKET`, `core/src/state/seam.rs:42`); served by `imp` itself, not `impromptu-store`. |
| Supervisor triad | `imp/src/supervise.rs`, `imp/src/supervise/triad.rs` | Supervises `imp {state, agent, ui}` service processes, not OOP plugins. |
| In-process `core::rpc` & schema | `core/src/rpc/mod.rs`, `core/src/rpc/schema.rs`, `core/src/rpc/transport/mod.rs:83,255`, `core/src/rpc/transport/registry.rs` | Powers `tokio::io::duplex` `InprocFactory`, `imp state --listen`, and shared JSON-RPC/schema validation (only `stdio` and `serve_stdio` are deleted). |
| External MCP servers & bridge | `packages/mcp/src/plugin.rs`, `agent/src/mcp_external/mod.rs:1697` | Standard MCP stdio and Streamable-HTTP protocol (`serve_external_mcp_stdio`). |
| External ACP / Codex / Claude CLIs | `packages/acp/src/transport.rs:26`, `packages/codex/src/app_server.rs:53`, `packages/claude/src/lib.rs:46` | Peer agent harnesses spawning third-party CLIs (`agy`, `gemini`, `opencode`, `muse`, `codex`, `claude`) over ACP JSON-RPC / `app-server` / `stream-json`. |
| Shell, Git & Computer subprocesses | `packages/shell/`, `packages/git/src/exec.rs:224`, `packages/computer/src/browser/launch.rs:250`, `packages/computer/src/desktop/mod.rs:619-640` | Real tool execution, `git` CLI, Chromium CDP, `Xvfb`, Wayland, `grim`, `wtype`, and `bwrap` (`find_{chromium,xvfb,wayland_compositor,grim,wtype}_bin`). |
| OS sandbox & `core::child` | `packages/permissions/src/sandbox.rs:53`, `core/src/child.rs`, `imp/src/supervise/triad.rs:1376`, `imp/src/supervise/staging.rs:1272`, `imp/src/wiring/setup.rs:101` | `core::child` is still used by the OS sandbox, supervisor, and `imp` (also `imp/src/store_server.rs:16`). |
| Pure tool/spawner seams & host spawner | `core/src/tool/remote.rs`, `core/src/tool/spawner.rs`, `core/src/tool/watchdog.rs`, `imp/src/runtime/child_spawner.rs` | Zero-I/O `RemoteSpec`/`ChildSpawner` contracts and host PGID spawner for non-plugin child processes. |
| `[setup]` install recipes | `core/src/plugin/manifest.rs:287-302`, `packages/services/src/plugin_setup.rs:709` | `SetupRecipe.cmd` (`:294`) installs external CLIs (for example `claude`, `codex`, `chromium`), not OOP plugins. |
| Other external CLI helpers | `state/http/src/tailscale.rs:1296,1386`, `core/src/stack.rs:1276`, `imp/src/runtime/stack.rs:1278`, `state/postgres/src/backup.rs`, `packages/models/src/oop_bin.rs:625,1591-1599` | Tailscale CLI, `find_node_bin` (TypeScript stripping), `pg_dump` backups, and `[models.advisor].cmd` (`run_advisor_cmd` external advisor CLI; scrub `"standalone OOP advisor model"` error text at `:1598` in P3). |
| Interactive REPL stdio | `imp/src/supervise/repl.rs:553,864` | `imp up` terminal REPL (`stdio`, `run_up_repl_stdio`). |
| Swarm child-agent processes | `packages/swarm/src/process.rs:304`, `packages/swarm/src/actor_bridge/mod.rs:1865`, `packages/swarm/src/role_fork/side_question.rs:215` | `is_inproc_child` distinguishes forked in-process subagents from child `imp` agent processes, not OOP plugins. |
| `<imp-frame>` & asset-only UI overlays | `packages/workbench/ui/frame_host.ts`, `clients/web/components/frame_commit.ts`, `clients/web/manifest/src/blocks.rs` | Browser strict-CSP iframe sandbox for Ring 2 / Ring 3b `cmd`-free UI overlay plugins. |
| 6 non-OOP `[[bin]]`s (7 files) | `imp/src/bin/imp.rs` (65L), `clients/web/src/bin/impromptu_ui.rs` (161L), `clients/mobile/push-relay/src/bin/imp_push_relay.rs` (162L), `clients/mobile/rust/src/bin/imp_mobile_demo.rs` (257L), `state/store/src/bin/store.rs` (288L) + `state/store/src/bin/cli.rs` (153L), `tools/eval/src/bin/eval.rs` (567L) | Primary CLI, stateless `StaticUiHost` PWA server, push relay, mobile demo/bundle CLI, standalone `store_cli`, and `eval` runner. |
| 30 fuzz `[[bin]]`s | `tools/fuzz/Cargo.toml:91-269` | Boundary fuzz targets (`fuzz 30` in assurance ratchet). |
| 2 stripped dual-purpose `[[bin]]`s | `packages/speech2text/src/bin/speech2text.rs` (18L), `packages/flywheel/src/bin/impromptu_flywheel.rs` (23L) | Standalone HTTP Capability Server (`serve`/`descriptor`) and 14-subcommand dev CLI; delete stdio-RPC mode only (Section 4.1). |
| `--build-info` helper | `core/src/plugin/mod.rs:223-261` | Still called by `imp/src/lib.rs:692`, `imp/src/cli/mod.rs:1337`, `impromptu-ui`, `store_cli`, `eval`, `impromptu-speech2text`, and `impromptu-flywheel`. |
| `rpc 158/158` assurance gate | `tools/verify/_coverage.py:1427-1431`, `tools/verify/coverage_ratchet.toml:33-34` | Measures UI-to-backend HTTP/SSE routes, command ops, and Store ops -- not OOP plugin stdio RPC (Section 6.1). |
| Non-OOP string collisions & env vars | `packages/workbench/ui/offline_cache.ts:103`, `packages/workbench/ui/feedback.ts:776`, `clients/web/tests/m2a_sync.test.ts:4646`, `packages/media/src/http.rs:343`, `packages/computer/tests/host_test.rs:1680`, `packages/workbench/ui/pages.ts:522` | `impromptu-workbench-v1` (IDB), `impromptu-feedback.png`, `x-impromptu-store-uid`, `impromptu-flywheel-media/0.1`, denied app-ID `"impromptu-workbench"`, `[impromptu-ui]` log prefix, cloud deploy `impromptu-{bootstrap,imds-guard,backup,health,1gib}`, `--imp-control-*` CSS vars, `NoopBackend`/`loop`/`loopback`, and `IMP_{CHROME,MOBILE_DEMO,STAGING,ARCH,UI}_BIN`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.3 Post-Removal Plugin & Package Contract

1.  **In-process plugins only:** Every runnable plugin MUST be registered in
    `BuiltinRegistry` (`core/src/plugin/inproc.rs:104`) keyed strictly by
    canonical `name`. `BuiltinEntry` drops `default_bins`, `matches_cmd`, and
    `!spec.cmd_overridden`; `PluginChildHandle` (renamed `PluginHandle`)
    launches strictly via `tokio::io::duplex` and fails closed if no
    `BuiltinEntry` is registered for `spec.name`.
2.  **Declarative external packages:** `imp pkg` continues to support
    `cmd`-free `ui` (`imp.view@1` and strict-CSP `<imp-frame>`), `skill`
    (`SKILL.md`), `state` (JSON schemas), and `protocol` (`PROTOCOL.md`
    instructions + `policy_overlay`) slots. `[[slots.tool]]`,
    `[[slots.agent]]`, and `[slots.protocol].coordinator` represent
    in-process registered manifests only (matching
    `packages/permissions/package.toml:2-4` and
    `packages/permissions/plugin.toml`).
3.  **External executables use standard protocols:** Third-party
    out-of-process tools and agents MUST integrate via MCP (`packages/mcp/`),
    ACP (`packages/acp/`), Store HTTP (`state/http/`), or standalone HTTP
    Capability Servers (such as `impromptu-speech2text serve`).
4.  **Fail-closed manifest & config rejection:** Parsing a `plugin.toml` that
    sets top-level `cmd`, `args`, `cwd`, `handshake`, `handshake_timeout_ms`,
    `[[tools]].command`, or `[[callbacks]].command`, or a `config.toml` that
    sets `[plugins.<name>].cmd`, MUST return a clear migration error (never
    silently drop the field), matching existing `[plugins.oop]` rejection at
    `core/src/plugin/manifest.rs:35,52,94` and
    `imp/src/cli/plugin_toml.rs:43,60`.

--------------------------------------------------------------------------------

## 3. Live-HEAD OOP Inventory

### 3.1 `core/` (Protected Root -- `IMPROMPTU_OWNER_APPROVED_CORE=1`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Exact Lines | Artifact | Action (P3) |
|---|---|---|---|
| `core/src/rpc/transport/mod.rs` | `115-121`, `279-287` | `RpcPeer::stdio`, `RpcPeer::serve_stdio` | DELETE (keep `spawn`, `serve`, `RpcPeer`) |
| `core/src/plugin/peer.rs` | `9`, `22-38`, `211-232`, `256-267` | `crate::child` import, `parse_config_cli_arg`, `PluginPeerSlot::serve_stdio`, `serve_stdio_plugin` | DELETE (keep `serve_io`, `serve_plugin_io`, `PluginPeerSlot`) |
| `core/src/plugin/builder.rs` | `451-453`, `516` | `PluginBuilder::serve_stdio` and `serve_stdio` branch | DELETE (keep `serve_io`) |
| `core/src/plugin/supervisor.rs` | `35-36`, `47-256` | `ONESHOT_OBS_SEMAPHORE`, `PLUGIN_BIN_DIR_ENV`, `resolve_bare_plugin_exe` (105L), `check_confined_exe` (18L), `resolve_command_program` (22L), `build_plugin_command` (26L), `oneshot_sem` (4L), `run_oneshot_command` (30L) | DELETE |
| `core/src/plugin/supervisor.rs` | `1042-1051`, `1101-1108`, `1123-1165`, `1325-1335`, `1604`, `1635-1657` | `PluginChildHandle` subprocess fields (`pid_val`, `group`, `stderr_task`), `ChildProcessGroup::spawn` branch, `pid()`/`pgid()`/`is_inproc()`, PGID shutdown/term/kill | DELETE subprocess path; rename to `PluginHandle`; keep `spawn_inproc_with_registry` (`1167-1214`) & `HostBridges` ACLs |
| `core/src/plugin/inproc.rs` | `33-47`, `53`, `62`, `81`, `87-99` | `parse_config_cli_arg` branch in `config_path`, `has_arg`, `default_bins`, `matches_cmd`, `matches_spec` | DELETE/simplify to `name`-only lookup |
| `core/src/plugin/discovery.rs` | `653-673` | `find_builtin_plugin_bin` (21L) | DELETE |
| `core/src/plugin/manifest.rs` | `145`, `152-168`, `619-624`, `693-698`, `805-818` | `PluginPolicyConfig.cmd`, `CmdField`, `PluginManifest.{cmd,args,cwd,handshake,handshake_timeout_ms}`, `PluginSpec.{cmd,cmd_overridden,cwd,handshake,handshake_timeout_ms}`, `is_{agent,store}_oop_eligible` | DELETE fields (keep `env` for `InprocLaunch` & `SetupRecipe.cmd:294`); reject on parse; rename `is_{agent,store}_eligible` |
| `core/src/plugin/manifest_parse.rs` | `132`, `219` | `cmd_overridden` derivation from `policy.cmd` | DELETE |
| `core/src/plugin/protocol.rs` | `234`, `257`, `732` | `CallbackDecl.command` and `ToolDecl.command` | DELETE (reject on parse) |
| `core/src/plugin/validate.rs` | `32-33`, `73-78` | `oop_widgets`/`oop_layouts` reserved names; `cb.command` validation | KEEP `32-33` (Sec. 4.4); DELETE `cb.command` check |
| `core/src/plugin/prepare.rs` | `377`, `386`, `440-447`, `527`, `538`, `553`, `693-696` | `!spec.cmd.is_empty()` gate, `oneshot_only` / `.command` branches | Replace `527` with `has_builtin_plugin`; DELETE oneshot branches |
| `core/src/plugin/exec.rs` | `40-42`, `48`, `159`, `163`, `329`, `647-652`, `692-733` | `OOP_{WIDGETS,LAYOUTS,PLUGINS}_KEY`, `oop.{plugin_name}`, `!s.cmd.is_empty()`, `is_plugin_inproc`, `install_oop_reap_hook`, `oop.reap`, `oop.config_error` | DELETE `is_plugin_inproc`; replace `329`; rename `oop.*` -> `plugin.*` |
| `core/src/plugin/mod.rs` | `20`, `48-49`, `54-59`, `116`, `150` | Re-exports of deleted helpers; `RuntimeBridge::persist_oop_plugins` | DELETE re-exports; rename `persist_plugins` |
| `core/src/pkg/manifest.rs` | `771-780`, `888-889`, `1089-1090` | `has_cmd` checks; `[[slots.tool]] requires cmd or one-shot ToolDecl.command` | Forbid `cmd` on all slots; allow `cmd`-free in-process `[[slots.tool]]` |
| `core/src/plugin/reload.rs` | `239` | `spec.cmd.is_empty()` runnable gate | Replace with `!has_builtin_plugin(&spec.name)` |
| `core/src/pkg/runtime.rs` | `534`, `537`, `539`, `642-656` | `SlotRuntimeStatus.{has_cmd,inproc,pid}`, `Ring3b`/asset-only `cmd` checks | DELETE `inproc`/`pid`; delete or rename `has_cmd` -> `runnable`; simplify to universal `cmd` ban |
| `core/src/stack.rs` | `69`, `497`, `553`, `639`, `658`, `756` | `StackProvenance.cmd_overridden` | DELETE |
| `core/src/state/seam.rs` | `50` | `STORE_BIN_ENV` (`IMP_STORE_BIN`) | DELETE |
| `core/src/state/helpers.rs` | `37`, `53`, `268-281` | `DRIVERLESS_BACKEND_ERR_MARKER`, `STORE_PLUGIN_ROOTS_ENV` (re-exported at `core/src/state/mod.rs:74,78`), `StoreBackendKind::binary_name` (called only at `state/store/src/rpc_backend.rs:1726,1743,1769` and `state/postgres/src/local_io.rs:133`) | DELETE `STORE_PLUGIN_ROOTS_ENV` and `binary_name`; keep `DRIVERLESS_BACKEND_ERR_MARKER` only if driverless error message checks remain (`imp/tests/store_http_cli_test.rs:1455`, `imp/tests/agent_http_test.rs:2504`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 3.2 `imp/` (Protected Root -- `IMPROMPTU_OWNER_APPROVED_CORE=1`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Exact Lines | Artifact | Phase & Action |
|---|---|---|---|
| `imp/src/builtins.rs` | `28-89`, `108-630` | 30 `OSS_BUILTIN_PLUGIN_NAMES` / `BuiltinEntry::new` | P1: add 6 feature-gated entries (Sec. 4.2); P3: drop `default_bin` arg & update renamed calls (`340`, `349`, `372`, `522`, `529`, `534`, `545`, `163`, `618`, `628`) |
| `imp/src/builtins.rs` | `360`, `479-489`, `952-960`, `4329` | `launch.has_arg("--defer-listen")`; `#[cfg(not(feature = "pkg-store"))]` postgres `rpc_stdio` call; `run_sqlite_rpc_server` stdio arm; `run_automation_cli` fallback | P2: require `pkg-store` for `postgres_store` built-in & DELETE `952-960`; P3: replace `360` with typed config |
| `imp/src/wiring/oop.rs` (705L) | `166`, `220`, `227`, `276`, `408`, `531-570`, `620`, `695` | `!spec.cmd.is_empty()`, `resolve_bundled_plugin_spec` `resolve_bare_plugin_exe` fallback (`541-545`), `Oop*`/`oop_*` names | P3: rename file to `imp/src/wiring/plugins.rs`; DELETE `541-545`; replace `166`; rename symbols |
| `imp/src/wiring.rs`, `setup.rs`, `store_swarm.rs` | `imp/src/wiring.rs:9,224,235-238`, `imp/src/wiring/setup.rs:286-344`, `imp/src/wiring/store_swarm.rs:42` | `attach_oop_store`, `oop_widgets`/`oop_layouts` publish call, `OopWireState` | P3: stop publishing `oop_widgets`/`oop_layouts`; rename symbols |
| `imp/src/event_router.rs` | `10`, `212-220`, `250-252` | `resolve_bare_plugin_exe("impromptu-net")` fallback; `spec.cmd.push("--defer-listen")` | P3: DELETE exe fallback; pass `defer_listen` via typed config |
| `imp/src/store_server.rs` | `240`, `311-317`, `593-626`, `985-989`, `1153-1158`, `1454-1455`, `1841-1935` | `oop_driver_fallback`, `OopStoreOpener` (`connect_stdio` at `603`), `run_stdio_store_server_with_init` arms (`1860`, `1893`, `1931`) | P2: DELETE `OopStoreOpener` & stdio arms; DELETE `oop_driver_fallback` (Sec. 4.3) |
| `imp/src/state_migrate.rs` | `424-437`, `619`, `632`, `706`, `719`, `860`, `874`, `1028`, `1041` | `SqliteMirrorEndpoint::with_sqlite_bin` & `sqlite_store_bin` plumbing | P2: inject `with_import_fn`; DELETE `with_sqlite_bin` |
| `imp/src/cli/state.rs` | `20`, `204-205`, `296-297` | Stdio NDJSON default when `--listen` and `--http` omitted; `--sqlite-store-bin` flags | P2: require `--listen` or `--http` (or subcommand); DELETE `--sqlite-store-bin` |
| `imp/src/cli/inspect.rs`, `collect.rs`, `dry_run.rs`, `render.rs` | `imp/src/cli/inspect.rs:77`, `imp/src/cli/inspect/collect.rs:335-363`, `imp/src/cli/inspect/dry_run.rs:272-280`, `imp/src/cli/inspect/render.rs:178` | `cmd_overridden` flag/doc, `resolve_bare_plugin_exe` fallback for policy plugins & `impromptu-tape` | P3: DELETE exe fallbacks & `cmd_overridden` |
| `imp/src/cli/plugin_check.rs`, `toggle.rs`, `compat/check.rs`, `plugin/scaffold.rs` | `imp/src/cli/plugin_check.rs:136,182-188,300`, `imp/src/cli/plugin_check/toggle.rs:274`, `imp/src/cli/plugin_compat/check.rs:237`, `imp/src/cli/plugin/scaffold.rs:43,54-70` | `spec.cmd.is_empty()` checks, `oop` locals, `open_store_path` | P3: replace with `has_builtin_plugin` & rename locals |
| `imp/src/pkg/scaffold.rs` | `193-219`, `283-295` | Scaffolds `tool/default/bin/run.sh` and `agent/default/bin/run.sh` shell `core::rpc` stubs with `cmd = ["bin/run.sh"]` | P3: DELETE `bin/run.sh` generation; emit `cmd`-free manifests |
| `imp/src/runtime/plugin_fs.rs`, `stack.rs`, `exec_plugins.rs` | `imp/src/runtime/plugin_fs.rs:154,221,241,1183-1192,1415-1435`, `imp/src/runtime/stack.rs:71,499,555,641,660,758`, `imp/src/runtime/exec_plugins.rs:445,454` | `find_builtin_plugin_bin` (21L), `cmd_overridden`, `cb.command`, `is_inproc()`/`pid()`, `has_cmd` (`!slot.spec.cmd.is_empty()`) | P3: DELETE (or map `has_cmd` -> `runnable`) |
| `imp/src/default_config.rs` | `146-319` (30 entries; only `206` non-empty) | `DefaultPluginEntry.oop_toml` | P3: rename to `config_toml` |
| `imp/src/store_seed.rs` | `181-182`, `261` | `oop_widgets`, `oop_layouts` protected-table seed entries | KEEP retired names (Sec. 4.4) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 3.3 `packages/*/` and `agent/`

-   **37 OOP/dual-purpose `[[bin]]` targets (2,783 LOC):** Full table in
    Appendix A.1 (33 deleted in Phase 1 = 1,407 LOC; 2 deleted in Phase 2 =
    1,335 LOC; 2 kept and stripped of stdio mode = 41 LOC). Note
    `packages/shell/src/bin/shell.rs:29-437` (409 LOC) embeds a standalone
    OOP Unix-socket `ToolAuthorizer` (`mod unix_rpc`) already superseded
    in-process by `imp/src/net_authorizer.rs`.
-   **6 test-only `*_host_bin` targets (146 LOC, DELETE in Phase 1):**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Source (`LOC`) | `Cargo.toml` `[[example]]` | `BUILD` `rust_binary` (`testonly`) |
|---|---|---|
| `packages/automations/tests/cron_host_bin.rs` (37) | `packages/automations/Cargo.toml:28-30` | `packages/automations/BUILD:70-82` |
| `packages/diff/tests/diff_host_bin.rs` (15) | `packages/diff/Cargo.toml:28-30` | `packages/diff/BUILD:82-94` |
| `packages/flywheel/tests/flywheel_host_bin.rs` (22) | `packages/flywheel/Cargo.toml:76-78` | `packages/flywheel/BUILD:154-171` |
| `packages/swarm/tests/swarm_host_bin.rs` (41) | `packages/swarm/Cargo.toml:55-58` | `packages/swarm/BUILD:167-180` |
| `packages/tasks/tests/tasks_host_bin.rs` (16) | `packages/tasks/Cargo.toml:24-26` | `packages/tasks/BUILD:87-99` |
| `packages/views/tests/views_host_bin.rs` (15) | `packages/views/Cargo.toml:32-34` | `packages/views/BUILD:89-101` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **3 POSIX shell `core::rpc` stubs (307 LOC, DELETE in Phase 3):**
    `packages/imp/tool/control/bin/imp-control` (256L; hand-rolled `awk` JSON
    parser that fails closed on all `two_way`/`one_way` calls because
    `ImpPackageToolHost` at `imp/src/supervise/preview.rs:1593` owns them
    in-process),
    `skills/create-package/fixtures/race/protocol/coordinator/bin/race-coord`
    (24L), and `skills/create-package/fixtures/race/tool/bench/bin/race-bench`
    (27L). These wait until Phase 3 because `core/src/pkg/manifest.rs:888-889`
    currently requires `cmd` on `[[slots.tool]]`.
-   **67 `stdio` entrypoints in OSS `src/` (Appendix A.3):** 40 deleted in
    Phase 1 (206 LOC), 12 deleted in Phase 2 (294 LOC, 1 gated in
    `oop_driver.rs`), 6 deleted in Phase 3 (57 LOC), 6 misnamed in-process
    `run_stdio_plugin_with_io` helpers renamed in Phase 3 (`codemode`, `fs`,
    `shell`, `speech2text`, `workbench`, `workspace`), and 3 kept (MCP +
    REPL).
-   **Duplicated binary resolvers & one-shot runners:**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Helper Family | Count | Locations | Phase |
|---|---|---|---|
| `resolve_bare_plugin_exe` | 13 | `packages/codemode/src/lib.rs:556-660`, `packages/computer/src/local_io.rs:123-227`, `packages/diff/src/local_io.rs:43-147`, `packages/fs/src/host_io.rs:252-356`, `packages/git/src/local_io.rs:182-286`, `packages/insights/src/local_io.rs:220-223` (+ `_with` `119-215`), `packages/knowledge/src/lib.rs:2240-2346`, `packages/shell/src/local_io.rs:495-599`, `packages/skills/src/local_io.rs:327-431`, `packages/views/src/tools.rs:2970-3074`, `packages/workspace/src/local_io.rs:191-295`, `state/store/src/plugin_bridge.rs:1522-1630`, `core/src/plugin/supervisor.rs:47-151` | P1 (11 pkg), P3 (2) |
| `find_builtin_plugin_bin` | 10 | `packages/codemode/src/lib.rs:662-682`, `packages/computer/src/local_io.rs:229-249`, `packages/diff/src/local_io.rs:149-169`, `packages/fs/src/host_io.rs:358-378`, `packages/git/src/local_io.rs:288-308`, `packages/shell/src/local_io.rs:601-621`, `packages/skills/src/local_io.rs:433-453`, `packages/workspace/src/local_io.rs:297-317`, `core/src/plugin/discovery.rs:653-673`, `imp/src/runtime/plugin_fs.rs:1415-1435` | P1 (8 pkg), P3 (2) |
| `find_<pkg>_bin` | 13 | `packages/codemode/src/lib.rs:443-449`, `packages/computer/src/lib.rs:1183`, `packages/diff/src/plugin.rs:2008`, `packages/feedback/src/lib.rs:1307-1374` (68L), `packages/fs/src/runtime.rs:281`, `packages/git/src/lib.rs:674`, `packages/github/src/lib.rs:2911-2978` (68L), `packages/knowledge/src/lib.rs:2348-2362`, `packages/shell/src/runtime.rs:65`, `packages/skills/src/contract.rs:804`, `packages/tasks/src/tools.rs:1933-1936` (+ `_with` `1831-1931`, 101L), `packages/views/src/tools.rs:3076-3090`, `packages/workspace/src/lib.rs:826` | P1 |
| Sibling / store resolvers | 6 | `packages/flywheel/src/child.rs:377-403` & `407-463`, `packages/automations/src/automation/cli.rs:611-624`, `state/postgres/src/local_io.rs:94-118` & `124-238`, `state/store/src/rpc_backend.rs:2962-2986` | P1 (3), P2 (3) |
| `run_oneshot_command` (+ `oneshot_sem`) | 3 | `core/src/plugin/supervisor.rs:222-256`, `packages/turn/src/plugin/runtime/child.rs:285,292`, `state/store/src/plugin_bridge.rs:1416-1455` | P3 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **19 named OOP locator env vars (DELETE):** `IMP_PLUGIN_BIN_DIR`
    (`core/src/plugin/supervisor.rs:36`,
    `packages/insights/src/local_io.rs:26`),
    `IMP_STORE_BIN` (`core/src/state/seam.rs:50`), `IMP_STORE_PLUGIN_ROOTS`
    (`core/src/state/helpers.rs:53`), `IMP_POSTGRES_STORE_BIN`
    (`state/postgres/src/cutover.rs:41`, plus dynamic `IMP_<NAME>_STORE_BIN`
    at `state/postgres/src/local_io.rs:121`), `IMPROMPTU_AGENTS_BIN`
    (`agent/src/hook_bridge.rs:1552`), `IMP_CODEMODE_BIN`
    (`packages/codemode/src/lib.rs:445`), `IMP_COMPUTER_BIN`
    (`packages/computer/src/lib.rs:1185`), `IMP_DIFF_BIN`
    (`packages/diff/src/plugin.rs:2009`), `IMP_FEEDBACK_BIN`
    (`packages/feedback/src/lib.rs:1308`), `IMP_FS_BIN`
    (`packages/fs/src/runtime.rs:282`), `IMP_GIT_BIN`
    (`packages/git/src/lib.rs:676`), `IMP_GITHUB_BIN`
    (`packages/github/src/lib.rs:2912`), `IMP_KNOWLEDGE_BIN`
    (`packages/knowledge/src/lib.rs:2349`), `IMP_SHELL_BIN`
    (`packages/shell/src/runtime.rs:67`), `IMP_SKILLS_BIN`
    (`packages/skills/src/contract.rs:806`), `IMP_TAPE_BIN`
    (`packages/insights/src/tape_io.rs:559`), `IMP_TASKS_BIN`
    (`packages/tasks/src/tools.rs:1835`), `IMP_VIEWS_BIN`
    (`packages/views/src/tools.rs:3077`; note its separate use in CDP tests
    as a host-binary override in Section 5.3), and `IMP_WORKSPACE_BIN`
    (`packages/workspace/src/lib.rs:828`).
-   **3 hidden sibling-plugin subprocess spawners (Phase 1):**
    -   `packages/flywheel/src/child.rs:486-543`
        (`connect_sibling_plugin_rpc_with_registry`) tries
        `lookup_builtin_plugin` first (`:497`), then falls back to spawning a
        child binary (`:516-542`). Called for `media`
        (`packages/flywheel/src/media_rpc.rs:931`), `tape`
        (`packages/flywheel/src/cycle_time_health.rs:2542`), and `github`
        (`packages/flywheel/src/source.rs:1339,1397`). Delete the subprocess
        fallback and `SiblingPluginGuard::Child`; keep the in-process branch.
        Standalone `impromptu-flywheel` does not register `media`, `tape`, or
        `github` (`impromptu_{github,media}` are `[dev-dependencies]` only;
        `cycle-time-health` already fails closed without a host
        `PluginStoreHost` at `packages/flywheel/src/cli.rs:1138-1143`), so
        sibling RPC stays host-only; Phase 3 also drops
        `cmd: vec![bin_name.to_string()]` at
        `packages/flywheel/src/child.rs:503`.
    -   `packages/insights/src/tape_io.rs:564-680` falls back to spawning
        `impromptu-tape` via `ScopedProcessGroup`
        (`packages/insights/src/local_io.rs:268-347`). Delete the fallback,
        `ScopedProcessGroup` (its sole caller is `tape_io.rs:602,655`), and
        its `nix` helper/test lines at
        `packages/insights/src/local_io.rs:252-262,550` and
        `packages/insights/src/tape_io.rs:1639-1649`.
    -   `packages/automations/src/automation/cli.rs:658-688` spawns
        `impromptu-store` when `--socket`/`IMP_STORE_SOCKET` is absent.
        Delete the fallback; require a Unix socket or host-injected
        `PluginStoreHost`.
-   **`packages/computer/src/local_io.rs:489-533`:** `wait_shutdown_signal`,
    `arm_parent_death_signal`, and `spawn_signal_shutdown` are used solely by
    `packages/computer/src/lib.rs:1165-1166` (`run_stdio_plugin`); delete in
    Phase 1 (keep `ChildProcessGroup` for Chromium/desktop backends).
-   **`packages/turn/` one-shot subprocess stack (Phase 3):** Delete
    `packages/turn/src/plugin/runtime/child.rs` (401L; move
    `is_sensitive_env_var` at `:265` to
    `packages/turn/src/plugin/runtime/tool_proxy.rs:58`),
    `packages/turn/src/plugin/runtime/callback_reg.rs:199-375` (177L),
    `packages/turn/src/plugin/runtime/tool_proxy.rs:694-765` (72L), and
    `packages/turn/src/plugin/builder.rs:557-560`.
-   **3 crates dropping `nix` and `process-wrap` from `[dependencies]`:**
    `packages/insights/Cargo.toml:26-27` (P1, drop both),
    `state/postgres/Cargo.toml:62-63` (P2, drop both under Option A), and
    `packages/turn/Cargo.toml:56-57` (P3, drop `process-wrap`; move `nix` to
    `[dev-dependencies]` for `packages/turn/tests/process_test.rs:27,47`).
-   **`packages/services/` (Phase 3):** Delete `pid`/`pgid`/`cmd_overridden`
    and `!spec.cmd.is_empty()` in
    `packages/services/src/plugin_host/types.rs:25,27,171-174` and
    `packages/services/src/plugin_host/lifecycle.rs:247-248,376-377,612` (plus
    `:628-629,655-656`);
    delete `oop_widgets_table_decl`, `oop_layouts_table_decl`, and
    `publish_plugin_descriptors`
    (`packages/services/src/plugin_bridge.rs:194-238,585-655`); remove
    `PLUGIN_BIN_DIR_ENV` at `packages/services/src/inspect/types.rs:147`;
    rename `DefaultPluginEntry.oop_toml`
    (`packages/services/src/plugin_config.rs:294`) and
    `AgentOopPluginsState` / `oop_plugins`
    (`packages/services/src/services.rs:285,303`); update
    `packages/services/src/contracts/arch_gates.rs:241-295,1491,1947,2027-2048`
    (Section 4.2).
-   **`packages/swarm/src/agent_bundle.rs:56,366,418,501,520` &
    `packages/views/src/catalog.rs:1300,1486`:** Drop `cmd_overridden` (P3).
-   **Other `src/*rpc*.rs` files (KEEP, Layer B):** `agent/src/rpc_runtime.rs`,
    `packages/turn/src/plugin/rpc.rs`, `packages/tape/src/plugin_rpc.rs`,
    `packages/insights/src/plugin_rpc.rs`, `packages/media/src/plugin_rpc.rs`,
    and `packages/telemetry/src/observatory_rpc.rs` are live in-process
    `core::rpc` handlers/payloads; delete only their `stdio` wrappers
    (Appendix A.3) and stale OOP doc comments (for example
    `agent/src/rpc_runtime.rs:2`).
-   **45 `plugin.toml` manifests (Appendix A.2):** All 45/45 already declare
    `[capabilities]` and `rpc_version = 1`. 39 set `cmd`, 40 set `handshake`
    (`packages/speech2text/plugin.toml:8` sets `handshake` without `cmd`), 37
    set `handshake_timeout_ms`, and 6 are already `cmd`-free.

### 3.4 `state/`, `clients/`, and `tools/eval/`

-   **`state/postgres/` (Phase 2):**
    -   `state/postgres/src/rpc_stdio.rs` (2,819L): **DELETE** (both
        `StdioStoreClient` at `:100`, `connect_stdio` at `:110`, and
        standalone `serve_postgres_store_io`
        / `serve_postgres_store_stdio` at `:2786`).
    -   `state/postgres/src/oop_driver.rs` (1,476L): **DELETE** under
        Option A (gated, Section 4.3).
    -   `state/postgres/src/bin/postgres_store.rs` (1,126L): **DELETE**
        (Section 4.1 & 4.3).
    -   `state/postgres/src/local_io.rs`: delete `resolve_bare_store_exe`
        (`94-118`), `resolve_store_plugin_cmd` (`124-238`), and
        `ChildProcessGroup` / `arm_parent_death_signal` (`299-461`; used only
        by `rpc_stdio.rs` and `oop_driver.rs`).
    -   `state/postgres/src/server.rs:40,77,156,579-593,986-1001` &
        `state/postgres/src/lib.rs:18,20,76,88`: drop `oop_driver_fallback`,
        `run_stdio_postgres_store_server*`, and `rpc_stdio` exports; update
        error text at `state/postgres/src/backend.rs:284`.
    -   `state/postgres/src/migrate.rs:1185-1211,1376,1403,1437-1444` (plus
        `:1694-1757,1901`),
        `state/postgres/src/mirror.rs:1343-1360`, and
        `state/postgres/src/cutover.rs:41,236,259,772-817,991,1046,1349,1612`:
        replace `impromptu-store` subprocess calls (`open_read_*_sqlite_rpc`,
        `backup`, `import-ndjson`) with injected callbacks (`open_fn`,
        `backup_fn`, plus new `with_import_fn`).
    -   `state/postgres/scripts/postgres_store_ctl.sh` (1,015L; binary
        lookups at `175-196`, `353-356`): migrate to `imp state` (or remove
        legacy binary forwarding).
-   **`state/store/` (Phase 2, except `plugin_bridge.rs` in Phase 3):**
    -   `state/store/src/bin/impromptu_store.rs` (209L): **DELETE** (P2).
    -   `state/store/src/rpc_server/runners.rs:102-253` (152L): **DELETE**
        `run_stdio_store_server*` and `DetachedStdinReader` (P2; keep
        `run_io_store_server*` at `30-95` and `run_unix_store_server*` at
        `340-650`).
    -   `state/store/src/rpc_backend.rs`: **DELETE** `connect_stdio*`
        (`930-1008`), `with_store_bin` (`1571`), `with_store_plugin_roots`
        (`1581`), `with_plugin_bin` (`1615`), `config_policy_cmd_override`
        (`1668`), `config_plugin_spec` (`1689`, `!s.cmd.is_empty()` at
        `1701,1708`), `has_explicit_plugin_cmd` (`1716`), the
        `explicit_or_env_bin` / `binary_name` gating inside
        `resolve_inproc_builtin` (`1738-1752`), `resolve_plugin_cmd`
        (`1768-1814`), `DRIVERLESS_BACKEND_ERR_MARKER` stdio fallback
        (`2184-2220`), `open_read_only_sqlite` stdio fallback (`2285-2294`),
        and `resolve_bare_store_exe` (`2962-2986`) (P2; keep `connect_unix*`
        and `connect_in_process_*`).
    -   `state/store/src/daemon.rs`: drop `impromptu-store` fallback (`175`)
        and `STORE_PLUGIN_ROOTS_ENV` (`290`), convert `SharedStoreServer`
        (`372-467`) to an in-process `run_unix_store_server` fixture (or
        `imp state --listen` for cross-process tests), and update
        `open_store_path` (`517`) doc/behavior to use the registered `store`
        built-in or `IMP_STORE_SOCKET` (P2).
    -   `state/store/src/hooks.rs`: delete ambient-root exe filter
        (`2439-2510`, P2/P3); rename `load_oop_store_plugins` (`701`) ->
        `load_store_plugins` (P3; also `state/store/src/rpc_server.rs:281`).
    -   `state/store/src/plugin_bridge.rs`: delete one-shot store callbacks
        (`1167-1305`, `1416-1455`) and `resolve_bare_plugin_exe` /
        `check_confined_exe` / `resolve_command_program` (`1522-1681`) plus
        their unit tests (`1858`, `1944`), and rename `oop.{}` (`1318`) ->
        `plugin.{}` (P3).
    -   `state/store/verifiers/contract_matrix.toml:123-124,134-156`: remove
        `connect_stdio*` and `[backends.StdioStoreClient]` (P2).
-   **`state/http/`:** Zero OOP production code. Only 2 tests call
    `connect_stdio` / `impromptu-store`:
    `state/http/tests/http_client_resilience_test.rs` and
    `state/http/tests/http_conformance_test.rs` (P2, Appendix A.5).
-   **`clients/web/`:** Drop `cmd_overridden` at
    `clients/web/src/config.rs:679,765` and update doc comments at
    `clients/web/manifest/src/blocks.rs:88,90` and
    `clients/web/manifest/src/shortcuts/manifest.rs:599` (P3). Keep
    `clients/web/src/rpc.rs` (37L, `widget/action` `MethodSpec`) and
    `clients/web/src/bin/impromptu_ui.rs` (161L).
-   **`clients/mobile/rust/src/runtime.rs`:** 16 `BuiltinEntry::new` calls
    (`124-331`, already registering `diff`, `speech2text`, and `views`
    in-process); drop `default_bin` args and update renamed calls at `197`,
    `210`, `265`, `271` (P3).
-   **`tools/eval/`:** `tools/eval/src/ablate.rs:1509,1522` calls
    `open_store_path` (backed by `BUILD:149` `data` dep on
    `:impromptu-store`). Enable `features = ["sqlite"]` on `impromptu_store`
    in `tools/eval/Cargo.toml:41` (and register the in-process `store`
    built-in or open SQLite directly) in Phase 2.

### 3.5 Misnamed Live Files, Symbols, Hooks & State Keys (Phase 3)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Current | Location | Replacement |
|---|---|---|
| `imp/src/wiring/oop.rs` | `imp/src/wiring/oop.rs` (705L) | `imp/src/wiring/plugins.rs` |
| `packages/gemini/src/oop_bin.rs` | `packages/gemini/src/oop_bin.rs` (422L) | `packages/gemini/src/plugin_server.rs` (`packages/gemini/src/plugin.rs` already exists) |
| `packages/models/src/oop_bin.rs` | `packages/models/src/oop_bin.rs` (2,715L) | `packages/models/src/plugin.rs` (update `doctor.sh:2339`) |
| `packages/models/src/oop_bin_tests.rs` | `packages/models/src/oop_bin_tests.rs` (1,872L) | `packages/models/src/plugin_tests.rs` |
| `packages/tape/src/stdio_plugin.rs` | `packages/tape/src/stdio_plugin.rs` (2,093L) | `packages/tape/src/plugin.rs` (update `tools/fuzz/src/targets.rs:1305`) |
| `OopModelRouter` | `packages/models/src/plugin_model.rs:293` | `PluginModelRouter` |
| `AgentOopPluginsState` / `oop_plugins` | `packages/services/src/services.rs:285,303` | `AgentPluginsState` / `plugins` |
| `DefaultPluginEntry.oop_toml` | `packages/services/src/plugin_config.rs:294` | `config_toml` (update `doctor.sh:8544`) |
| `build_rbac_oop_plugin` | `packages/services/src/rbac.rs:2243` | `build_rbac_plugin` |
| `build_oop_store_plugin{,_with_host}` | `packages/swarm/src/lib.rs:1187,1202` | `build_store_plugin{,_with_host}` |
| `attach_oop_swarm_domain_tools{,_with_host}` | `packages/swarm/src/tools.rs:1080,1088` | `attach_swarm_domain_tools{,_with_host}` |
| `load_oop_store_plugins` | `state/store/src/hooks.rs:701` | `load_store_plugins` (update `doctor.sh:12123,12873,13062`) |
| `is_{agent,store}_oop_eligible` | `core/src/plugin/manifest.rs:805,812` | `is_{agent,store}_eligible` |
| `persist_oop_plugins` | `core/src/plugin/mod.rs:116` | `persist_plugins` |
| `PluginChildHandle` | `core/src/plugin/supervisor.rs:1042` | `PluginHandle` |
| `run_stdio_plugin_with_io` (6 fns) | Appendix A.3 | `run_plugin_io_from_config` |
| `oop.{widgets,layouts,plugins,reap,config_error}` | `core/src/plugin/exec.rs:40-42,703,733` | `plugin.{widgets,layouts,plugins,reap,config_error}` |
| `oop.<name>` / `oop.<name>.skills` | `packages/turn/src/plugin/runtime/callback_reg.rs:387`, `packages/turn/src/plugin/runtime/stream.rs:195`, `state/store/src/plugin_bridge.rs:1318`, `packages/swarm/src/spawn/inproc.rs:644` | `plugin.<name>` / `plugin.<name>.skills` (see Sec. 4.4 for `oop.tape`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

All remaining `oop`/`Oop` identifiers (`OopWireState`, `OopPluginWireOpts`,
`OopRuntime`, `OopState`, `OopSwarmToolCtx`, `OopPartition*`, `OopIoHooks`,
`OopToolState`, `OopVirtualInFlight`, `OopPluginHandle`, etc.) are indexed in
Appendix A.7 (79 files, 509 lines, 544 tokens).

--------------------------------------------------------------------------------

## 4. Key Edge Cases, Dual-Purpose Binaries & Decision Gates

### 4.1 The 9 Dual-Purpose `impromptu-*` Binaries

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Binary (`LOC`) | Non-OOP Subcommand / Mode | Current Status / Callers | Disposition |
|---|---|---|---|
| `impromptu-agents` (26) | `--hook-relay <dir> [event]` (`agent/src/bin/impromptu_agents.rs:10-20`) | Called by generated `hook.sh` (`agent/src/hook_bridge.rs:1600`) | **DELETE (P1):** add hidden `imp agent hook-relay` calling `run_hook_relay_cli` (`agent/src/hook_bridge.rs:1455`); point `hook.sh` at `imp`. |
| `impromptu-cron` (49) | `automation` (`packages/automations/src/bin/cron.rs:32-43`) | Already exposed as `imp automation` (`imp/src/cli/mod.rs:590,838`, `imp/src/builtins.rs:4264`) | **DELETE (P1).** |
| `impromptu-flywheel` (23) | 14 `FlywheelSubcommand`s (`packages/flywheel/src/cli.rs:61-90`) | Not exposed on `imp`; invoked as standalone dev CLI (`ui-fast`, `ecosystem-audit`, `oss`, etc.) | **KEEP/STRIP (P1):** delete no-arg `run_stdio_plugin()` (`packages/flywheel/src/bin/impromptu_flywheel.rs:19-22`); require a subcommand. |
| `impromptu-insights` (239) | `diagnose-friction`, `skill-telemetry`, `skill-prune-audit` (`packages/insights/src/bin/insights.rs:170,200`) | Not shipped in releases; only `packages/insights/tests/friction_test.rs:305` calls the CLI; `0` non-spec callers for the other two | **DELETE (P1):** keep `pub fn`s and `insights/*` RPCs; convert `friction_test.rs` to call `diagnose_friction` directly. |
| `impromptu-speech2text` (18) | `serve` (HTTP Capability Server), `descriptor` (`packages/speech2text/src/server.rs:1167-1210`) | Standalone zero-Store HTTP server (`service:speech2text`) | **KEEP/STRIP (P1):** delete `Speech2TextCliCommand::Stdio` (`packages/speech2text/src/server.rs:1164-1166`) and `run_stdio_plugin`. |
| `impromptu-swarm` (59) | `migrate` (`packages/swarm/src/bin/impromptu_swarm.rs:28-45`) | Calls `run_store_migrate_cli` (`host = None`); fails closed on all non-`noop` stores (`packages/swarm/src/migrate.rs:1800-1808`) | **DELETE (P1):** keep `run_store_migrate_cli_with_host` and `store_migrate` tool. |
| `impromptu-tasks` (35) | `migrate` (`packages/tasks/src/bin/impromptu_tasks.rs:14-30`) | Calls `run_migrate_cli` (`host = None`); fails closed without `PluginStoreHost` (`packages/tasks/tests/tasks_test.rs:5940-5949`) | **DELETE (P1):** keep `run_migrate_cli_with_host` and `task_migrate` tool. |
| `impromptu-postgres-store` (1,126) | `mirror`, `export-ndjson`, `driver`, `cutover`, `rollback`, `backup` (`state/postgres/src/bin/postgres_store.rs:53-63`) | `mirror`/`cutover`/`rollback`/`backup` already on `imp state` (`imp/src/cli/state.rs:124-135`); `driver` gated (Sec. 4.3) | **DELETE* (P2):** keep `export` library API; delete binary under Option A (or strip to `driver` only if Option C chosen). |
| `impromptu-store` (209) | `--listen`, `backup`, `import-ndjson` (`state/store/src/bin/impromptu_store.rs:14-18`) | `--listen` & `backup` already on `imp state`; `import-ndjson` replaced by `with_import_fn` | **DELETE (P2).** |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.2 The 7 Unregistered-in-`imp` Packages & `distribution = "external-only"`

All 7 packages with `[[bin]]`s absent from `OSS_BUILTIN_PLUGIN_NAMES` already
expose in-process `serve_io` entrypoints:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Package | In `imp/Cargo.toml`? | In `clients/mobile`? | Existing `serve_io` Entrypoint | Phase 1 Action |
|---|---|---|---|---|
| `computer` | `pkg-computer` (`:18,56`) | no | `packages/computer/src/lib.rs:1111,1120` | Register `BuiltinEntry` (keep `default_enabled = false`) |
| `diff` | `pkg-diff` (`:20,58`) | yes (`:138`) | `packages/diff/src/plugin.rs:2012,2035` | Register `BuiltinEntry` (preserve opt-in / UI-asset gate) |
| `git` | no | no | `packages/git/src/lib.rs:647,655` | Add optional `pkg-git` & register `BuiltinEntry` |
| `insights` | `pkg-insights` (`:27,65`) | no | `packages/insights/src/plugin_rpc.rs:1152` | Register `BuiltinEntry` |
| `media` | no | no | `packages/media/src/plugin_rpc.rs:955,964` | Add optional `pkg-media` & register `BuiltinEntry` (needed by `flywheel/src/media_rpc.rs:931`) |
| `speech2text` | `pkg-speech2text = []` (`:37,76`) | yes (`:231`) | `packages/speech2text/src/lib.rs:1129` | Keep server crate unlinked in `imp` (HTTP server); embedded hosts register `run_plugin_io` |
| `views` | no | yes (`:317`) | `packages/views/src/tools.rs:3092,3116` | Add optional `pkg-views` & register `BuiltinEntry` (preserve UI-asset gate) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**`distribution = "external-only"` is NOT synonymous with OOP:** Eight
manifests set it (`acp`, `claude`, `codex`, `computer`, `diff`, `git`,
`speech2text`, `views`). Three (`acp`, `claude`, `codex`) are already linked
in `OSS_BUILTIN_PLUGIN_NAMES`. `packages/services/src/contracts/arch_gates.rs`
uses the flag for G2 bundling (`:241,277`), G8 `TrustRing::Ring2` assignment
(`:1491`) and shortcut `first_party` gating (`:1947`), and G9 dead-crate
exemption (`:2027`). `packages/views/src/catalog.rs:1300`,
`imp/tests/inproc_builtins_test.rs:2361-2368`, and
`tools/verify/doctor.sh:17530` also read it. Phase 3 MUST keep its Ring 2 /
opt-in bundling semantics (do not silently promote `acp`/`claude`/`codex`/
`computer`/`diff` to `Ring1a`!), updating only `doctor.sh:17536`'s message
and G2/G9 wording so it no longer implies OOP subprocess execution. (Also fix
the stale `ARCHITECTURE.md:207` line calling `state/http/` "external-only";
`state/http/tests/auth_test.rs:58` forbids it.)

### 4.3 `OopPgDriver` Decision Gate (Driverless PostgreSQL Builds)

`state/postgres/Cargo.toml:9-15` enables `postgres-client` (`tokio-postgres`,
`tokio-postgres-rustls`, `rustls`, `rustls-platform-verifier`) by default, so
Cargo-built `imp` **never** runs `OopPgDriver`
(`state/postgres/src/server.rs:579`:
`if !opts.oop_driver_fallback || crate::HAS_POSTGRES_CLIENT`). However,
`state/postgres/BUILD:66-75` compiles `impromptu_postgres_store` without
`postgres-client` (omitting `src/tokio_driver.rs`), and
`imp/src/store_server.rs:311-317` exposes
`postgres_backend_entry(oop_driver_fallback: bool)` so a downstream host
compiled without an embedded PostgreSQL wire crate can delegate raw TLS/SCRAM
I/O to a pooled `impromptu-postgres-store driver` subprocess.

Before Phase 2 deletes `state/postgres/src/oop_driver.rs`, the owner MUST
confirm one option for any driverless downstream build:

-   **Option A (Recommended -- full deletion):** Driverless hosts connect to
    a Cargo-built `imp state --http` server over `state/http`, supply an
    in-process `PgDriver`, or use a natively linked Store backend. Delete
    `oop_driver.rs` (1,476L), `postgres_store.rs` (1,126L),
    `oop_driver_fallback`, and `state/postgres`'s `nix`/`process-wrap` deps.
-   **Option B (Relocate downstream):** Move the raw `PgDriver` subprocess
    bridge out of OSS `state/postgres/` into the driverless downstream
    overlay (keeping OSS 100% free of OOP machinery; same OSS LOC delta as A).
-   **Option C (Narrow non-plugin exception):** Retain only a renamed
    `pg_wire_bridge` + `driver` subcommand strictly for
    `#[cfg(not(feature = "postgres-client"))]` (not a `core::rpc` plugin, not
    in `plugin.toml`). Reduces Phase 2 deletion by ~2,000 LOC and requires
    explicit owner sign-off.

### 4.4 On-Disk State, Compatibility & Subtle Runtime Couplings

1.  **Write-only `oop_widgets` / `oop_layouts` ORM tables:** Delete
    `oop_widgets_table_decl`, `oop_layouts_table_decl`, and
    `publish_plugin_descriptors`
    (`packages/services/src/plugin_bridge.rs:194-238,585-655`), stop
    publishing from `imp/src/wiring.rs:238`, and remove the publication
    assertions at `imp/tests/store_skills_test.rs:643-644` (comment `:648`)
    and `packages/services/src/plugin_bridge.rs:1487,1491`. **KEEP**
    `"oop_widgets"` and
    `"oop_layouts"` in the reserved/protected-table denylists
    (`core/src/plugin/validate.rs:32-33`,
    `core/src/state/approval.rs:95-96`, `imp/src/store_seed.rs:181-182,261`,
    `clients/web/components/frame_commit.ts:51`) so untrusted plugins or
    frames cannot claim leftover tables in existing `store.db` files.
2.  **Historical tape JSONL replay (`"oop.tape"`):** Rename live hook names
    from `oop.<name>` to `plugin.<name>`, updating
    `packages/tape/src/lib.rs:125,762` and
    `packages/swarm/src/spawn/inproc.rs:644`, while keeping `"oop.tape"` as a
    read-only skip filter alongside `"plugin.tape"` in
    `packages/tape/src/replay.rs:303` so existing `.jsonl` tapes still replay.
3.  **`net` `--defer-listen` coupling:** The sole caller of
    `InprocLaunch::has_arg` (`core/src/plugin/inproc.rs:44`) is
    `imp/src/builtins.rs:360`, fed by
    `imp/src/event_router.rs:250-252` pushing `"--defer-listen"` onto
    `spec.cmd`. Move it into typed plugin config before deleting `spec.cmd`.
4.  **Runnable-plugin checks (`spec.cmd.is_empty()`):** Replace all 12 sites
    (`core/src/plugin/prepare.rs:527`, `core/src/plugin/exec.rs:329`,
    `core/src/plugin/reload.rs:239`, `imp/src/wiring/oop.rs:166`,
    `imp/src/cli/plugin_check.rs:136,300`,
    `imp/src/cli/plugin_check/toggle.rs:274`,
    `imp/src/cli/plugin_compat/check.rs:237`,
    `imp/src/runtime/exec_plugins.rs:454`,
    `packages/services/src/plugin_host/lifecycle.rs:612`,
    `packages/services/src/local_io/plugin_fs.rs:848`, and
    `packages/services/src/inspect/build.rs:117`) with
    `has_builtin_plugin(&spec.name)` (matching polarity). In
    `tools/verify/doctor.sh:8525`,
    enforce `[capabilities]` and `rpc_version = 1` unconditionally (all 45/45
    OSS `plugin.toml` files already satisfy both).
5.  **SQLite test boundary (`doctor.sh:2179-2196`):** Gate `#7b` currently
    scans entire `BUILD` files of `core`, `clients/web`, and
    `packages/{skills,services,models,swarm}` for `impromptu_store_sqlite`.
    When Phase 2 removes `impromptu-store`, package tests calling
    `open_store_path`, `connect_stdio`, or `SharedStoreServer` (including
    `#[cfg(test)]` in `agent/src/lib.rs:1939,2053`,
    `packages/telemetry/src/observatory_rpc.rs:1186,1266`,
    `packages/skills/src/store_paths.rs:459`,
    `packages/models/src/catalog.rs:1064`, and
    `packages/models/src/oop_bin_tests.rs:245`) switch to an in-process
    SQLite test helper (`impromptu_store` `features = ["sqlite"]` in
    `[dev-dependencies]` / `rust_test` only). Scope `doctor.sh:2179-2196` to
    non-test `rust_library`/`rust_binary` stanzas so production libraries and
    `state/store` (`default = []`) stay strictly zero-SQLite.
6.  **Coverage ratchet floors:** `tools/verify/coverage_ratchet.toml:9-19`
    enforces `min_line_pct = 81.18`, `min_subcommand_pct = 100.00`
    (`cli-cmds 55/55`), and `min_new_file_line_pct = 80.00` (`:50`). Any new
    `imp agent hook-relay` subcommand MUST include a CLI test, and deleting
    OOP tests MUST NOT drop covered domain lines (Section 5.1).
7.  **External Cargo consumers & downstream overlays:** Phase 3 renames public
    symbols (`OopModelRouter`, `impromptu_models::oop_bin`,
    `impromptu_tape::stdio_plugin`, `BuiltinEntry::new`) and deletes
    `run_*_plugin_stdio`. External Cargo consumers of `impromptu_core`,
    `impromptu_models`, `impromptu_gemini`, or `impromptu_grok` and any
    downstream overlay plugins MUST migrate in lockstep before Phase 3 drops
    `core::plugin` OOP APIs.
8.  **ADR 0001 coordination:** Sequence Phase 2 (`state/{store,postgres}/`)
    cleanly around ADR 0001 Phase 1a; deleting `state/postgres/src/rpc_stdio.rs`
    removes 27 ADR 0001 tenancy-migration sites outright.

--------------------------------------------------------------------------------

## 5. Test Suite & UI/CDP Classification

### 5.1 All 27 `oop_*_test.rs` and `rpc_contract_test.rs` Files

Across OSS there are **5 `oop_*_test.rs`** (9,168 LOC, 39 tests) and
**22 `rpc_contract_test.rs`** (27,890 LOC, 98 tests), totaling **27 files,
37,058 LOC, and 137 tests**. **None** of the 27 files should be blindly
deleted in full: every file pairs pure OOP-subprocess tests with at least one
manifest-parity, schema, or unique domain/security test (such as `turn_store`
scope/token isolation, RO/UID guards, cross-owner bridge ACLs, or tape
resume). Below, **DELETE** marks pure OOP-subprocess parity tests (plus
binary-locator/spawn helpers); **KEEP/CONVERT** marks assertions preserved
in-process over `tokio::io::duplex` (`run_plugin_io*` / `BuiltinEntry`).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | LOC | Tests | Pure OOP -- DELETE (line) | Unique Coverage -- KEEP/CONVERT In-Process (line) | File Action (P1) |
|---|---|---|---|---|---|
| `agent/tests/oop_bridge_test.rs` | 1,235 | 5 | `standalone_oop_impromptu_agents_subprocess_...` (1134) | Bridge lifecycle multi/current-thread (666, 671), fail-closed caps/URI redaction (676), human-caller non-downgrade (903) | Rename -> `plugin_bridge_test.rs` |
| `packages/swarm/tests/oop_bridge_test.rs` | 325 | 4 | None (`0` `Command::new`; already duplex) | Reverse-RPC bridge roundtrip (87), fail-closed (222, 247), manifest least-privilege (286) | Rename -> `plugin_bridge_test.rs` |
| `packages/swarm/tests/oop_parity_test.rs` | 2,554 | 10 | `oop_binary_enforces_vetoes_...` (108) + `swarm_host_bin` spawn boilerplate | Manifest parity (86), periodic cron wake flush (306), multi-group reload (504), `commit_before` meta (637), edge-kind isolation (947), `forked_from` pre-isolation (1319), host-ctx/principal (1461), promote dual-audit/UID/RO (1864), UI block reads (2354) | Rename -> `plugin_contract_test.rs` |
| `packages/tape/tests/oop_tape_test.rs` | 2,815 | 12 | None (`0` `Command::new`; register `tape` built-in for `ExecPlugins` at 45, 79, 2777) | All 12 tests: JSONL/traces restore (12), 250ms flush (96), rewind (303, 573), fork/blobs/locks (720, 1004, 1252, 1430), 16 MB resume (1591), corrupt resume (2050), compact blob (2271), async partitioning (2441) | Rename -> `tape_plugin_test.rs` |
| `packages/tasks/tests/oop_parity_test.rs` | 2,239 | 8 | `oop_binary_full_tool_...` (252), `standalone_oop_binary_store_bridge_...` subprocess half (1864) | Manifest parity (123), SQLite restart (717), alias/env routing (785), `turn_store` scope/token matrix (903), RO/UID (1523), `migrate_cli` (1722), bridge fail-closed (1864 via duplex) | Rename -> `plugin_contract_test.rs` |
| `packages/automations/tests/rpc_contract_test.rs` | 3,619 | 9 | `live_ndjson_cron_binary_...` subprocess wrapper (322), `cron_host_bin` harness | Manifest parity (229), null defaults (322), `turn_store` scope/token (854), primary-path open (1366), shared-profile cmd gating (1820, 2044, 2233), `client_only` 2-replica race (2463), bridge UID-pin/fail-closed (2698) | Convert to duplex |
| `packages/codemode/tests/rpc_contract_test.rs` | 506 | 4 | Subprocess harness for 267, 448 | Manifest parity (108), config layering (201), `config/reload` & disabled-group/invalid-config (267, 448) | Merge into `codemode_test.rs` & DELETE (or duplex) |
| `packages/compaction/tests/rpc_contract_test.rs` | 389 | 2 | `live_ndjson_rpc_methods_...` (113, check null/state parity vs `compaction_plugin_test.rs`) | Manifest parity (55) | Migrate 55 (+ any gap) & DELETE |
| `packages/computer/tests/rpc_contract_test.rs` | 731 | 3 | Subprocess spawn in 496 | Manifest/Gemini-safe schemas (89), duplex tools/reload (253), `ExecPlugins` taint & rolling pruning (496 via built-in) | Convert to duplex |
| `packages/diff/tests/rpc_contract_test.rs` | 3,087 | 9 | Stdio half of 256, `diff_host_bin` harness, subprocess half of 2625 | Manifest/anchor schemas (92, 724), inproc roundtrip (256), `turn_store` scope/token (822), shared-turn `jj`/repo clamp (1740), RO/UID (1941), bridge fail-closed (2625, 2901), transient RO cache (2969) | Convert to duplex |
| `packages/feedback/tests/rpc_contract_test.rs` | 1,425 | 8 | `oop_stdio_binary_roundtrips_...` (250) & stdio spawn in 371, 465 | Manifest parity (64), foreign `store_id`/group isolation (371), principal handling (465, 546), RO/redaction (679), duplex bridge grants/cross-owner (967, 1183) | Convert to duplex |
| `packages/fs/tests/rpc_contract_test.rs` | 261 | 2 | `live_impromptu_fs_hello_...` (138, keep null-args if missing in `fs_plugin_test.rs`) | Manifest/schema parity (56) | Migrate 56 (+ null-args) & DELETE |
| `packages/gemini/tests/rpc_contract_test.rs` | 913 | 6 | Subprocess spawns in 441 (`impromptu-models`) & 711 | Manifest/setup/config schemas (256, 349, 394), fail-closed hello & enable/disable (441, 711 via duplex), quota-header resilience (870) | Convert to duplex |
| `packages/git/tests/rpc_contract_test.rs` | 458 | 3 | `git_plugin_standalone_oop_binary_stdio_rpc` (366) | Manifest parity (60), inproc funcs & duplex roundtrip (177) | Drop 366; keep duplex (or merge) |
| `packages/github/tests/rpc_contract_test.rs` | 1,012 | 5 | `standalone_oop_github_binary_bridges_...` (786) | Manifest parity (72), duplex hello (178), bridge cross-owner/grants (428), injected host socket/rehello (928) | Drop 786; keep duplex |
| `packages/grok/tests/rpc_contract_test.rs` | 161 | 2 | `oop_binary_handshake_and_shutdown` (115) | Manifest parity (33) | Migrate 33 & DELETE |
| `packages/insights/tests/rpc_contract_test.rs` | 745 | 5 | `insights_live_binary_ndjson_...` subprocess harness (107) | Manifest parity (36), fail-closed config (107), lightbulb disable/principal/no-clobber (179, 492), skill-prune dedup task (622) | Convert to duplex |
| `packages/knowledge/tests/rpc_contract_test.rs` | 2,245 | 5 | `live_ndjson_knowledge_binary_...` subprocess half (165) | Manifest parity (53), `turn_store` scope/token (476), hydration/dream isolation (1213), bridge security/cross-owner (1453) | Convert to duplex |
| `packages/mcp/tests/rpc_contract_test.rs` | 636 | 3 | Subprocess harness in 231, 385 | Manifest parity (94), null defaulting (231), inline image parts forwarding (385 via duplex) | Convert to duplex |
| `packages/models/tests/rpc_contract_test.rs` | 748 | 3 | Subprocess spawn in 211, 490 | Provider-neutral manifest/zero-HTTP (136), independent group disables (211), manifest-ACL bridge (490 via duplex) | Convert to duplex |
| `packages/net/tests/rpc_contract_test.rs` | 442 | 2 | `live_ndjson_net_binary_...` (261, keep config validation via duplex) | Manifest/config bounds (98) | Migrate 98 (+ config) & DELETE |
| `packages/shell/tests/rpc_contract_test.rs` | 644 | 4 | Subprocess harness in 211, 429, 465 | Manifest parity (99), bounds/null-default/invalid-config (211, 429), `event/handle` responsiveness & PGID reap during long cmd (465 via duplex) | Convert to duplex |
| `packages/skills/tests/rpc_contract_test.rs` | 3,204 | 7 | `live_ndjson_skills_binary_...` (355), OOP halves of 661 & 865, subprocess wrapper of 2114 | Manifest/config schemas (73, 196), inproc disable matrix (661), `turn_store` gating/cache-bust (865), scoped auth/UID redaction (1345), reverse-RPC bridge fail-closed (2114) | Convert to duplex |
| `packages/slack/tests/rpc_contract_test.rs` | 348 | 2 | `standalone_oop_binary_handshake_and_shutdown` (299) | `inproc_rpc_contract_with_scoped_secrets` (153) | Migrate 153 & DELETE |
| `packages/tape/tests/rpc_contract_test.rs` | 364 | 2 | `tape_live_binary_ndjson_...` (212, keep fail-closed config if unique) | Manifest parity (125) | Migrate 125 & DELETE |
| `packages/telemetry/tests/rpc_contract_test.rs` | 2,470 | 4 | `telemetry_live_binary_ndjson_...` (336), OOP subprocess half of 780 | Manifest/config bounds (181), no-sibling/multi-user visibility (780), pooled principal-bound session (1736) | Convert to duplex |
| `packages/views/tests/rpc_contract_test.rs` | 3,482 | 8 | Stdio half of 496, `views_host_bin` harness | Manifest/schemas (335), inproc lifecycle/disable (496), current-thread non-blocking (788), `turn_store` scope/token (1037), `ui_dir` suppression (1590, 2299), untrusted paths/cache (2109), bridge cross-owner (3030) | Convert to duplex |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 5.2 Sibling `rpc_*` Test Files & Other OOP-Heavy Rust Tests

-   `core/tests/rpc_test.rs` (902L, 14 tests): **KEEP** (100% duplex
    `core::rpc` framing, schema, streaming, cancellation, and compatibility).
-   `packages/turn/tests/rpc_protocol_test.rs` (144L, 4 tests): **KEEP**
    (additive schema compatibility against `core/tests/rpc_schema_v1.json`,
    2,039L, and `turn_store` envelope invariants; update if `ToolDecl.command`
    / `CallbackDecl.command` removal changes the snapshot).
-   `state/postgres/tests/rpc_and_listen_test.rs` (5,965L, 22 tests): **KEEP**
    `LISTEN/NOTIFY`, pooler, and `PostgresStoreOpener` tests. In Phase 2,
    delete `standalone_postgres_store_server_...` (`:3984`) and
    `OopPgDriver` tests (`:2371`, `:3187`, plus OOP leg of `:1551` under
    Option A); for `ec1`--`ec4` (`:5158,5374,5508,5707`, currently using
    `StandaloneHarness`), verify coverage in `impromptu_store::rpc_server` or
    re-point `StandaloneHarness` at `run_io_store_server_with_env` before
    deleting.
-   `state/store/tests/rpc_store_test.rs` (16,669L, 85 tests; 25 touch
    `connect_stdio`, `store_bin_path`, `SharedStoreServer`, `with_store_bin`,
    `with_plugin_bin`, `load_oop_store_plugins`, or `impromptu-store`):
    **DELETE** pure stdio-subprocess tests (`:784` parent-SIGKILL, `:858`
    stdin-EOF, `:6913` driverless OOP fallback, `:6967` missing ambient-root
    exe, and one-shot leg of `:15519`); **CONVERT** the remaining 20 to
    in-process `connect_in_process_*` / in-process `run_unix_store_server`
    (moving true multi-process daemon-restart/SIGKILL checks such as `:3628`
    to `imp/tests/` against `imp state --listen`).
-   **Script-spawning host tests (Phase 3):**
    `packages/turn/tests/plugin_test.rs` (2,869L),
    `packages/turn/tests/plugin_isolation_test.rs` (2,079L),
    `packages/turn/tests/plugin_discovery_test.rs` (770L),
    `packages/turn/tests/exec_plugins_test.rs` (59L),
    `packages/turn/tests/turn_plugin_test.rs` (1,130L),
    `packages/services/tests/plugin_host_test.rs` (4,558L),
    `imp/tests/cli_plugin_test.rs` (1,079L),
    `imp/tests/race_pkg_e2e_test.rs` (1,561L),
    `imp/tests/pkg_test.rs` (2,803L),
    `imp/tests/self_update_e2e_test.rs:538-565` (`bin/imp-control`), and
    `imp/tests/inproc_builtins_test.rs` (3,244L). Delete subprocess-only and
    one-shot tests; convert capability/isolation/reload tests to registered
    in-process `BuiltinEntry` test fakes; add regression tests asserting
    `cmd` / `command` fail closed on parse.
-   **100 other `tests/**/*.rs` files (699 hit lines):** Indexed in
    Appendix A.5 (includes
    `packages/compaction/tests/compaction_parity_test.rs`,
    `packages/compaction/tests/compaction_plugin_test.rs`,
    `packages/fs/tests/fs_plugin_test.rs`,
    `packages/shell/tests/shell_plugin_test.rs`, and `open_store_path`
    callers).

### 5.3 UI & CDP Tests

**Zero** UI/CDP tests launch any `impromptu-*` OOP plugin binary. Every CDP
suite below launches only `IMP_BIN` (or `IMP_VIEWS_BIN`, a host `imp` binary
bundling first-party `views`) plus headless Chrome. Only **one** test
(`construct_host_cdp.test.ts`) spawns a custom `/bin/sh` JSON-RPC stub:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Launches OOP Binary? | What It Actually Does | Action (P3) |
|---|---|---|---|
| `packages/workbench/ui/tests/frame_host_cdp.test.ts` | No (`IMP_BIN` `:588`, Chrome `:723`) | `cmd`-free Ring 2 `<imp-frame>` overlay named `oop_demo` (`:225-240`) | KEEP test; rename `oop_demo` -> `ext_demo` |
| `packages/workbench/ui/tests/plugin_owned_pages_cdp.test.ts` | No (`IMP_BIN` `:253`, Chrome `:969`) | `cmd`-free Ring 2/3b `<imp-frame>` page fixtures (`oop_notes`, `:1899-1915`) | KEEP test; rename `oop_*` fixtures |
| `packages/workbench/ui/tests/aux_views_cdp.test.ts` | No (`IMP_BIN` `:374`, Chrome `:406`) | Ring 2/3b UI fixtures with dummy `cmd = ["true"]` (`:319,343`) | KEEP test; drop `cmd = ["true"]`; rename `aux-oop` |
| `packages/views/ui/tests/views_cdp.test.ts` | No (`SERVER_BIN` `:181`, Chrome `:417`) | Ring 2 `oopframe` UI fixture with dummy `cmd = ["/bin/true"]` (`:2426,2469`) | KEEP test; drop `cmd = ["/bin/true"]`; rename `oopframe` |
| `packages/workbench/ui/tests/keyboard_shortcuts_cdp.test.ts` | No (`SERVER_BIN` `:355`, Chrome `:433`) | `cmd`-free Ring 2 shortcut fixture `oop_keys` (`:267-302`) | KEEP test; rename `oop_keys` -> `ext_keys` |
| `packages/workbench/ui/tests/construct_host_cdp.test.ts` | **Shell stub** (`/bin/sh run.sh`, `:220-267,373-405`) | Node test loop invokes `live_svc/run.sh` directly for `plugin.widget_action` (`:995`) | Replace `run.sh`/`invokeOopAction` with in-process Node handler; drop `cmd`/`handshake` |
| `packages/workbench/ui/tests/{frame_host,aux_views,pages,workbench}.test.ts`, `packages/views/ui/tests/views.test.ts:1230` | No | Unit tests with `oop_*` / `notes_oop` / `tainted_oop` / `oopframe` fixture names | KEEP tests; rename fixture names |
| `packages/swarm/ui/tests/{swarm_ui,feed_reply_thread_cdp,thread_reply_edge_cdp}.test.ts` | No | Assert/mock `commit vetoed by 'oop.swarm'` (`swarm_ui.test.ts:14981`, `feed_reply_thread_cdp.test.ts:244,278`, `thread_reply_edge_cdp.test.ts:409`) | Update `oop.swarm` -> `plugin.swarm` |
| `packages/swarm/ui/message_status.ts:56` | N/A (prod UI) | `MISSING_MODEL_RE` matches `/\bno (?:oop )?model\b.../` | Drop `(?:oop )?` once error text drops `oop` (rebuild `dist/`) |
| `agent/ui/tests/agents_rpc.test.ts` | No | Direct-Store command RPC & HTTP interaction reply unit tests (`:1-3`) | KEEP unchanged |
| `clients/web/components/frame_commit.ts:51` | N/A (prod UI) | `CORE_TBL` reserves `oop_widgets`, `oop_layouts` | KEEP retired names (Sec. 4.4) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Note: `agent/ui/tests/agents_cdp.test.ts:397` uses `server_name:
'impromptu-tasks'` as an MCP server fixture label (KEEP).

--------------------------------------------------------------------------------

## 6. Verifiers, CI, Fuzz, Installer, Skills & Docs

### 6.1 `tools/verify/doctor.sh`, `coverage.sh`, and Architecture G-Gates

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Gate / Location | Current Behavior | Phase & Update |
|---|---|---|
| `tools/verify/doctor.sh:18155` -> `tools/verify/_coverage.py:1427` (`rpc 158/158`) | Runs `coverage.sh --surface --assurance --check-ratchet --from-doctor`; `rpc 158/158` counts UI HTTP/SSE routes, command ops, and Store ops (`coverage_ratchet.toml:33-34`) | **KEEP unchanged** (not OOP stdio RPC) |
| `tools/verify/doctor.sh:2179-2196` (`#7b` `boundary-store-deps`) | Bans `impromptu_store_sqlite` anywhere in 6 `BUILD` files | P2: scope to non-test `rust_library`/`rust_binary` stanzas (Sec. 4.4) |
| `tools/verify/doctor.sh:2339` (`models_internal_re`) | Bans cross-plugin imports of `impromptu_models::oop_bin` | P3: update `oop_bin` -> `plugin` |
| `tools/verify/doctor.sh:8525-8531` (`#11d` `plugin-manifest-sync`) | When `mdata.get("cmd")`, requires `[capabilities]`, `rpc_version = 1`, `handshake = true` | P3: require `[capabilities]` & `rpc_version = 1` unconditionally; forbid `cmd`/`args`/`cwd`/`handshake*` |
| `tools/verify/doctor.sh:8544` (`#11d`) | Rejects `allow`/`emit_allow` inside `oop_toml:` in `imp/src/default_config.rs` | P3: update `oop_toml:` -> `config_toml:` |
| `tools/verify/doctor.sh:8868` (`#11f` `FROZEN_STORE_SRC_FILES`) | Allowlists `"bin/impromptu_store.rs"` | P2: remove `"bin/impromptu_store.rs"` |
| `tools/verify/doctor.sh:8896-9245` (`#11f-2` `store-contract-parity`) | Checks `state/store/verifiers/contract_matrix.toml` parity | P2: keep gate; drop `connect_stdio*` & `StdioStoreClient` from matrix |
| `tools/verify/doctor.sh:12017,12122-13163` (`_RG_OOP_*`) | Detects `load_oop_store_plugins` / `METHOD_STORE_OPEN` quorum in tests | P3: rename `_RG_OOP_*` and match `load_store_plugins` |
| `tools/verify/doctor.sh:17329-17346,17530-17538` (`#16b`) | Checks `external-only` plugins inspect `HostContext.{is_subagent, spawn_depth}` | P3: keep guard; drop "in-process only" OOP phrasing |
| `tools/verify/doctor.sh:17548` (`#14c` `test-current-exe-parent-lookup`) | Guards 2-level `current_exe()` parent lookups against `[[bin]]` | KEEP (still protects `imp`, `impromptu-ui`, etc.) |
| `packages/services/src/contracts/arch_gates.rs:241-295,1491,1947,2027-2048` | G2, G8, G9 checks using `m.cmd.is_none()` and `distribution = "external-only"` | P3: drop `m.cmd.is_none()` (lines `268,275`); keep Ring 2 / opt-in semantics |
| `tools/verify/doctor_gates_test.py:5338,5390,8496,8531` | Test fixtures containing `cmd = ["impromptu-store"]` / `impromptu-postgres-store` | P3: update fixtures + add `no-oop-plugins` ratchet tests |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 6.2 Scripts, CI Workflows, Fuzz, Eval, Installer & `verifiers/`

-   **`.github/workflows/ci.yml:181-182`:** Delete `:182` (`impromptu-skills`,
    `impromptu-tape`, `impromptu-feedback`, `impromptu-models`) in Phase 1 and
    `:181` (`impromptu-store`) in Phase 2.
-   **Other `.github/workflows/` (KEEP):** `release.yml:1048`,
    `release-cache-warm.yml:394`, `visual-checks.yml:131` build only
    `--bin imp`; `ios.yml:260` and `ui-bundle.yml:240` build
    `--bin imp-mobile-demo`; `coverage.yml:562,565` checks fuzz `--bins`.
-   **`tools/verify/test.sh`:** Delete `impromptu-swarm` and `impromptu-rbac`
    builds (`:285-286,567-568,602-603,924-925`) in Phase 1; delete
    `impromptu-store` builds (`:284,566,601,923`) in Phase 2. Keep
    `--workspace --bins` (`:976`, now linking only 8 non-fuzz binaries instead
    of 43) and `impromptu_ui` lines (`:795-936`).
-   **`tools/verify/pre_push_audit.sh:1349-1357`:** Delete `impromptu-swarm`
    (`:1354`) and `impromptu-rbac` (`:1357`) in Phase 1; delete
    `impromptu-store` (`:1352`) and update banner (`:1349`) in Phase 2.
-   **`tools/verify/coverage.sh:415,433`:** Keep `--workspace --bins`
    (automatically shrinks to the 8 retained binaries).
-   **`tools/fuzz/`:** All 30 fuzz targets stay; update only
    `tools/fuzz/src/targets.rs:1305` (`impromptu_tape::stdio_plugin` ->
    `impromptu_tape::plugin`) in Phase 3. (`tools/fuzz/src/targets.rs:556`
    continues fuzzing `parse_plugin_manifest_str`.)
-   **`tools/eval/suites/spec_gap/spec_gap_suite_test.rs:1306-1392`:** Keep in
    sync with `doctor.sh` `#16b` (`external-only` guard).
-   **`install.sh`, `tools/scripts/install_test.sh`, `tools/deploy/cloud/`:**
    Zero OOP plugin binary references (already `--bin imp` only).
-   **`verifiers/verify.sh` (34 files, Appendix A.4):** 27 assert
    `handshake is True` (P3), 13 build `--bin impromptu-store` (P2), 2 build
    sibling leaf binaries (`packages/swarm/verifiers/verify.sh:34`,
    `packages/flywheel/verifiers/verify.sh:32`, P1), 2 check `external-only`
    (`claude`, `computer`), 1 asserts `"cmd" not in m` (`permissions`, Keep),
    and 4 have zero direct OOP assertions (`cos`, `gemini`, `grok`, `imp`).
-   **`BUILD` manifests (Appendix A.6):** 266 reference lines across 41
    `BUILD` files point to `:impromptu-*` (excluding `:impromptu-ui`) or
    `:*_host_bin`, plus 35 deleted `rust_binary` stanzas (438 LOC) and 6
    deleted `*_host_bin` `rust_binary` stanzas (84 LOC).

### 6.3 Skills, Specs & Documentation (Phase 3)

94 OSS Markdown files contain 485 OOP/binary hit lines (Appendix A.8):

-   **`skills/create-plugin/`:** Already absent at `HEAD`. Stale references
    remain in `specs/keyboard-shortcuts.md:1218`,
    `specs/workbench.md:2894,2962,3002-3008,3037`, and
    `specs/packages.md:2293,2522-2553,2891,2903` (plus historical fixture
    strings in `packages/flywheel/tests/shift_left_test.rs:4957`,
    `packages/swarm/ui/tests/swarm_ui_cdp.test.ts:8257`, and
    `packages/swarm/ui/tests/provenance_expand.test.ts:419`).
-   **`skills/hacking-impromptu/SKILL.md:8,22,56,83,113`:** Replace OOP
    `plugin.toml` bundle guidance with in-process packages, `cmd`-free
    `<imp-frame>` UI overlays, and MCP/ACP.
-   **`skills/create-package/SKILL.md:50`:** Remove OOP `coordinator` note;
    delete `fixtures/race` shell stubs (Section 3.3).
-   **`ARCHITECTURE.md` (15 hit lines) & `packages/README.md` (42 hit
    lines):** Remove `impromptu-*` OOP binary labels, the "OOP Plugin"
    extension bullet (`ARCHITECTURE.md:282`), and stale `external-only` on
    `state/http/` (`ARCHITECTURE.md:207`). Keep `G11` `arch_doc_drift = 0`
    (`tools/verify/arch_ratchet.toml:18`).
-   **`specs/README.md:75,115`:** Update in Phase 3 together with the
    frontmatter `summary` of `specs/web.md` and `specs/computer-use.md` (left
    untouched in Phase 0 to preserve `doctor.sh` summary parity).
-   **`specs/adr/0001-unified-actors-and-tenancy.md`:** Keep its 5 historical
    lines unchanged.

--------------------------------------------------------------------------------

## 7. Three-Phase Disjoint Deletion Roadmap & LOC Impact

### 7.1 LOC Impact Summary (OSS Workspace, Option A)

Whole-file figures are exact `HEAD` line counts; partial-file and test
deletions are conservative estimates grounded in the verified spans above.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Phase | Whole-File Deletions (Exact) | Partial Prod / Build / Manifest (Est.) | OOP-Only Tests Deleted (Est.) | New Glue / Ratchet (Est.) | Net Delta (Est.) |
|---|---|---|---|---|---|
| **Phase 1** (leaf bins & tests) | 1,553L (39 files: 33 `src/bin` + 6 `*_host_bin`) | ~3,000L (206L stdio fns, ~1,740L resolvers, ~340L spawners, ~714L `Cargo`/`BUILD`) | ~4,000--6,000L | +~200L | **~-8,350 to -10,350L** |
| **Phase 2** (store & postgres) | 5,630L (4 files: 2 `src/bin` + `rpc_stdio.rs` + `oop_driver.rs`) | ~1,500L (308L `pg/local_io`, 152L `runners`, ~250L `rpc_backend`, ~790L other/`BUILD`) | ~2,000--2,800L | +~150L | **~-8,980 to -9,780L** |
| **Phase 3** (`core/`, manifests, scrub, ratchet) | 708L (4 files: `turn/.../child.rs` + 3 shell stubs) | ~1,500L (~500L `core`, 339L `store/plugin_bridge`, 253L `turn`, 116L `services`, 116L `plugin.toml`, ~176L `imp`/gates) | ~1,500--2,500L | +~150L | **~-3,560 to -4,560L** |
| **Total (Option A)** | **7,891L (47 files)** | **~6,000L** | **~7,500--11,300L** | **+~500L** | **~-20,890 to -24,690L** |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

*Notes:* Under Option C (retaining a renamed `pg_wire_bridge`), subtract
~2,000L from Phase 2. Non-fuzz workspace `[[bin]]` targets drop from **43 to
8** (35 deleted: `imp`, `impromptu-ui`, `imp-push-relay`, `imp-mobile-demo`,
`store_cli`, `eval`, `impromptu-speech2text`, `impromptu-flywheel` remain),
and 3 crates drop `nix`/`process-wrap` from `[dependencies]`.

### 7.2 Phase 1 -- Leaf Plugin Binaries, Registration & Leaf Tests

-   **Protected-root flag:** `IMPROMPTU_OWNER_APPROVED_CORE=1` (for `imp/`
    only; **`core/` and `state/` stay 100% untouched**).
-   **Fence:** `packages/*` (excluding `plugin.toml` `cmd`/`handshake*` and
    `packages/imp/tool/control/bin/imp-control`), `agent/`,
    `imp/{Cargo.toml,BUILD,src/builtins.rs,src/cli/agent.rs}`,
    `imp/tests/*` (non-store binary refs), `.github/workflows/ci.yml:182`,
    `tools/verify/{test.sh,pre_push_audit.sh}` (leaf-bin lines only). May be
    split into 2--3 parallel leaf-crate sub-changes after registering the 6
    built-ins and `hook-relay`.
-   **Steps:**
    1.  Register `computer`, `diff`, `git`, `insights`, `media`, and `views`
        as feature-gated `BuiltinEntry`s in `imp/src/builtins.rs` (Sec. 4.2).
    2.  Add hidden `imp agent hook-relay` (+ CLI test for `cli-cmds` 100%) and
        update `agent/src/hook_bridge.rs:1552,1600`.
    3.  Delete 33 non-store `src/bin/*.rs` (1,407L) + 6 `tests/*_host_bin.rs`
        (146L) + their `Cargo.toml` and `BUILD` stanzas; strip stdio mode from
        `impromptu-flywheel` and `impromptu-speech2text`.
    4.  Delete 40 leaf `run_*stdio*` functions, 11 package-local
        `resolve_bare_plugin_exe`, 8 `find_builtin_plugin_bin`, 13
        `find_<pkg>_bin`, the 3 sibling subprocess fallbacks (`flywheel`,
        `insights`, `automations`), `computer/src/local_io.rs:489-533`, and
        `nix`/`process-wrap` from `packages/insights/Cargo.toml:26-27`.
    5.  Execute Section 5.1 across all 27 `oop_*_test.rs` /
        `rpc_contract_test.rs` files and migrate non-store binary spawns in
        Appendix A.5 (leave `plugin.toml` `cmd` intact so
        `BuiltinEntry::matches_cmd` and `doctor.sh:8525` stay green).
    6.  Update `.github/workflows/ci.yml:182`, `tools/verify/test.sh`,
        `tools/verify/pre_push_audit.sh`,
        `packages/{swarm,flywheel,codex}/verifiers/verify.sh`, and leaf
        `BUILD` `data` refs (Appendix A.6).
-   **Exit gate & revert:** `cargo clippy --workspace --all-targets -- -D
    warnings`, `cargo test --workspace`, `doctor.sh --strict`,
    `pre_push_audit.sh --changed-only`, and `coverage.sh --check-ratchet` all
    exit `0`. Cleanly revertible because `core/` and `plugin.toml` contracts
    are unchanged.

### 7.3 Phase 2 -- Store & Postgres OOP Removal

-   **Prerequisite:** Owner confirmation on `OopPgDriver` (Section 4.3) and
    coordination with ADR 0001 Phase 1a on `state/{store,postgres}/`.
-   **Protected-root flag:** `IMPROMPTU_OWNER_APPROVED_CORE=1` (for `imp/`
    only; **`core/` stays 100% untouched**).
-   **Fence:** `state/{store,postgres,http}/` (excluding
    `state/store/src/plugin_bridge.rs` oneshot/resolver, kept for Phase 3),
    `tools/eval/Cargo.toml`, `BUILD`,
    `imp/src/{store_server.rs,state_migrate.rs,cli/state.rs,builtins.rs}`,
    remaining `open_store_path`/`connect_stdio`/`SharedStoreServer` test
    callers (Appendix A.5) + their `Cargo.toml` `[dev-dependencies]` and
    `BUILD` `rust_test` deps, `tools/verify/doctor.sh` (`#7b`, `#11f`),
    `.github/workflows/ci.yml:181`, `tools/verify/{test.sh,pre_push_audit.sh}`,
    and the 13 `verifiers/verify.sh` building `impromptu-store`.
-   **Steps:**
    1.  Add `SqliteMirrorEndpoint::with_import_fn` and inject it in
        `imp/src/state_migrate.rs`; migrate
        `state/postgres/src/{mirror,migrate,cutover}.rs`
        and `state/postgres/scripts/postgres_store_ctl.sh` off
        `impromptu-store` / `impromptu-postgres-store`.
    2.  Delete `state/postgres/src/rpc_stdio.rs` (2,819L),
        `state/postgres/src/oop_driver.rs` (1,476L, Option A),
        `state/postgres/src/bin/postgres_store.rs` (1,126L), and
        `state/postgres/src/local_io.rs` OOP blocks (`94-238`, `299-461`);
        drop `nix`/`process-wrap` from `state/postgres/Cargo.toml:62-63`;
        require `pkg-store` for `postgres_store` in `imp/src/builtins.rs`.
    3.  Scope `tools/verify/doctor.sh:2179-2196` to non-test
        `rust_library`/`rust_binary` stanzas; add an in-process SQLite test
        helper and convert `SharedStoreServer` to in-process
        `run_unix_store_server`; migrate all `open_store_path` /
        `connect_stdio` / `SharedStoreServer` callers + `tools/eval` (moving
        cross-process daemon tests to `imp/tests/` via `imp state --listen`).
    4.  Delete `state/store/src/bin/impromptu_store.rs` (209L),
        `runners.rs:102-253`, `rpc_backend.rs` stdio/resolver/fallback paths,
        `imp/src/store_server.rs` `OopStoreOpener` + stdio arms +
        `oop_driver_fallback`, `imp/src/builtins.rs:952-960`, and
        `imp/src/cli/state.rs` stdio default + `--sqlite-store-bin`.
    5.  Update `state/store/verifiers/contract_matrix.toml`,
        `doctor.sh:8868`, `.github/workflows/ci.yml:181`, `test.sh`,
        `pre_push_audit.sh`, the 13 `verifiers/verify.sh` (+
        `state/store/verifiers/verify.sh:6`), and `BUILD` `data` refs.
-   **Exit gate & revert:** Full workspace clippy/tests (including
    `state/store` conformance, `state/postgres` `rpc_and_listen_test` with
    `ec1`--`ec4` verified, `state/http`, and
    `imp state {mirror,migrate,backup}`),
    `doctor.sh --strict`, and `pre_push_audit.sh --changed-only` exit `0`.
    Cleanly revertible independent of Phase 1 and Phase 3.

### 7.4 Phase 3 -- `core/` Runtime, Manifest Cutover, Scrub, Docs & Ratchet

-   **Prerequisite:** Phases 1--2 landed and any downstream overlay migrated
    off `core::plugin` OOP APIs and `plugin.toml` `cmd`.
-   **Protected-root flag:** `IMPROMPTU_OWNER_APPROVED_CORE=1` (for `core/`
    and `imp/`).
-   **Fence:** `core/`, `imp/`, `packages/turn/`, `packages/services/`,
    `state/store/src/{plugin_bridge.rs,hooks.rs,rpc_server.rs}`,
    `clients/{web,mobile}/`, all 40 `plugin.toml` files,
    `packages/imp/tool/control/bin/imp-control`,
    `skills/create-package/fixtures/race/`, `tools/fuzz/src/targets.rs:1305`,
    UI/CDP files (Sec. 5.3), remaining `verifiers/verify.sh`,
    `tools/verify/{doctor.sh,doctor_gates_test.py}`, and the 93 non-ADR-0001
    Markdown files (Appendix A.8). May land as 3a (`core/` + manifest cutover)
    and 3b (renames + docs + ratchet) for smaller review diffs.
-   **Steps:**
    1.  Move `net` `--defer-listen` to typed config; key `BuiltinRegistry` by
        `name`; replace all 12 `spec.cmd.is_empty()` checks with
        `has_builtin_plugin`; delete all `core/` OOP items in Section 3.1,
        `packages/turn/src/plugin/runtime/child.rs` (401L) + one-shot
        dispatch (drop `process-wrap`, move `nix` to dev-deps), and
        `state/store/src/plugin_bridge.rs` one-shot/resolver blocks (339L).
    2.  Add fail-closed parse rejection for `cmd`, `args`, `cwd`, `handshake`,
        `handshake_timeout_ms`, `[[tools]].command`, `[[callbacks]].command`,
        and `[plugins.<name>].cmd`; strip those 116 lines from the 40
        `plugin.toml` files; delete the 3 shell RPC stubs (307L); update
        `core/src/pkg/manifest.rs` and `imp/src/pkg/scaffold.rs`.
    3.  Delete write-only `oop_widgets`/`oop_layouts` publication (keeping
        retired names in denylists); execute all renames in Section 3.5 and
        Appendix A.7 (keeping `"oop.tape"` read-only in `replay.rs:303`);
        update `tools/fuzz/src/targets.rs:1305` and
        `clients/mobile/rust/src/runtime.rs`.
    4.  Update UI/CDP tests (Sec. 5.3), script-spawning host tests (Sec. 5.2),
        the 27 `verifiers/verify.sh` `handshake` assertions, `doctor.sh`
        gates (Sec. 6.1), `arch_gates.rs`, and the 93 Markdown files
        (including `specs/README.md:75,115` with `specs/{web,computer-use}.md`).
    5.  Add the permanent `no-oop-plugins` ratchet (Section 7.5) + positive
        and negative unit tests in `tools/verify/doctor_gates_test.py`.
-   **Exit gate & revert:** Full `./tools/verify/doctor.sh --strict`,
    `./tools/verify/compile.sh`, `./tools/verify/test.sh`,
    `./tools/verify/pre_push_audit.sh --skip-tests`, `imp inspect arch
    --check` (`arch_doc_drift = 0`), `clients/web/scripts/build_frontend.sh`,
    `perf_ratchet.sh`, and affected CDP suites (`construct_host_cdp`,
    `frame_host_cdp`, `plugin_owned_pages_cdp`, `aux_views_cdp`,
    `keyboard_shortcuts_cdp`, `views_cdp`, `thread_reply_edge_cdp`,
    `feed_reply_thread_cdp`) all exit `0`.

### 7.5 Permanent `doctor.sh` Anti-Regression Ratchet (`no-oop-plugins`)

Phase 3 adds a hard-fail `no-oop-plugins` check in `tools/verify/doctor.sh`
(active even under `STRICT_ARCH=0`) enforcing:

1.  **Closed `[[bin]]` allowlist:** Non-fuzz OSS `Cargo.toml` `[[bin]]`
    targets MUST be a subset of `{imp, impromptu-ui, imp-push-relay,
    imp-mobile-demo, store_cli, eval, impromptu-speech2text,
    impromptu-flywheel}`, with zero `*_host_bin` `[[example]]` targets and
    zero undeclared `src/bin/*.rs` files (except
    `state/store/src/bin/cli.rs` with `autobins = false` at
    `state/store/Cargo.toml:5`) so Cargo auto-discovery cannot bypass the
    allowlist.
2.  **`cmd`-free `plugin.toml`:** Every OSS `plugin.toml` MUST declare
    `[capabilities]` and `rpc_version = 1`, and MUST NOT declare top-level
    `cmd`, `args`, `cwd`, `handshake`, `handshake_timeout_ms`,
    `[[tools]].command`, `[[callbacks]].command`, or `[runtime]`/`[rpc]`.
    (`SetupRecipe` `cmd` under `[setup]` remains permitted.)
3.  **Zero OOP runtime symbols:** Reject `RpcPeer::stdio`,
    `RpcPeer::serve_stdio`, `serve_stdio_plugin`, `run_stdio_plugin`,
    `connect_stdio`, `run_stdio_store_server`, `resolve_bare_plugin_exe`,
    `find_builtin_plugin_bin`, `build_plugin_command`, `run_oneshot_command`,
    `IMP_PLUGIN_BIN_DIR`, `IMP_STORE_BIN`, `IMP_STORE_PLUGIN_ROOTS`, and
    `IMP_POSTGRES_STORE_BIN` across **all** OSS `src/`; also reject
    `ChildProcessGroup` inside `core/src/plugin/`, `packages/turn/src/`, and
    `state/postgres/src/` (under Option A).
4.  **Zero new `oop`/`Oop` filenames or identifiers:** Reject files matching
    `(^|_)oop(_|\.)` or `rpc_stdio` and identifiers matching
    `\b(oop_|[a-z0-9_]*_oop|Oop[A-Z]|OOP_)` (excluding `loop`/`noop` words)
    across OSS `src/`, `tests/`, and `ui/` (excluding `dist/`).
5.  **Narrow explicit allowlist:** (a) retired reserved-table names
    `"oop_widgets"` / `"oop_layouts"` in the 4 denylist files (5 sites,
    Sec. 4.4) plus their 2 denylist assertions
    (`packages/services/tests/rbac_elevations_test.rs:4068`,
    `packages/services/tests/read_authorizer_test.rs:692`);
    (b) fail-closed `[plugins.oop]` rejection messages in
    `core/src/plugin/manifest.rs` and `imp/src/cli/plugin_toml.rs`;
    (c) read-only `"oop.tape"` replay filter in
    `packages/tape/src/replay.rs`; (d) `serve_external_mcp_stdio` and
    `run_up_repl_stdio`; and (e) historical ADRs under `specs/adr/`.

--------------------------------------------------------------------------------

## 8. Non-Goals & Deferred Follow-Ups

-   **No runtime edits in Phase 0:** This ADR touches only
    `specs/adr/0002-remove-oop-plugins.md` and `specs/README.md`.
-   **Layer B (`tokio::io::duplex` -> direct Rust calls):** Replacing
    in-process JSON-RPC framing in `core/src/plugin/{inproc,peer,supervisor}.rs`
    and `PluginBuilder` with direct `core::Plugin` /
    `core::protocol::Protocol` trait calls is deferred to a follow-up ADR
    (unlocking a further large deletion of `core::rpc::transport`,
    `rpc_schema_v1.json`, and `PluginBuilder` serialization wrappers).
-   **Retiring `imp state --listen` Unix socket:** Consolidating
    `RpcStoreBackend::connect_unix` and `state/store/src/rpc_server/` onto
    `state/http` is tracked separately under `specs/service-topology.md`.
-   **Folding `impromptu-flywheel` into `imp`:** Optional future CLI cleanup;
    Phase 1 only strips its stdio-RPC plugin mode.
-   **Moving `core/src/child.rs` out of `core/`:** Deferred to `W4.1b` in
    `specs/packages.md` once `packages/permissions/src/sandbox.rs` and `imp/`
    migrate off it.

--------------------------------------------------------------------------------

## Appendix A: Exhaustive Live-HEAD Inventory Tables

All tables below are generated directly from repository `HEAD` as of
2027-01-01, excluding `dist/`, `target/`, `node_modules/`, and any
non-exported downstream overlay directory. `BUILD` citations point to
companion Bazel manifests in the source tree.

### A.1 All 37 OOP and Dual-Purpose Plugin Binaries

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Binary | Source (`LOC`) | `Cargo.toml` | `BUILD` | In `imp`? | Kind | Action | Notes |
|---|---|---|---|---|---|---|---|
| `impromptu-agents` | `agent/src/bin/impromptu_agents.rs` (26) | `agent/Cargo.toml:8-10` | `agent/BUILD:83-96` | yes | Dual | DELETE (P1) | `--hook-relay` -> `imp agent hook-relay` |
| `impromptu-acp` | `packages/acp/src/bin/impromptu_acp.rs` (9) | `packages/acp/Cargo.toml:8-10` | `packages/acp/BUILD:49-62` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-cron` | `packages/automations/src/bin/cron.rs` (49) | `packages/automations/Cargo.toml:8-10` | `packages/automations/BUILD:58-68` | yes | Dual | DELETE (P1) | `automation` already on `imp automation` |
| `impromptu-claude` | `packages/claude/src/bin/impromptu_claude.rs` (9) | `packages/claude/Cargo.toml:8-10` | `packages/claude/BUILD:51-64` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-codemode` | `packages/codemode/src/bin/codemode.rs` (37) | `packages/codemode/Cargo.toml:9-11` | `packages/codemode/BUILD:43-53` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-codex` | `packages/codex/src/bin/impromptu_codex.rs` (9) | `packages/codex/Cargo.toml:8-10` | `packages/codex/BUILD:48-61` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-compaction` | `packages/compaction/src/bin/compaction.rs` (32) | `packages/compaction/Cargo.toml:8-10` | `packages/compaction/BUILD:40-50` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-computer` | `packages/computer/src/bin/impromptu_computer.rs` (31) | `packages/computer/Cargo.toml:11-13` | `packages/computer/BUILD:109-123` | no | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-diff` | `packages/diff/src/bin/impromptu_diff.rs` (15) | `packages/diff/Cargo.toml:8-10` | `packages/diff/BUILD:66-80` | no | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-feedback` | `packages/feedback/src/bin/impromptu_feedback.rs` (15) | `packages/feedback/Cargo.toml:8-10` | `packages/feedback/BUILD:42-56` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-flywheel` | `packages/flywheel/src/bin/impromptu_flywheel.rs` (23) | `packages/flywheel/Cargo.toml:8-10` | `packages/flywheel/BUILD:133-152` | yes | Dual | KEEP/STRIP (P1) | Keep 14-cmd CLI; drop stdio fallback |
| `impromptu-fs` | `packages/fs/src/bin/fs.rs` (37) | `packages/fs/Cargo.toml:8-10` | `packages/fs/BUILD:57-67` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-gemini` | `packages/gemini/src/bin/impromptu_gemini.rs` (9) | `packages/gemini/Cargo.toml:8-10` | `packages/gemini/BUILD:52-60` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-git` | `packages/git/src/bin/impromptu_git.rs` (31) | `packages/git/Cargo.toml:8-10` | `packages/git/BUILD:54-68` | no | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-github` | `packages/github/src/bin/impromptu_github.rs` (15) | `packages/github/Cargo.toml:8-10` | `packages/github/BUILD:48-62` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-grok` | `packages/grok/src/bin/impromptu_grok.rs` (9) | `packages/grok/Cargo.toml:8-10` | `packages/grok/BUILD:46-54` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-insights` | `packages/insights/src/bin/insights.rs` (239) | `packages/insights/Cargo.toml:12-14` | `packages/insights/BUILD:78-89` | no | Dual | DELETE (P1) | 3 CLI cmds stay `pub fn` + `insights/*` RPCs |
| `impromptu-knowledge` | `packages/knowledge/src/bin/knowledge.rs` (15) | `packages/knowledge/Cargo.toml:8-10` | `packages/knowledge/BUILD:56-70` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-mcp` | `packages/mcp/src/bin/mcp.rs` (9) | `packages/mcp/Cargo.toml:8-10` | `packages/mcp/BUILD:49-58` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-media` | `packages/media/src/bin/media.rs` (17) | `packages/media/Cargo.toml:8-10` | `packages/media/BUILD:70-79` | no | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-models` | `packages/models/src/bin/impromptu_models.rs` (11) | `packages/models/Cargo.toml:8-10` | `packages/models/BUILD:81-89` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-net` | `packages/net/src/bin/net.rs` (34) | `packages/net/Cargo.toml:8-10` | `packages/net/BUILD:49-59` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-rbac` | `packages/services/src/bin/impromptu_rbac.rs` (21) | `packages/services/Cargo.toml:8-10` | `packages/services/BUILD:132-142` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-shell` | `packages/shell/src/bin/shell.rs` (458) | `packages/shell/Cargo.toml:8-10` | `packages/shell/BUILD:80-91` | yes | Pure OOP | DELETE (P1) | Includes 409L OOP `mod unix_rpc` (`ToolAuthorizer`) |
| `impromptu-skills` | `packages/skills/src/bin/skills.rs` (15) | `packages/skills/Cargo.toml:12-14` | `packages/skills/BUILD:56-66` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-slack` | `packages/slack/src/bin/impromptu_slack.rs` (15) | `packages/slack/Cargo.toml:12-14` | `packages/slack/BUILD:58-72` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-speech2text` | `packages/speech2text/src/bin/speech2text.rs` (18) | `packages/speech2text/Cargo.toml:9-11` | `packages/speech2text/BUILD:54-64` | no | Dual | KEEP/STRIP (P1) | Keep HTTP `serve`/`descriptor`; drop `Stdio` |
| `impromptu-swarm` | `packages/swarm/src/bin/impromptu_swarm.rs` (59) | `packages/swarm/Cargo.toml:12-15` | `packages/swarm/BUILD:154-165` | yes | Dual | DELETE (P1) | `migrate` fails closed with `host = None` |
| `impromptu-tape` | `packages/tape/src/bin/tape.rs` (18) | `packages/tape/Cargo.toml:12-14` | `packages/tape/BUILD:73-84` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-tasks` | `packages/tasks/src/bin/impromptu_tasks.rs` (35) | `packages/tasks/Cargo.toml:8-10` | `packages/tasks/BUILD:71-85` | yes | Dual | DELETE (P1) | `migrate` fails closed with `host = None` |
| `impromptu-telemetry` | `packages/telemetry/src/bin/telemetry.rs` (32) | `packages/telemetry/Cargo.toml:8-10` | `packages/telemetry/BUILD:63-73` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-turn` | `packages/turn/src/bin/turn.rs` (17) | `packages/turn/Cargo.toml:8-10` | `packages/turn/BUILD:69-79` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-views` | `packages/views/src/bin/impromptu_views.rs` (15) | `packages/views/Cargo.toml:8-10` | `packages/views/BUILD:73-87` | no | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-workbench` | `packages/workbench/src/bin/workbench.rs` (32) | `packages/workbench/Cargo.toml:7-9` | `packages/workbench/BUILD:48-58` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-workspace` | `packages/workspace/src/bin/impromptu_workspace.rs` (32) | `packages/workspace/Cargo.toml:6-8` | `packages/workspace/BUILD:50-64` | yes | Pure OOP | DELETE (P1) | Stdio-RPC wrapper only |
| `impromptu-postgres-store` | `state/postgres/src/bin/postgres_store.rs` (1126) | `state/postgres/Cargo.toml:17-19` | `state/postgres/BUILD:77-89` | yes | Dual | DELETE* (P2) | `imp state`; `driver` gated (Sec. 4.3) |
| `impromptu-store` | `state/store/src/bin/impromptu_store.rs` (209) | `state/store/Cargo.toml:17-20` | `state/store/BUILD:109-122` | yes | Dual | DELETE (P2) | `imp state` + `with_import_fn` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.2 All 45 `plugin.toml` Manifests

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Manifest | `name` | `rpc_version` | `cmd` | `handshake` | `handshake_timeout_ms` | `distribution` | Action (P3) |
|---|---|---|---|---|---|---|---|
| `agent/plugin.toml` | `agents` | `agent/plugin.toml:3` | `["impromptu-agents"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/acp/plugin.toml` | `acp` | `packages/acp/plugin.toml:3` | `["impromptu-acp"]` (L7) | L8 | L9 | `external-only` (L4) | Drop `cmd`, `handshake*` |
| `packages/automations/plugin.toml` | `automations` | `packages/automations/plugin.toml:3` | `["impromptu-cron"]` (L4) | L5 | L6 | -- | Drop `cmd`, `handshake*` |
| `packages/automations/ui/plugin.toml` | `automations` | `packages/automations/ui/plugin.toml:7` | -- | -- | -- | -- | Keep (already `cmd`-free) |
| `packages/claude/plugin.toml` | `claude` | `packages/claude/plugin.toml:3` | `["impromptu-claude"]` (L7) | L8 | L9 | `external-only` (L4) | Drop `cmd`, `handshake*` |
| `packages/codemode/plugin.toml` | `codemode` | `packages/codemode/plugin.toml:3` | `["impromptu-codemode"]` (L6) | L7 | L8 | -- | Drop `cmd`, `handshake*` |
| `packages/codex/plugin.toml` | `codex` | `packages/codex/plugin.toml:3` | `["impromptu-codex"]` (L7) | L8 | L9 | `external-only` (L4) | Drop `cmd`, `handshake*` |
| `packages/compaction/plugin.toml` | `compaction` | `packages/compaction/plugin.toml:3` | `["impromptu-compaction"]` (L4) | L5 | L6 | -- | Drop `cmd`, `handshake*` |
| `packages/computer/plugin.toml` | `computer` | `packages/computer/plugin.toml:3` | `["impromptu-computer"]` (L7) | L8 | L9 | `external-only` (L4) | Drop `cmd`, `handshake*` |
| `packages/cos/ui/plugin.toml` | `cos` | `packages/cos/ui/plugin.toml:6` | -- | -- | -- | -- | Keep (already `cmd`-free) |
| `packages/diff/plugin.toml` | `diff` | `packages/diff/plugin.toml:3` | `["impromptu-diff"]` (L6) | L7 | L8 | `external-only` (L4) | Drop `cmd`, `handshake*` |
| `packages/feedback/plugin.toml` | `feedback` | `packages/feedback/plugin.toml:3` | `["impromptu-feedback"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/flywheel/plugin.toml` | `flywheel` | `packages/flywheel/plugin.toml:3` | `["impromptu-flywheel"]` (L6) | L7 | L8 | -- | Drop `cmd`, `handshake*` |
| `packages/fs/plugin.toml` | `fs` | `packages/fs/plugin.toml:3` | `["impromptu-fs"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/gemini/plugin.toml` | `gemini` | `packages/gemini/plugin.toml:3` | `["impromptu-gemini"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/git/plugin.toml` | `git` | `packages/git/plugin.toml:3` | `["impromptu-git"]` (L6) | L7 | L8 | `external-only` (L4) | Drop `cmd`, `handshake*` |
| `packages/github/plugin.toml` | `github` | `packages/github/plugin.toml:3` | `["impromptu-github"]` (L6) | L7 | L8 | -- | Drop `cmd`, `handshake*` |
| `packages/grok/plugin.toml` | `grok` | `packages/grok/plugin.toml:3` | `["impromptu-grok"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/imp/tool/control/plugin.toml` | `imp_tool_control` | `packages/imp/tool/control/plugin.toml:7` | `["bin/imp-control"]` (L9) | L8 | -- | -- | Drop `cmd`, `handshake` |
| `packages/insights/agent/insights/plugin.toml` | `insights` | `packages/insights/agent/insights/plugin.toml:3` | `["impromptu-insights"]` (L4) | L5 | L6 | -- | Drop `cmd`, `handshake*` |
| `packages/knowledge/plugin.toml` | `knowledge` | `packages/knowledge/plugin.toml:3` | `["impromptu-knowledge"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/mcp/plugin.toml` | `mcp` | `packages/mcp/plugin.toml:3` | `["impromptu-mcp"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/media/agent/media/plugin.toml` | `media` | `packages/media/agent/media/plugin.toml:3` | `["impromptu-media"]` (L4) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/models/plugin.toml` | `models` | `packages/models/plugin.toml:3` | `["impromptu-models"]` (L4) | L5 | L6 | -- | Drop `cmd`, `handshake*` |
| `packages/net/plugin.toml` | `net` | `packages/net/plugin.toml:3` | `["impromptu-net"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/permissions/plugin.toml` | `permissions` | `packages/permissions/plugin.toml:3` | -- | -- | -- | -- | Keep (already `cmd`-free) |
| `packages/services/plugin.toml` | `rbac` | `packages/services/plugin.toml:3` | `["impromptu-rbac"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/shell/plugin.toml` | `shell` | `packages/shell/plugin.toml:3` | `["impromptu-shell"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/skills/plugin.toml` | `skills` | `packages/skills/plugin.toml:3` | `["impromptu-skills"]` (L4) | L5 | L6 | -- | Drop `cmd`, `handshake*` |
| `packages/slack/plugin.toml` | `slack` | `packages/slack/plugin.toml:3` | `["impromptu-slack"]` (L6) | L7 | L8 | -- | Drop `cmd`, `handshake*` |
| `packages/speech2text/plugin.toml` | `speech2text` | `packages/speech2text/plugin.toml:3` | -- | L8 | L9 | `external-only` (L6) | Drop `handshake*` |
| `packages/swarm/plugin.toml` | `swarm` | `packages/swarm/plugin.toml:3` | `["impromptu-swarm"]` (L6) | L7 | L8 | -- | Drop `cmd`, `handshake*` |
| `packages/tape/plugin.toml` | `tape` | `packages/tape/plugin.toml:3` | `["impromptu-tape"]` (L4) | L5 | L6 | -- | Drop `cmd`, `handshake*` |
| `packages/tasks/plugin.toml` | `tasks` | `packages/tasks/plugin.toml:3` | `["impromptu-tasks"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/telemetry/plugin.toml` | `telemetry` | `packages/telemetry/plugin.toml:3` | `["impromptu-telemetry"]` (L4) | L5 | L6 | -- | Drop `cmd`, `handshake*` |
| `packages/turn/plugin.toml` | `turn` | `packages/turn/plugin.toml:3` | `["impromptu-turn"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/views/plugin.toml` | `views` | `packages/views/plugin.toml:3` | `["impromptu-views"]` (L6) | L7 | L8 | `external-only` (L4) | Drop `cmd`, `handshake*` |
| `packages/workbench/plugin.toml` | `workbench` | `packages/workbench/plugin.toml:3` | `["impromptu-workbench"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `packages/workspace/plugin.toml` | `workspace` | `packages/workspace/plugin.toml:3` | `["impromptu-workspace"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `skills/create-package/fixtures/race/protocol/coordinator/plugin.toml` | `race_coord` | `skills/create-package/fixtures/race/protocol/coordinator/plugin.toml:3` | `["bin/race-coord"]` (L6) | L4 | -- | -- | Drop `cmd`, `handshake` |
| `skills/create-package/fixtures/race/tool/bench/plugin.toml` | `race_tool_bench` | `skills/create-package/fixtures/race/tool/bench/plugin.toml:3` | `["bin/race-bench"]` (L5) | L4 | -- | -- | Drop `cmd`, `handshake` |
| `skills/create-package/fixtures/race/ui/plugin.toml` | `race` | `skills/create-package/fixtures/race/ui/plugin.toml:3` | -- | -- | -- | -- | Keep (already `cmd`-free) |
| `state/http/plugin.toml` | `store_http` | `state/http/plugin.toml:3` | -- | -- | -- | -- | Keep (already `cmd`-free) |
| `state/postgres/plugin.toml` | `postgres_store` | `state/postgres/plugin.toml:3` | `["impromptu-postgres-store"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |
| `state/store/plugin.toml` | `store` | `state/store/plugin.toml:3` | `["impromptu-store"]` (L5) | L6 | L7 | -- | Drop `cmd`, `handshake*` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.3 All `stdio` Entrypoints in OSS `src/` (67 Functions)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Location | Function | Lines | Action |
|---|---|---|---|
| `agent/src/lib.rs:1872-1874` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `agent/src/mcp_external/mod.rs:1697-1702` | `serve_external_mcp_stdio` | 6 | KEEP (non-OOP MCP/REPL) |
| `core/src/plugin/builder.rs:451-453` | `serve_stdio` | 3 | DELETE (P3) |
| `core/src/plugin/peer.rs:211-232` | `serve_stdio` | 22 | DELETE (P3) |
| `core/src/plugin/peer.rs:256-267` | `serve_stdio_plugin` | 12 | DELETE (P3) |
| `core/src/rpc/transport/mod.rs:115-121` | `stdio` | 7 | DELETE (P3) |
| `core/src/rpc/transport/mod.rs:279-287` | `serve_stdio` | 9 | DELETE (P3) |
| `imp/src/supervise/repl.rs:553-564` | `stdio` | 12 | KEEP (non-OOP MCP/REPL) |
| `imp/src/supervise/repl.rs:864-866` | `run_up_repl_stdio` | 3 | KEEP (non-OOP MCP/REPL) |
| `packages/acp/src/lib.rs:498-507` | `run_stdio_plugin` | 10 | DELETE (P1) |
| `packages/automations/src/lib.rs:3786-3790` | `run_stdio_plugin` | 5 | DELETE (P1) |
| `packages/automations/src/lib.rs:3792-3799` | `run_stdio_plugin_with_host` | 8 | DELETE (P1) |
| `packages/claude/src/lib.rs:447-454` | `run_stdio_plugin` | 8 | DELETE (P1) |
| `packages/codemode/src/lib.rs:427-429` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `packages/codemode/src/lib.rs:431-441` | `run_stdio_plugin_with_io` | 11 | RENAME -> `run_plugin_io_from_config` (P3) |
| `packages/codex/src/lib.rs:440-447` | `run_stdio_plugin` | 8 | DELETE (P1) |
| `packages/compaction/src/runtime.rs:1430-1434` | `run_stdio_plugin` | 5 | DELETE (P1) |
| `packages/computer/src/lib.rs:1161-1181` | `run_stdio_plugin` | 21 | DELETE (P1) |
| `packages/diff/src/plugin.rs:2050-2053` | `run_stdio_plugin` | 4 | DELETE (P1) |
| `packages/diff/src/plugin.rs:2056-2061` | `run_stdio_plugin_with_host` | 6 | DELETE (P1) |
| `packages/feedback/src/lib.rs:1413-1415` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `packages/flywheel/src/lib.rs:3504-3506` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `packages/flywheel/src/lib.rs:3510-3514` | `run_stdio_plugin_with_host` | 5 | DELETE (P1) |
| `packages/fs/src/runtime.rs:638-640` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `packages/fs/src/runtime.rs:642-652` | `run_stdio_plugin_with_io` | 11 | RENAME -> `run_plugin_io_from_config` (P3) |
| `packages/gemini/src/oop_bin.rs:391-393` | `run_gemini_plugin_stdio` | 3 | DELETE (P1) |
| `packages/git/src/lib.rs:669-672` | `run_stdio_plugin` | 4 | DELETE (P1) |
| `packages/github/src/lib.rs:3016-3019` | `run_stdio_plugin` | 4 | DELETE (P1) |
| `packages/grok/src/plugin.rs:728-730` | `run_grok_plugin_stdio` | 3 | DELETE (P1) |
| `packages/insights/src/plugin_rpc.rs:1161-1164` | `run_stdio_plugin` | 4 | DELETE (P1) |
| `packages/knowledge/src/lib.rs:2403-2405` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `packages/mcp/src/plugin.rs:535-537` | `run_mcp_stdio_plugin` | 3 | DELETE (P1) |
| `packages/media/src/plugin_rpc.rs:979-981` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `packages/models/src/oop_bin.rs:2709-2711` | `run_models_plugin_stdio` | 3 | DELETE (P1) |
| `packages/net/src/lib.rs:246-248` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `packages/net/src/lib.rs:267-278` | `run_stdio_plugin_with_opts` | 12 | DELETE (P1) |
| `packages/shell/src/runtime.rs:962-964` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `packages/shell/src/runtime.rs:968-982` | `run_stdio_plugin_with_authorizer` | 15 | DELETE (P1) |
| `packages/shell/src/runtime.rs:985-995` | `run_stdio_plugin_with_io` | 11 | RENAME -> `run_plugin_io_from_config` (P3) |
| `packages/skills/src/plugin.rs:2517-2519` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `packages/slack/src/lib.rs:928-931` | `run_stdio_plugin` | 4 | DELETE (P1) |
| `packages/speech2text/src/lib.rs:1141-1156` | `run_stdio_plugin_with_io` | 16 | RENAME -> `run_plugin_io_from_config` (P3) |
| `packages/speech2text/src/lib.rs:1158-1162` | `run_stdio_plugin` | 5 | DELETE (P1) |
| `packages/tape/src/plugin_rpc.rs:507-510` | `run_stdio_plugin` | 4 | DELETE (P1) |
| `packages/tasks/src/tools.rs:1977-1980` | `run_stdio_plugin` | 4 | DELETE (P1) |
| `packages/tasks/src/tools.rs:1983-1988` | `run_stdio_plugin_with_host` | 6 | DELETE (P1) |
| `packages/telemetry/src/lib.rs:1599-1601` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `packages/turn/src/plugin/builder.rs:557-560` | `serve_stdio` | 4 | DELETE (P3) |
| `packages/turn/src/runtime.rs:343-347` | `run_stdio_plugin` | 5 | DELETE (P1) |
| `packages/views/src/tools.rs:3131-3133` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `packages/views/src/tools.rs:3136-3140` | `run_stdio_plugin_with_host` | 5 | DELETE (P1) |
| `packages/workbench/src/lib.rs:297-307` | `run_stdio_plugin_with_io` | 11 | RENAME -> `run_plugin_io_from_config` (P3) |
| `packages/workbench/src/lib.rs:309-311` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `packages/workspace/src/lib.rs:810-812` | `run_stdio_plugin` | 3 | DELETE (P1) |
| `packages/workspace/src/lib.rs:814-824` | `run_stdio_plugin_with_io` | 11 | RENAME -> `run_plugin_io_from_config` (P3) |
| `state/postgres/src/oop_driver.rs:1456-1476` | `run_stdio_pg_driver_server` | 21 | DELETE* (P2) |
| `state/postgres/src/rpc_stdio.rs:110-198` | `connect_stdio` | 89 | DELETE (P2) |
| `state/postgres/src/rpc_stdio.rs:2786-2819` | `serve_postgres_store_stdio` | 34 | DELETE (P2) |
| `state/postgres/src/server.rs:992-994` | `run_stdio_postgres_store_server` | 3 | DELETE (P2) |
| `state/postgres/src/server.rs:997-1004` | `run_stdio_postgres_store_server_with_options` | 8 | DELETE (P2) |
| `state/store/src/rpc_backend.rs:930-938` | `connect_stdio` | 9 | DELETE (P2) |
| `state/store/src/rpc_backend.rs:942-954` | `connect_stdio_with_token` | 13 | DELETE (P2) |
| `state/store/src/rpc_backend.rs:956-965` | `connect_stdio_filtered` | 10 | DELETE (P2) |
| `state/store/src/rpc_backend.rs:967-1008` | `connect_stdio_inner` | 42 | DELETE (P2) |
| `state/store/src/rpc_server/runners.rs:102-108` | `run_stdio_store_server` | 7 | DELETE (P2) |
| `state/store/src/rpc_server/runners.rs:110-120` | `run_stdio_store_server_with_init` | 11 | DELETE (P2) |
| `state/store/src/rpc_server/runners.rs:207-253` | `run_stdio_store_server_with_auth` | 47 | DELETE (P2) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.4 Package and State `verifiers/verify.sh` Checks (30 of 34 Files)

The remaining 4 files (`packages/cos/verifiers/verify.sh`,
`packages/gemini/verifiers/verify.sh`, `packages/grok/verifiers/verify.sh`,
and `packages/imp/verifiers/verify.sh`) contain zero direct OOP assertions;
`packages/imp/verifiers/verify.sh:5` delegates to `imp pkg check --strict`.
Of the 30 rows below, `packages/permissions/verifiers/verify.sh:24` already
asserts `"cmd" not in m` (Keep).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | `handshake` | `cmd` / `IMP_STORE_BIN` | `--bin` builds | `external-only` | Phase |
|---|---|---|---|---|---|
| `packages/automations/verifiers/verify.sh` | L19 | -- | L29 | -- | P2/P3 |
| `packages/claude/verifiers/verify.sh` | -- | -- | -- | L18,L20 | P3 |
| `packages/codemode/verifiers/verify.sh` | L19 | -- | -- | -- | P3 |
| `packages/codex/verifiers/verify.sh` | -- | L2 | -- | -- | P1 |
| `packages/compaction/verifiers/verify.sh` | L19 | -- | -- | -- | P3 |
| `packages/computer/verifiers/verify.sh` | L19 | -- | -- | L20 | P3 |
| `packages/feedback/verifiers/verify.sh` | L19 | -- | L29 | -- | P2/P3 |
| `packages/flywheel/verifiers/verify.sh` | L19 | -- | L32 | -- | P1/P2/P3 |
| `packages/fs/verifiers/verify.sh` | L19 | -- | -- | -- | P3 |
| `packages/git/verifiers/verify.sh` | L19 | -- | -- | -- | P3 |
| `packages/github/verifiers/verify.sh` | L19 | -- | L29 | -- | P2/P3 |
| `packages/knowledge/verifiers/verify.sh` | L19 | -- | L29 | -- | P2/P3 |
| `packages/mcp/verifiers/verify.sh` | L19 | -- | -- | -- | P3 |
| `packages/models/verifiers/verify.sh` | L19 | -- | L32 | -- | P2/P3 |
| `packages/net/verifiers/verify.sh` | L19 | -- | -- | -- | P3 |
| `packages/permissions/verifiers/verify.sh` | -- | L24 | -- | -- | Keep |
| `packages/services/verifiers/verify.sh` | L19 | -- | L29 | -- | P2/P3 |
| `packages/shell/verifiers/verify.sh` | L19 | -- | -- | -- | P3 |
| `packages/skills/verifiers/verify.sh` | L19 | -- | L31 | -- | P2/P3 |
| `packages/slack/verifiers/verify.sh` | L20 | -- | -- | -- | P3 |
| `packages/speech2text/verifiers/verify.sh` | L19 | -- | -- | -- | P3 |
| `packages/swarm/verifiers/verify.sh` | L19 | -- | L34 | -- | P1/P2/P3 |
| `packages/tape/verifiers/verify.sh` | L19 | -- | L29 | -- | P2/P3 |
| `packages/tasks/verifiers/verify.sh` | L19 | -- | L32 | -- | P2/P3 |
| `packages/telemetry/verifiers/verify.sh` | L19 | -- | L29 | -- | P2/P3 |
| `packages/turn/verifiers/verify.sh` | L19 | -- | -- | -- | P3 |
| `packages/workbench/verifiers/verify.sh` | L19 | -- | -- | -- | P3 |
| `packages/workspace/verifiers/verify.sh` | L19 | -- | -- | -- | P3 |
| `state/postgres/verifiers/verify.sh` | L68 | L12,L66 | L155 | -- | P2/P3 |
| `state/store/verifiers/verify.sh` | L27 | L6 | -- | -- | P2/P3 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.5 Other OSS `tests/**/*.rs` Files Touching OOP Binaries or Store Helpers

Excludes the 27 files in Section 5.1, the 3 non-store `rpc_*` files in
Section 5.2, and the 2 files referencing only the kept `impromptu-ui`
binary (`clients/web/tests/health_probes_test.rs` and
`packages/services/tests/auto_update_test.rs:169`). Note that
`packages/computer/tests/host_test.rs:1680` is a kept desktop app-ID
denylist literal (`"impromptu-workbench"`), and
`packages/swarm/tests/swarm_host_bin.rs` is omitted from this regex
because it calls `serve_stdio` directly (listed in Section 3.3).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hit Lines | Line Numbers | Matched Tokens |
|---|---|---|---|
| `clients/mobile/rust/tests/mobile_demo_test.rs` | 2 | 504, 1031 | `impromptu-tasks`, `open_store_path` |
| `clients/web/tests/common.rs` | 1 | 32 | `open_store_path` |
| `imp/tests/cli_pair_test.rs` | 1 | 662 | `open_store_path` |
| `imp/tests/cli_plugin_test.rs` | 7 | 291, 338, 345, 357, 540, 553, 570 | `IMP_PLUGIN_BIN_DIR`, `impromptu-fs` |
| `imp/tests/cli_setup_test.rs` | 1 | 1571 | `open_store_path` |
| `imp/tests/cli_test.rs` | 42 | 418, 586, 707, 723, 724, 797, 822, 823, 860, 931, 971, 992, 993, 1151, 1165, 1171, 1176, 1177, 1205, 1206, 1265, 1266, 1267, 1268, 1269, 1270, 1271, 1272, 1273, 1274, 1275, 1420, 1431, 1433, 1460, 1528, 1546, 1673, 1701, 1702, 1758, 1759 | `IMP_PLUGIN_BIN_DIR`, `IMP_STORE_BIN`, `impromptu-feedback`, `impromptu-fs`, `impromptu-knowledge`, `impromptu-models`, `impromptu-shell`, `impromptu-skills`, `impromptu-store`, `impromptu-tape`, `impromptu-tasks`, `impromptu-telemetry`, `impromptu-turn`, `impromptu-workspace`, `open_store_path`, `resolve_bare_plugin_exe` |
| `imp/tests/common/mod.rs` | 1 | 316 | `resolve_bare_plugin_exe` |
| `imp/tests/feedback_e2e_test.rs` | 11 | 1, 12, 57, 58, 68, 142, 143, 177, 178, 233, 235 | `IMP_PLUGIN_BIN_DIR`, `IMP_STORE_BIN`, `SharedStoreServer`, `impromptu-feedback`, `impromptu-store`, `open_store_path` |
| `imp/tests/headless_test.rs` | 14 | 380, 472, 798, 850, 953, 989, 1006, 1024, 1095, 1098, 1182, 1195, 1199, 1204 | `IMP_PLUGIN_BIN_DIR`, `SharedStoreServer`, `impromptu-net`, `impromptu-store`, `impromptu-telemetry`, `open_store_path` |
| `imp/tests/inproc_builtins_test.rs` | 5 | 188, 196, 268, 269, 1865 | `IMP_PLUGIN_BIN_DIR`, `IMP_STORE_BIN`, `impromptu-store`, `open_store_path` |
| `imp/tests/inspect_cli_test.rs` | 6 | 7, 108, 227, 500, 507, 843 | `IMP_PLUGIN_BIN_DIR`, `impromptu-fs`, `open_store_path` |
| `imp/tests/knowledge_e2e_test.rs` | 9 | 1, 55, 56, 69, 107, 138, 139, 173, 174 | `IMP_PLUGIN_BIN_DIR`, `IMP_STORE_BIN`, `SharedStoreServer`, `impromptu-knowledge`, `impromptu-store` |
| `imp/tests/role_inheritance_test.rs` | 1 | 226 | `open_store_path` |
| `imp/tests/scoped_state_runner_test.rs` | 1 | 150 | `connect_stdio` |
| `imp/tests/services_test.rs` | 2 | 61, 62 | `open_store_path` |
| `imp/tests/store_seed_e2e_test.rs` | 1 | 1190 | `connect_stdio` |
| `imp/tests/store_skills_test.rs` | 8 | 187, 243, 268, 344, 371, 421, 640, 768 | `open_store_path` |
| `packages/acp/tests/acp_test.rs` | 3 | 1, 6, 2121 | `impromptu-acp` |
| `packages/automations/tests/automation_test.rs` | 4 | 1592, 1593, 1598, 1770 | `CARGO_BIN_EXE_impromptu-cron`, `CARGO_BIN_EXE_impromptu-store`, `impromptu-cron`, `impromptu-store` |
| `packages/automations/tests/cron_host_bin.rs` | 2 | 5, 32 | `run_stdio_plugin` |
| `packages/automations/tests/cron_test.rs` | 7 | 2, 70, 84, 97, 104, 275, 299 | `CARGO_BIN_EXE_impromptu-cron`, `impromptu-cron` |
| `packages/automations/tests/trigger_test.rs` | 6 | 39, 53, 66, 73, 742, 748 | `CARGO_BIN_EXE_impromptu-cron`, `impromptu-cron` |
| `packages/claude/tests/claude_test.rs` | 2 | 541, 620 | `impromptu-claude` |
| `packages/codemode/tests/callable_test.rs` | 6 | 132, 133, 147, 162, 168, 1162 | `CARGO_BIN_EXE_impromptu-codemode`, `find_codemode_bin`, `impromptu-codemode` |
| `packages/codemode/tests/codemode_test.rs` | 9 | 2, 816, 817, 831, 837, 841, 1883, 1898, 2028 | `CARGO_BIN_EXE_impromptu-codemode`, `find_codemode_bin`, `impromptu-codemode` |
| `packages/codex/tests/codex_test.rs` | 9 | 2, 870, 880, 2486, 2809, 2810, 2816, 2845, 3000 | `CARGO_BIN_EXE_impromptu-codex`, `impromptu-codex` |
| `packages/compaction/tests/compaction_parity_test.rs` | 6 | 64, 76, 83, 84, 104, 941 | `CARGO_BIN_EXE_impromptu-compaction`, `impromptu-compaction` |
| `packages/compaction/tests/compaction_plugin_test.rs` | 9 | 2, 69, 81, 88, 89, 370, 383, 575, 658 | `CARGO_BIN_EXE_impromptu-compaction`, `impromptu-compaction` |
| `packages/computer/tests/browser_cdp_test.rs` | 6 | 52, 74, 1299, 1372, 1373, 1374 | `CARGO_BIN_EXE_impromptu-computer`, `impromptu-computer` |
| `packages/computer/tests/desktop_test.rs` | 2 | 3438, 3460 | `CARGO_BIN_EXE_impromptu-computer`, `impromptu-computer` |
| `packages/computer/tests/host_test.rs` | 1 | 1680 | `impromptu-workbench` |
| `packages/diff/tests/diff_host_bin.rs` | 3 | 5, 11, 12 | `impromptu-diff`, `run_stdio_plugin` |
| `packages/diff/tests/policy_test.rs` | 6 | 2, 47, 55, 62, 64, 229 | `CARGO_BIN_EXE_impromptu-store`, `connect_stdio`, `impromptu-store` |
| `packages/feedback/tests/feedback_test.rs` | 2 | 18, 39 | `open_store_path` |
| `packages/flywheel/tests/ecosystem_audit_test.rs` | 1 | 541 | `impromptu-flywheel` |
| `packages/flywheel/tests/flywheel_host_bin.rs` | 2 | 5, 16 | `run_stdio_plugin` |
| `packages/flywheel/tests/flywheel_test.rs` | 6 | 8429, 9382, 25406, 25454, 25574, 25679 | `impromptu-github`, `impromptu-media` |
| `packages/flywheel/tests/host_bridge_test.rs` | 1 | 70 | `impromptu-flywheel` |
| `packages/flywheel/tests/oss_test.rs` | 4 | 1, 33, 47, 81 | `impromptu-flywheel` |
| `packages/flywheel/tests/pre_promote_test.rs` | 3 | 22, 897, 933 | `open_store_path` |
| `packages/flywheel/tests/pure_store_test.rs` | 3 | 3, 44, 116 | `impromptu-store` |
| `packages/fs/tests/attachments_test.rs` | 4 | 571, 572, 573, 617 | `CARGO_BIN_EXE_impromptu-fs`, `find_fs_bin`, `impromptu-fs` |
| `packages/fs/tests/fs_plugin_test.rs` | 9 | 2, 335, 416, 437, 477, 584, 585, 586, 638 | `CARGO_BIN_EXE_impromptu-fs`, `find_fs_bin`, `impromptu-fs`, `run_stdio_plugin` |
| `packages/fs/tests/fs_test.rs` | 2 | 683, 692 | `impromptu-fs` |
| `packages/gemini/tests/gemini_test.rs` | 5 | 1, 145, 148, 862, 889 | `CARGO_BIN_EXE_impromptu-gemini`, `impromptu-gemini` |
| `packages/insights/tests/friction_test.rs` | 3 | 291, 318, 670 | `impromptu-insights`, `impromptu-tape` |
| `packages/insights/tests/insights_test.rs` | 7 | 15, 22, 165, 173, 177, 183, 189 | `CARGO_BIN_EXE_impromptu-insights`, `impromptu-insights`, `impromptu-tape` |
| `packages/knowledge/tests/dreaming_test.rs` | 2 | 15, 482 | `find_knowledge_bin`, `impromptu-knowledge` |
| `packages/knowledge/tests/memory_hydration_test.rs` | 3 | 32, 1598, 1713 | `find_knowledge_bin`, `impromptu-knowledge` |
| `packages/models/tests/models_test.rs` | 4 | 4267, 4271, 4274, 4284 | `CARGO_BIN_EXE_impromptu-models`, `impromptu-models` |
| `packages/models/tests/quota_test.rs` | 6 | 372, 381, 771, 894, 1025, 1028 | `open_store_path` |
| `packages/net/tests/net_test.rs` | 8 | 2, 67, 81, 94, 101, 547, 562, 666 | `CARGO_BIN_EXE_impromptu-net`, `impromptu-net` |
| `packages/services/tests/arch_ratchet_test.rs` | 1 | 1589 | `impromptu-store` |
| `packages/services/tests/contract_graph_test.rs` | 1 | 1515 | `impromptu-store` |
| `packages/services/tests/inbox_policy_test.rs` | 10 | 2, 13, 49, 115, 117, 118, 122, 140, 231, 1228 | `CARGO_BIN_EXE_impromptu-rbac`, `impromptu-rbac`, `impromptu-store`, `resolve_bare_plugin_exe` |
| `packages/services/tests/input_bridge_test.rs` | 3 | 979, 984, 1129 | `open_store_path` |
| `packages/services/tests/plugin_host_test.rs` | 13 | 343, 687, 1547, 1677, 1691, 2575, 2771, 2784, 2860, 2862, 3093, 4517, 4556 | `SharedStoreServer`, `impromptu-store`, `open_store_path` |
| `packages/services/tests/rbac_elevations_test.rs` | 19 | 1002, 1073, 1078, 1080, 1081, 1085, 1110, 1269, 4848, 4886, 4888, 4889, 4890, 4892, 4893, 4897, 4922, 5032, 5036 | `CARGO_BIN_EXE_impromptu-rbac`, `CARGO_BIN_EXE_impromptu-store`, `impromptu-rbac`, `impromptu-store`, `open_store_path`, `resolve_bare_plugin_exe` |
| `packages/services/tests/read_authorizer_test.rs` | 7 | 3, 15, 44, 46, 47, 51, 69 | `CARGO_BIN_EXE_impromptu-rbac`, `impromptu-rbac`, `impromptu-store`, `resolve_bare_plugin_exe` |
| `packages/services/tests/settings_patch_test.rs` | 8 | 1143, 1176, 1328, 1622, 3945, 3979, 4011, 4093 | `impromptu-fs`, `impromptu-gemini`, `impromptu-mcp`, `impromptu-postgres-store`, `impromptu-shell`, `impromptu-swarm` |
| `packages/services/tests/support/bin.rs` | 1 | 7 | `resolve_bare_plugin_exe` |
| `packages/services/tests/tool_access_test.rs` | 3 | 2500, 2841, 2885 | `open_store_path` |
| `packages/shell/tests/net_grants_test.rs` | 5 | 1485, 1528, 1645, 1681, 1711 | `impromptu-shell` |
| `packages/shell/tests/shell_plugin_test.rs` | 12 | 2, 24, 25, 439, 482, 552, 588, 627, 659, 679, 747, 971 | `find_shell_bin`, `impromptu-shell`, `run_stdio_plugin` |
| `packages/shell/tests/shell_test.rs` | 1 | 459 | `impromptu-shell` |
| `packages/skills/tests/role_scoping_test.rs` | 6 | 31, 1073, 1079, 1287, 1293, 1301 | `find_skills_bin`, `impromptu-skills` |
| `packages/speech2text/tests/speech2text_test.rs` | 3 | 691, 696, 704 | `impromptu-speech2text` |
| `packages/swarm/tests/channel_policy_test.rs` | 6 | 3, 22, 34, 41, 61, 330 | `CARGO_BIN_EXE_impromptu-swarm`, `impromptu-swarm`, `load_oop_store_plugins` |
| `packages/swarm/tests/commit_policy_test.rs` | 6 | 3, 62, 70, 77, 79, 309 | `CARGO_BIN_EXE_impromptu-store`, `connect_stdio`, `impromptu-store` |
| `packages/swarm/tests/lease_test.rs` | 6 | 2, 58, 66, 73, 75, 278 | `CARGO_BIN_EXE_impromptu-store`, `connect_stdio`, `impromptu-store` |
| `packages/swarm/tests/lifecycle_test.rs` | 32 | 145, 235, 236, 350, 439, 662, 668, 823, 827, 955, 970, 2778, 2910, 2911, 3290, 4503, 4712, 4731, 5810, 6107, 6206, 6427, 6740, 7127, 7427, 7564, 7728, 7763, 7777, 8097, 8099, 8483 | `open_store_path` |
| `packages/swarm/tests/pause_checkpoint_test.rs` | 5 | 251, 259, 264, 266, 394 | `CARGO_BIN_EXE_impromptu-store`, `impromptu-store` |
| `packages/swarm/tests/role_fork_test.rs` | 9 | 863, 3210, 3251, 3629, 3663, 4304, 4334, 5340, 5379 | `impromptu-tape`, `open_store_path` |
| `packages/swarm/tests/spawn_store_free_test.rs` | 12 | 567, 572, 578, 963, 983, 2599, 2603, 2607, 2713, 3696, 3725, 3900 | `IMP_STORE_BIN`, `find_workspace_bin`, `impromptu-fs`, `impromptu-shell`, `impromptu-store`, `impromptu-tape`, `impromptu-workspace` |
| `packages/swarm/tests/supervisor_test.rs` | 12 | 223, 406, 630, 781, 784, 1032, 1154, 1438, 1513, 2837, 7398, 7423 | `SharedStoreServer`, `impromptu-store`, `open_store_path`, `with_store_bin` |
| `packages/swarm/tests/task_shepherd_test.rs` | 3 | 40, 658, 715 | `open_store_path` |
| `packages/swarm/tests/tool_access_wait_test.rs` | 4 | 219, 231, 238, 1434 | `CARGO_BIN_EXE_impromptu-swarm`, `impromptu-swarm` |
| `packages/swarm/tests/waiting_test.rs` | 8 | 16, 829, 856, 904, 916, 923, 1695, 1722 | `CARGO_BIN_EXE_impromptu-swarm`, `impromptu-swarm`, `open_store_path` |
| `packages/swarm/tests/wake_router_test.rs` | 18 | 4, 221, 233, 240, 1278, 1296, 2154, 2168, 2178, 2221, 2250, 2258, 2352, 6296, 6314, 6535, 6542, 6559 | `CARGO_BIN_EXE_impromptu-swarm`, `impromptu-swarm`, `load_oop_store_plugins` |
| `packages/swarm/tests/workflow_tools_test.rs` | 6 | 1342, 1554, 1562, 1566, 1587, 1717 | `impromptu-swarm`, `load_oop_store_plugins` |
| `packages/tasks/tests/tasks_host_bin.rs` | 3 | 7, 12, 13 | `impromptu-tasks`, `run_stdio_plugin` |
| `packages/tasks/tests/tasks_test.rs` | 3 | 8688, 8784, 8789 | `find_tasks_bin`, `impromptu-tasks` |
| `packages/telemetry/tests/events_ingest_test.rs` | 2 | 4, 21 | `open_store_path` |
| `packages/telemetry/tests/multi_user_attribution_test.rs` | 2 | 1, 72 | `open_store_path` |
| `packages/telemetry/tests/rollups_test.rs` | 4 | 889, 900, 1163, 1175 | `open_store_path` |
| `packages/telemetry/tests/telemetry_test.rs` | 27 | 1, 168, 182, 195, 203, 243, 289, 1041, 1080, 1201, 1243, 1391, 1422, 1596, 1736, 1797, 2005, 2015, 2241, 2250, 2268, 2393, 2420, 2775, 2787, 2805, 3286 | `CARGO_BIN_EXE_impromptu-telemetry`, `impromptu-telemetry`, `open_store_path` |
| `packages/telemetry/tests/usage_test.rs` | 12 | 4, 100, 278, 325, 368, 445, 510, 533, 543, 632, 678, 747 | `open_store_path` |
| `packages/telemetry/tests/views_test.rs` | 22 | 1, 98, 204, 315, 464, 575, 645, 760, 918, 1101, 1228, 1238, 1282, 1331, 1345, 1509, 1563, 1663, 1756, 1811, 1882, 2213 | `open_store_path` |
| `packages/turn/tests/turn_plugin_test.rs` | 9 | 32, 39, 40, 41, 49, 109, 696, 899, 901 | `CARGO_BIN_EXE_impromptu-turn`, `impromptu-turn` |
| `packages/views/tests/policy_test.rs` | 6 | 2, 49, 57, 64, 66, 220 | `CARGO_BIN_EXE_impromptu-store`, `connect_stdio`, `impromptu-store` |
| `packages/views/tests/views_host_bin.rs` | 3 | 6, 11, 12 | `impromptu-views`, `run_stdio_plugin` |
| `packages/workspace/tests/workspace_test.rs` | 7 | 2, 34, 160, 176, 177, 1079, 1087 | `CARGO_BIN_EXE_impromptu-workspace`, `find_workspace_bin`, `impromptu-workspace`, `run_stdio_plugin` |
| `state/http/tests/http_client_resilience_test.rs` | 7 | 4, 1180, 1193, 1199, 1200, 1333, 1334 | `connect_stdio`, `impromptu-postgres-store`, `impromptu-store` |
| `state/http/tests/http_conformance_test.rs` | 4 | 511, 512, 518, 527 | `connect_stdio`, `impromptu-store` |
| `state/postgres/tests/config_and_schema_test.rs` | 1 | 1093 | `impromptu-postgres-store` |
| `state/postgres/tests/cutover_test.rs` | 9 | 70, 71, 77, 78, 83, 92, 263, 280, 830 | `CARGO_BIN_EXE_impromptu-postgres-store`, `CARGO_BIN_EXE_impromptu-store`, `connect_stdio`, `impromptu-postgres-store`, `impromptu-store` |
| `state/postgres/tests/mirror_test.rs` | 12 | 2, 71, 72, 77, 86, 92, 93, 1376, 1518, 1540, 2039, 2044 | `CARGO_BIN_EXE_impromptu-postgres-store`, `CARGO_BIN_EXE_impromptu-store`, `IMP_STORE_BIN`, `connect_stdio`, `impromptu-postgres-store`, `impromptu-store` |
| `state/postgres/tests/state_mirror_migrate_test.rs` | 3 | 76, 78, 142 | `CARGO_BIN_EXE_impromptu-store`, `connect_stdio`, `impromptu-store` |
| `state/store/tests/rpc_store_test.rs` | 66 | 1, 107, 112, 117, 121, 123, 200, 226, 228, 414, 562, 618, 627, 725, 726, 752, 794, 824, 833, 850, 873, 940, 948, 955, 965, 977, 983, 984, 985, 986, 987, 1029, 1068, 1072, 1075, 1082, 1084, 1097, 1099, 1107, 1117, 1119, 1142, 1215, 1217, 1222, 1416, 2204, 2216, 2742, 2755, 3355, 3740, 3914, 3917, 3969, 4244, 4285, 4302, 6782, 6943, 6967, 7094, 8377, 8387, 15622 | `CARGO_BIN_EXE_impromptu-store`, `CARGO_BIN_EXE_impromptu-stubfallback-store`, `SharedStoreServer`, `connect_stdio`, `impromptu-store`, `load_oop_store_plugins`, `with_plugin_bin`, `with_store_bin` |
| `state/store/tests/store_test.rs` | 8 | 1764, 1811, 1864, 2068, 2069, 2340, 2525, 2526 | `open_store_path` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.6 `BUILD` Target References to OOP Binaries and `*_host_bin` (41 Files)

Excludes `:impromptu-ui` (kept). References to `:impromptu-flywheel` and
`:impromptu-speech2text` used strictly by CLI/HTTP-server tests stay;
all other references are deleted in Phase 1 (leaf) or Phase 2 (store).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `BUILD` File | Ref Lines | Line Numbers |
|---|---|---|
| `BUILD` | 2 | 149, 184 |
| `agent/BUILD` | 4 | 102, 117, 139, 166 |
| `clients/web/BUILD` | 5 | 247, 275, 277, 387, 409 |
| `imp/BUILD` | 94 | 359, 361, 363, 365, 367, 369, 371, 373, 375, 377, 379, 381, 383, 385, 387, 389, 391, 393, 395, 397, 399, 401, 403, 405, 407, 409, 411, 413, 415, 450, 452, 454, 456, 458, 460, 462, 464, 491, 493, 495, 497, 499, 501, 503, 506, 509, 513, 520, 522, 524, 526, 548, 614, 650, 751, 896, 898, 900, 902, 904, 906, 908, 910, 912, 914, 916, 917, 919, 921, 923, 925, 927, 929, 931, 933, 935, 963, 965, 967, 969, 970, 971, 973, 975, 976, 978, 980, 1006, 1101, 1103, 1154, 1156, 1181, 1183 |
| `packages/acp/BUILD` | 1 | 88 |
| `packages/automations/BUILD` | 9 | 75, 102, 125, 126, 149, 150, 151, 181, 182 |
| `packages/claude/BUILD` | 1 | 87 |
| `packages/codemode/BUILD` | 3 | 63, 84, 105 |
| `packages/codex/BUILD` | 2 | 85, 90 |
| `packages/compaction/BUILD` | 3 | 84, 106, 130 |
| `packages/computer/BUILD` | 3 | 170, 201, 231 |
| `packages/diff/BUILD` | 5 | 87, 128, 129, 132, 156 |
| `packages/feedback/BUILD` | 4 | 65, 67, 89, 91 |
| `packages/flywheel/BUILD` | 16 | 139, 140, 161, 162, 163, 191, 192, 196, 197, 198, 226, 250, 317, 318, 449, 577 |
| `packages/fs/BUILD` | 4 | 89, 117, 155, 175 |
| `packages/gemini/BUILD` | 3 | 71, 73, 96 |
| `packages/git/BUILD` | 1 | 99 |
| `packages/github/BUILD` | 4 | 71, 73, 98, 100 |
| `packages/grok/BUILD` | 2 | 62, 86 |
| `packages/insights/BUILD` | 3 | 132, 133, 134 |
| `packages/knowledge/BUILD` | 4 | 79, 102, 126, 163 |
| `packages/mcp/BUILD` | 2 | 73, 96 |
| `packages/media/BUILD` | 2 | 100, 101 |
| `packages/models/BUILD` | 5 | 100, 129, 167, 169, 213 |
| `packages/net/BUILD` | 2 | 80, 108 |
| `packages/services/BUILD` | 9 | 269, 312, 334, 377, 379, 731, 733, 762, 764 |
| `packages/shell/BUILD` | 4 | 114, 140, 177, 215 |
| `packages/skills/BUILD` | 6 | 74, 97, 125, 126, 169, 194 |
| `packages/slack/BUILD` | 1 | 114 |
| `packages/speech2text/BUILD` | 1 | 73 |
| `packages/swarm/BUILD` | 23 | 211, 231, 311, 313, 343, 345, 375, 408, 438, 440, 475, 551, 553, 603, 605, 651, 652, 684, 731, 788, 789, 842, 871 |
| `packages/tape/BUILD` | 2 | 153, 181 |
| `packages/tasks/BUILD` | 6 | 92, 118, 121, 141, 143, 144 |
| `packages/telemetry/BUILD` | 10 | 80, 100, 101, 126, 144, 160, 178, 179, 199, 215 |
| `packages/turn/BUILD` | 1 | 111 |
| `packages/views/BUILD` | 5 | 94, 171, 173, 174, 199 |
| `packages/workbench/BUILD` | 1 | 67 |
| `packages/workspace/BUILD` | 1 | 73 |
| `state/http/BUILD` | 2 | 163, 177 |
| `state/postgres/BUILD` | 7 | 111, 196, 197, 245, 246, 311, 312 |
| `state/store/BUILD` | 3 | 206, 257, 304 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.7 OSS `src/**/*.rs` Files Containing `oop`/`Oop` Identifiers

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hit Lines | Line Numbers |
|---|---|---|
| `clients/mobile/rust/src/runtime.rs` | 4 | 197, 210, 265, 271 |
| `core/src/plugin/builder.rs` | 4 | 374, 447, 517, 523 |
| `core/src/plugin/discovery.rs` | 2 | 284, 290 |
| `core/src/plugin/exec.rs` | 13 | 40, 41, 42, 159, 163, 692, 703, 713, 733, 839, 840, 841, 842 |
| `core/src/plugin/manifest.rs` | 5 | 27, 33, 50, 805, 812 |
| `core/src/plugin/mod.rs` | 2 | 116, 150 |
| `core/src/plugin/validate.rs` | 2 | 32, 33 |
| `core/src/state/approval.rs` | 2 | 95, 96 |
| `imp/src/builtins.rs` | 6 | 340, 349, 372, 522, 529, 534 |
| `imp/src/cli/inspect.rs` | 1 | 405 |
| `imp/src/cli/inspect/collect.rs` | 8 | 256, 257, 269, 275, 335, 336, 449, 450 |
| `imp/src/cli/plugin/scaffold.rs` | 6 | 57, 61, 62, 63, 66, 70 |
| `imp/src/cli/plugin_check.rs` | 3 | 183, 184, 188 |
| `imp/src/default_config.rs` | 30 | 146, 152, 158, 164, 170, 176, 182, 188, 194, 200, 206, 212, 218, 224, 230, 236, 242, 248, 254, 260, 266, 272, 278, 283, 289, 295, 301, 307, 313, 319 |
| `imp/src/lib.rs` | 7 | 434, 898, 946, 972, 1200, 1226, 1227 |
| `imp/src/runtime/plugin_fs.rs` | 2 | 1033, 1039 |
| `imp/src/store_seed.rs` | 3 | 181, 182, 261 |
| `imp/src/store_server.rs` | 21 | 240, 308, 311, 316, 399, 498, 578, 593, 600, 985, 989, 1153, 1158, 1209, 1210, 1454, 1455, 1532, 1841, 1844, 1913 |
| `imp/src/supervise/triad.rs` | 2 | 1169, 2189 |
| `imp/src/wiring.rs` | 7 | 9, 18, 224, 233, 235, 236, 238 |
| `imp/src/wiring/oop.rs` | 38 | 3, 11, 220, 227, 232, 249, 276, 282, 284, 287, 390, 408, 413, 414, 415, 425, 436, 450, 515, 516, 517, 518, 520, 521, 522, 523, 528, 574, 578, 620, 622, 636, 669, 673, 681, 686, 695, 698 |
| `imp/src/wiring/setup.rs` | 11 | 2, 3, 6, 9, 286, 309, 314, 322, 334, 341, 344 |
| `imp/src/wiring/store_swarm.rs` | 1 | 42 |
| `packages/automations/src/lib.rs` | 1 | 1011 |
| `packages/codemode/src/lib.rs` | 10 | 83, 151, 275, 281, 290, 305, 333, 347, 383, 387 |
| `packages/computer/src/lib.rs` | 9 | 475, 483, 594, 996, 1012, 1090, 1130, 1155, 1167 |
| `packages/fs/src/host_io.rs` | 1 | 824 |
| `packages/fs/src/runtime.rs` | 2 | 594, 598 |
| `packages/gemini/src/lib.rs` | 2 | 9, 21 |
| `packages/git/src/lib.rs` | 4 | 358, 370, 397, 406 |
| `packages/insights/src/friction.rs` | 3 | 72, 709, 711 |
| `packages/insights/src/lightbulb.rs` | 1 | 1354 |
| `packages/insights/src/tape_io.rs` | 1 | 1582 |
| `packages/models/src/advisor.rs` | 12 | 868, 869, 874, 882, 889, 891, 892, 893, 990, 1068, 1069, 1072 |
| `packages/models/src/auto_mode_judge.rs` | 10 | 3, 6, 20, 30, 32, 38, 41, 95, 96, 97 |
| `packages/models/src/bin/impromptu_models.rs` | 1 | 3 |
| `packages/models/src/lib.rs` | 4 | 4, 14, 25, 97 |
| `packages/models/src/oop_bin.rs` | 22 | 166, 171, 436, 515, 673, 1126, 1134, 1409, 1413, 1493, 1499, 1503, 1517, 1523, 1664, 1665, 1666, 1675, 1676, 1901, 1947, 2714 |
| `packages/models/src/oop_bin_tests.rs` | 6 | 53, 165, 296, 460, 846, 1270 |
| `packages/models/src/plugin_model.rs` | 16 | 1, 293, 303, 437, 520, 523, 533, 553, 588, 610, 642, 664, 670, 673, 688, 716 |
| `packages/models/src/policy_tests.rs` | 8 | 17, 138, 144, 173, 190, 214, 231, 232 |
| `packages/services/src/bin/impromptu_rbac.rs` | 1 | 14 |
| `packages/services/src/contracts/ingest.rs` | 1 | 202 |
| `packages/services/src/local_io/mod.rs` | 1 | 487 |
| `packages/services/src/local_io/plugin_fs.rs` | 1 | 777 |
| `packages/services/src/plugin_bridge.rs` | 26 | 188, 192, 194, 196, 200, 201, 202, 203, 204, 205, 206, 207, 210, 218, 220, 222, 226, 227, 228, 229, 232, 593, 623, 1468, 1487, 1491 |
| `packages/services/src/plugin_config.rs` | 5 | 294, 505, 506, 508, 532 |
| `packages/services/src/plugin_host/mod.rs` | 2 | 599, 771 |
| `packages/services/src/rbac.rs` | 4 | 2209, 2243, 2280, 2291 |
| `packages/services/src/services.rs` | 6 | 303, 320, 834, 1037, 1358, 1387 |
| `packages/shell/src/runtime.rs` | 3 | 851, 921, 1341 |
| `packages/swarm/src/actor_bridge/mod.rs` | 2 | 2187, 2576 |
| `packages/swarm/src/actor_bridge/pre_promote.rs` | 1 | 94 |
| `packages/swarm/src/bin/impromptu_swarm.rs` | 3 | 7, 47, 54 |
| `packages/swarm/src/checkpoint.rs` | 1 | 61 |
| `packages/swarm/src/lib.rs` | 6 | 515, 1187, 1197, 1202, 1293, 1297 |
| `packages/swarm/src/spawn/inproc.rs` | 3 | 433, 634, 644 |
| `packages/swarm/src/tools.rs` | 44 | 703, 727, 756, 757, 782, 791, 801, 802, 819, 876, 935, 936, 952, 986, 1025, 1031, 1062, 1080, 1083, 1086, 1088, 1092, 1095, 1110, 1142, 1171, 1240, 1410, 1428, 1433, 1459, 1475, 1490, 1511, 1545, 1558, 1570, 1575, 1595, 1821, 1823, 1839, 1863, 1885 |
| `packages/tape/src/branch_state.rs` | 10 | 1023, 1031, 1055, 1056, 1059, 1063, 1064, 1127, 1147, 1435 |
| `packages/tape/src/lib.rs` | 2 | 125, 762 |
| `packages/tape/src/replay.rs` | 1 | 303 |
| `packages/tape/src/stdio_plugin.rs` | 3 | 4, 479, 593 |
| `packages/tasks/src/tools.rs` | 1 | 2363 |
| `packages/turn/src/lib.rs` | 1 | 328 |
| `packages/turn/src/plugin/bridge.rs` | 9 | 2, 147, 148, 319, 325, 346, 364, 372, 379 |
| `packages/turn/src/plugin/builder.rs` | 4 | 414, 553, 633, 644 |
| `packages/turn/src/plugin/mod.rs` | 1 | 33 |
| `packages/turn/src/plugin/runtime/callback_reg.rs` | 2 | 396, 562 |
| `packages/turn/src/plugin/runtime/stream.rs` | 5 | 16, 17, 93, 101, 105 |
| `packages/turn/src/step.rs` | 1 | 869 |
| `packages/workspace/src/lib.rs` | 6 | 674, 682, 741, 754, 778, 796 |
| `state/postgres/src/lib.rs` | 2 | 18, 76 |
| `state/postgres/src/oop_driver.rs` | 14 | 731, 738, 760, 838, 879, 910, 942, 949, 1029, 1038, 1045, 1055, 1351, 1454 |
| `state/postgres/src/server.rs` | 8 | 77, 99, 156, 157, 211, 549, 579, 593 |
| `state/store/src/hooks.rs` | 18 | 199, 200, 273, 274, 632, 662, 664, 701, 707, 729, 730, 739, 746, 747, 761, 846, 852, 2479 |
| `state/store/src/hooks/after_loop.rs` | 1 | 1468 |
| `state/store/src/plugin_bridge.rs` | 2 | 1798, 1892 |
| `state/store/src/rpc_backend.rs` | 2 | 2200, 2202 |
| `state/store/src/rpc_server.rs` | 13 | 122, 281, 1303, 1331, 1344, 1639, 1640, 1690, 1691, 1695, 1706, 2561, 2568 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.8 OSS Markdown Docs, Skills, and Specs with OOP References

Excludes `specs/adr/0002-remove-oop-plugins.md` and the ADR 0002 index row
added at `specs/README.md:172`. Keep
`specs/adr/0001-unified-actors-and-tenancy.md` as a historical ADR record
(5 lines: `1118, 1386, 1991, 2088, 2232`).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hit Lines | Line Numbers |
|---|---|---|
| `ARCHITECTURE.md` | 15 | 79, 95, 99, 101, 106, 107, 117, 150, 166, 198, 202, 207, 228, 282, 329 |
| `agent/README.md` | 3 | 1, 8, 14 |
| `clients/web/README.md` | 1 | 124 |
| `clients/web/SPEC.md` | 3 | 85, 1586, 1592 |
| `clients/web/skills/construct-view/references/grammar-and-lifecycle.md` | 1 | 390 |
| `clients/web/skills/design-ui/references/components/inputs-actions-and-atoms.md` | 1 | 81 |
| `imp/README.md` | 1 | 57 |
| `packages/README.md` | 42 | 4, 82, 87, 122, 127, 133, 138, 139, 140, 146, 149, 150, 158, 164, 169, 174, 175, 179, 185, 189, 190, 195, 202, 207, 214, 220, 224, 229, 234, 243, 245, 250, 257, 265, 266, 270, 275, 278, 285, 286, 292, 301 |
| `packages/acp/README.md` | 1 | 1 |
| `packages/automations/README.md` | 10 | 5, 10, 15, 43, 44, 70, 72, 101, 103, 104 |
| `packages/claude/README.md` | 2 | 4, 25 |
| `packages/codemode/README.md` | 5 | 7, 8, 21, 37, 71 |
| `packages/codex/README.md` | 2 | 1, 23 |
| `packages/compaction/README.md` | 6 | 4, 10, 57, 59, 61, 62 |
| `packages/computer/README.md` | 7 | 3, 4, 82, 114, 214, 219, 220 |
| `packages/cos/protocol/PROTOCOL.md` | 2 | 14, 40 |
| `packages/diff/README.md` | 3 | 1, 6, 7 |
| `packages/feedback/README.md` | 1 | 4 |
| `packages/flywheel/README.md` | 1 | 47 |
| `packages/flywheel/skills/flywheel/references/kernel.md` | 4 | 159, 197, 237, 250 |
| `packages/flywheel/skills/flywheel/references/store.md` | 6 | 34, 148, 192, 197, 201, 227 |
| `packages/flywheel/skills/flywheel/references/swarm.md` | 2 | 17, 18 |
| `packages/flywheel/skills/flywheel/references/ui-architecture.md` | 1 | 53 |
| `packages/flywheel/skills/flywheel/references/ui.md` | 4 | 48, 246, 266, 267 |
| `packages/fs/README.md` | 4 | 1, 9, 31, 33 |
| `packages/gemini/README.md` | 1 | 3 |
| `packages/git/README.md` | 2 | 4, 6 |
| `packages/github/README.md` | 1 | 4 |
| `packages/grok/README.md` | 1 | 3 |
| `packages/knowledge/README.md` | 2 | 46, 51 |
| `packages/mcp/README.md` | 1 | 3 |
| `packages/models/README.md` | 5 | 4, 38, 39, 59, 61 |
| `packages/net/README.md` | 5 | 3, 9, 20, 45, 48 |
| `packages/services/README.md` | 3 | 29, 31, 32 |
| `packages/shell/README.md` | 4 | 3, 8, 27, 32 |
| `packages/skills/README.md` | 4 | 3, 9, 109, 120 |
| `packages/speech2text/README.md` | 2 | 36, 41 |
| `packages/swarm/README.md` | 1 | 21 |
| `packages/tape/README.md` | 4 | 10, 73, 77, 79 |
| `packages/tasks/README.md` | 1 | 4 |
| `packages/telemetry/README.md` | 3 | 3, 9, 69 |
| `packages/turn/README.md` | 5 | 4, 10, 24, 25, 29 |
| `packages/views/README.md` | 2 | 1, 22 |
| `packages/workbench/README.md` | 1 | 10 |
| `packages/workspace/README.md` | 2 | 4, 15 |
| `skills/create-package/SKILL.md` | 1 | 50 |
| `skills/hacking-impromptu/SKILL.md` | 5 | 8, 22, 56, 83, 113 |
| `specs/README.md` | 2 | 75, 115 |
| `specs/adr/0001-unified-actors-and-tenancy.md` | 5 | 1118, 1386, 1991, 2088, 2232 |
| `specs/agent-docs.md` | 1 | 183 |
| `specs/agent-runtimes.md` | 6 | 45, 135, 150, 164, 294, 916 |
| `specs/agent-types.md` | 9 | 50, 101, 310, 332, 370, 390, 838, 1023, 1032 |
| `specs/agentic-calculus.md` | 3 | 272, 1264, 1779 |
| `specs/app-host-contract.md` | 1 | 117 |
| `specs/architecture-roadmap.md` | 10 | 40, 48, 49, 54, 64, 65, 115, 117, 231, 239 |
| `specs/automations.md` | 6 | 121, 123, 133, 134, 138, 139 |
| `specs/blocks.md` | 9 | 231, 301, 303, 734, 739, 1203, 1245, 1246, 1266 |
| `specs/code-style.md` | 1 | 159 |
| `specs/computer-use.md` | 28 | 4, 19, 20, 21, 46, 94, 153, 154, 169, 178, 242, 337, 341, 350, 411, 459, 503, 604, 606, 607, 628, 632, 652, 721, 866, 916, 1972, 1973 |
| `specs/concentric-trust-rings.md` | 6 | 79, 113, 173, 181, 229, 231 |
| `specs/contributing.md` | 6 | 90, 103, 196, 245, 271, 323 |
| `specs/cos.md` | 1 | 85 |
| `specs/diff-mode.md` | 7 | 24, 96, 107, 110, 129, 134, 1217 |
| `specs/flywheel-media.md` | 6 | 75, 351, 929, 1048, 1074, 1376 |
| `specs/flywheel-publish.md` | 6 | 57, 101, 116, 149, 308, 317 |
| `specs/flywheel.md` | 2 | 1210, 1332 |
| `specs/instant-local-ui.md` | 4 | 533, 550, 893, 910 |
| `specs/keyboard-shortcuts.md` | 8 | 496, 511, 596, 611, 919, 1082, 1218, 1278 |
| `specs/meta-muse.md` | 4 | 138, 139, 795, 1257 |
| `specs/mobile-native.md` | 4 | 128, 383, 398, 1082 |
| `specs/multi-user.md` | 7 | 687, 1618, 1684, 1840, 1897, 1978, 2109 |
| `specs/offline.md` | 5 | 262, 361, 1166, 1578, 1806 |
| `specs/packages.md` | 24 | 195, 304, 474, 1128, 1736, 2293, 2294, 2512, 2522, 2537, 2539, 2540, 2541, 2553, 2610, 2612, 2614, 2635, 2715, 2891, 2897, 2903, 2966, 3010 |
| `specs/plugin-setup.md` | 6 | 31, 151, 232, 297, 371, 541 |
| `specs/self-hosting-tiers.md` | 1 | 98 |
| `specs/self-update-and-hot-reload.md` | 7 | 16, 250, 551, 562, 568, 614, 635 |
| `specs/service-topology.md` | 23 | 87, 104, 138, 344, 456, 462, 472, 474, 592, 593, 594, 595, 765, 935, 969, 978, 1046, 1169, 1171, 1236, 1976, 2112, 2184 |
| `specs/store.md` | 12 | 44, 221, 256, 296, 297, 309, 330, 332, 338, 340, 428, 477 |
| `specs/tailscale.md` | 3 | 253, 932, 934 |
| `specs/tasks.md` | 6 | 292, 1662, 1840, 1841, 1894, 1948 |
| `specs/tool-access.md` | 3 | 29, 254, 286 |
| `specs/trust.md` | 2 | 277, 278 |
| `specs/views.md` | 2 | 90, 1231 |
| `specs/visual-style.md` | 1 | 500 |
| `specs/web.md` | 15 | 4, 11, 14, 136, 226, 270, 310, 317, 368, 394, 1308, 1321, 1411, 1417, 1478 |
| `specs/work-calculus.md` | 2 | 59, 182 |
| `specs/workbench.md` | 19 | 537, 1619, 1630, 2323, 2370, 2430, 2558, 2606, 2812, 2894, 2962, 3002, 3004, 3006, 3007, 3008, 3021, 3036, 3037 |
| `state/README.md` | 4 | 9, 11, 16, 17 |
| `state/postgres/README.md` | 16 | 4, 56, 62, 65, 84, 85, 100, 103, 104, 108, 171, 181, 191, 246, 265, 288 |
| `state/store/README.md` | 3 | 96, 100, 101 |
| `state/store/skills/store/SKILL.md` | 2 | 53, 91 |
| `state/store/skills/store/references/contract-surface.md` | 1 | 138 |
| `tools/eval/README.md` | 1 | 310 |
| `tools/verify/README.md` | 1 | 126 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->
