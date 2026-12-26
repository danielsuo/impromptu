---
title: Plugin Setup, Secret Storage & Proactive Readiness
status: active
summary: Declarative plugin.toml [setup], DoorClass::OneWay install recipes, keychain/vault secrets, and readiness UX.
updated: 2026-12-23
---

# Plugin Setup, Secret Storage & Proactive Readiness

Normative specification for declarative `plugin.toml [setup]` across all
Impromptu plugins: binary discovery and `DoorClass::OneWay` install/uninstall
recipes, non-interactive auth probes and OAuth/device-code login, three-tier
`SecretStore` (OS keychain primary + `0600` AEAD vault fallback + read-only
environment fallback) governed by seven hard security invariants, the six-state
`PluginSetupState` machine, proactive Workbench Setup Banner and auto-clearing
`INBOX_KIND_SETUP_REQUIRED` `Inbox` cards, fail-closed write-only HTTP API, and
`imp plugin {setup,status}`, `imp secret`, and `imp doctor` CLI commands.

Companion specs: [`specs/agent-runtimes.md`](agent-runtimes.md),
[`specs/tool-access.md`](tool-access.md), [`specs/trust.md`](trust.md),
[`specs/offline.md`](offline.md), and [`specs/workbench.md`](workbench.md).

## 1. Scope & Kernel Boundaries

`[setup]` is a general plugin-platform contract shared identically by API-only
model providers (`plugins/gemini` using `GEMINI_API_KEY` at
`plugins/models/src/gemini/contract.rs:66`, `openai`, `anthropic`), peer agent
runtimes (`claude`, `codex`, `acp`, `muse`), SaaS connectors (`plugins/github`
using `GITHUB_TOKEN` at `plugins/github/plugin.toml:45`), local-binary tools
(`plugins/speech2text`), downstream overlay plugins, and third-party
out-of-process (OOP) plugins:

1. **L0 `core/` (declarative schema, redaction & child-env boundary only):**
   - `core/src/plugin/manifest.rs:286` (`PluginManifest`) adds `setup:
     Option<ManifestSetup>`, validated at parse time in
     `core/src/plugin/validate.rs:39` and exported in `imp plugin schema`.
   - `core/src/redact.rs:69,90,99` extends `redact_secrets`, `redact_json`, and
     `redact_json_with_extra_keys` with an in-memory `Zeroizing` exact-literal
     secret registry.
   - `core/src/child.rs:121,416,431` (`ChildProcessGroup`,
     `should_scrub_env_var`, `scrub_child_env`) adds scoped post-scrub
     child-environment injection for a single spawn call.
   - Zero keychain, AEAD vault I/O, installer execution, `Inbox`, or HTTP code
     lives in `core/`.
2. **`plugins/services` (secret storage, readiness evaluation & receipts):**
   Owns `SecretStore`, `SetupEvaluator` (extending `PluginRuntimeStatus` and
   `compute_spawn_hash` at
   `plugins/services/src/plugin_host/types.rs:21,167`), `DoorClass::OneWay`
   (`plugins/turn/src/turn/model.rs:312`) recipe execution with
   `state_dir()/setup_receipts.json` (`core/src/config.rs:293`), and 1:1
   deduplicated `INBOX_KIND_SETUP_REQUIRED` lifecycle
   (`plugins/services/src/inbox.rs:41`).
3. **Workbench (`ui/src/`) & CLI (`imp/src/cli/`):** Render one schema across
   `/api/plugins` (`ui/src/api.rs:522`), `/api/settings` (`:457`, extending
   `"x-secret"` and `"x-door"` in `plugins/services/src/settings.rs:643,794`),
   `/api/inbox` (`:574`), `/api/onboarding` (`:593`), and `imp` subcommands.

## 2. Declarative `plugin.toml [setup]` Contract

### 2.1 Stanza & Field Reference

<!-- disableFinding(LINE_OVER_80) -->
<!-- mdformat off(reason: standard GFM table rendering) -->

