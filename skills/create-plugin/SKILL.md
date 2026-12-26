---
name: create-plugin
description: >-
  Scaffold and validate a new Impromptu plugin using the bundled idempotent
  script and templates: asset-only plugin.toml, out-of-process core::rpc v1
  (POSIX shell or Rust), or in-process Rust core::Plugin crate, with declarative
  [setup] (binaries, auth, secrets), [contracts], config_schema, mandatory
  tests/ and verifiers/verify.sh, plus optional TypeScript widget and skill.
  Use after picking a seam; not for live inspection (hacking-impromptu),
  layouts (create-layout), or self-dev (flywheel).
tags: [impromptu, plugins, scaffold, setup, templates, rpc]
---

# Creating an Impromptu Plugin

Use `skills/create-plugin/scripts/scaffold.py` (stdlib Python 3, zero deps) and
`skills/create-plugin/templates/` to generate a validated plugin directory
(`plugin.toml`, mandatory `tests/`, executable `<dir>/verifiers/verify.sh`)
aligned with `core::rpc` v1, `core/src/plugin/{protocol,validate}.rs`,
`plugins/services/`, and `specs/{plugin-setup,agent-runtimes,workbench}.md`.

## MECE Boundary

-   **Use `create-plugin`** (this skill): Creating an `asset`, `oop`, or
    `inproc` plugin, declaring `[setup]` / `[[setup.secrets]]` / `[contracts]` /
    internal `config_schema`, and wiring `tests/` + `<dir>/verifiers/verify.sh`.
-   **Don't use `create-plugin` for**: live workspace inspection or picking a
    lighter seam (`SKILL.md`, `[[cron]]`, `ViewSpec`) ->
    `skills/hacking-impromptu/SKILL.md`; views/layouts/widgets ->
    `ui/skills/views/SKILL.md`, `ui/skills/create-layout/SKILL.md`,
    `ui/skills/ui-widgets/SKILL.md`; repo verification & self-dev loop ->
    `skills/verify/SKILL.md` and `plugins/flywheel/skills/flywheel/SKILL.md`.

## 1. Choose a Flavor & Optional Add-Ons

Impromptu has strictly two top-level code tiers (`core/` + `plugins/`—zero
separate top-level contract or bundle directories). Pick the lightest flavor:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Flavor | Flag | Default `--out` | Use When | Generated Core Files |
|---|---|---|---|---|
| `asset` | `--flavor asset` | `./<name>` | Shipping only skills, widgets, layouts, or themes (no subprocess) | `plugin.toml`, `tests/<snake>_test.sh`, `<dir>/verifiers/verify.sh`, `README.md` |
| `oop` (shell) | `--flavor oop --lang sh` | `./<name>` | Lightweight external `core::rpc` v1 tool/hook daemon, zero compile step | `plugin.toml`, `run.sh`, `tests/<snake>_test.sh`, `<dir>/verifiers/verify.sh`, `README.md` |
| `oop` (Rust) | `--flavor oop --lang rust` | `./<name>` | Standalone typed external `core::rpc` v1 binary (`serde` + `serde_json`) | `plugin.toml`, `Cargo.toml`, `src/main.rs`, `tests/<snake>_test.rs`, `<dir>/verifiers/verify.sh`, `README.md` |
| `inproc` | `--flavor inproc` | `plugins/<name>` | In-repo Rust crate implementing `core::Plugin` (atomic `Context::install`) | `plugin.toml`, `Cargo.toml`, `src/lib.rs`, `tests/<snake>_test.rs`, `plugins/<name>/verifiers/verify.sh`, `README.md` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Composable flags: `--with-skill` (`<dir>/skills/<name>/SKILL.md`), `--with-ui`
(strict `<dir>/ui/widget.ts` using `ui/theme/tokens.css` `--imp-*` tokens +
`<dir>/ui/tsconfig.json`, zero plain `.js` sources), `--with-page` (declarative
`[[ui.pages]]` + `[[ui.blocks]]` Workbench page; `--page-mode frame|module`,
default `frame` for `asset`/`oop` and `module` for `inproc`),
`--contract <name>` (`[contracts] <name> = 1` on `oop`/`inproc`),
`--requires-bin <bin>` (plus `--require-any-binary`), `--secret <KEY>`,
`--with-auth-probe`, and `--with-config-schema` (built-in on `inproc`).

