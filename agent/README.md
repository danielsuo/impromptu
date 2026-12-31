# `agent/` (`impromptu_agents` / `impromptu-agents`)

Thin, `reqwest`-free L1 peer-agent runtime coordinator and pure-data
`[contracts] agent_runtime = 1` wire module (`impromptu_agents::wire`),
depending strictly on `impromptu_core` (`impromptu_store` is a dev-dependency
only; `default = []`, zero `rusqlite`). Consolidated under top-level `agent/`
to match `imp agent` 1-to-1 while keeping the Rust crate name
`impromptu_agents`, binary `impromptu-agents`, and `plugin.toml` logical name
`"agents"` unchanged.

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
- `src/mcp_bridge.rs`, `src/mcp_tools.rs`, & `src/mcp_tools_lead.rs`: Loopback
  attenuated MCP bridge and per-session bearer-authenticated tool surface for
  supervised peer-agent runtimes.
- `src/mcp_external/` (`mod.rs`, `auth.rs`, `tools.rs`): External-agent MCP
  server (`imp mcp` / `imp agent mcp`) over Streamable HTTP MCP (`/mcp`) and
  bounded NDJSON stdio MCP. Dynamically spawns and maintains a dedicated,
  token-scoped `agent:<prefix>-<12hex>` Store actor and isolated inbox cursor
  per session UUID (via `Mcp-Session-Id` or the optional `session_id` tool
  argument, with `DELETE /mcp` and configurable idle-TTL cleanup; pass
  `--static-agent` to pin to `agent:<name>` with per-session cursors on
  principal-bound upstream HTTP State servers), enforcing constant-time SHA-256
  bearer-token auth and strict `Origin` checks.
- `ui/` (`index.ts`, `agents_model.ts`, `agents_panel.ts`, `agents.css`,
  `dist/`, `tests/`): Agent Runtimes Workbench panel (`agents.runtimes`,
  `?view=runtimes`) for session launch, setup/Secret Vault, inline approvals,
  file checkpoints/revert, and unified quota pills.
- `profiles/{lead,worker,reviewer,pm,cos}/AGENT.md`: Built-in versioned agent
  role and persona profile bundles (swarm roles `lead`, `worker`, `reviewer`,
  `pm`, plus opt-in standing Chief of Staff `cos`).

## Mixed AGY + Claude Code Local Quickstart

Run **AGY CLI** (`packages/acp`, built-in `agy` preset over ACP v1 stdio) and
**Claude Code** (`packages/claude`, native bidirectional `stream-json` driver)
side by side on one local Impromptu host backed by a single SQLite store.

Both runtimes share Impromptu's loopback attenuated MCP bridge (`store`,
`tasks`, `swarm`, `knowledge`, `diff`, `workspace`, `cron`), Inbox
tool-approval broker, per-turn file-level checkpoints (with revert on
`packages/claude`), and unified usage/quota tracking without modifying
`~/.claude/settings.json` or repo settings.

### 1. Prerequisites

