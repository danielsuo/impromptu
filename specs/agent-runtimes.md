---
title: Peer Agent Runtimes, Contract Seam & Unified Quota Architecture
status: active
summary: Peer agent runtimes, agent_runtime = 1 wire seam, plugin-vs-agent composition, and unified usage/quota.
updated: 2026-12-30
---

# Peer Agent Runtimes, Contract Seam & Unified Quota Architecture

Normative specification for running native `imp` and external stateful coding
agent CLIs (`claude`, `codex`, `acp`, `muse`, and downstream overlay or
third-party runtimes) as peer Agent runtimes over a strict two-tier `core/` +
`packages/` topology, `[contracts] agent_runtime = 1`, and one shared
`effective_bucket_key` usage and quota pipeline. In Workbench Settings
(**Harness & Model Providers**, `packages/workbench/ui/provider_onboarding.ts`)
and the `imp up --setup` wizard, these surface as 7 independent provider
sections: **Claude**, **Codex**, **Gemini**, **AGY**, **OpenCode**, **Muse**,
and **Generic ACP** (with `agy`, `opencode`, and `muse` derived from
`packages/acp/` presets).

Companion specs: [`specs/plugin-setup.md`](plugin-setup.md) (declarative
`[setup]`, secrets, and readiness), [`specs/agent-types.md`](agent-types.md)
(`[agents.<id>]` and `[deploy.<name>]`),
[`specs/model-usage-quota.md`](model-usage-quota.md) (`UsageEvent`,
`QuotaProfile`, and materialized rollups), and
[`specs/tool-access.md`](tool-access.md) (`DoorClass` and escalation).

## 1. Domain Model & Two-Tier Topology (`core/` + `packages/`)

### 1.1 Strictly Two Tiers and Two Nouns

1. **Two top-level code tiers (`core/` + `packages/`):** Impromptu has zero
   separate contract-crate directory and zero separate plugin-bundle directory.
   Every extension, provider, coordinator, and external agent driver is a plain
   `plugin.toml` plugin.
2. **Two domain nouns (`Plugin` and `Agent`):** Impromptu distinguishes
   stateless **Models** (`Model::complete(&[Message], &[ToolSpec]) ->
   ModelReply` at `packages/turn/src/turn/model.rs:229`, consumed by
   `packages/turn`) from stateful, loop-owning **Agents** (native `imp` via
   `packages/turn` + `packages/compaction` + `packages/models`, and external CLI
   REPL plugins implementing `[contracts] agent_runtime = 1`).
3. **Strict OSS purity:** Every file under `core/`, `packages/`, `specs/`, and
   `skills/` remains free of private enterprise paths, hosts, or provider
   identifiers (`copy.bara.sky:6-20`). Downstream monorepo overlays and
   third-party out-of-process plugins implement the identical
   `[contracts] agent_runtime = 1` and `[setup]` contracts with zero references
   from OSS crates.

### 1.2 Why External Agent CLIs Are Peer Agents, Not `Model` Implementations

Disabling `packages/compaction` inside `run_turn_loop`
(`packages/turn/src/engine.rs:375`) still leaves `Model` as the wrong boundary
for a full CLI REPL:

<!-- disableFinding(LINE_OVER_80) -->
<!-- mdformat off(reason: standard GFM table rendering) -->

| Loop Responsibility | Native `imp` (`packages/turn` + `packages/compaction` + `packages/models`) | External Agent Runtime (`claude`, `codex`, `acp`, `muse`, overlay CLIs) | Failure Mode Under Stateless `Model::complete` |
|---|---|---|---|
| **History & prefix cache** | Replays `Vec<Message>` per HTTP request | Owns session log / thread store natively (`~/.claude/projects/<slug>/<id>.jsonl`, `codex app-server` thread store, ACP session) | Re-flattening turns destroys prefix caching and requires a hidden side-table of session IDs |
| **Compaction** | `packages/compaction` strategies over `packages/turn` state | Owns auto/manual compaction (`compact_boundary`, `thread/compact/start`, ACP `compaction_update`) | Must disable `packages/compaction` entirely |
| **Tool loop & step retries** | Dispatches `ToolCall`s, runs `ToolAuthorizer`, iterates steps | Executes dozens of internal Read/Edit/Bash/LSP/Web/MCP steps per user turn | Passes empty `&[]` tools; internal tool spans, diffs, and exit codes disappear from `ModelReply` |
| **Prompt & skill loading** | Assembles system prompt from `packages/turn` + `packages/skills` | Loads `CLAUDE.md` / `AGENTS.md` / `GEMINI.md`, native skills, slash commands, and user hooks from `cwd` | Prompt assembly must be suppressed in favor of additive prompt append |
| **Streaming & mid-turn interactions** | `StreamChunk::{Thought, Text}` (`packages/turn/src/turn/model.rs:87`) | Streams tool deltas, unified diffs, plans, subagent trees, hook spans, live usage/quota, and blocks mid-turn on bidirectional approvals, structured questions, and MCP elicitations | Unrepresentable without bloating `Model` for plain HTTP LLM providers |
| **Lifecycle & steering** | Turn-local `steer` between steps; Store replay | `Start`, `Resume`, `Attach`, `Fork`, `Revert`, in-flight `turn_steer`, soft-to-PGID interrupt | Unrepresentable in a single-call completion trait |

<!-- mdformat on -->
<!-- enableFinding(LINE_OVER_80) -->

Once compaction, tool dispatch, prompt assembly, and history replay are turned
off, `packages/turn` has no remaining role on external agent sessions. Native
`imp` runs directly on `packages/turn` + `packages/models` (zero extra RPC hop),
while external agent runtimes execute as peer Agents coordinated by
`agent` over the same `Store`, `TraceDb`, `Inbox`, `SecretStore`,
`Workspace`, `Diff`, `Cron`, and `Telemetry`/`Models` substrate.

### 1.3 Locked Dependency DAG & L1 Substrate Promotion

Workspace crate imports move strictly downward across three layers enforced by
`packages/services/src/contracts/arch.rs:293` (`L1_SUBSTRATE_CRATES`),
`packages/services/src/contracts/arch_gates.rs:55` (`l2_sibling_dep_edges = 0`
in `tools/verify/arch_ratchet.toml`), and
`tools/verify/doctor.sh:1202,1368`:

1. **L0 Kernel (`core/`, `impromptu_core`):** Domain- and LLM-free microkernel
   (`Context`, `Event`, `Func`, `Source`, `emit`, `Plugin`, `core::rpc`,
   `core::plugin`, `core::child`, `core::redact`, `core::config`). Zero
   dependencies on any `packages/*` crate.
2. **L1 Substrate Plugins (`L1_SUBSTRATE_CRATES`):** Foundational plugins that
   higher plugins may import directly, strictly acyclic among themselves and
   free of HTTP transport crates (`reqwest`) and vendor policy:
   - `state/store` (`impromptu_store`): coordination graph, `TypedNode` /
     `GraphSchemaRegistry` (`state/store/src/orm.rs:1834,2291`), and
     delegated HMAC capability tokens (`state/store/src/policy.rs:1475`).
   - `packages/turn` (`impromptu_turn`): native turn engine, `Model`,
     `ToolSpec`, and `DoorClass` (`packages/turn/src/turn/model.rs:229,312`),
     with quota/window wire modules removed after moving home to
     `packages/models`.
   - `packages/workspace` (`impromptu_workspace`): `RuntimeCwd` and
     `WorkspaceBackend` (`packages/workspace/src/backend.rs:41,351`).
   - `packages/models` (`impromptu_models`): refactored `reqwest`-free model
     catalog, router, quota-governance substrate, and `pub mod wire`
     (`impromptu_models::wire`) housing the canonical catalog, usage, and quota
     wire types (originally split across
     `packages/models/src/catalog_rpc.rs:11,70,93`,
     `packages/turn/src/quota_contract.rs:445,898,1206`,
     `packages/turn/src/quota_window.rs:14`, and
     `packages/telemetry/src/events.rs:32,67,121,157,331,370`). Direct Gemini
     HTTP provider code (`packages/models/src/gemini/*`) and `reqwest` move out
     into a normal peer provider plugin `packages/gemini/`; `impromptu_models`
     has zero non-dev dependency on `impromptu_telemetry`
     (`packages/models/Cargo.toml:44`) and is removed from `forbidden_high` in
     `tools/verify/doctor.sh:1202`.
   - `agent` (`impromptu_agents`): thin, `reqwest`-free peer-agent
     session coordinator and `pub mod wire` (`impromptu_agents::wire`) owning
     the `[contracts] agent_runtime = 1` wire types and JSON Schema export, with
     zero Claude-, Codex-, ACP-, Muse-, or overlay-specific code.