## 2. Run the Scaffolder

```bash
./skills/create-plugin/scripts/scaffold.py my-notes \
  --flavor asset --with-skill --with-ui --out /tmp/my-notes
./skills/create-plugin/scripts/scaffold.py my-notes \
  --flavor oop --lang sh --with-page --out /tmp/my-notes-page
./skills/create-plugin/scripts/scaffold.py my-api \
  --flavor oop --lang rust --secret MY_API_KEY --with-config-schema --out /tmp/my-api
./skills/create-plugin/scripts/scaffold.py my-agent \
  --flavor oop --lang rust --contract agent_runtime --requires-bin my-cli \
  --secret MY_AGENT_API_KEY --with-auth-probe --with-config-schema --out /tmp/my-agent
./skills/create-plugin/scripts/scaffold.py my-notes \
  --flavor inproc --with-page --description "Track structured scratch notes."
```

Other flags: `--description TEXT` (single line, `<= 240` chars), `--dry-run`
(stage and validate without writing), `--force` (overwrite in non-empty dir),
`--imp PATH` (overrides `IMP_BIN`/`PATH`), `--no-imp-check`, and `--json`.

-   **Canonical ID & no-clobber**: matches `^[a-z][a-z0-9_-]{0,62}$` (no
    trailing/repeated `-`/`_`, reserved keywords, or `*plugin` suffix;
    `my-notes` -> `impromptu_my_notes`, `pub struct MyNotes`, `my_notes_ping`).
    Identical re-runs exit `0` (`unchanged`); conflicts fail closed without
    `--force`; protected `core/` and `imp/` are never modified
    (`IMPROMPTU_OWNER_APPROVED_CORE=1` required for `imp/src/builtins.rs`).

## 3. Declarative `[setup]`, Secrets, `[contracts]` & Internal `config_schema`

Declare external dependencies, secrets, protocol contracts, and plugin-internal
knobs in `plugin.toml` (`specs/plugin-setup.md`, `specs/agent-runtimes.md`):

```toml
name = "acme-agent"
version = "0.1.0"
rpc_version = 1
description = "Acme CLI peer agent runtime with OAuth-or-API-key onboarding."
cmd = ["./target/release/impromptu-acme-agent"]
handshake = true
handshake_timeout_ms = 5000

[contracts]
agent_runtime = 1

[capabilities]
allow = []
allow_in_subagent = false

[[setup.requires_binaries]]
name = "Acme CLI"
binary = "acme"
config_key = "binary_path"
version_args = ["--version"]
identity_match = '^acme-cli\b'
version_regex = '(\d+\.\d+\.\d+)'
min_version = "1.4.0"
docs_url = "https://docs.acme.example/cli"
install.macos = [{ id = "brew", label = "Homebrew", manager = "brew", requires_bin = "brew", cmd = ["brew", "install", "acme-cli"] }]
uninstall.macos = [{ id = "brew", manager = "brew", cmd = ["brew", "uninstall", "acme-cli"] }]

[setup.auth]
label = "Acme account"
probe_cmd = ["acme", "auth", "status"]
probe_format = "exit_code"
login_cmd = ["acme", "auth", "login"]
device_login_cmd = ["acme", "auth", "login", "--device-code"]
logout_cmd = ["acme", "auth", "logout"]
satisfies_secrets = ["ACME_API_KEY"]
help = "Sign in with Acme OAuth, or store ACME_API_KEY for API-key billing."

[[setup.secrets]]
key = "ACME_API_KEY"
label = "Acme API Key"
required = "unless_auth"
placeholder = "sk-acme-..."
shared = true
console_url = "https://console.acme.example/keys"
help = "Stored in OS keychain or 0600 AEAD vault (`imp secret set ACME_API_KEY`)."
validate = { kind = "http_get", url = "https://api.acme.example/v1/models", header = "Authorization: Bearer" }

[config_schema]
type = "object"
additionalProperties = false
"x-section" = "plugins.acme-agent"

[config_schema.properties]
binary_path = { type = ["string", "null"], title = "Acme binary override" }
effort = { type = "string", enum = ["low", "medium", "high"], default = "high" }
user_hooks = { type = "string", enum = ["preserve", "isolated"], default = "preserve" }
```

