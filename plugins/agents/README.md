# `plugins/agents` (`impromptu_agents` / `impromptu-agents`)

Thin, `reqwest`-free L1 peer-agent runtime coordinator and pure-data
`[contracts] agent_runtime = 1` wire module (`impromptu_agents::wire`),
depending strictly on `impromptu_core`, `impromptu_store` (`default = []`,
zero `rusqlite`), and `impromptu_turn`.

- `src/wire.rs` (`pub mod wire`): Runtime-agnostic `AgentRuntimeDescriptor`,
  `AgentCapabilities`, `AgentSessionSpec`, `AgentEvent`, `InteractionDecision`,
  `SessionCheckpoint`, usage/quota wire records, JSON Schema bundle export for
  out-of-process/non-Rust plugins, and `core::rpc` `MethodSpec`s.
- `src/config.rs` & `src/registry.rs`: Fail-closed Plugin-vs-Agent composition
  (`[plugins.<id>]` defaults + `[agents.<id>]` profiles + automatic default
  preset registration) with path-attributed `runtime_config` JSON Schema and
  MCP capability allowlist validation.
- `src/coordinator.rs` & `src/inbox_broker.rs`: `AgentCoordinator` session
  lifecycle (`Create`, `Resume`, `Fork`, `TurnStart`, `Steer`, `Cancel`,
  `Revert`, `Close`, `UsageSnapshot`), durable Store `agent_session` +
  `runtime_session_id` + redacted monotonic `agent_tape`, and non-blocking
  Store `inbox` interaction broker with fail-closed timeout/cancel cleanup.
- `src/usage_bridge.rs`: Unified `effective_bucket_key` usage/quota bridge
  (shared API-key HMAC `key_fp8` merge vs isolated subscription buckets, strict
  `LiveTurn > HarnessTranscript > ProviderSyncApi` dedup, and single-ingest
  `origin = "agent:<runtime>"` guard).