3. **L2 / L3 Feature, Provider & Runtime Plugins (`packages/*` and downstream
   overlay plugins):** Include `packages/gemini`, `packages/telemetry`,
   `packages/claude`, `packages/codex`, `packages/acp`, optional
   `packages/muse`,
   `packages/diff`, `packages/git`, `packages/automations`, `packages/swarm`,
   `packages/tasks`, `packages/knowledge`, `packages/services`, and any overlay
   provider or runtime plugin.
   - **Zero sibling implementation edges:** L2/L3 crates MUST NOT import other
     L2/L3 crates (in both OSS and downstream overlays), and `packages/*/ui`
     modules MUST NOT cross-import sibling plugin UIs (`frontend-dag`,
     `tools/verify/doctor.sh:1368`).
   - **`::wire`-only data imports & `core::rpc` v1 runtime boundary:** Leaf
     provider and agent-runtime plugins importing `impromptu_models` or
     `impromptu_agents` consume their public `::wire` data types (deriving
     `Serialize`, `Deserialize`, `schemars::JsonSchema`) and communicate at
     runtime strictly over `core::rpc` v1, `Event`s, and `Store` — never by
     calling internal router, policy, or coordinator state helpers directly.
   - **100% out-of-process and polyglot parity:** `impromptu_models::wire` and
     `impromptu_agents::wire` export canonical Draft 2020-12 JSON Schemas via
     `imp pkg schema`, so external plugins in any language speak the exact
     same wire contract without linking Rust.

### 1.4 Flat Plugin Discovery & Automatic Grouping

All runtime plugins live directly in `packages/` (or configured external/overlay
`[plugins].roots` / `[plugins].paths`) as standard `plugin.toml` directories:
`agent/`, `packages/claude/`, `packages/codex/`, `packages/acp/`, and
`packages/muse/` (when Muse Code requires a non-ACP wire). Workbench Settings,
`/api/plugins` (`clients/web/src/api.rs:522`), and `imp pkg list` group them under
**Agent Runtimes** automatically from `[contracts] agent_runtime = 1`
(mirroring `diff_provider = 1` in `packages/git/plugin.toml:11`). Built-in Rust
runtime plugins link in-process over `core::rpc` duplex (zero extra supervisor
process) and also support out-of-process execution
(`distribution = "external-only"`).

## 2. `[contracts] agent_runtime = 1` Wire & JSON Schema Contract

### 2.1 Manifest Declaration

Every external agent runtime plugin declares `agent_runtime = 1` under
`PluginManifest.contracts` (`core/src/plugin/manifest.rs:300`):

```toml
name = "claude"
version = "0.1.0"
rpc_version = 1
description = "Claude Code peer agent runtime over bidirectional stdio stream-json."
cmd = ["impromptu-claude"]
handshake = true
handshake_timeout_ms = 5000

[contracts]
agent_runtime = 1

[capabilities]
allow = []
allow_in_subagent = false
```

`core/src/plugin/manifest_parse.rs:177` currently asserts each `[contracts]`
value equals `CORE_PLUGIN_RPC_VERSION` (`1`). Version `1` requires zero `core/`
changes; per-contract version negotiation MUST be decoupled from `rpc_version`
before introducing any future `agent_runtime = 2` revision.

### 2.2 `core::rpc` v1 Methods & Notification Stream

All requests flow `agent` (coordinator) -> runtime plugin over
`core::rpc` v1 JSON-RPC 2.0; ordered session telemetry flows runtime plugin ->
coordinator via the `agent.event` notification. Optional methods are gated by
`AgentRuntimeCapabilities` and return JSON-RPC `-32601` (`Method not found`) or
typed `unsupported_capability` if called when unadvertised.

<!-- disableFinding(LINE_OVER_80) -->
<!-- mdformat off(reason: standard GFM table rendering) -->

| Method / Notification | Direction | Capability Gate | Request -> Response |
|---|---|---|---|
| `agent_runtime/describe` | coord -> plugin | required | `{}` -> `AgentRuntimeDescriptor` (`runtime_id`, `display_name`, `binary`, `version`, `capabilities`, `default_presets`, `runtime_config_schema`) |
| `agent_runtime/auth_status` | coord -> plugin | required | `{ account_id? }` -> `AgentAuthStatus` (`authenticated`, `mode`, `credential_mode`, `cli_authenticated`, `api_key_present`, `api_key_source?`, `account_id?`, `plan?`, `bucket_keys`, `presets?`, `message?`; shared with `[setup.auth].probe_rpc`) |
| `agent_runtime/auth_login` | coord -> plugin | `caps.auth_login` | `{ mode: "browser" \| "device_code", account_id? }` -> `AgentAuthLoginChallenge` (`status`, `verification_url?`, `user_code?`, `expires_at_ms?`) |
| `agent_runtime/catalog` | coord -> plugin | required | `{ account_id? }` -> `impromptu_models::wire::CatalogDelta` (available models + `effective_bucket_keys`) |
| `agent_runtime/quota` | coord -> plugin | `caps.quota_probe` | `{ account_id? }` -> `{ profiles: Vec<QuotaProfile>, snapshots: Vec<QuotaSnapshot> }` |
| `agent_runtime/scan_usage` | coord -> plugin | `caps.usage_scan` | `{ cursors: Vec<UsageSourceCursor>, limit?: u32 }` -> `{ events: Vec<UsageEvent>, cursors: Vec<UsageSourceCursor>, profiles: Vec<QuotaProfile> }` |
| `agent_runtime/session_open` | coord -> plugin | required (`resume`/`attach`/`fork` per `caps`) | `AgentSessionSpec` -> `AgentSessionHandle` (`session_id`, `native_session_id`, `model`, `checkpoint?`) |
| `agent_runtime/session_list` | coord -> plugin | `caps.session_list` | `{ cwd?, limit?: u32, cursor? }` -> `{ sessions: Vec<NativeSessionSummary>, next_cursor? }` |
| `agent_runtime/session_revert` | coord -> plugin | `caps.revert` | `{ session_id, checkpoint: SessionCheckpoint }` -> `{ session_id, native_session_id, checkpoint: SessionCheckpoint }` |
| `agent_runtime/session_compact` | coord -> plugin | `caps.compact` | `{ session_id, instructions? }` -> `{ compacted: bool, tokens_before?, tokens_after? }` |
| `agent_runtime/session_close` | coord -> plugin | required | `{ session_id, reason? }` -> `{ closed: bool }` |
| `agent_runtime/turn_start` | coord -> plugin | required | `{ session_id, turn_id, input: Vec<ContentPart>, model?, effort? }` -> `{ turn_id, accepted: bool, checkpoint?: SessionCheckpoint }` |
| `agent_runtime/turn_steer` | coord -> plugin | `caps.mid_turn_steer` | `{ session_id, turn_id, input: Vec<ContentPart> }` -> `{ applied: "in_flight" \| "queued_next_turn" }` |
| `agent_runtime/turn_interrupt` | coord -> plugin | required | `{ session_id, turn_id?, grace_ms?: u64 }` -> `{ status: "interrupted" \| "already_idle" }` |
| `agent_runtime/interaction_reply` | coord -> plugin | required | `{ session_id, interaction_id, decision: AgentInteractionDecision }` -> `{ delivered: bool }` |
| `agent.event` *(notification)* | plugin -> coord | required | `AgentEventEnvelope` (`seq: u64`, `session_id`, `runtime_id`, `native_session_id?`, `turn_id?`, `ts_ms: i64`, `event: AgentEvent`) |

<!-- mdformat on -->
<!-- enableFinding(LINE_OVER_80) -->

### 2.3 Canonical Rust Wire Types (`impromptu_agents::wire`)

`agent/src/wire.rs` contains pure `serde` + `schemars` types importing
only `serde`, `serde_json`, `schemars`, and `impromptu_models::wire` (zero
process, network, or vendor-CLI types):

- **`AgentRuntimeDescriptor`:** `{ runtime_id: String, display_name: String,
  binary: Option<String>, version: Option<String>, capabilities:
  AgentRuntimeCapabilities, default_presets: Vec<DefaultAgentPreset>,
  runtime_config_schema: serde_json::Value }`.