1. Install Impromptu (`imp`) using the one-liner in the root `README.md`.
2. Install the agent CLIs and ensure they are on `PATH` (or set
   `agy_binary_path` / `binary_path` in the config below):
   - **Claude Code** (`>= 2.1.0`): `claude --version`
     (see https://code.claude.com/docs/en/setup)
   - **AGY CLI** (ACP v1): `agy --version`
     (see https://agentclientprotocol.com/)

### 2. Authenticate (OAuth or scoped API keys)

Choose **either** CLI-managed subscription OAuth **or** a plugin-scoped API key
stored in Impromptu's secret vault (never passed in `argv` or shared across
plugins):

- **Option A — CLI-managed OAuth (recommended for subscriptions):** sign in
  with `claude auth login` and `agy login`.
- **Option B — Plugin-scoped API keys** (hidden TTY prompt, or pass `--stdin`;
  never passed in `argv`):

```bash
imp secret set ANTHROPIC_API_KEY --pkg claude
imp secret set GEMINI_API_KEY --pkg acp
```

When `GEMINI_API_KEY` is stored for `acp`, Impromptu automatically completes the
ACP `authenticate` handshake (`methodId = "gemini-api-key"`) if `agy acp`
responds with `auth_required` (`-32000`) on `session/new`, reading the key from
the child environment without sending it over JSON-RPC.

### 3. Copy-paste `~/.config/impromptu/config.toml`

```toml
[plugins.agents]
enabled = true
default_agent = "claude"
file_checkpoints_enabled = true

[plugins.acp]
enabled = true
# Optional if `agy` is not on PATH:
# agy_binary_path = "/usr/local/bin/agy"

[plugins.claude]
enabled = true
# Optional if `claude` is not on PATH:
# binary_path = "/usr/local/bin/claude"

[agents.agy]
runtime = "acp"
display_name = "AGY Builder"
mcp_capabilities = ["store", "tasks", "swarm", "knowledge", "diff", "workspace"]

[agents.agy.runtime_config]
preset = "agy"
# Optional: isolate each ACP session in its own worker process:
# extra_args = ["--process-per-session"]

[agents.claude]
runtime = "claude"
display_name = "Claude Reviewer"
model = "sonnet"
effort = "high"
mcp_capabilities = ["store", "tasks", "swarm", "knowledge", "diff", "workspace"]

[agents.claude.runtime_config]
permission_mode = "default"
include_hook_events = true
```

If one runtime is not yet installed or signed in (for example, `claude` is still
waiting on `claude auth login`), Impromptu defers only that profile with a
warning and keeps the healthy runtime (`agy`) available.

### 4. Check setup and start the local host

```bash
# Verify binaries, auth probes, and vault secrets
imp status --check --config ~/.config/impromptu/config.toml

# Start the local supervised workspace (state, UI, and lead agent)
imp up --config ~/.config/impromptu/config.toml --port 7700
```

Open `http://127.0.0.1:7700` to launch `[agents.agy]` and `[agents.claude]`
sessions on the same workspace, approve tool requests in **Inbox**, stream
turns, inspect or revert checkpoints, and collaborate over shared Swarm threads
and tasks.

> **Note (OAuth-only `agy`):** When using `agy login` without a stored
> `GEMINI_API_KEY`, `packages/acp` still starts and registers, but its
> `setup.state` remains `needs_auth` (so the UI Launch button stays disabled).
> Open the session via the API and then interact with it in the UI:
>
> ```bash
> curl -sf -X POST http://127.0.0.1:7700/api/agents/sessions \
>   -H 'Content-Type: application/json' \
>   -d '{"mode":"open","agent_id":"agy","cwd":"/path/to/repo"}'
> ```

### 5. Quick API smoke check

```bash
curl -sf http://127.0.0.1:7700/api/agents/runtimes | jq '{agents_plugin_running, runtimes: [.runtimes[] | {id: .plugin_id, enabled, state: .setup.state}]}'
curl -sf http://127.0.0.1:7700/api/agents/profiles | jq '[.profiles[] | {agent_id, runtime_id, display_name}]'
```

### Security & isolation notes

- **Loopback MCP auth:** Each session gets a fresh per-session bearer token in a
  `0600` file scoped strictly to `http://127.0.0.1:<port>` /
  `http://[::1]:<port>`. `packages/claude` injects it into the child environment
  as `IMP_MCP_BEARER_IMPROMPTU` (referenced as `${IMP_MCP_BEARER_IMPROMPTU}` in
  a `0600` ephemeral `--mcp-config` file); `packages/acp` attaches it as an
  `Authorization: Bearer` header only on the matching loopback `impromptu` HTTP
  MCP mount. Tokens are revoked and ephemeral files are deleted on session
  close.
- **Non-clobbering hooks:** `packages/claude` passes subscribed hook events via a
  `0600` ephemeral `--settings` file pointing at the session's `0600` relay
  script. Existing `~/.claude/settings.json` and `<repo>/.claude/settings.json`
  files are never modified.
- **File checkpoints:** `packages/claude` enables
  `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true` alongside Impromptu's
  deterministic post-turn workspace file checkpoints and supports revert via
  `rewind_files` + snapshot restore. `packages/acp` records per-turn checkpoints
  and returns `400 capability_unsupported` on revert because ACP v1 does not
  define a `session/revert` RPC.