-   **Binaries & `DoorClass::OneWay` recipes**: never auto-install on `enable`,
    boot, or inside `run.sh`. Pair every `install.<os>` recipe `id` with
    `uninstall.<os>` (or `manual_uninstall_instructions`). Never wrap `sh -c` /
    `bash -c` inside `cmd`; declare `shell = "..."` explicitly so the shell
    warning badge is never bypassed. For multi-preset optional binaries, set
    `[setup] require_any_binary = true` (or `any_of`) so 0 installed reports
    `NeedsBinary` (6-state `PluginSetupState`: `Ready | NeedsBinary | Outdated |
    NeedsAuth | NeedsSecret | Error`, with auto-clearing `Inbox` setup cards).
-   **Secrets hygiene**: keys match `^[A-Z][A-Z0-9_]{1,63}$`, resolve from OS
    keychain -> `0600` AEAD vault -> read-only env, and enter children strictly
    via scoped post-scrub env injection (`core/src/child.rs`). Never put secrets
    in `config.toml`, `[config_schema]`, `Store`, logs, or `argv`
    (`imp secret set` accepts TTY prompt or `--stdin`, never `--value`); scrub
    errors via `core/src/redact.rs` (`redact_secrets` + exact-literal
    redaction); require HTTPS on `docs_url`/`console_url`/`validate.url`.
    API-only `[[models]]` plugins declare `schemes = ["<provider>"]` (never
    `prefix`) plus `[[setup.secrets]]` with zero `requires_binaries`.
-   **`[contracts]` & `config_schema`**: keep vendor knobs inside
    `[config_schema]` (`additionalProperties = false`,
    `"x-section" = "plugins.<name>"`), never in shared contracts. Agent runtimes
    declare `[contracts] agent_runtime = 1` (composable in `[agents.<id>]` via
    `runtime`, `mcp_plugins`, and validated `runtime_config`, emitting
    usage/quota into unified `effective_bucket_key` pools); diff backends
    declare `[contracts] diff_provider = 1`.
-   **Versioning & updates (`GET /api/version`, Settings)**: top-level
    `version` is reported automatically. Optionally register `label`,
    `installed_version`, `available_version`, `status`, `summary`, `channel`,
    `checked_at_ms`, and public credential-free `https://` `release_url` via
    `plugin.toml [versioning]`, OOP `"host/plugin_version"` / `plugin.version`,
    or `PluginVersionRegistry` (bounded, scrubbed, zero load-time I/O).

## 4. Decoupling & Anti-Coupling Checklist

See `plugins/flywheel/skills/flywheel/references/kernel.md`:

-   **Two-tier DAG & minimal features**: keep `[features] default = []`; import
    only L0 `core/` and L1 substrate crates (`plugins/store/`, `plugins/turn/`,
    `plugins/workspace/`, plus promoted `reqwest`-free `impromptu_models::wire`
    and `impromptu_agents::wire` per `specs/agent-runtimes.md`—OOP/non-Rust
    plugins consume their exported JSON Schemas via `imp plugin schema`). Never
    depend on higher layers (`impromptu`, `impromptu_ui`, `impromptu_eval`) or
    sibling L2/L3 plugins (or `plugins/<a>/ui/` from `plugins/<b>/ui/`).
-   **Capability != policy & single owner**: capability plugins own tools,
    state, and I/O; policy plugins are `Func`-only hooks (`kind = "policy"`).
    One plugin owns each Store tag prefix, edge kind, and node schema; never
    scrape sibling sections/tags, mutate user CLI dotfiles, or write custom
    `src/rpc.rs` (use `impromptu_core::plugin::PluginBuilder`).