| Stanza | Fields | Runtime & Validation Semantics |
|---|---|---|
| **`[setup]`** | `require_any_binary: bool` (default `false`), `docs_url?: String` (HTTPS), `last_verified?: String` (`YYYY-MM-DD`), `update_instructions?: String` (`1..=1024` bytes) | Top-level setup and onboarding metadata (`deny_unknown_fields`). When `require_any_binary = true`, at least one `[[setup.requires_binaries]]` entry MUST be installed and satisfy `min_version` / `identity_match`, even when individual entries set `optional = true` (used by multi-preset plugins such as `plugins/acp` so a fresh enable with zero preset CLIs installed evaluates to `NeedsBinary` rather than falling through to `NeedsAuth`). For harness provider plugins (`[contracts]` `agent_runtime` or `model_provider`), `docs_url`, `last_verified` (fresh within `<= 90` UTC days), and `update_instructions` are required (§2.4). |
| **`[[setup.steps]]`** | `id: String` (unique plugin ident, `<= 64`), `kind: "detect" \| "install" \| "auth" \| "secret" \| "verify"`, `title: String` (`1..=128` bytes), `body: String` (`1..=1024` bytes), `url?: String` (HTTPS), `url_label?: String` (`1..=64` bytes, requires `url`), `secret_key?: String` (must match a declared `[[setup.secrets]].key`), `optional: bool` (default `false`) | Ordered simplest-happy-path onboarding flow (at most 12 steps, `deny_unknown_fields`), served as the single source of truth over `GET /api/plugins/setup` and `imp plugin setup <id>`. Evaluated into `SetupStepStatus` (`complete \| skipped \| action_required \| optional \| pending`) plus `can_override` and non-secret `detail`. |
| **`[[setup.requires_binaries]]`** | `name: String`, `binary: String`, `config_key?: String` (e.g. `"binary_path"`), `version_args: Vec<String>` (default `["--version"]`), `version_regex?: String`, `identity_match?: String` (regex rejecting PATH collisions such as a non-OpenAI `codex`), `min_version?: String` (SemVer), `optional: bool` (default `false`), `any_of?: String` (named group requiring `>= 1` present member), `docs_url?: String` (HTTPS), `install.<os>?: Vec<InstallRecipe>`, `uninstall.<os>?: Vec<InstallRecipe>`, `manual_uninstall_instructions?: String` (`<os>` in `macos \| linux \| windows`) | **Probe (`DoorClass::Read`):** Resolves `[plugins.<id>].<config_key>` override or `PATH`, executes direct `argv` (`version_args`, no shell, `<= 3s` timeout, scrubbed env), checks `identity_match` then `version_regex` against `min_version`. **Install / Uninstall (`DoorClass::OneWay`):** Never auto-runs on `plugin enable`, `plugin add`, or startup; always requires explicit human confirmation after previewing the exact command, package manager, and `docs_url` (plus `[Copy command]`; fails closed with `E_OFFLINE_ONE_WAY` when offline). |
| **`InstallRecipe`** *(element of `install.<os>` / `uninstall.<os>`)* | `id: String` (`^[a-z][a-z0-9_-]{0,31}$`), `label?: String` (required on `install`), `manager?: String` (`"brew" \| "npm" \| "winget" \| "apt" \| "dnf" \| "pacman" \| "cargo" \| "pipx" \| "uv" \| "script"`), `cmd?: Vec<String>`, `shell?: String`, `requires_bin?: String`, `docs_url?: String` (HTTPS) | `cmd` and `shell` are strictly mutually exclusive (exactly one required). Direct package-manager `cmd` recipes rank ahead of `shell` recipes whenever `requires_bin` is on `PATH`. Every `install.<os>` recipe `id` MUST have a matching `uninstall.<os>` recipe `id` or non-empty `manual_uninstall_instructions`. |
| **`[setup.auth]`** | `label: String`, `probe_cmd?: Vec<String>`, `probe_rpc?: String` (e.g. `"agent_runtime/auth_status"`), `probe_format: "exit_code" \| "json"` (default `"exit_code"`), `ok_json_path?: String` (required when `probe_format = "json"` and exit code alone is insufficient), `login_cmd?: Vec<String>`, `device_login_cmd?: Vec<String>`, `logout_cmd?: Vec<String>`, `satisfies_secrets: Vec<String>` (default `[]`), `docs_url?: String` (HTTPS), `help?: String` | `probe_cmd` and `probe_rpc` are mutually exclusive (exactly one required); probes run non-interactively (`<= 3s`, zero browser launches, scrubbed env). Models **"OAuth login OR API key"** symmetrically: a passing auth probe satisfies every secret in `satisfies_secrets` declared with `required = "unless_auth"`; conversely, a present valid `"unless_auth"` secret satisfies `[setup.auth]` without forcing OAuth. Remote/headless sessions prefer `device_login_cmd` and stream the verification URL and one-time code. |
| **`[[setup.secrets]]`** | `key: String` (`^[A-Z][A-Z0-9_]{1,63}$`), `label?: String`, `env_var?: String` (`^[A-Z][A-Z0-9_]{1,63}$`, defaults to `key`; `argv` injection forbidden), `optional: bool` (default `false`), `description?: String`, `help_url?: String` (canonical HTTPS API-key console URL), `placeholder?: String` (`1..=64` bytes, e.g. `"sk-ant-..."`), `key_prefix?: String` (`1..=24` printable non-space ASCII chars, no `"..."`), `format_hint?: String` (`1..=256` bytes), `find_instructions?: String` (`1..=1024` bytes), `update_instructions?: String` (`1..=1024` bytes), `shared_with: Vec<String>` (default `[]`), `validate?: SetupValidateSpec` (`{ kind: "http_get" \| "rpc" \| "auth_probe", url?: String, header?: String, extra_headers?: BTreeMap<String, String>, method?: String }`) | Enumerates every secret a plugin may receive (`deny_unknown_fields`). `key_prefix` + `format_hint` drive advisory, zero-echo pre-validation (`check_secret_format_hint`) without ever logging, echoing, or passing raw secrets via `argv`. `validate` specifies the declarative live verification probe (`http_get` requires HTTPS `url` + `header` as `Name` or `Name: Scheme` and forbids `method` or `extra_headers` overriding `header`; `rpc` requires `method` only; `auth_probe` requires `[setup.auth]` and no `url`/`header`/`extra_headers`/`method`). |

<!-- mdformat on -->
<!-- enableFinding(LINE_OVER_80) -->

### 2.2 Mandatory Static Validation & Anti-Bypass Rules

`core/src/plugin/validate.rs`, `imp plugin check --strict`
(`imp/src/cli/plugin_check.rs:49`), and
`skills/create-plugin/scripts/scaffold.py` fail closed (zero silent
`unwrap_or_default()`) on any of the following:

1. **Shell-in-`cmd` anti-bypass:** Any recipe `cmd` (or `probe_cmd` /
   `login_cmd` / `device_login_cmd` / `logout_cmd`) that invokes a shell
   interpreter (`sh`, `bash`, `zsh`, `dash`, `ksh`, `fish`, `csh`, `tcsh`,
   `pwsh`, `powershell`, `cmd`, `cmd.exe`, path-qualified equivalents such as
   `/bin/sh` or `/bin/bash`, or `/usr/bin/env <shell>`) with a command-string
   flag (`-c`, `-lc`, `/c`, `/C`, `-Command`, `-EncodedCommand`) is rejected in
   `cmd`. Authors MUST declare `shell = "..."` explicitly on install/uninstall
   recipes (never on read-only probes), and runtime execution classifies any
   shell-interpreter `cmd` identically to `shell = "..."` in defense-in-depth
   so no recipe can bypass the shell-script `DoorClass::OneWay` warning badge.
2. **Paired uninstall & receipt integrity:** Every `install.<os>` recipe `id`
   must pair with an `uninstall.<os>` recipe of the same `id` or explicit
   `manual_uninstall_instructions`. When an install recipe succeeds,
   `plugins/services` appends an entry to `state_dir()/setup_receipts.json`
   (`0600` mode); `uninstall` executes only the receipt-matched `recipe_id` and
   refuses to remove pre-existing user-installed binaries unless `--force` is
   confirmed under `DoorClass::OneWay`. `imp plugin disable` leaves binaries
   and secrets intact; `imp plugin remove` prompts separately for
   receipt-matched binary uninstall and secret deletion.
3. **Optional-only binary guard:** If `[[setup.requires_binaries]]` is
   non-empty and every entry has `optional = true` with no `any_of` group and
   `require_any_binary = false`, `imp plugin check --strict` emits a warning
   prompting `require_any_binary = true` unless the binaries are genuinely
   auxiliary accelerators.
4. **Secret key, URL & interpolation hygiene:** Reject duplicate `key` or
   `env_var` entries, `satisfies_secrets` or `steps[].secret_key` naming
   undeclared keys, non-HTTPS `docs_url` / `help_url` / `steps[].url` /
   `validate.url`, malformed `last_verified` dates (must be a strict Gregorian
   `YYYY-MM-DD` in `1970..=9999`), invalid `key_prefix` / `validate` specs,
   and any `$KEY` / `${KEY}` / `%KEY%` / `{{KEY}}` secret interpolation inside
   `cmd`, `args`, `shell`, `validate.*`, `help_url`, `docs_url`, or onboarding
   instruction strings.
5. **Harness provider default-OFF & onboarding completeness:** Every plugin
   declaring `[contracts]` `agent_runtime` or `model_provider` MUST satisfy
   `audit_provider_onboarding` (§2.4), enforced deterministically by
   `imp/tests/settings_schema_parity_test.rs` and `verifiers/doctor.sh`
   (hard-fail category `provider-onboarding`).

Receipt file format (`state_dir()/setup_receipts.json`, zero secrets):

```json
{
  "version": 1,
  "receipts": [
    {
      "plugin": "codex",
      "binary": "codex",
      "os": "macos",
      "recipe_id": "brew",
      "manager": "brew",
      "installed_by_imp": true,
      "installed_version": "0.114.0",
      "installed_at_ms": 1798062000000
    }
  ]
}
```