- **`AgentRuntimeCapabilities`:** explicit boolean flags (`resume`, `attach`,
  `fork`, `revert`, `compact`, `session_list`, `mid_turn_steer`,
  `structured_questions`, `mcp_elicitations`, `mcp_http`, `mcp_stdio`,
  `hooks_bridge`, `subagents`, `multimodal_input`, `auth_login`, `quota_probe`,
  `usage_scan`, `multi_account`) — all defaulting to `false` so missing
  capabilities never masquerade as supported.
- **`DefaultAgentPreset`:** `{ agent_id: String, display_name: String,
  runtime_id: String, default_model: Option<String>, default_mcp_plugins:
  Vec<String>, runtime_config_defaults: serde_json::Value }`.
- **`AgentSessionSpec`:** `{ session_id: String, agent_id: String, mode:
  OpenMode, cwd: String, model: Option<String>, effort: Option<String>,
  mcp_mounts: Vec<McpMountSpec>, hook_callback: Option<HookCallbackSpec>,
  system_prompt_append: Option<String>, isolation: SessionIsolation,
  account_id: Option<String>, runtime_config: serde_json::Value }`, where
  `OpenMode` is `Start | Resume { native_id } | Attach { native_id } | Fork {
  native_id, at_turn: Option<u32> }` and `SessionIsolation` is `Preserve |
  Isolated`.
- **`SessionCheckpoint`:** `{ checkpoint_id: String, turn_index: u32,
  native_ref: Option<String>, workspace_snapshot_ref: Option<String>,
  created_at_ms: i64 }`, pairing runtime history rewind with
  `packages/workspace` / `packages/git` snapshot refs.
- **`AgentEvent`** (`#[serde(tag = "kind", rename_all = "snake_case")]`):
  1. `SessionState { state: AgentSessionState, native_session_id:
     Option<String>, detail: Option<String> }` (`starting | ready | running |
     waiting_interaction | interrupted | quota_paused | disconnected | closed |
     failed`)
  2. `MessageDelta { text: String, parent_tool_call_id: Option<String> }`
  3. `ThoughtDelta { text: String, parent_tool_call_id: Option<String> }`
  4. `ToolCallStarted { call_id: String, tool_name: String,
     door: Option<String>, input: serde_json::Value,
     parent_tool_call_id: Option<String> }`
  5. `ToolCallDelta { call_id: String, stream: String, delta: String }`
  6. `ToolCallCompleted { call_id: String, is_error: bool, output:
     serde_json::Value, exit_code: Option<i32>, duration_ms: Option<u64> }`
  7. `PlanUpdated { steps: Vec<PlanStep> }`
  8. `DiffUpdated { files: Vec<DiffFileSummary>, unified_patch: Option<String>,
     checkpoint: Option<SessionCheckpoint> }`
  9. `InteractionRequested { interaction_id: String, request:
     AgentInteractionRequest }` (`ToolApproval` | `UserQuestion` |
     `McpElicitation` | `DynamicToolCall`)
  10. `InteractionResolved { interaction_id: String, resolution: String }`
  11. `HookFired { hook_event: String, source: String, duration_ms: Option<u64>,
      outcome: String, payload: Option<serde_json::Value> }`
  12. `SubagentUpdated { subagent_id: String, parent_tool_call_id:
      Option<String>, label: Option<String>, model: Option<String>, status:
      String }`
  13. `Compacted { trigger: String, tokens_before: Option<u64>, tokens_after:
      Option<u64> }`
  14. `UsageUpdated { usage: impromptu_models::wire::UsageEvent }`
  15. `QuotaUpdated { profiles: Vec<impromptu_models::wire::QuotaProfile>,
      snapshots: Vec<impromptu_models::wire::QuotaSnapshot> }`
  16. `ModelRerouted { from_model: String, to_model: String, reason:
      Option<String> }`
  17. `TurnCompleted { turn_id: String, status: TurnStatus, failure_kind:
      Option<TurnFailureKind>, assistant_text: String, checkpoint:
      Option<SessionCheckpoint>, reset_at_ms: Option<i64>, error:
      Option<String> }`, where `TurnFailureKind` is a closed enum
      (`auth_required | billing_exhausted | quota_blocked | one_way_denied |
      interrupted | protocol_error | process_exit | timeout`).
- **`AgentInteractionDecision`** (`#[serde(tag = "kind", rename_all =
  "snake_case")]`): `AllowOnce | AllowSession | AllowUpdated { updated_input:
  serde_json::Value } | Deny { reason: Option<String> } | Answers { answers:
  BTreeMap<String, serde_json::Value> } | ElicitationSubmit { content:
  serde_json::Value } | ElicitationDecline | ElicitationCancel | ToolResult {
  is_error: bool, content: serde_json::Value }`.

### 2.4 Exported JSON Schema (`agent_runtime = 1`)