-   **Explicit contracts & fail-closed config**: declare every tool `door`
    (`"read" | "two_way" | "one_way"`), callback (never `state = "full"`),
    `emit_allow` (never `"*"`), `state_reads`/`state_writes`, and non-reserved
    `[[tables]]`; avoid silent `.unwrap_or_default()` and `#[allow(dead_code)]`.

## 5. Mandatory `tests/`, `<dir>/verifiers/verify.sh` & Registration

Every plugin MUST ship both (from `skills/create-plugin/templates/`):

-   **`tests/`**: behavioral tests covering install/handshake, tool/contract
    dispatch, fail-closed bad-config rollback, `NeedsBinary`/`NeedsSecret`
    degradation, and zero secret leakage (prefix Rust tests with `<snake>_`).
-   **`<dir>/verifiers/verify.sh`**: executable, CWD-agnostic
    (`set -euo pipefail`, honoring `CARGO_TARGET_DIR` /
    `verifiers/_cargo_env.sh`), checking `plugin.toml` (`[setup]` hygiene),
    `tests/`, `default = []`, no higher-layer deps, optional `tsc --noEmit`,
    `cargo clippy --no-deps --all-targets -- -D warnings` + `cargo test`
    (`--no-default-features` & opt-in features), and
    `imp plugin {check --strict,compat}` (strict on `REQUIRE_{IMP,TSC}=1`).

```bash
./plugins/<name>/verifiers/verify.sh                  # in-repo (also add to plugins/README.md)
<dir>/verifiers/verify.sh                             # external asset or OOP
imp plugin test <dir> <snake>_ping '{"name":"world"}' # OOP smoke test
imp plugin add <dir>                                  # register (never auto-runs installers)
imp secret set <KEY>                                  # silent TTY prompt (or --stdin; no --value)
imp plugin setup <name> && imp plugin status <name>   # OneWay install/auth + readiness check
imp doctor                                            # verify setup readiness & keychain/vault
```

-   **`--with-page` (`specs/workbench.md` §7, zero `plugins/workbench/` or `ui/`
    edits)**: emits `[ui]`, `[ui.omnibox]`, owned `[[ui.blocks]]`
    (`<snake>.page`), `[[ui.pages]]` (`id = "<name>"`, `<= 32` chars,
    non-reserved, `icon = "file"`, `params = ["q"]`), and `"widgets"` in
    `[capabilities].allow`. `frame` (Ring 2 OOP/asset default; grant
    `allow = ["widgets"]` in `[plugins.<name>]`) ships `<dir>/ui/page.ts`
    (`window.impFrame`, `imp.frame@1`, `frame_entry = "ui/dist/page.js"`);
    `module` (Ring 1 first-party trust only) ships `<dir>/ui/index.ts`
    (`registerWidgets`) + `@layer widgets` `<dir>/ui/<name>.css`.
-   **Keyboard shortcuts (`specs/keyboard-shortcuts.md`)**: declare every
    remappable/bindable (`chord = ""`) key in `plugin.toml` `[[ui.shortcuts]]`
    under `<name>.*` (scoped `when`, non-sacred, `<= 32`) + `CommandSpec`; never
    add private `createKeyEngine(` or non-Tier-2 `doc`/`window` `keydown` (G8 &
    `doctor.sh` `ui-shortcut-ownership`).
-   With `--with-ui`/`--with-page`, compile `<dir>/ui/*.ts` -> `<dir>/ui/dist/`
    (`tsc -p <dir>/ui/tsconfig.json --noEmit false --outDir <dir>/ui/dist` for
    `asset`/`oop`, or `ui-feature-map.md` + `ui/scripts/build_frontend.sh` for
    `inproc`); run `imp ui check <dir> --strict` for `[[widgets]]`.
-   For in-repo or skill edits, run `verifiers/test_create_plugin.py`,
    `verifiers/doctor.sh --strict`, and `verifiers/pre_push_audit.sh --fast`.
