---
title: External App Host Contract
status: landed
summary: Typed boundaries for external hosts composing Impromptu cleanly.
updated: 2026-12-30
---

# Impromptu External App Host Contract

Canonical contract for building external applications, control planes,
orchestration scripts, and custom UI surfaces on top of Impromptu (`imp`) with
**zero modifications** to `core/`, `imp/`, or `clients/web/`.

For workflow composition patterns over `impromptu::spawn`, see
`specs/workflows.md`. For crate DAG boundaries and the "Touch X -> Update Y"
matrix, see `ARCHITECTURE.md`. For authoring plugins (`plugin.toml`), see
`packages/README.md`.

--------------------------------------------------------------------------------

## 1. Host Integration Surfaces (Overview)

External hosts compose Impromptu across four strictly typed, fail-closed
boundaries:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Surface | Transport / Entry | Ownership & Invariant |
|---|---|---|
| **Agent Execution** | `impromptu_turn::run_single_turn_prompt`, `imp agent`, `imp run` (hidden) | One bounded turn/session per call or persistent `keep_alive` actor; host owns durable workflow state. |
| **Plugin & Tool Extensions** | `plugin.toml` / `package.toml` + `core::rpc` v1 NDJSON (`[plugins].paths`) | Supervised child processes; default-deny `[capabilities]` and explicit table ACLs. |
| **Shared State & HTTP+SSE** | `packages/store/`, `packages/store_http/`, `imp state`, `imp ui`, `/api/v1/*` | Host reads/commits `nodes`, `edges`, `events`, `tables`, `leases`, `blobs`; `Tape` stays separate for traces. |
| **UI Extensions (Tiers 1–3)** | `[windows].paths`, `ViewSpec`, `ui_construct`, `<imp-frame>` (`/api/frame`), `@imp/*` | Declarative Tier 1/2 surfaces require zero JS; Tier 3 iframes run under strict CSP (`default-src 'none'`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 2. Execution & Emit Boundary (`core::emit`, `imp`)

External hosts invoke Impromptu agents without embedding internal runtime loops:

-   **Typed Rust Boundary (`core/src/emit.rs`, `packages/turn/`,
    `imp/src/lib.rs`)**:
    -   `Context::emit` / `Context::emit_delayed` / `Context::fork` +
        `EmitRouter`
    -   `impromptu_turn::run_single_turn_prompt` and
        `impromptu::{run_turn_loop, parse_output_schema, RunOutcome}` (with
        `--output-schema` / `validate_json_schema` driving `return_output`
        validation).
-   **Polyglot CLI & Daemon Endpoints (`imp/src/cli/mod.rs`)**:
    -   Full local triad (`Lifecycle:`): `imp up` (`(re)start`, `--detach`,
        `--service`, `--tailscale`, `--pair`), `imp down`, `imp status`
        (`--check`, `--strict`), and `imp upgrade`.
    -   Standalone triad services (`Services:`): `imp state` (`--http`,
        `--listen`, or stdio, plus `seed`/`mirror`/`migrate`/`backup`/`scope`),
        `imp ui` (`--state <PATH>` or `--endpoint <ID=URL>`), and `imp agent`
        (`--state-url <URL>`, `--once` / `--keep-alive`).
    -   One-shot / keep-alive turn loop (hidden):
        `imp run -p <PROMPT> [--json] [--output-schema <JSON_OR_PATH>]` and
        `imp run --keep-alive [--idle-timeout-ms <MS>]` coordinated over
        `Store` and `agent://<id>` `emit_event` messages (outbound events route
        through `core::emit` / `packages/net/`; the legacy `imp emit` CLI was
        removed, and `imp serve --http <ADDR> | --unix <SOCK>
        [--bearer-token-env <VAR>]` remains only as a hidden compatibility
        shim).
-   **Side-Effect-Free Introspection (`imp/src/cli/inspect.rs`)**: External
    hosts and CI verify contracts without mutating live stores:
    -   `imp inspect plugins|hooks [event]|tools [name] [--schema]|methods
        [method] [--schema]|config [key]|tables [name]|trace`
    -   `*scratch*` dry-runs: `imp inspect rpc`, `imp inspect tool`,
        `imp inspect commit --request <JSON>` (plus `--json` / `--live`).

--------------------------------------------------------------------------------

## 3. Out-of-Process Plugin Contract (`plugin.toml`, `core::rpc` v1)

Any external capability bundle can plug into `imp` by placing a directory
containing `plugin.toml` under `[plugins].paths` or `[plugins].roots`
(`core/src/plugin/manifest.rs`):

-   **Manifest Declarations (`PluginManifest`)**:
    -   `name`, `version`, `rpc_version = 1`, `contracts`, `cmd`, `args`, `cwd`,
        `env`, `handshake`, `handshake_timeout_ms`.
    -   Static/declarative entries: `skills`, `[[tools]]`, `[[callbacks]]`,
        `[[events]]`, `[[widgets]]`, `[[commands]]`, `[[layouts]]`,
        `[[tables]]`, `[[models]]`, `consumes`, `emits`, `[capabilities]`.
-   **Reserved Core Tables vs. Plugin Tables**: Core tables (`nodes`, `edges`,
    `events`, `agents`, `skills`, `role_skills`, `agent_skills`, `tags`,
    `node_tags`, `edge_tags`, `windows`, `panes`, `models`, `quota_buckets`,
    `quota_samples`, `blobs`, etc. — see `is_reserved_core_table` in
    `core/src/plugin/manifest.rs`) cannot be re-declared as plugin-owned.
    Plugins declare their own `[[tables]]` or request explicit `table_access`.
-   **Lifecycle & Compatibility CLI (`imp/src/cli/pkg.rs`)**: `imp pkg
    {install,uninstall,list,enable,disable,init,setup,check,codegen,pack,test,
    schema,sync-manifest,compat}`. Run `imp pkg check --live` and
    `imp pkg compat` in host CI to validate manifests and `core::rpc` v1
    `MethodSpec` compatibility before release.

--------------------------------------------------------------------------------

## 4. Store, Trace & HTTP+SSE Substrate (`packages/store/`, `clients/web/`)

When hosting a UI or coordinating multi-agent state (`imp ui` / `imp --ui`):

-   **`Store` vs. `Tape` Separation**:
    -   `Store` (`packages/store/`) owns durable coordination state (`nodes`,
        `edges`, `events`, `agents`, `windows`, `blobs`, `artifacts`, `inbox`)
        with optimistic CAS
        (`Precondition::{NodeVersion, EdgeExists, TableVersion}`).
    -   `Tape` (`packages/tape/`) owns append-only execution traces (`trace.*`,
        model thoughts/chunks, tool deltas) queried read-only via
        `impromptu-tape` `core::rpc` (`tape/latest_seq`, `tape/since_seq`,
        `tape/rewind`). Hosts never mix raw trace streams into user-facing Store
        conversation nodes.
-   **Key HTTP+SSE Endpoints (`packages/store_http/src/server.rs`,
    `clients/web/src/static_host.rs`; legacy `/api/*` paths below predate Option B
    `/api/v1/*` cutover)**:
    -   Health & live stream: `GET /healthz`, `GET /readyz`, `GET /api/events`
        (SSE), `GET /api/agents/{id}/trajectory`.
    -   Store & coordination: `GET /api/state`, `POST /api/read`,
        `POST /api/commit`, `POST /api/reply`, `POST /api/steer`,
        `POST /api/event`, `POST /api/node`, `DELETE /api/nodes/{id}`.
    -   Inspector & `*scratch*`: `GET /api/inspect`,
        `POST /api/inspect/dry-run`, `POST /api/inspect/scratch`.
    -   Windows, blobs & artifacts: `GET|POST|DELETE /api/windows`,
        `POST /api/windows/activate`, `DELETE /api/windows/{id}`,
        `POST /api/blobs`, `GET /api/blobs/{id}`, `GET|POST /api/artifacts`,
        `GET|PATCH|POST|DELETE /api/artifacts/{id}`.
    -   UI construction & plugin widgets: `POST /api/ui/construct`,
        `GET /widgets/plugins/{plugin}/{file}`,
        `GET /api/plugins/widgets/{plugin}/{kind}/tables`,
        `POST /api/plugins/widgets/{plugin}/{kind}/{store,action}`.
-   **Loopback & Remote Auth (`imp/src/widgets.rs`, `clients/web/src/auth.rs`)**:
    `imp ui` binds `127.0.0.1:7700` by default, with `[ui].device_auth = true`
    on loopback so `imp pair` and Settings Pairing Mode work out of the box.
    Non-loopback `--allow-remote` requires `--auth-token-env <VAR>` (or
    `IMP_UI_TOKEN` / `IMP_UI_AUTH_TOKEN` / `[ui].auth_token` / explicit
    `[ui].device_auth = true`) unless `--no-auth` is explicitly passed for
    trusted networks; CSRF origin checks protect mutating endpoints.

--------------------------------------------------------------------------------

## 5. Three-Tier UI Extension & `<imp-frame>` Contract

Hosts extend the UI cleanly without modifying `clients/web/src/`:

1.  **Tier 1 — Zero-JS Layouts & Pages (`clients/web/skills/design-ui/SKILL.md`)**:
    Declare `*.layout.json` shells and `[[ui.pages]]` / `[[ui.blocks]]`
    contributions in `plugin.toml` (validated via `imp ui check`), or manage
    declarative Store views via `packages/views/` (`specs/views.md`).
2.  **Tier 2 — Zero-JS Declarative `ViewSpec` & `ui_construct`**: Compose live
    Store-SSE-bound views (`clients/web/src/view_compiler.rs`, `clients/web/src/ui_construct.rs`,
    `clients/web/skills/construct-view/SKILL.md`) from the closed atom set
    (`feed`, `list`, `table`, `board`, `kv`, `sparkline`, `chart`, `filter_bar`,
    `metric_chip`, `text`, `button`, `confirm_gate`) with zero `eval` and zero
    `innerHTML`. Servers validate payloads via `surface_verify` before SSE
    broadcast (`clients/web/skills/construct-view/SKILL.md`:
    `shell -> skeleton -> controls -> live`).
3.  **Tier 3 — Sandboxed Plugin Blocks (`[[ui.blocks]]` & `<imp-frame>`)**:
    -   `imp.frame@1` (and legacy `[[widgets]]` adapted read-only as sandboxed
        blocks; `specs/blocks.md` §7.1) renders inside `<imp-frame>` via
        `POST /api/frame` -> single-use `GET /api/frame/{cap}`
        (`clients/web/src/frame.rs`) under strict `blob:`-free CSP (`default-src 'none'`,
        `connect-src 'none'`, `sandbox allow-scripts`, per-request nonce,
        `frame-ancestors <origin>`, and zero `'unsafe-inline'` on the `imp`
        profile), links versioned `theme.css`, serves cap-scoped CORS assets
        (`/plugin-assets/<plugin>/<sha16>/<cap>/` and
        `/user-assets/<sha16>/<cap>/`), syncs theme/state over a private
        `MessageChannel` (`host.theme`, `host.sync`), and exposes frozen
        `window.impFrame` (`ready`, `notifyReady`, `dispatch`, `state`, `open`,
        `setSelection`, `registerTools`, `resize`, `escapeFocus`, `reportError`,
        `onTheme`, `onSync`, `onParams`, `onAvailability`, `onMessage`;
        `one-way` confirmation stays strictly host-mediated via `dispatch`).
    -   `imp.module@1` (first-party `trust = "first-party"` plugins only) loads
        TypeScript-compiled ES2022 modules (`ui/dist/*.js`) importing
        `@imp/{theme,core,components}` (see
        `packages/flywheel/skills/flywheel/references/ui-architecture.md`).

--------------------------------------------------------------------------------

## 6. Fail-Closed Security & Capability Boundaries

-   **Plugin Capability Default-Deny (`core/src/plugin/manifest.rs`)**:
    `PluginPolicyConfig` defaults `grant_manifest = false`. Grant capabilities
    explicitly per plugin under `[plugins.<name>]` (`allow`, `tables_allow`,
    `read_tables`, `write_tables`, `emit_allow`, `allow_in_subagent`).
    `PluginSpec::check_table_access` fails closed with HTTP `403` for
    unpermitted tables.
-   **Tool & UI Reversibility (`specs/tool-access.md`, `clients/web/core/doors.ts`)**:
    Actions classify into `TwoWay` (reversible/optimistic) vs. `OneWay`
    (confirmation-gated via `GetInput::into_door_confirm` on harness or
    `confirmOneWay` / `<imp-confirm-gate>` on UI). Tainted turns are clamped to
    read-only (`clampTaintedManifest`, `DoorClass::Read`).
-   **Strict OSS Purity**: Host contracts, skills, and plugins shipped in this
    repository must stay 100% open-source pure
    (`./tools/verify/pre_push_audit.sh`).
