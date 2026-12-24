# `plugins/codex` (`impromptu_codex` / `impromptu-codex`)

Native OpenAI Codex CLI peer agent runtime (`[contracts] agent_runtime = 1`),
`reqwest`-free and `rusqlite`-free, depending strictly on `impromptu_core`,
`impromptu_agents`, `impromptu_store` (`default = []`), and `impromptu_turn`
(zero sibling L2/L3 dependencies).

- `plugin.toml` & `src/config.rs`: Declarative `[setup]` (`codex` binary probe,
  ChatGPT/Codex auth probe + `codex login`, optional `OPENAI_API_KEY` secret)
  and strict 1:1 `[config_schema]` (`model`, `reasoning_effort`,
  `approval_policy`, `sandbox_mode`, `network_access`, `web_search`,
  `auth_mode`, `codex_home`, `extra_args`, and pool/restart policy) with default
  `codex` agent preset.
- `src/app_server.rs` & `src/protocol.rs`: Pooled `codex app-server` JSON-RPC
  2.0 transport over stdio (`ChildProcessGroup` supervision, fail-closed crash
  drain, bounded restart backoff) for `thread/{start,resume,fork,rollback}`,
  `turn/{start,steer,interrupt}`, server-initiated approval/question/elicitation
  RPCs, and non-mutating per-session MCP injection.
- `src/usage.rs`: Unified turn token usage (including `> 272K` long-context
  tier) and `account/rateLimits/{read,updated}` mapping into `QuotaProfile` /
  `QuotaSnapshot`, isolating `codex:sub:<account>` while merging shared
  `openai:api_key:<key_fp8>` with native `imp`.
- `src/lib.rs` & `src/bin/impromptu_codex.rs`: In-process `AgentRuntime` and
  out-of-process `core::rpc` v1 `agent_runtime/*` server.
