# `packages/claude` (`impromptu_claude`)

Peer Claude Code agent runtime plugin implementing `[contracts] agent_runtime =
1` over `core::rpc` v1 (`impromptu-claude`) and `ClaudeRuntime`
(`specs/agent-runtimes.md`, `specs/plugin-setup.md`).

## Modules

- `src/config.rs`: Fail-closed `ClaudeRuntimeConfig` (`[plugins.claude]` and
  per-agent `runtime_config` overrides), manifest `[config_schema]` sync, and
  default `claude` agent preset.
- `src/protocol.rs`: Pure Claude Code bidirectional `stream-json` NDJSON parser
  and encoder (`system`, `stream_event`, `assistant`, `user`, `control_request`
  <-> `control_response`, hooks, subagents, diffs, `rate_limit_event`,
  `result`).
- `src/transport.rs`: `ChildProcessGroup` session supervision (`Create`,
  `Resume`, `Fork`, `TurnStart`, `Steer`, `Cancel`, `Revert`, `Close`), post-
  scrub secret injection, `CLAUDE_CODE_DISABLE_CRON=1` isolation, and `0600`
  ephemeral `--mcp-config` / prompt files (zero mutation of `~/.claude/*`).
- `src/usage.rs`: Unified `effective_bucket_key` usage and quota accounting
  (shared `ANTHROPIC_API_KEY` `key_fp8` vs isolated `5h`/`7d` OAuth subscription
  windows, `billed_usd` vs `shadow_usd`, incremental `.jsonl` transcript cursor
  fallback, and `LiveTurn > HarnessTranscript` deduplication).
- `src/lib.rs` & `src/bin/impromptu_claude.rs`: `Claude` plugin registration and
  out-of-process `core::rpc` v1 server streaming `agent.event` notifications.

## Dependency Boundary

Imports strictly `impromptu_core` with zero `impromptu_agents`, `reqwest`,
`rusqlite`, or sibling plugin dependencies.