`impromptu_agents::wire::json_schema()` (surfaced through
`imp pkg schema`) emits a self-contained Draft
2020-12 bundle for out-of-process and non-Rust plugins:

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://impromptu.dev/schemas/agent-runtime.v1.json",
  "title": "ImpromptuAgentRuntimeContractV1",
  "type": "object",
  "additionalProperties": false,
  "required": ["contract", "version"],
  "properties": {
    "contract": { "const": "agent_runtime" },
    "version": { "const": 1 }
  },
  "$defs": {
    "AgentRuntimeDescriptor": {
      "type": "object",
      "additionalProperties": false,
      "required": ["runtime_id", "display_name", "capabilities", "default_presets", "runtime_config_schema"],
      "properties": {
        "runtime_id": { "type": "string", "pattern": "^[a-z][a-z0-9_-]{0,62}$" },
        "display_name": { "type": "string", "minLength": 1 },
        "binary": { "type": ["string", "null"] },
        "version": { "type": ["string", "null"] },
        "capabilities": { "$ref": "#/$defs/AgentRuntimeCapabilities" },
        "default_presets": { "type": "array", "items": { "$ref": "#/$defs/DefaultAgentPreset" } },
        "runtime_config_schema": { "type": "object" }
      }
    },
    "AgentRuntimeCapabilities": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "resume": { "type": "boolean", "default": false },
        "attach": { "type": "boolean", "default": false },
        "fork": { "type": "boolean", "default": false },
        "revert": { "type": "boolean", "default": false },
        "compact": { "type": "boolean", "default": false },
        "session_list": { "type": "boolean", "default": false },
        "mid_turn_steer": { "type": "boolean", "default": false },
        "structured_questions": { "type": "boolean", "default": false },
        "mcp_elicitations": { "type": "boolean", "default": false },
        "mcp_http": { "type": "boolean", "default": false },
        "mcp_stdio": { "type": "boolean", "default": false },
        "hooks_bridge": { "type": "boolean", "default": false },
        "subagents": { "type": "boolean", "default": false },
        "multimodal_input": { "type": "boolean", "default": false },
        "auth_login": { "type": "boolean", "default": false },
        "quota_probe": { "type": "boolean", "default": false },
        "usage_scan": { "type": "boolean", "default": false },
        "multi_account": { "type": "boolean", "default": false }
      }
    },
    "DefaultAgentPreset": {
      "type": "object",
      "additionalProperties": false,
      "required": ["agent_id", "display_name", "runtime_id"],
      "properties": {
        "agent_id": { "type": "string", "pattern": "^[a-z][a-z0-9_-]{0,62}$" },
        "display_name": { "type": "string", "minLength": 1 },
        "runtime_id": { "type": "string", "pattern": "^[a-z][a-z0-9_-]{0,62}$" },
        "default_model": { "type": ["string", "null"] },
        "default_mcp_plugins": { "type": "array", "items": { "type": "string" }, "default": [] },
        "runtime_config_defaults": { "type": "object", "default": {} }
      }
    },
    "OpenMode": {
      "oneOf": [
        {
          "type": "object",
          "additionalProperties": false,
          "required": ["kind"],
          "properties": { "kind": { "const": "start" } }
        },
        {
          "type": "object",
          "additionalProperties": false,
          "required": ["kind", "native_id"],
          "properties": {
            "kind": { "const": "resume" },
            "native_id": { "type": "string", "minLength": 1 }
          }
        },
        {
          "type": "object",
          "additionalProperties": false,
          "required": ["kind", "native_id"],
          "properties": {
            "kind": { "const": "attach" },
            "native_id": { "type": "string", "minLength": 1 }
          }
        },
        {
          "type": "object",
          "additionalProperties": false,
          "required": ["kind", "native_id"],
          "properties": {
            "kind": { "const": "fork" },
            "native_id": { "type": "string", "minLength": 1 },
            "at_turn": { "type": ["integer", "null"], "minimum": 0 }
          }
        }
      ]
    },
    "AgentSessionSpec": {
      "type": "object",
      "additionalProperties": false,
      "required": ["session_id", "agent_id", "mode", "cwd", "isolation", "runtime_config"],
      "properties": {
        "session_id": { "type": "string", "minLength": 1 },
        "agent_id": { "type": "string", "minLength": 1 },
        "mode": { "$ref": "#/$defs/OpenMode" },
        "cwd": { "type": "string", "minLength": 1 },
        "model": { "type": ["string", "null"] },
        "effort": { "type": ["string", "null"] },
        "mcp_mounts": { "type": "array", "items": { "type": "object" }, "default": [] },
        "hook_callback": { "type": ["object", "null"] },
        "system_prompt_append": { "type": ["string", "null"] },
        "isolation": { "type": "string", "enum": ["preserve", "isolated"] },
        "account_id": { "type": ["string", "null"] },
        "runtime_config": { "type": "object" }
      }
    },
    "SessionCheckpoint": {
      "type": "object",
      "additionalProperties": false,
      "required": ["checkpoint_id", "turn_index", "created_at_ms"],
      "properties": {
        "checkpoint_id": { "type": "string", "minLength": 1 },
        "turn_index": { "type": "integer", "minimum": 0 },
        "native_ref": { "type": ["string", "null"] },
        "workspace_snapshot_ref": { "type": ["string", "null"] },
        "created_at_ms": { "type": "integer" }
      }
    },
    "AgentEventEnvelope": {
      "type": "object",
      "additionalProperties": false,
      "required": ["seq", "session_id", "runtime_id", "ts_ms", "event"],
      "properties": {
        "seq": { "type": "integer", "minimum": 1 },
        "session_id": { "type": "string", "minLength": 1 },
        "runtime_id": { "type": "string", "minLength": 1 },
        "native_session_id": { "type": ["string", "null"] },
        "turn_id": { "type": ["string", "null"] },
        "ts_ms": { "type": "integer" },
        "event": {
          "type": "object",
          "required": ["kind"],
          "properties": {
            "kind": {
              "type": "string",
              "enum": [
                "session_state",
                "message_delta",
                "thought_delta",
                "tool_call_started",
                "tool_call_delta",
                "tool_call_completed",
                "plan_updated",
                "diff_updated",
                "interaction_requested",
                "interaction_resolved",
                "hook_fired",
                "subagent_updated",
                "compacted",
                "usage_updated",
                "quota_updated",
                "model_rerouted",
                "turn_completed"
              ]
            }
          }
        }
      }
    },
    "AgentInteractionDecision": {
      "type": "object",
      "required": ["kind"],
      "properties": {
        "kind": {
          "type": "string",
          "enum": [
            "allow_once",
            "allow_session",
            "allow_updated",
            "deny",
            "answers",
            "elicitation_submit",
            "elicitation_decline",
            "elicitation_cancel",
            "tool_result"
          ]
        }
      }
    }
  }
}
```

### 2.5 Optional Stateless `[[models]]` Compatibility Facade

For stateless single-turn consumers (`ModelRouter` fallback chains in
`packages/models/src/router.rs:379`, `tools/eval/` matrices, and one-shot
`imp run -m <runtime>:<model>`), `agent` exposes an opt-in thin
`ModelDecl` (`core/src/plugin/protocol.rs:278`, declaring `schemes` for each
ready `agent_runtime = 1` plugin ID, e.g. `schemes = ["claude", "codex",
"acp"]`) that runs `session_open(Start, isolation = Isolated) -> turn_start ->
session_close` over the same driver — zero duplicate subprocess stacks.

## 3. Plugin-vs-Agent Composition & Internal `[plugins.<id>]` `config_schema`

### 3.1 Three-Layer Ownership Split

Extends `AgentRuntimeKind`, `AgentTypeConfig`, and `DeployConfig` in
`packages/swarm/src/agent_types.rs:365,527,956` (`specs/agent-types.md`) without
introducing a second configuration model:

<!-- disableFinding(LINE_OVER_80) -->
<!-- mdformat off(reason: standard GFM table rendering) -->

| Layer | Artifact | Owns | Never Owns |
|---|---|---|---|
| **1. Common Contract** | `impromptu_agents::wire` (`[contracts] agent_runtime = 1`) | Session lifecycle, turns, `AgentEvent` stream, typed interactions, capability flags, `mcp_mounts`, `hook_callback`, opaque `runtime_config: Value`, and `impromptu_models::wire` hooks | Vendor-specific flags or enums (`setting_sources`, `permission_mode`, `auth_mode`, CLI transport flags) |
| **2. Runtime Plugin** | `packages/<runtime>/` (`plugin.toml` + driver; `packages/turn` for native `imp`) | `[setup]` (`specs/plugin-setup.md`), typed internal `[config_schema]` (`core/src/plugin/manifest.rs:338`) or `[groups.config_schema]` (`:247`) mapped to `[plugins.<runtime>]`, wire translation, `default_presets`, and `CatalogDelta` / `UsageEvent` / `QuotaProfile` emission | Store graph schema, Workbench shell, `Inbox` policy engine, swarm scheduling, or cross-agent MCP composition |
| **3. Composed Agent** | `[agents.<id>]` (+ `[deploy.<name>]`, and legacy `[roles.<name>]` shim) | Binds `runtime` (`"imp"`, `"claude"`, `"codex"`, `"acp"`, `"muse"`, any registered `agent_runtime = 1` ID, plus unmanaged `"exec"` / `"endpoint"`), `model`, `mcp_plugins` allowlist, `workspace`, `DoorClass` `tool_policy`, and per-agent `runtime_config` overrides | Subprocess protocol details, secret plaintext, or unvalidated raw CLI flags |

<!-- mdformat on -->
<!-- enableFinding(LINE_OVER_80) -->

### 3.2 Fail-Closed `runtime_config` Merge & Default Presets

1. **Zero-config default presets:** Enabling a runtime plugin immediately
   registers its `default_presets` (`packages/turn` -> `imp`, `packages/claude`
   -> `claude`, `packages/codex` -> `codex`, `packages/acp` -> `agy`, `gemini`,
   `opencode`, `packages/muse` -> `muse`, plus any overlay runtime's preset)
   without requiring any `[agents.<id>]` entry in `config.toml`. An explicit
   `[agents.<preset_id>]` stanza overlays the preset deterministically.
2. **Deterministic merge & strict validation:** Before
   `agent_runtime/session_open`, `agent` merges:
   `default_preset.runtime_config_defaults` -> `[plugins.<runtime>]` ->
   `[agents.<id>].runtime_config` (object-key overlay), then validates the
   merged object against `runtime_config_schema`
   (`additionalProperties = false`) via `core::rpc::validate_json_schema`.
   Unknown keys, type mismatches, or out-of-range bounds fail closed with the
   exact JSON Pointer path (e.g.
   `agents.claude-reviewer.runtime_config.permission_mode`) — never silent
   `unwrap_or_default()`. Secret keys declared in `[[setup.secrets]]` are
   forbidden in both `[plugins.<runtime>]` and `runtime_config`. Host-reserved
   `PLUGIN_POLICY_KEYS` (including `enabled`, `grant_manifest`,
   `allow_in_subagent`, and `env`) are stripped before applying `plugin/hello`
   and `config/reload` payloads; accordingly `packages/acp` exposes
   top-level non-secret child overrides as `[plugins.acp].child_env` (while
   nested `[plugins.acp.profiles.<name>].env` keeps `env`).
3. **Uniform surface routing:** Workbench Chat/Omnibox (per-thread agent picker
   + bounded transcript handoff summary when switching runtimes mid-thread),
   CLI (`imp agent` / hidden `imp run --role <ROLE> -p "..."`; `imp repl` was
   removed and `--agent` is now the global compact-JSON output flag), and
   `packages/swarm` (`[agents.<id>]`, `[deploy.<name>]`, legacy
   `[roles.<name>]`) all dispatch through the same resolved agent profile.

### 3.3 Normative `config.toml` Composition Example

```toml
# User-wide Claude runtime defaults (validated by packages/claude/plugin.toml [config_schema]):
[plugins.claude]
default_model = "sonnet"
effort = "high"
permission_mode = "default"
setting_sources = ["user", "project", "local"]
user_hooks = "preserve"
idle_ttl_ms = 600000
max_budget_usd = 10.0