### 2.3 Normative `plugin.toml [setup]` Examples

#### Example A — `plugins/claude/plugin.toml` (CLI + OAuth or API key + internal `[config_schema]`)

```toml
name = "claude"
version = "0.1.0"
rpc_version = 1
description = "Claude Code peer agent runtime (persistent stdio stream-json, hooks, usage & quota)."
cmd = ["impromptu-claude"]
handshake = true
handshake_timeout_ms = 5000

[contracts]
agent_runtime = 1

[capabilities]
allow = []
allow_in_subagent = false

[[setup.requires_binaries]]
name = "Claude Code CLI"
binary = "claude"
config_key = "binary_path"
version_args = ["--version"]
version_regex = '(\d+\.\d+\.\d+)'
min_version = "2.1.0"
docs_url = "https://code.claude.com/docs/en/setup"
install.macos = [
  { id = "brew", label = "Homebrew Cask (recommended)", manager = "brew", requires_bin = "brew", cmd = ["brew", "install", "--cask", "claude-code"] },
  { id = "npm", label = "npm global", manager = "npm", requires_bin = "npm", cmd = ["npm", "install", "-g", "@anthropic-ai/claude-code"] },
]
uninstall.macos = [
  { id = "brew", manager = "brew", cmd = ["brew", "uninstall", "--cask", "claude-code"] },
  { id = "npm", manager = "npm", cmd = ["npm", "uninstall", "-g", "@anthropic-ai/claude-code"] },
]
install.linux = [
  { id = "npm", label = "npm global", manager = "npm", requires_bin = "npm", cmd = ["npm", "install", "-g", "@anthropic-ai/claude-code"] },
]
uninstall.linux = [
  { id = "npm", manager = "npm", cmd = ["npm", "uninstall", "-g", "@anthropic-ai/claude-code"] },
]

[setup.auth]
label = "Claude account (Pro / Max / Team / Enterprise OAuth)"
probe_cmd = ["claude", "auth", "status"]
probe_format = "json"
ok_json_path = "loggedIn"
login_cmd = ["claude", "auth", "login"]
logout_cmd = ["claude", "auth", "logout"]
satisfies_secrets = ["ANTHROPIC_API_KEY"]
docs_url = "https://code.claude.com/docs/en/cli-reference"
help = "Sign in with your Claude subscription, or store ANTHROPIC_API_KEY for metered API billing."

[[setup.secrets]]
key = "ANTHROPIC_API_KEY"
label = "Anthropic API Key"
env_var = "ANTHROPIC_API_KEY"
optional = true
placeholder = "sk-ant-..."
key_prefix = "sk-ant-"
shared_with = ["models"]
help_url = "https://platform.claude.com/keys/api-keys"
description = "Optional when signed in via `claude auth login`; required for direct Anthropic API billing."

[config_schema]
type = "object"
additionalProperties = false
"x-section" = "plugins.claude"

[config_schema.properties]
binary_path = { type = ["string", "null"], title = "Claude binary override" }
default_model = { type = "string", default = "sonnet", title = "Default Claude model" }
effort = { type = "string", enum = ["low", "medium", "high"], default = "high" }
permission_mode = { type = "string", enum = ["default", "acceptEdits", "plan", "auto"], default = "default" }
setting_sources = { type = "array", items = { type = "string", enum = ["user", "project", "local"] }, default = ["user", "project", "local"] }
model_aliases = { type = "object", additionalProperties = { type = "string" }, default = {} }
user_hooks = { type = "string", enum = ["preserve", "isolated"], default = "preserve" }
idle_ttl_ms = { type = "integer", minimum = 0, default = 600000 }
max_budget_usd = { type = ["number", "null"], minimum = 0 }
disable_native_cron = { type = "boolean", default = false, description = "Set CLAUDE_CODE_DISABLE_CRON=1 for ephemeral or sandboxed sessions." }
```

#### Example B — `plugins/codex/plugin.toml` (Binary identity check + device-code login)

```toml
name = "codex"
version = "0.1.0"
rpc_version = 1
description = "OpenAI Codex peer agent runtime over pooled codex app-server JSON-RPC 2.0."
cmd = ["impromptu-codex"]
handshake = true
handshake_timeout_ms = 5000

[contracts]
agent_runtime = 1

[capabilities]
allow = []
allow_in_subagent = false

[[setup.requires_binaries]]
name = "OpenAI Codex CLI"
binary = "codex"
config_key = "binary_path"
version_args = ["--version"]
identity_match = '^codex-cli\b'
version_regex = '(\d+\.\d+\.\d+)'
min_version = "0.110.0"
docs_url = "https://github.com/openai/codex"
install.macos = [
  { id = "brew", label = "Homebrew Cask", manager = "brew", requires_bin = "brew", cmd = ["brew", "install", "--cask", "codex"] },
  { id = "npm", label = "npm global", manager = "npm", requires_bin = "npm", cmd = ["npm", "install", "-g", "@openai/codex"] },
]
uninstall.macos = [
  { id = "brew", manager = "brew", cmd = ["brew", "uninstall", "--cask", "codex"] },
  { id = "npm", manager = "npm", cmd = ["npm", "uninstall", "-g", "@openai/codex"] },
]
install.linux = [
  { id = "npm", label = "npm global", manager = "npm", requires_bin = "npm", cmd = ["npm", "install", "-g", "@openai/codex"] },
]
uninstall.linux = [
  { id = "npm", manager = "npm", cmd = ["npm", "uninstall", "-g", "@openai/codex"] },
]

[setup.auth]
label = "ChatGPT / Codex account"
probe_cmd = ["codex", "login", "status"]
probe_format = "exit_code"
login_cmd = ["codex", "login"]
device_login_cmd = ["codex", "login", "--device-auth"]
logout_cmd = ["codex", "logout"]
satisfies_secrets = ["OPENAI_API_KEY"]
docs_url = "https://github.com/openai/codex"
help = "Sign in with ChatGPT, or store OPENAI_API_KEY for API-metered usage."

[[setup.secrets]]
key = "OPENAI_API_KEY"
label = "OpenAI API Key"
env_var = "OPENAI_API_KEY"
optional = true
placeholder = "sk-..."
key_prefix = "sk-"
shared_with = ["models"]
help_url = "https://platform.openai.com/api-keys"
description = "Optional when signed in with `codex login`; required for headless API-key billing."
```

#### Example C — `plugins/acp/plugin.toml` (Multi-preset `require_any_binary = true`)

