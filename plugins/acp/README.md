# `plugins/acp` (`impromptu_acp` / `impromptu-acp`)

Universal Agent Client Protocol (ACP v1, `https://agentclientprotocol.com/`)
JSON-RPC 2.0 over stdio peer agent runtime implementing `[contracts]
agent_runtime = 1` (`specs/agent-runtimes.md`, `specs/plugin-setup.md`).
Depends strictly on `impromptu_core` and L1 substrate crates
(`impromptu_agents`, `impromptu_store` with `default = []`, `impromptu_turn`) —
zero `reqwest`, zero `rusqlite`, and zero sibling L2/L3 imports.

## Built-in Wave 1 Presets & Custom ACP Profiles

All four built-in presets are verified against upstream CLI documentation and
the official ACP v1 Registry
(`https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json`):

- **`agy`** (`agy` ACP CLI): `agy acp` (supports optional
  `extra_args = ["--process-per-session"]` or `["--sandbox"]`), version
  `agy --version`, auth via `agy acp --login` or `GEMINI_API_KEY`
  (`https://agentclientprotocol.com/`).
- **`gemini`** (Gemini CLI, registry `gemini`): `gemini --acp`, version
  `gemini --version`, auth via interactive OAuth login or `GEMINI_API_KEY`
  (`https://github.com/google-gemini/gemini-cli`).
- **`opencode`** (OpenCode CLI, registry `opencode`): `opencode acp`, version
  `opencode --version`, auth via `opencode auth login` (`opencode-login`) or
  provider API keys (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`)
  (`https://opencode.ai/docs/cli/acp/`).
- **`muse`** (Meta Muse Code CLI, registry `muse-code`): verified ACP-native
  local coding CLI via `muse acp` with `MUSE_EXPERIMENTAL_ACP=on` (remains
  compatible with earlier experimental builds while `muse acp` is enabled by
  default in `1.5.x`), version `muse --version`, default model `muse-spark-1.2`,
  auth via `muse login` / `muse auth set` (Muse Code subscription `window_5h`)
  or `META_API_KEY` for non-interactive/pay-as-you-go billing
  (`https://dev.meta.ai/docs/muse-code`, `/docs/muse-code/auth`,
  `/docs/muse-code/changelog`). Distinct from `specs/meta-muse.md`, which is a
  draft outbound personal `muse.ai` cloud companion connector into a
  self-hosted `imp` swarm rather than the local `muse` coding CLI.
- **Custom ACP profiles**: Define arbitrary `[plugins.acp.profiles.<name>]`
  entries (`command`, `args`, `env`, `env_passthrough`, `provider_family`,
  `default_model`, `default_mode`, `api_key_env`, `client_capabilities`) or pass
  `command` / `args` / `child_env` overrides directly in
  `[agents.<id>].runtime_config` (top-level `[plugins.acp].child_env` avoids
  colliding with host-reserved `[plugins.acp].env`).

## Setup & Unified Usage/Quota

- `plugin.toml` declares `[setup] require_any_binary = true` across the four
  optional preset CLIs (`any_of = "acp_cli"`), evaluating to `NeedsBinary` when
  none are installed, plus `probe_rpc = "agent_runtime/auth_status"` and
  optional shared secrets (`GEMINI_API_KEY`, `META_API_KEY`,
  `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`).
- Maps disjoint ACP v1 `Usage` counts, `usage_update { used, size, cost }`,
  `token_usage`, `PromptResponse` usage/`_meta`, and `quota/{status,
  status_update}` pools into `impromptu_agents::usage_bridge` (shared API-key
  HMAC `key_fp8` buckets vs isolated `acp:sub:<preset>.<account>:<window>`
  subscription buckets with `billed_usd = None` / `shadow_usd`, and shared
  enterprise pools).