# Specialized composed agents reusing runtime plugins with distinct MCP grants & overrides:
[agents.claude-reviewer]
runtime = "claude"
model = "opus"
mcp_plugins = ["store", "tasks", "knowledge", "diff"]
workspace = "git_worktree"
tool_policy = { one_way = "deny", two_way = "ask" }
runtime_config = { permission_mode = "plan", effort = "high", max_budget_usd = 4.0, disable_native_cron = true }

[agents.codex-worker]
runtime = "codex"
model = "gpt-5.4"
mcp_plugins = ["store", "tasks", "knowledge", "workspace", "diff", "cron", "swarm"]
workspace = "git_worktree"
runtime_config = { sandbox = "workspace-write", approval_policy = "on-request", auth_mode = "overlay" }

[agents.gemini-researcher]
runtime = "acp"
model = "gemini-2.5-pro"
mcp_plugins = ["store", "knowledge"]
runtime_config = { preset = "gemini", user_hooks = "preserve" }

[deploy.peer-lead]
type = "claude-reviewer"
principal = "peer-lead"
handles = ["type:claude-reviewer", "role:lead"]
leads = ["imp::sandbox"]
lifecycle = "standing"
max_concurrent = 1
[deploy.peer-lead.restart]
policy = "on_failure"
min_backoff_ms = 2000
max_backoff_ms = 300000
```

### 3.3 Standing Peer-Runtime Deployments (`lifecycle = "standing"`)

`agent/src/standing.rs` (`StandingSupervisor`) supervises one
persistent, non-ephemeral session per `[deploy.<name>]` targeting a composed
peer-runtime `[agents.<id>]` profile. `clients/web/src/agents_rpc.rs` automatically runs
`agents/sync_runtimes` (with running `runtime_generations` and config-hash
tracking) on `PluginHost` startup, reconcile, and reload so standing actors boot
without visiting `/?view=runtimes`.

- **Actor & protection:** Registers `agent:<principal>` with tags `actor`,
  `agent`, `standing`, `runtime:<id>`, and declared `handles` (granting `role:*`
  via `commit_with_delegated_tags`), zero `ephemeral` tags,
  `spec.keep_alive = true`, `meta.lifecycle = "standing"`,
  `meta.managed_by = "agents"`, and reconciled `leads` edges to
  `node:channel:<slug>`. Native `ActorBridge` and `CapacityWatchdog` treat it as
  protected standing and never retire, page out, or `proc://`-respawn it;
  `agent.stop`/`agent.start` toggle `meta.manually_stopped`, and closing an
  active standing session returns `409` (`invalid_session_state`) until stopped.
- **Wakes, resume & shutdown:** Persists session binding, monotonic
  `wake_cursor`, and bounded out-of-order `completed_wake_seqs` in
  `state:agent:<principal>:agents.standing.<deploy>`. Watches `wake.deliver` for
  `agent:<principal>`, suppresses self-authored wakes, and dispatches
  cache-first (`StandingDispatchPolicy`): steers same-thread human follow-ups
  mid-turn into an active warm turn when `capabilities.steer` is true (never
  while blocked on an interaction or stalled), coalesces queued same-thread
  non-decision wakes in FIFO order into one turn on turn boundary, and routes
  human wakes blocked past the responsiveness SLA (3s when waiting on an
  interaction or stalled, 10s on a busy disjoint thread, 15s on a blocked same
  thread) to a bounded, thread-affine warm overflow session pool (default cap 2,
  120s idle reclaim, `standing_deploy = None`, identical system prompt). Updates
  heartbeat plus `active_turn`, `active_thread`, `active_nodes`,
  `consumed_wake_seq`, `fork_consumed_seqs`, and `last_turn_done_ms` (advancing
  the contiguous cursor only below the oldest unfinished wake). Resumes across
  child exit or host restart via
  `SessionOpenMode::Resume { runtime_session_id }` with bounded exponential
  backoff (falling back to a fresh session with a recorded diagnostic only when
  the runtime lacks `resume` or reports a missing native session), coordinates
  `quota_reset` auto-resume wakes, and marks the actor `offline` + closes
  cleanly on shutdown.
- **Lead MCP parity:** Binds the session's loopback MCP bridge to
  `Caller::agent(<principal>)` (rejecting `store` and `agent:agents`).
  `store_reply` accepts `body`/`text`, `thread_id`, `node_id`, inherited/`main`
  `channel`, `to`, and `waiting_on`; `store_conversation` traverses incoming
  `replies_to` trees plus `node_id`/`channel`; `set_waiting_on` updates
  `waiting:*`/`attention:*` with paired `wait.*` events; and
  `task_{create,get,list,update}` support `origin_message_id`, `channel`,
  `acceptance`, `file_scopes`, `depends_on`, and `parent_id` (with atomic
  `tasks:dag_epoch` bumps, omitting `thread_id`).

## 4. Capability Split, Non-Clobbering Hooks, Loopback MCP & Durable `cron`

### 4.1 Native vs Bridged vs Host-Owned Capabilities

Never re-supply tools the external CLI owns natively; bridge only durable,
cross-agent, and governance-critical capabilities selected in
`[agents.<id>].mcp_plugins`:

<!-- disableFinding(LINE_OVER_80) -->
<!-- mdformat off(reason: standard GFM table rendering) -->

| Capability | Native Inside External CLI (Not Re-Supplied) | Opt-In `impromptu` MCP / Hook Bridge | Owned by Impromptu Host | Visibility Boundary |
|---|---|---|---|---|
| **REPL loop, prompt & compaction** | Turn loop, base prompt, prompt caching, native compaction, retries | Optional additive prompt append (`system_prompt_append`) | `packages/turn` + `packages/compaction` run only for `runtime = "imp"` | Exposed: turn/step/compaction events & context usage. Opaque: vendor prompt bytes & cache heuristics |
| **Coding tools (`fs`, `shell`, LSP, web)** | Native Read/Edit/Write/Bash/Grep/LSP/web tools | Omitted from MCP bridge (saves tokens & preserves native ergonomics) | `DoorClass` + `RoleToolPolicyConfig` gates approvals before execution | Exposed: tool name, args, outputs, exit code, diffs, duration -> `TraceDb` |
| **Scheduling & watches (`cron`)** | Ephemeral in-process timers (e.g. Claude `CronCreate`/`CronList`/`CronDelete`/`ScheduleWakeup`/`/loop`/`Monitor`, active only while child lives; disabled via `CLAUDE_CODE_DISABLE_CRON=1` when `disable_native_cron = true`) | Durable `packages/automations` (`cron_trigger_upsert` & sibling tools at `packages/automations/plugin.toml:46`) + Store-event triggers when `"cron"` is in `mcp_plugins` | Fires across child exit, `idle_ttl_ms` reap, quota pauses, and `imp` restarts; wakes via `OpenMode::Resume { native_id }` + `turn_start` | Exposed: native timer calls in `TraceDb`; durable schedules persisted in `Store` |
| **Memory, tasks, threads & `swarm`** | Ephemeral local plan/todo state | `store_*`, `task_*`, `knowledge_*`, and `swarm` tools attenuated by `mint_delegated_tag_token` (`state/store/src/policy.rs:1475`) | `state/store` + `packages/{tasks,knowledge,swarm}` coordinate mixed-runtime agent teams | Exposed: 100% in `Store` + live `PlanUpdated` events |
| **Skills, repo docs & user MCPs** | `CLAUDE.md` / `AGENTS.md` / `GEMINI.md`, native skills, slash commands, user MCP servers | Shared `packages/skills` exposed without mutating dotfiles | `Preserve` vs `Isolated` session mode enforcement | Exposed: loaded-instruction & MCP init metadata, elicitations |
| **Subagents** | Native in-CLI subagents for local fan-out | Cross-runtime spawns via `swarm` MCP bounded by `SpawnLimits` (`packages/swarm/src/limits.rs:39`) | Child trace lanes (`<actor>/sub/<subagent_id>`) + per-model usage attribution | Exposed: start/stop, forwarded text, `parent_tool_call_id`, per-model tokens |
| **Workspaces, checkpoints & diff** | Operates inside assigned `cwd` | `workspace_*`, `diff_*`, and worktree-lifecycle hook delegation to `packages/workspace` | `WorkspaceBackend` (`packages/workspace/src/backend.rs:351`), pre-turn checkpoints, `packages/diff` inline comments -> `turn_start`/`turn_steer` | Exposed: full file diffs, `DiffUpdated`, paired code+chat `session_revert` |
| **Approvals, questions & elicitations** | Pauses mid-turn and emits protocol callback | In-band `InteractionRequested` -> `agent_runtime/interaction_reply` | `agent` -> `DoorClass` + `Inbox` cards, fail-closed `Deny` | Exposed: full request & decision audit trail |
| **Install, auth & secrets** | Native OAuth cache (`~/.claude`, `~/.codex`, `~/.gemini`) or scoped injected env var | Never exposed to agent or MCP tools | `[setup]` + `SecretStore` + post-scrub env injection + literal redaction (`specs/plugin-setup.md`) | Exposed: readiness, auth mode, account/plan, irreversible `key_fp8`. Opaque: CLI OAuth refresh tokens (never read or copied) |
| **Usage, cost & quota** | Per-call/turn token breakdowns, rate-limit windows, local `.jsonl` transcripts | — | Normalized into `impromptu_models::wire` -> `packages/telemetry` + `packages/models` (§6) | Exposed: disjoint token leaves, `billed_usd` / `shadow_usd`, rolling/credit windows, `reset_at_ms` |