```toml
name = "acp"
version = "0.1.0"
rpc_version = 1
description = "Universal Agent Client Protocol (ACP v1) runtime with built-in agy, gemini, and opencode presets."
cmd = ["impromptu-acp"]
handshake = true
handshake_timeout_ms = 5000

[contracts]
agent_runtime = 1

[capabilities]
allow = []
allow_in_subagent = false

[setup]
require_any_binary = true

[[setup.requires_binaries]]
name = "AGY CLI (agy preset)"
binary = "agy"
optional = true
any_of = "acp_cli"
version_args = ["--version"]
docs_url = "https://agentclientprotocol.com/"

[[setup.requires_binaries]]
name = "Gemini CLI (gemini preset)"
binary = "gemini"
optional = true
any_of = "acp_cli"
version_args = ["--version"]
version_regex = '(\d+\.\d+\.\d+)'
docs_url = "https://github.com/google-gemini/gemini-cli"
install.macos = [
  { id = "brew", label = "Homebrew", manager = "brew", requires_bin = "brew", cmd = ["brew", "install", "gemini-cli"] },
]
uninstall.macos = [
  { id = "brew", manager = "brew", cmd = ["brew", "uninstall", "gemini-cli"] },
]
install.linux = [
  { id = "brew", label = "Homebrew", manager = "brew", requires_bin = "brew", cmd = ["brew", "install", "gemini-cli"] },
]
uninstall.linux = [
  { id = "brew", manager = "brew", cmd = ["brew", "uninstall", "gemini-cli"] },
]

[[setup.requires_binaries]]
name = "OpenCode CLI (opencode preset)"
binary = "opencode"
optional = true
any_of = "acp_cli"
version_args = ["--version"]
docs_url = "https://opencode.ai/docs/cli/acp/"

[setup.auth]
label = "ACP profile authentication"
probe_rpc = "agent_runtime/auth_status"
probe_format = "json"
ok_json_path = "authenticated"
satisfies_secrets = ["GEMINI_API_KEY"]
help = "Authenticate inside your selected ACP CLI (`agy`, `gemini`, or `opencode`), or store GEMINI_API_KEY."

[[setup.secrets]]
key = "GEMINI_API_KEY"
label = "Gemini API Key"
optional = true
placeholder = "AIza..."
key_prefix = "AIza"
shared_with = ["gemini", "models"]
help_url = "https://aistudio.google.com/apikey"
description = "Shared with the peer `gemini` model provider plugin when granted."
```

#### Example D — Plain API-Only Model Provider (`ModelDecl.schemes`, Zero Binaries)

Uses `ModelDecl.schemes` (`core/src/plugin/protocol.rs:278-286`) and works
identically for `plugins/gemini`, `openai`, `anthropic`, `plugins/github`, and
third-party OOP connectors:

```toml
name = "openai"
version = "0.1.0"
rpc_version = 1
description = "OpenAI HTTP model provider for native imp turns."
cmd = ["impromptu-openai"]
handshake = true
handshake_timeout_ms = 5000

[capabilities]
allow = ["models"]
allow_in_subagent = true

[[models]]
name = "openai"
schemes = ["openai"]

[[setup.secrets]]
key = "OPENAI_API_KEY"
label = "OpenAI API Key"
optional = false
placeholder = "sk-..."
key_prefix = "sk-"
shared_with = ["codex", "models"]
help_url = "https://platform.openai.com/api-keys"
description = "Used by native `imp` turns calling `openai:*` models; merges quota bucket with `codex` via key_fp8 when sharing a key."
validate = { kind = "http_get", url = "https://api.openai.com/v1/models", header = "Authorization: Bearer" }
```

### 2.4 Harness Provider Onboarding Contract & Freshness Audit

Harness provider plugins are identified structurally by declaring
`agent_runtime` or `model_provider` in `[contracts]`
(`PROVIDER_CONTRACTS` in `plugins/services/src/plugin_setup/onboarding.rs`).
L1 coordinator plugins (`plugins/agents`, `plugins/models`) omit those
provider contracts and remain enabled by default. (For live, authoritative
onboarding text and URLs, read each provider's `plugin.toml` directly; the
snippets in §2.3 are abbreviated schema illustrations.)

1. **Off by default (`default_enabled = false`):** Every harness provider
   manifest MUST explicitly declare `default_enabled = false` at the top level
   and on every `[[groups]]` entry. Disabled providers are not spawned or
   probed during `PluginHost` startup, produce zero `setup_required` Inbox
   cards, and report zero `imp doctor` issues. User config
   (`[plugins.<id>] enabled = true`) overrides the default without mutating
   the reported manifest `default_enabled`. Disabling a provider never deletes
   stored `SecretStore` keys; rotating a key via
   `PUT /api/plugins/{id}/secrets` or `imp secret set <KEY> --plugin <id>`
   overwrites atomically with no server restart.
2. **Single source of truth:** Each provider's `[setup]` MUST declare
   `docs_url`, `last_verified`, `update_instructions`, and ordered
   `[[setup.steps]]` starting with `kind = "detect"` (auto-detect existing
   CLI, OAuth session, or env/vault/keychain key first), including
   `kind = "verify"`, and including `install`, `auth`, and `secret` whenever
   `requires_binaries`, `auth`, or `secrets` are declared. Every
   `[[setup.secrets]]` entry MUST declare `help_url` (official HTTPS console
   URL), `key_prefix`, `format_hint`, `find_instructions`,
   `update_instructions`, and `validate`. Production Rust/TS/JS/HTML code MUST
   NOT hardcode duplicate provider console URLs or verbatim onboarding copy
   outside `plugin.toml`.
3. **API & CLI projection:** `GET /api/plugins/setup` (and
   `imp plugin setup <id>` in text and `--json` modes) returns
   `PluginSetupReport` with `default_enabled`, `is_harness_provider`,
   enriched `secrets[]` (`label`, `key_prefix`, `format_hint`,
   `find_instructions`, `update_instructions`, `validate`,
   `satisfied_by_auth`, `can_override`), and `onboarding:
   SetupOnboardingReport`:
   - `freshness`: `{ status: "fresh" | "stale" | "future" | "missing" |
     "invalid", last_verified, age_days, max_age_days: 90, stale }`.
   - `auto_detected`: `{ already_authenticated, binaries_ready,
     detected_binaries, sources, detected_secret_keys, can_override_key }`,
     where `sources` lists `cli_auth | keychain | vault | environment` (never
     secret bytes). When `already_authenticated` is `true`, UI/CLI flows skip
     key creation (`secret` step becomes `complete` or `skipped`) while
     keeping "Update / override key" available whenever `can_override_key` is
     `true` (set when the manifest declares at least one secret and either
     `already_authenticated` is `true` or `detected_secret_keys` is non-empty,
     so fresh unconfigured providers stay `false`).
   - `steps[]`: each declared step plus computed `status`, `can_override`, and
     non-secret `detail`.
   - `PUT /api/plugins/{id}/secrets` (and `imp secret set`) runs
     `check_secret_format_hint` and returns an optional advisory
     `format_warning` when a value contains whitespace or misses `key_prefix`
     — never rejecting custom/enterprise keys and never echoing any byte,
     prefix, suffix, or length of the submitted secret.
   - Semantic onboarding validation (`validate_setup_onboarding` in
     `plugins/services/src/plugin_setup/onboarding.rs`, complementing
     `core`'s `deny_unknown_fields` schema and `validate_manifest_setup`)
     runs during discovery (`append_discovery_contract_checks`),
     `evaluate_plugin_setup` (failing closed with `PluginSetupState::Error`
     and `onboarding: None` so unvalidated URLs/steps are never served), and
     `audit_provider_onboarding`.
   - Note for API-only `plugins/gemini`: `GEMINI_API_KEY` is declared with
     `optional = false` so enabling `gemini` without a stored or ambient
     `GEMINI_API_KEY` surfaces `needs_secret` in `PluginHost` rather than
     falsely reporting `ready`. Caveat: `PluginHost` checks only the declared
     `GEMINI_API_KEY` slot, so it still gates `gemini` with
     `[setup:needs_secret]` even when `GOOGLE_API_KEY`,
     `[gemini].api_key_env`, `[gemini].api_key`, or
     `[gemini].allow_unauthenticated = true` is configured instead.
4. **90-day freshness SLA:** `last_verified` is compared against UTC today
   (allowing `+1` day forward tolerance for timezone skew). Stamps older than
   `90` days are flagged `stale` and fail `audit_provider_onboarding`,
   `imp/tests/settings_schema_parity_test.rs`, and `verifiers/doctor.sh`
   (downstream overlay manifests are checked by the downstream doctor). To
   refresh a stamp, re-verify the official console/docs URLs, CLI auth
   commands, and key prefix against primary sources before bumping
   `last_verified`.

## 3. Three-Tier `SecretStore` & Seven Hard Security Invariants

### 3.1 Storage Hierarchy & Deterministic Precedence

`plugins/services` implements `SecretStore` with three backends and strict
per-plugin lookup precedence:

1. **Tier 1 — OS Keychain (primary on interactive macOS & Linux):** Stores
   entries under service `dev.impromptu.secrets` with account
   `plugin:<plugin_id>/<KEY>` (plugin-scoped override) or `global/<KEY>`
   (grant-gated shared secret) via macOS Keychain Services and Linux
   `org.freedesktop.secrets` Secret Service. Secret bytes cross the boundary
   exclusively over native API or piped stdin — never CLI `argv`.
2. **Tier 2 — `0600` AEAD Local Vault (automatic fallback on headless
   Linux/SSH/containers/CI when no unlocked keychain session is reachable):**
   Stored at `state_dir()/secrets.vault` (`core/src/config.rs:293`) inside a
   `0700` state directory, written via `O_NOFOLLOW` temp file + `fsync` +
   atomic rename with POSIX mode `0600` (and existing-file mode verification on
   open). Encrypts entries with `chacha20poly1305` (random 96-bit nonce per
   write, authenticated associated data binding `{ version, scope, key }`),
   key derivation via `hkdf` (plus `pbkdf2` with `hmac` + `sha2` when sealed
   with an optional user passphrase or `IMP_VAULT_KEY_FILE` on shared hosts),
   and holds all decrypted key material and secret strings in
   `zeroize::Zeroizing<...>` using standard pure-Rust `RustCrypto` crates
   (`hmac`, `sha2`, and `zeroize` already in the workspace, adding pure-Rust
   `chacha20poly1305`, `hkdf`, and `pbkdf2` with zero native C/OpenSSL deps).
   Non-secret grant and verification metadata is
   bound into the authenticated payload so tampered grants fail AEAD open.
3. **Tier 3 — Read-Only Ambient Environment (`std::env::var`):** Consulted only
   when neither keychain nor vault holds a matching entry and the plugin
   declares `<KEY>` in `[[setup.secrets]]`. Never persisted or copied into the
   vault/keychain; reported as `backend = "environment"`.

**Resolution order for `(plugin_id, key)`:**
`plugin:<plugin_id>/<KEY>` (keychain, then vault) -> `global/<KEY>` where
`plugin_id` is in `granted_plugins` (keychain, then vault) -> ambient
`std::env::var(key)` (read-only).

### 3.2 Seven Non-Negotiable Security Invariants

1. **Zero plaintext outside `SecretStore`:** Secret values MUST NOT be written
   to `config.toml` (`default_config_path` at `core/src/config.rs:287`;
   `patch_user_config_toml` at `plugins/services/src/settings_patch.rs:573`
   rejects any key matching a declared `[[setup.secrets]].key` or `inject_env`
   with a pointer to `imp secret set` and the write-only secrets API), `Store`
   nodes/edges/tables, `traces.db`, `telemetry.db`, `setup_receipts.json`,
   process `argv`, logs, or any HTTP response body.
2. **Scoped post-scrub child-env injection:** The host MUST NOT call
   `std::env::set_var` for plugin secrets. Every plugin or external-agent
   `ChildProcessGroup` spawn (`core/src/child.rs:121`) first clears inherited
   ambient credentials via `should_scrub_env_var` / `scrub_child_env`
   (`core/src/child.rs:416,431`) and then sets `cmd.env(inject_env, &*value)`
   exclusively for secrets declared in that plugin's `[[setup.secrets]]` and
   granted to that plugin. Sibling plugins never observe each other's secrets.
3. **Explicit `DoorClass::OneWay` cross-plugin sharing grant:** Secrets with
   `shared = false` are bound strictly to `plugin:<id>/<KEY>`. For
   `shared = true` global keys (e.g. `OPENAI_API_KEY` shared by `openai` and
   `codex`), `granted_plugins` records the exact allowlist; granting an
   already-stored global secret to another plugin — and unconditionally for any
   external or git-installed OOP plugin — requires explicit human
   `DoorClass::OneWay` confirmation (`Allow plugin '<id>' to receive <KEY>?`)
   so adding a plugin can never silently exfiltrate stored credentials.
4. **Exact-literal runtime redaction:** Alongside pattern-based
   `redact_secrets` (`core/src/redact.rs:69`), active secret values of length
   `>= 8` (and trimmed/URL-encoded variants) register in an in-memory
   `Zeroizing` literal scrubber applied to child stdout/stderr logs, setup
   recipe output, RPC errors, `TraceDb` payloads, HTTP error bodies, and
   diagnostic bundles — scrubbing custom tokens regardless of prefix format.
5. **Invisibility to agent and MCP tools:** No model-callable or MCP-bridged
   tool may read or enumerate secret values. `imp inspect config`,
   `/api/settings` (`"x-secret"` in `plugins/services/src/settings.rs:643`), and
   `/api/plugins/setup` expose strictly boolean presence, backend kind, grant
   list, and verification timestamps.
6. **Irreversible quota-bucket fingerprinting:** Cross-runtime bucket
   correlation (`specs/agent-runtimes.md` §6.1) receives only
   `key_fp8 = hex(hmac_sha256(host_salt, secret))[..8]` using a `0600`
   per-host random 256-bit `host_salt` — never raw secret bytes, prefixes, or
   suffixes.
7. **Atomic one-step rotate, revoke & uninstall:** Updating or deleting a
   secret mixes an updated keyed digest (never plaintext) into the affected
   plugins' `compute_spawn_hash`
   (`plugins/services/src/plugin_host/types.rs:167`), restarts only affected
   plugin processes, swaps the literal-redaction entry (retaining the retired
   literal in-memory until affected children exit), and re-runs `SetupEvaluator`
   immediately.

## 4. Six-State `PluginSetupState` & Proactive Readiness UX

### 4.1 Closed State Machine

Every enabled plugin evaluates to one of six closed `PluginSetupState` variants
(`#[serde(rename_all = "snake_case")]`): `Ready`, `NeedsBinary`, `Outdated`,
`NeedsAuth`, `NeedsSecret`, or `Error`. Disabled plugins are not probed unless
explicitly targeted by `imp plugin status <id>` or `imp plugin setup <id>`.

Evaluation triggers on: (a) startup (cached with bounded TTL, default `60s`),
(b) `plugin enable` / `plugin add`, (c) user selecting an agent or model backed
by the plugin, (d) secret set/rotate/delete or install/uninstall/auth
completion, (e) runtime `auth_required` turn failure, and (f) explicit
re-check. Precedence is strictly deterministic:

<!-- disableFinding(LINE_OVER_80) -->
<!-- mdformat off(reason: standard GFM table rendering) -->

| Step | Condition | Resulting `PluginSetupState` | Primary User Action |
|---|---|---|---|
| **1a** | Any `requires_binaries` probe matches a binary failing `identity_match` (wrong executable on `PATH`) or invalid `config_key` path | `Error` (`error_code = "binary_identity_mismatch"` \| `"invalid_binary_path"`) | Set `[plugins.<id>].<config_key>` override or install official CLI |
| **1b** | Any required binary (`optional = false`) is missing, OR any `any_of` group has `0` present binaries, OR `require_any_binary = true` and `0` listed binaries are present | `NeedsBinary` | `[Install]` (`DoorClass::OneWay` command preview & manager picker) + `[Copy command]` + `docs_url` |
| **1c** | Any required binary (or the sole satisfying binary of `require_any_binary` / `any_of`) reports version `< min_version` | `Outdated` | `[Update]` (`DoorClass::OneWay` preview showing detected vs `min_version`) |
| **2a** | `[setup.auth]` or `[[setup.secrets]].validate` ran and failed with expired token, `401`/`403`, or probe crash | `Error` (`error_code = "auth_expired"` \| `"secret_invalid"` \| `"probe_failed"`, literal-redacted detail) | `[Re-authenticate]` or `[Rotate Key]` |
| **2b** | `[setup.auth]` is declared and unauthenticated, and no `satisfies_secrets` key (`required = "unless_auth"`) is present | `NeedsAuth` | `[Sign In]` (OAuth / device-code) + secondary `[Enter API Key]` when `satisfies_secrets` is non-empty |
| **2c** | Any `[[setup.secrets]]` with `required = true` is absent (or ungranted to this plugin) | `NeedsSecret` | `[Enter Key]` masked write-only modal with `console_url` + `[Save & Verify]` |
| **3** | All binary, version, auth, and required-secret checks pass (or plugin declares no `[setup]`) | `Ready` | Auto-clear Setup Banner and `INBOX_KIND_SETUP_REQUIRED` card; enable green agent/model selection |

<!-- mdformat on -->
<!-- enableFinding(LINE_OVER_80) -->

### 4.2 Proactive Workbench Setup Banner & Auto-Clearing `Inbox` Card

1. **Workbench Setup Banner:** Renders inline on the plugin row in
   `Settings -> Plugins` and above the chat composer whenever an unready
   plugin, agent, or model is enabled or chosen. Displays the status chip
   (`Needs CLI`, `Update Required`, `Sign In or API Key Needed`,
   `API Key Needed`, `Setup Error`), plain-language missing requirement,
   primary CTA (opening the `DoorClass::OneWay` command preview modal, OAuth /
   device-code modal, or masked `<input type="password" autocomplete="off"
   spellcheck="false">` secret dialog with storage-backend badge `Keychain` /
   `Encrypted Vault (0600)` / `Environment (read-only)` and `console_url`),
   `[Copy manual steps]`, and a non-destructive session dismiss. Clears live
   over SSE when `PluginSetupState` becomes `Ready`.
2. **Auto-clearing `INBOX_KIND_SETUP_REQUIRED` card:** Registers
   `INBOX_KIND_SETUP_REQUIRED = "setup_required"` and adds `"plugin"` to
   `INBOX_SUBJECT_NODE_KINDS` (`plugins/services/src/inbox.rs:41`).
   - Opened whenever an enabled plugin evaluates to any state `!= Ready`
     (including `Ready -> NeedsAuth | NeedsSecret | Error` credential expiry).
   - **Strictly 1:1 deduplicated** on deterministic key `plugin:<id>:setup`
     (repeated probes update the existing card in place; zero duplicate cards
     across restarts or re-checks).
   - Rendered as an actionable `imp.view@1` card on desktop and mobile, and
     surfaced in first-run onboarding (`/api/onboarding`, `ui/src/api.rs:593`).
   - **Atomically auto-resolved** the moment `SetupEvaluator` observes `Ready`
     or the plugin is disabled/removed.

## 5. Write-Only HTTP API (Fail-Closed on Untrusted HTTP)

### 5.1 Endpoints

<!-- disableFinding(LINE_OVER_80) -->
<!-- mdformat off(reason: standard GFM table rendering) -->

| Method & Route | Door | Purpose & Payload Contract |
|---|---|---|
| `GET /api/plugins/setup` | `Read` | Returns `{ plugins: Vec<PluginSetupReport> }` across discovered plugins (plus `vault_backend` health). Metadata only — zero secret bytes. |
| `GET /api/plugins/{id}/setup` | `Read` | Single-plugin `PluginSetupReport`; optional `?refresh=1` bypasses probe TTL cache. |
| `POST /api/plugins/{id}/setup/install` | `OneWay` | Body `{ binary, recipe_id?, confirmed: true, dry_run?: bool }`. Validates `recipe_id` against declared `install.<os>`, executes recipe inside `ChildProcessGroup`, writes `setup_receipts.json`, returns redacted output + refreshed `PluginSetupReport`. |
| `POST /api/plugins/{id}/setup/uninstall` | `OneWay` | Body `{ binary, recipe_id?, force?: bool, confirmed: true, dry_run?: bool }`. Requires matching receipt unless `force = true`; executes `uninstall.<os>`, clears receipt, returns refreshed `PluginSetupReport`. |
| `POST /api/plugins/{id}/setup/auth` | `OneWay` | Body `{ action: "login" \| "device_login" \| "logout" \| "cancel", confirmed: true, session_id?, headless? }` (`deny_unknown_fields`). Runs only manifest-declared `[setup.auth]` commands (`config_key` binary overrides substituted) inside a scrubbed `ChildProcessGroup` PGID (zero API-key env leakage), prefers `device_login_cmd` on headless/remote sessions (or returns `422` with structured `guidance`), streams sanitized `https://` challenge URL + one-time `user_code`, prevents concurrent per-plugin spawns (`409`), reaps the full PGID on cancel/TTL/shutdown, invalidates setup cache, syncs `INBOX_KIND_SETUP_REQUIRED`, and notifies `PluginHost`. |
| `GET /api/plugins/{id}/setup/auth` | `Read` | Direct-human owner-only status poll for the latest CLI auth session (`session`, sanitized `challenge`, `output_lines`), plus a refreshed `PluginSetupReport` once terminal (or on `?refresh=1`) (`Cache-Control: no-store`). |
| `DELETE /api/plugins/{id}/setup/auth` *(also `POST .../auth/cancel`)* | `OneWay` | Requires `confirmed=true` (or JSON `{ confirmed: true, session_id? }`); cancels the active CLI auth session, terminates its entire PGID (`SIGTERM` -> `SIGKILL`), invalidates setup cache, syncs `Inbox`, and returns refreshed `PluginSetupReport`. |
| `POST /api/plugins/{id}/setup/verify` | `Read` | Body `{ target?: "auth" \| "secret" \| "both", secret_key? }`. Probes CLI login (`[setup.auth]`, including bounded live `probe_rpc`), a specific/configured API key (`[[setup.secrets]].validate`), or both tracks together with per-track `checks[]` (`track: "cli" \| "api"`) so a failing API key never hides behind a valid CLI login and an expired CLI login never hides behind a valid API key. |
| `PUT /api/plugins/{id}/secrets` | `OneWay` | Write-only body `{ key, value?, global?: bool, grant_existing?: bool, confirmed?: bool }`. Validates `key` is declared in `[[setup.secrets]]`, stores in `SecretStore` (or records explicit `OneWay` cross-plugin grant), restarts affected plugin, returns metadata + zero-echo `format_warning` + refreshed `PluginSetupReport`. |
| `DELETE /api/plugins/{id}/secrets?key=<KEY>[&global=true]` | `OneWay` | Removes plugin-scoped key or revokes `{id}`'s global grant (or deletes global entry when `global=true`), restarts affected plugins, and returns refreshed `PluginSetupReport`. |
| `GET /api/secrets` | `Read` | Global metadata inventory `{ secrets: [{ key, scope, present, backend, granted_plugins, updated_ms, last_verified_ok }] }` — **no plaintext secret read endpoint exists anywhere in the API**. |

<!-- mdformat on -->
<!-- enableFinding(LINE_OVER_80) -->

### 5.1.1 Dual-Track CLI-Login vs. API-Key Readiness Projection

`PluginSetupReport` exposes additive dual-track fields alongside legacy `auth`
and `secrets` so callers can inspect and configure CLI sign-in, API keys, or
both independently:

- `cli_access`: `{ declared, authenticated, label, login_cmd, device_login_cmd,
  logout_cmd, has_login, has_device_login, has_logout, device_auth_recommended,
  docs_url, help, diagnostic }`. `[[setup.requires_binaries]].config_key` path
  overrides are substituted across `probe_cmd`, `login_cmd`,
  `device_login_cmd`, and `logout_cmd`; API-only plugins report
  `declared: false`.
- `api_access`: `{ declared, configured, configured_keys, backends,
  has_stored_key, has_env_key, ungranted_shareable_keys, shareable_from }`.
  Shared global keys continue to surface `grant_required` + `shareable_from`
  until explicitly granted under `DoorClass::OneWay`.
- `both_configured`: `true` iff `cli_access.authenticated` AND
  `api_access.configured`.
- `credential_mode`: read from `[plugins.<id>].credential_mode` (`auto` default,
  `cli_login`, `api_key`, `subscription`, `enterprise`).
- `effective_access` (`cli_login | api_key | unconfigured`) and optional
  `precedence_note`: reflects `credential_mode` (`cli_login` / `subscription`
  -> `cli_login`; `api_key` -> `api_key`; `auto` -> stored key > active CLI
  login > ambient env key, honestly flagging ambient-env-vs-CLI precedence).
- Both `auth` and `secret` entries in `onboarding.steps` retain
  `can_override: true` once either track is configured so users can still add
  or switch the second track.
- **Settings & Runtimes dual-track UI:**
  `plugins/workbench/ui/provider_onboarding.ts` (lazy chunk) and
  `plugins/agents/ui/` (thin `index.ts`, `agents_model.ts`, lazy
  `agents_panel.ts`, `agents.css`)
  render independent **CLI Sign-In (Subscription)** and **API Key (Metered)**
  tracks without cross-track masking, surface a compact `credential_mode`
  selector (`Auto | CLI login | API key`) backed by `PATCH /api/settings`, gate
  `Sign in`, `Device code`, `Sign out`, `Delete key`, and `Share from <plugin>`
  behind `<imp-confirm-gate>` (disabled offline with `E_OFFLINE_ONE_WAY`),
  render `https://`-only ephemeral login challenges (never cached in SWR or
  `localStorage`, wiped on completion/cancel/collapse/sign-out), and expose
  independent `Verify CLI`, `Verify API key`, and `Verify both` per-track
  receipts.

### 5.2 Mandatory HTTP Security Gates

1. **Untrusted/tainted & scope rejection:** Every setup and secret route
   (`GET /api/plugins/setup`, `POST .../install`, `POST .../uninstall`,
   `GET|POST|DELETE .../auth`, `POST .../auth/cancel`, `POST .../verify`,
   `PUT|DELETE .../secrets`) MUST return `403 Forbidden` for untrusted/tainted
   provenance (`is_http_untrusted`) or non-human/agent callers (and
   `401 Unauthorized` when unauthenticated). All mutating routes and every
   `GET|POST|DELETE .../auth` + `POST .../auth/cancel` route also reject
   `read_only` paired devices with `403 Forbidden`.
2. **Owner auth, same-origin CSRF & transport:** Mutating routes require an
   authenticated direct-human owner session, pass same-origin CSRF checks, and
   reject cross-site origins/referers with `403 Forbidden` (remote access
   permitted strictly over TLS / Tailscale HTTPS or loopback).
3. **Zero echo & no-store headers:** All `/api/plugins/*/secrets*`,
   `/api/plugins/*/setup/*`, and `/api/secrets` responses set
   `Cache-Control: no-store`, never echo request bodies on validation errors,
   and pass all output/error strings through the exact-literal scrubber.
4. **Explicit `OneWay` confirmation, offline safety & CLI env scrubbing:**
   `install`, `uninstall`, `auth` (including `cancel`), and `grant_existing`
   reject missing `confirmed: true` with `403 Forbidden`, honor
   `E_OFFLINE_ONE_WAY` (`specs/offline.md`) instead of silently queueing
   unconfirmed destructive actions, reject undeclared commands, and scrub all
   ambient/stored API-key env vars before spawning CLI auth subprocesses.

Example `GET /api/plugins/setup` payload (metadata-only, zero secrets):

```json
{
  "vault_backend": "keychain",
  "plugins": [
    {
      "plugin": "claude",
      "enabled": true,
      "state": "needs_auth",
      "inbox_dedup_key": "plugin:claude:setup",
      "binaries": [
        {
          "binary": "claude",
          "name": "Claude Code CLI",
          "status": "ok",
          "detected_version": "2.1.12",
          "min_version": "2.1.0",
          "installed_by_imp": true,
          "receipt_recipe_id": "brew",
          "install_recipes": [
            {
              "id": "brew",
              "label": "Homebrew Cask (recommended)",
              "manager": "brew",
              "execution_kind": "argv",
              "preview": "brew install --cask claude-code",
              "available": true
            },
            {
              "id": "npm",
              "label": "npm global",
              "manager": "npm",
              "execution_kind": "argv",
              "preview": "npm install -g @anthropic-ai/claude-code",
              "available": true
            }
          ]
        }
      ],
      "auth": {
        "label": "Claude account (Pro / Max / Team / Enterprise OAuth)",
        "authenticated": false,
        "has_login": true,
        "has_device_login": false,
        "satisfies_secrets": ["ANTHROPIC_API_KEY"]
      },
      "secrets": [
        {
          "key": "ANTHROPIC_API_KEY",
          "label": "Anthropic API Key",
          "required": "unless_auth",
          "present": false,
          "backend": null,
          "granted_plugins": [],
          "help_url": "https://platform.claude.com/keys/api-keys",
          "updated_ms": null,
          "last_verified_ok": null
        }
      ]
    }
  ]
}
```

## 6. CLI Contract (`imp plugin {setup,status}`, `imp secret`, `imp doctor`)

Extends `EngineCommand` (`imp/src/cli/mod.rs:105`), `PluginCommand`
(`imp/src/cli/mod.rs:227`), `InspectCommand` (`imp/src/cli/inspect.rs:41`),
`imp setup` (`imp/src/cli/setup.rs:18`), `imp plugin init`
(`imp/src/cli/plugin/scaffold.rs:13`), and `imp plugin check`
(`imp/src/cli/plugin_check.rs:49`):

<!-- disableFinding(LINE_OVER_80) -->
<!-- mdformat off(reason: standard GFM table rendering) -->

| Command | Behavior & Safety Contract |
|---|---|
| `imp plugin status [id] [--json]` | Evaluates `[setup]` across enabled plugins (or a specific plugin `id`, enabled or disabled) and prints a concise readiness table (`plugin`, `state`, binary versions, auth status, secret presence/backend, next action). Exits `0` when reporting status (`--require-ready` exits `1` if any target plugin is not `Ready`). |
| `imp plugin setup <id> [--check-only] [--json]` | Interactive one-command onboarding: runs binary probes -> offers ranked `DoorClass::OneWay` install/update recipes with verbatim command preview and `y/N` confirmation -> runs `[setup.auth]` login/device-code or silent secret prompt -> runs `validate` probe -> prints final `Ready` summary and clears `INBOX_KIND_SETUP_REQUIRED`. `--check-only` performs read-only probes only and never invokes installers or prompts. |
| `imp plugin enable <id>` *(extended)* | Enables `<id>` immediately and **never** runs install recipes automatically; if `PluginSetupState != Ready`, prints the missing checklist and `Next: imp plugin setup <id>`. |
| `imp secret set <KEY> [--plugin <id>] [--stdin] [--verify]` | Stores `<KEY>` in `SecretStore` (keychain primary, `0600` AEAD vault fallback). Reads exclusively from a silent no-echo TTY prompt or `--stdin` (trailing `\r?\n` stripped, zero echo). **A `--value` flag MUST NOT exist** and MUST fail CLI parsing so secrets never enter `argv`, `/proc/<pid>/cmdline`, or shell history. |
| `imp secret list [--plugin <id>] [--json]` | Prints metadata only (`key`, `scope`, `backend`, `granted_plugins`, `updated_ms`, `last_verified_ok`) — never secret values, lengths, or prefixes. |
| `imp secret test <KEY> [--plugin <id>] [--json]` | Executes the declared `validate` (or `[setup.auth]`) probe (`<= 5s`) and reports literal-redacted pass/fail status. |
| `imp secret rotate <KEY> [--plugin <id>] [--stdin]` | Atomically replaces `<KEY>` (silent TTY prompt or `--stdin`), triggers affected-plugin restart via `compute_spawn_hash`, runs `validate` when declared, and re-evaluates readiness. |
| `imp secret unset <KEY> [--plugin <id>]` *(alias: `delete`)* | Removes `<KEY>` (or revokes `--plugin <id>`'s grant on a shared global key), restarts affected plugins, and updates readiness + `Inbox`. |
| `imp doctor [--json]` *(alias of `imp inspect doctor`)* | Runs local health diagnostics including enabled-plugin `[setup]` readiness, keychain reachability, `secrets.vault` `0600` permissions and header integrity, orphaned `setup_receipts.json` entries, and ungranted/missing required secrets (never printing secret values). |
| `imp plugin {schema,check,init}` *(extended)* | `imp plugin schema` includes `[setup]`; `imp plugin check --strict` enforces all §2.2 rules; `imp plugin init` and `skills/create-plugin/` (`--requires-bin`, `--secret`, `--with-auth-probe`, `--contract`, `--with-config-schema`) emit valid `[setup]` manifests and tests out of the box. |

<!-- mdformat on -->
<!-- enableFinding(LINE_OVER_80) -->

## 7. Verification Invariants

1. **End-to-end zero-leak test:** Store a canary secret via `imp secret set
   --stdin` and `PUT /api/plugins/{id}/secrets/{key}`, spawn a child, emit the
   canary to stderr/RPC error, query `GET /api/plugins/setup`, `GET
   /api/secrets`, `imp secret list --json`, `config.toml`, `Store`, and
   `TraceDb`, and assert zero occurrences of the canary plaintext across every
   surface and verified presence ONLY inside the target plugin's post-scrub
   child environment (absent from sibling plugin children).
2. **Vault hygiene & fallback test:** With keychain unavailable, assert
   `secrets.vault` is created with POSIX mode `0600`, rejects symlink targets,
   contains zero canary plaintext bytes on disk, fails closed on tampered grant
   AAD, and round-trips across restarts.
3. **HTTP & CLI boundary tests:** Assert `403 Forbidden` on every mutating route
   when `is_http_untrusted` is `true` or on plaintext non-loopback HTTP; assert
   `400` when `confirmed_one_way` is omitted; assert `imp secret set --value
   ...` fails argument parsing.
4. **State machine, `OneWay` recipe & `Inbox` tests:** Exercise all 6
   `PluginSetupState` states (including `require_any_binary = true` with all
   optional binaries absent -> `NeedsBinary`, `identity_match` failure ->
   `Error`, shell-in-`cmd` rejection, OAuth-vs-`"unless_auth"` mutual
   satisfaction, receipt-matched uninstall refusing unreceipted binaries,
   non-executing `plugin enable`, 1:1 `plugin:<id>:setup` deduplication, and
   atomic `INBOX_KIND_SETUP_REQUIRED` auto-resolution on `Ready`).