<!-- mdformat on -->
<!-- enableFinding(LINE_OVER_80) -->

### 4.2 Hard Non-Clobbering & Hook Coexistence Contract

1. **Zero user/repo dotfile mutation:** Impromptu MUST NOT create, edit, or
   overwrite `.claude/settings.json`, `~/.claude.json`, `.mcp.json`,
   `CLAUDE.md`, `AGENTS.md`, `~/.codex/config.toml`, `~/.codex/hooks.json`,
   `.gemini/settings.json`, or `GEMINI.md`. Session-only config, MCP mounts,
   and additive prompt text pass solely through in-memory RPC parameters
   (Codex `ThreadStartParams.{config, developer_instructions, dynamic_tools}`,
   ACP `session/new.mcpServers`) or `0600` ephemeral files under
   `$IMP_RUNTIME_DIR/agents/<session_id>/` (Claude `--settings`, `--mcp-config`,
   `--append-system-prompt-file`), unlinked on `session_close` and stale-swept
   on boot.
2. **Hook coexistence (`user_hooks`):**
   - `"preserve"` (interactive default): user and repo hooks execute untouched
     and emit read-only `AgentEvent::HookFired` spans into `TraceDb`.
   - `"isolated"` (hermetic evals and sandboxed workers): disables ambient user
     hooks, skills, MCP servers, and in-session cron (e.g. Claude `--bare
     --setting-sources "" --strict-mcp-config` + `CLAUDE_CODE_DISABLE_CRON=1`;
     Codex isolated home overlay).
   - Additive Impromptu hooks (authenticated via per-session HMAC over loopback
     HTTP/UDS) attach only for lifecycle signals not delivered over the primary
     approval channel (worktree create/remove, pre/post compact, subagent
     start/stop, rate-limit stop failure, and optional verifier stop hooks).

### 4.3 Capability-Attenuated `impromptu` MCP Bridge & Anti-Recursion Guards

`agent` hosts a loopback Streamable-HTTP (plus stdio shim) MCP server
per active session, authenticated by a 256-bit random session bearer token,
`mint_delegated_tag_token` (`state/store/src/policy.rs:1475`), and
`RoleToolPolicyConfig` (`packages/services/src/policy/config.rs:121`). It
exposes strictly the tools owned by `[agents.<id>].mcp_plugins` with
`caps(mcp) <= caps(agent)` and enforces four structural guards:

1. **Single-gate authorization:** Calls to `mcp__impromptu__*` authorize once
   inside the MCP server; duplicate outer `PreToolUse` approval prompts are
   suppressed and `TraceDb` spans deduplicate on `(session_id, call_id)`.
2. **Disjoint event origin:** Projected events carry
   `origin = "agent:<runtime>"`, streaming to `TraceDb` without re-entering
   `packages/turn`'s mutating `tool.call` callbacks.
3. **Bounded cross-runtime spawn depth:** Propagates `session_id`, depth,
   deadline, and `trace_id` into `swarm` spawn calls, decrementing
   `SpawnLimits.max_depth` (`packages/swarm/src/limits.rs:39`) across mixed
   `imp` <-> external runtime trees.
4. **Stop-hook circuit breaker:** Honors native re-entry flags (Claude
   `stop_hook_active = true`) and caps automated stop continuations to
   `max_stop_continuations` (default `1`) per user turn across all runtimes.

## 5. Session Lifecycle, Supervision, Workspaces & `Inbox` Broker

1. **Durable `agent_session` node & zero second transcript store:**
   `agent` registers `agent_session` (`TypedNode` on
   `GraphSchemaRegistry`, `state/store/src/orm.rs:1834,2291`) linked via
   canonical edges `assigned_to`, `working_on`, `derived_from`, and
   `relates_to` (`packages/services/src/contracts/arch.rs:294`). Live
   `AgentEvent`s project into `TraceDb` (`packages/tape/src/trace_db.rs:214`),
   committed turn messages into `Store` `message` nodes (so multiple agent
   runtimes share threads seamlessly), and `DiffUpdated` snapshots into
   `packages/diff`. `native_session_id` and monotonic `last_seq` persist before
   the first streamed token.
2. **Process supervision & lifetimes:** All child CLIs spawn inside
   `ChildProcessGroup` (`core/src/child.rs:121`; dedicated PGID +
   `PR_SET_PDEATHSIG(SIGKILL)` on Linux), scrub inherited environment via
   `should_scrub_env_var` / `scrub_child_env` (`core/src/child.rs:416,431`),
   and inject only declared, granted `[[setup.secrets]]`
   (`specs/plugin-setup.md` §3).
   - `codex`: pools one `codex app-server` per `(binary, extra_args, auth_mode,
     credential_mode, api_key_fp8, account_slot, sandbox_mode, codex_home)`
     multiplexing threads so `cli_login` and `api_key` profiles (and rotated
     keys) never cross-contaminate `OPENAI_API_KEY` or quota buckets;
     per-session `0600` loopback MCP bearer tokens (`mcp_token_file`) attach
     exclusively to that thread's in-memory `thread/{start,resume,fork}`
     `config.mcp_servers.<name>.http_headers.Authorization` (omitting `type` and
     `bearer_token_env_var` on the bound mount, preserving pooling without
     putting the token in `argv`, `~/.codex/config.toml`, or shared child env,
     and unregistering its `core::redact` literal on session drop);
     `auth_mode = "overlay"` isolates `auth.json` + `auth.lock` per account
     while pinning `CODEX_SQLITE_HOME` to the shared root to prevent SQLite WAL
     divergence, `api_key` sessions run inside a separate `0700`
     `codex-apikey/<slot>-<fp8>` `CODEX_HOME` (never reusing cached `~/.codex`
     OAuth), and `credential_mode = "cli_login"` fails closed when combined with
     `auth_mode = "isolated"`.
   - `claude`: keeps one persistent `stream-json` child per active session,
     reaps after `idle_ttl_ms` (default `600_000` ms), transparently resumes via
     `--resume <native_session_id>` on next prompt/cron/swarm/quota-reset wake,
     and recycles via `--resume` if external terminal appends advance the
     session `.jsonl`.
   - `acp` / `muse` / overlay runtimes: keep one supervised child per active
     session (or pooled server when `caps.attach` is advertised).
3. **Interrupt & crash recovery:** `turn_interrupt` sends the soft protocol
   cancel first, waits `3s`, then escalates PGID `SIGINT` (`2s`) -> `SIGTERM`
   (`2s`) -> `SIGKILL`, leaving `agent_session` resumable in `interrupted`. On
   unexpected EOF, `agent` atomically cancels every pending `Inbox`
   interaction for that session (`reason = "agent_runtime_exited"`), flips
   state to `disconnected`, logs a literal-redacted stderr tail (`<= 32 KiB`)
   to `TraceDb`, and resumes via `native_session_id` on the next turn. Over
   `core::rpc` v1, runtime plugins forward `notify_disconnected` via
   `impromptu_agents::disconnect_sentinel_event` (`envelope.turn_id = None`,
   `TurnCompleted { turn_id: "disconnect", status: Failed, stop_reason:
   "disconnected", error.code: Disconnected }`), which
   `AgentEventRouter::dispatch` translates into token-guarded unbind +
   `notify_disconnected` without changing the `AgentEvent` wire enum. Removing
   or disabling a runtime during `agents/sync_runtimes` disconnects its live
   sessions, unregisters the runtime, and defers dependent enabled
   `[agents.<id>]` profiles / `default_agent` with warnings so sibling runtimes
   stay healthy.
   `auth_required`, `billing_exhausted`, `quota_blocked`, and `one_way_denied`
   failures are never auto-retried; `auth_required` triggers a `[setup]`
   re-probe into `NeedsAuth` / `NeedsSecret` (`specs/plugin-setup.md` §4).
4. **Unified `DoorClass` + `Inbox` interaction broker:** Adds `"agent_session"`
   to `INBOX_SUBJECT_NODE_KINDS` (`packages/services/src/inbox.rs:41`):
   - *Tool approvals:* classify into `DoorClass::{Read, TwoWay, OneWay}`
     (`packages/turn/src/turn/model.rs:312`) under `[agents.<id>].tool_policy` /
     `RoleToolPolicyConfig` and untrusted-input taint ceilings. Hard denies
     reply `Deny` immediately; permitted `Read`/`TwoWay` auto-approve with a
     `TraceDb` span; `OneWay`, `ask`, and mandatory-interactive MCP prompts
     open `INBOX_KIND_TOOL_ACCESS_REQUEST`
     (`packages/services/src/inbox.rs:26`),
     respect `E_OFFLINE_ONE_WAY`, auto-dismiss on remote resolve/cancel, and
     **fail closed to `Deny`** on timeout, cancel, or disconnect.
   - *Structured questions:* open `INBOX_KIND_INPUT_REQUEST`
     (`packages/services/src/inbox.rs:24`); runtime drivers keep the interactive
     callback attached even in `acceptEdits` / `auto` modes so questions never
     degrade into empty auto-approvals.
   - *MCP elicitations:* validate form responses with
     `core::rpc::validate_json_schema`
     (`packages/services/src/input_bridge.rs:175`); present URL elicitations as
     explicit user-click cards (never auto-launched).

## 6. Unified `effective_bucket_key` Usage & Quota Pipeline

Usage attaches to atomic model calls or turns
(`impromptu_models::wire::UsageEvent`) and quota attaches to account/billing
buckets (`effective_bucket_key` ->
`impromptu_models::wire::{QuotaProfile, QuotaSnapshot, QuotaConstraint}`) —
never to `packages/turn`. Native `imp`, peer agent runtimes, model providers,
and opt-in passive transcript scanners feed the identical pipeline:
`telemetry.ingest_usage` / `telemetry.ingest_quota`
(`packages/telemetry/src/contract.rs:70,71`), `catalog.delta` ->
`apply_catalog_delta` (`packages/models/src/catalog.rs:654`), reset-epoch burn
(`packages/telemetry/src/quota_burn.rs:17`), `models.quota_pill`
(`packages/models/plugin.toml:277`), `?view=quota`, `QuotaGuard`
(`packages/models/src/policy.rs:1387`), and `packages/swarm` `SpareQuota`
(`packages/swarm/src/spare_quota.rs:1`).

### 6.1 Shared vs Separate Bucket Keys

`ObservationProvenance` (`packages/telemetry/src/events.rs:67`) tags the peer
runtime ID in `harness` (`:76`, accepting `#[serde(alias = "runtime")]`:
`"imp"`, `"claude"`, `"codex"`, `"acp:agy"`, `"acp:gemini"`, `"acp:opencode"`,
`"muse"`, or overlay runtime ID) alongside `agent_id`, `role`, `session_id`,
and `task_id`; `ModelTargetRef` (`:121`) and
`CatalogModelEntry.effective_bucket_keys`
(`packages/models/src/catalog_rpc.rs:24`) bind every call to one or more
canonical buckets:

<!-- disableFinding(LINE_OVER_80) -->
<!-- mdformat off(reason: standard GFM table rendering) -->

| Credential Topology | Canonical `effective_bucket_key` | Cross-Runtime Accounting & Throttling |
|---|---|---|
| **Shared API key** (e.g. `imp` + `claude` sharing `ANTHROPIC_API_KEY`; `imp` + `codex` sharing `OPENAI_API_KEY`) | `<provider>:api_key:<key_fp8>:<scope>` (`key_fp8 = hex(hmac_sha256(host_salt, secret))[..8]` using shared `default_key_fp8_host_salt()` when no explicit salt is supplied, zero plaintext) | Merged pool: tokens, `billed_usd`, RPM/TPM/spend headroom, and `429` `CatalogHealthEvent` cooldowns aggregate across native `imp` and external runtimes; `?view=quota` breaks down spend by `runtime`, `agent_id`, `role`, and `task_id` |
| **Shared cloud project or org pool** (e.g. `imp` + `claude` on same Vertex project/region; shared enterprise capacity pools) | `vertex:<project>:<region>:<model>`, `bedrock:<account>:<region>:<model>`, or `<provider>:<pool_id>` | Merged pool: shared `429`/dynamic-quota health, unified `QuotaGuard` blocking, and `SpareQuota` concurrency scaling so peer runtimes never stampede a shared pool |
| **Separate OAuth subscription** (Claude Pro/Max/Team/Enterprise, ChatGPT Plus/Pro/Team/Enterprise, multi-account Codex `authOverlay`) | `claude:sub:<account_id>:{window_5h,window_7d,model_<slug>}`, `codex:sub:<account_id>:<window>`, `acp:sub:<preset>.<account_id>:<window>` | Strictly isolated: records `billed_usd = None` (except metered `extra_usage`/overage) and `shadow_usd = Some(rate_card_usd)`; exhausting a `5h` subscription window never cools down a sibling API key or second OAuth account |
| **Multi-model subagent turns & cross-runtime drain** (e.g. Opus spawning Haiku subagents; swarm shifting across runtimes) | Multi-bucket `effective_bucket_keys` (e.g. `[window_5h, window_7d, model_opus_7d]`) | Per-model `UsageEvent` emission; `QuotaGuard` records `reset_at_ms` for opt-in auto-resume of `quota_paused` sessions; `SpareQuota` drains low-priority work into expiring windows or shifts new tasks to a healthy peer runtime |

<!-- mdformat on -->
<!-- enableFinding(LINE_OVER_80) -->

### 6.2 Deduplication, Single-Ingest & Disjoint Signal Invariants

1. **Single-ingest guard:** Non-`TraceDb` observers seeing projected
   `turn.done` events with `origin = "agent:<runtime>"` skip trace-derived
   token ingestion; `packages/telemetry` records only explicit `UsageEvent`
   emissions.
2. **Deterministic cross-source precedence:** `SourceKind`
   (`packages/telemetry/src/events.rs:32`) deduplicates on `dedup_key`
   (`claude:req:<request_id>`, `codex:turn:<thread_id>:<turn_id>`,
   `acp:turn:<session_id>:<turn_id>`) in strict priority order:
   `LiveTurn (3) > HarnessTranscript (2) > ProviderSyncApi (1) > LegacyBackfill
   (0)`. Opt-in incremental `agent_runtime/scan_usage` over
   `UsageSourceCursor` (`packages/telemetry/src/usage_cursors.rs:23`) captures
   standalone terminal CLI turns (`requests_429_tracked = 0`) without
   double-counting Impromptu-managed sessions.
3. **Disjoint `TokenUsage` & honest `CapabilityValue`:** Runtimes populate
   disjoint `TokenUsage` leaves (`packages/telemetry/src/events.rs:157`:
   `input_uncached`, `cache_read`, `cache_write_5m`, `cache_write_1h`,
   `cache_write_other`, `input_tool_use`, `output_visible`, `output_thought`),
   evaluate long-context pricing cliffs (`>200k` Claude/Gemini, `>272k` Codex)
   per API call (never summed across steps), map rolling/credit limits into
   `QuotaConstraint::{RollingBudget, CreditBalance, RateLimit}`
   (`window_5h = 18_000_000` ms, `window_7d = 604_800_000` ms, Codex
   `window_duration_mins * 60_000` and `reset_at_ms = resets_at * 1000`), and
   emit `CapabilityValue::Unavailable` when a runtime does not report static
   ceilings (never fabricated zeros; `specs/model-usage-quota.md` §3).

### 6.3 Dual-Track CLI-Login vs. API-Key Isolation (`credential_mode`)

CLI subscription logins and metered API keys coexist independently across OSS
runtimes (`claude`, `codex`, `acp`) via a single shared selector in
`agent/src/usage_bridge.rs` (`ApiKeySource`, `RuntimeCredentialMode`,
`EffectiveCredentialMode`, `select_effective_credential`). `ScopedSecretEnv`
slots prefixed with `env:` (and standalone process env) classify as
`environment`; explicit `SecretStore` slots (`plugin:*`, `global/*`) classify as
`stored`. `credential_mode` defaults to `"auto"`, reloads live via
`config/reload` (rejecting invalid enum values fail-closed), and may be
overridden per agent in `[agents.<id>].runtime_config.credential_mode` so
subscription and API-key profiles run concurrently with isolated child envs and
distinct `effective_bucket_key`s:

- **`"auto"`:** prefers a `stored` `SecretStore` key, then an active CLI login,
  and finally an ambient `environment` API key only when the CLI is signed out
  (so an exported shell key never silently overrides an active subscription).
- **`"cli_login"`** (plus backward-compatible `"subscription"` in `acp`):
  strictly scrubs declared API-key env vars (`ANTHROPIC_API_KEY`,
  `OPENAI_API_KEY`, `GEMINI_API_KEY`, `META_API_KEY`) even when stored or listed
  in `env_passthrough`, never invokes ACP `api_key_auth_method`, and binds
  `*:sub:*` buckets. `claude` and `codex` fail closed with actionable login
  guidance when no active CLI login exists (`codex` also rejects
  `auth_mode = "isolated"`).
- **`"api_key"`:** requires and injects a real declared API key via
  `ScopedSecretEnv` (`<provider>:api_key:<key_fp8>:<scope>`); `api_key_fp8`
  alone never satisfies auth. Missing or revoked keys fail closed on
  `open_session` without falling back to cached personal CLI OAuth.
- **Independent dual-auth status & key sharing:** `agent_runtime/auth_status`
  reports `cli_authenticated`, `api_key_present`, `api_key_source`,
  `credential_mode`, and active `mode` independently. `acp` (also via
  `acp/setup_status`) probes `gemini`, `opencode`, `muse`, and `agy` within
  `<= 3s` with scrubbed env, `DISPLAY`/`WAYLAND_DISPLAY`/`BROWSER` unset,
  `NO_BROWSER=1`, explicit `HOME`/`XDG_*`, and zero raw token reads/retention
  (returning per-preset `cli_authenticated`, `present_secret_keys`,
  `api_key_source`, `login_cmd`, and `mode`). `packages/gemini` is API-only (no
  CLI login track); global API keys declare symmetric `shared_with`
  (`claude` <-> `acp`, `codex` <-> `acp`, `gemini` <-> `acp`, plus `models`)
  gated on explicit `OneWay` grants (`specs/plugin-setup.md` §3).

## 7. Wave 1 Roster & Protocol Matrix

<!-- disableFinding(LINE_OVER_80) -->
<!-- mdformat off(reason: standard GFM table rendering) -->

| Plugin | Layer & Default Preset(s) | Primary Wire Protocol | Session, Interaction & Quota Highlights |
|---|---|---|---|
| **`agent/`** | L1 substrate coordinator (no vendor binary) | Consumes `[contracts] agent_runtime = 1` over `core::rpc` v1; exports `impromptu_agents::wire` + JSON Schema | Owns `agent_session` Store schema, `TraceDb`/`Store`/`diff` projection, unified `DoorClass` + `Inbox` broker, loopback `impromptu` MCP + hook bridge, default preset registry, fail-closed `runtime_config` validation, optional `[[models]]` facade, durable `cron`/quota-reset wake, and shared `agents.*` Workbench views |
| **`packages/claude/`** | Peer plugin -> `claude` | Direct Rust bidirectional NDJSON: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --include-hook-events --forward-subagent-text --permission-prompt-tool stdio` | `--session-id`, `--resume`, `--fork-session`, `claude attach`; `control_request` (`can_use_tool`, `AskUserQuestion` via `updatedInput.answers`, `elicitation`, `interrupt`, `get_usage`); `rate_limit_event`; 35 lifecycle hooks; `~/.claude/projects/**/*.jsonl` (incl. `subagents/*.jsonl`) cursor scan |
| **`packages/codex/`** | Peer plugin -> `codex` | Direct Rust JSON-RPC 2.0 stdio: pooled `codex app-server` (fallback `codex exec --json`) | `thread/{start,resume,fork,revert,archive,list,compact/start}`, native in-flight `turn/steer`, `turn/interrupt`; `item/*/requestApproval`, `item/tool/requestUserInput`, `mcpServer/elicitation/request`; `model/list`, `thread/tokenUsage/updated`, `account/rateLimits/{read,updated}`, `account/usage/read`; `authOverlay` multi-account; `~/.codex/{sessions,archived_sessions}/**/*.jsonl` scan |
| **`packages/acp/`** | Peer plugin -> `agy` (`agy` ACP CLI), `gemini` (Gemini CLI), `opencode` (OpenCode CLI), + user profiles | Direct Rust ACP v1 JSON-RPC 2.0 stdio (`agy` ACP stdio, `gemini --acp` per `https://github.com/google-gemini/gemini-cli`, `opencode acp` per `https://opencode.ai/docs/cli/acp/`, custom ACP commands per `https://agentclientprotocol.com/`, and opt-in SHA-256-pinned ACP Registry) | Stable `session/{new,load,resume,list,delete,close,options,set_mode,set_config_option,set_title}`, `session/cancel`, `session/request_permission`, `elicitation/create`, `usage_update { used, size, cost }`; unstable `session/{fork,archive}`, `subagent_update`, `compaction_update`, `quota/{status,status_update}` when advertised; `[setup] require_any_binary = true` across preset CLIs |
| **`muse`** (`packages/acp/` preset or `packages/muse/`) | Peer plugin -> `muse` | Meta Muse Code local CLI (`https://dev.meta.ai/products/muse-code`): built-in `packages/acp/` preset when ACP-capable, otherwise standalone Rust `packages/muse/` driver speaking its native CLI stdio protocol (zero Node.js dependency) | Same `[contracts] agent_runtime = 1` + `[setup]` + unified `impromptu_models::wire` usage/quota mapping. Distinct from [`specs/meta-muse.md`](meta-muse.md), which specifies an outbound personal cloud connector to a self-hosted swarm rather than a local coding CLI runtime |
| **Downstream overlay & 3P out-of-process runtimes** | Peer plugins in external/overlay `[plugins].roots` -> runtime-declared presets | `[contracts] agent_runtime = 1` over `core::rpc` v1 (ACP v1 stdio or native CLI wire, in Rust via `impromptu_agents::wire` or any language via §2.4 JSON Schema) | Auto-join the **Agent Runtimes** Settings group, `Inbox` broker, loopback `impromptu` MCP/hook bridge, and shared `effective_bucket_key` quota governance (including shared enterprise capacity pools) with zero OSS-to-overlay imports and zero duplicate interaction brokers |

<!-- mdformat on -->
<!-- enableFinding(LINE_OVER_80) -->

## 8. Verification Invariants

1. **DAG & tier gates:** `tools/verify/doctor.sh --strict` verifies zero
   top-level
   contract or bundle directories, zero `reqwest` and zero non-dev
   `impromptu_telemetry` in `impromptu_models` and `impromptu_agents`, and zero
   L2/L3-to-L2/L3 implementation edges across OSS and downstream overlays.
2. **Contract & schema round-trip:** Hermetic `MockAgentRuntime` tests exercise
   `describe -> session_open (start/resume/attach/fork) -> turn_start ->
   interaction_reply -> turn_steer -> turn_interrupt -> session_revert ->
   scan_usage -> session_close`, fail-closed `runtime_config` rejection,
   crash/cancel `Inbox` cleanup, and Draft 2020-12 JSON Schema conformance.
3. **Non-clobbering & anti-recursion:** Integration tests verify zero writes to
   user/repo CLI dotfiles, `0600` session tempfile cleanup, single-gate MCP
   authorization, `SpawnLimits.max_depth` enforcement, and `Stop`-hook circuit
   breaking.
4. **Unified quota & dedup:** Deterministic matrix tests verify shared
   `key_fp8` bucket merging between native `imp` and external runtimes,
   strict isolation of OAuth subscription windows (`billed_usd = None`),
   `LiveTurn > HarnessTranscript > ProviderSyncApi` deduplication, and zero
   double-counting on `origin = "agent:<runtime>"` `turn.done` events.
