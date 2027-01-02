---
title: Recursive Callables and Store-Backed Automations
status: active
summary: Symmetric Callable (Program or Agent) boundary, bounded agent.invoke, and push-based Store Automations.
updated: 2026-12-31
---

<!-- disableFinding(LINE_OVER_80) -->

# Recursive Callables and Store-Backed Automations

This specification defines Impromptu's two-primitive model for deterministic
agentic checks, symmetric `Program <-> Agent` composition, and persistent,
push-based automations stored in the Option B 6-primitive `Store`
([`store.md`](./store.md), [`service-topology.md`](./service-topology.md)) and
grounded in [`agentic-calculus.md`](./agentic-calculus.md) (`ScopeBudget`,
`INV-AC-09`, `INV-AC-11`, `OD-AC-02`, `OD-AC-05`).

**Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` are normative
(RFC 2119). `[Slice A]` marks contracts implemented in `packages/codemode` and
`packages/turn`; `[Slice B]` marks the Store persistence, daemon dispatch, Chat
tools, UI view, and CLI contracts to be implemented directly against this
document. All timestamps are UTC Unix epoch milliseconds (`i64`) unless a field
carries an explicit `_s` (seconds) suffix.

Pair with [`agentic-calculus.md`](./agentic-calculus.md),
[`store.md`](./store.md), [`packages.md`](./packages.md),
[`tool-access.md`](./tool-access.md),
[`concentric-trust-rings.md`](./concentric-trust-rings.md),
[`visual-style.md`](./visual-style.md), and [`workflows.md`](./workflows.md).

## 1. Two-Primitive Algebra

Everything reduces to two primitives over the existing `Store` (`Node`, `Edge`,
`Event`, `Table`, `Lease`, `Blob`), with zero new storage engines, zero
embedded workflow DSLs in `imp/`, and zero domain policy in `core/` or
`state/store/`:

1.  **`Callable = Program | Agent`** — an arbitrarily nestable unit of execution
    (`Program -> Agent -> Program -> Agent ...`) governed by one uniform,
    monotonically shrinking typed envelope (`CallContext`).
2.  **`Automation` (`Store Node`, `kind: "automation"`)** — a persistent rule
    `{ id, title, enabled, source, when: Callable<WhenVerdict>, do: Callable,
    guardrails }` whose `when` predicate and `do` action are both `Callable`s,
    and whose every evaluation writes an immutable `automation_run` `Node`
    linked by a typed `Edge`.

## 2. Primitive 1: `Callable = Program | Agent` `[Slice A]`

### 2.1 Variants and Uniform Envelope

`Callable` is a tagged union (`kind: "program" | "agent"`) with
`deny_unknown_fields` on both variants (`packages/codemode/src/callable.rs`):

<!-- mdformat off -->

| Type | Field | Type | Default / Bounds | Semantics |
|---|---|---|---|---|
| `ProgramSpec` | `code` | `string` | Required, non-empty, `<= max_code_bytes` | Sandboxed JS (`boa_engine`); supports final expression, top-level `return`, and top-level `await`. |
| `ProgramSpec` | `max_calls` | `u32?` | `None` (`1..=100`, tightened to config) | Shared cap on `call(...)` and `agent.invoke(...)` calls in this hop. |
| `AgentInvokeSpec` | `prompt` | `string` | Required, non-empty after trim | Task instruction for the invoked agent turn. |
| `AgentInvokeSpec` | `model` | `string?` | `None` (non-empty if set) | Optional model identifier hint for the host `AgentInvoker`. |
| `AgentInvokeSpec` | `effort` | `ReasoningEffort?` | `None` | Reuses `impromptu_core::agent::ReasoningEffort`. |
| Shared | `input` | `JSON?` | `None` | Structured input (`input` read-only global in `Program`; `null` when omitted). |
| Shared | `output_schema` | `JSON?` | `None` (`<= 12_288` B, depth `<= 16`) | Bounded JSON Schema subset (§2.4); validated before dispatch and against output. |
| Shared | `allowed_tools` | `BTreeSet<string>` | `[]` (empty, default-deny) | Explicit tool allowlist; omitting grants zero tools (never silently inherits writes). |
| Shared | `timeout_s` | `u64?` | `None` (`1..=3600`) | Optional tighter wall-clock timeout in seconds; clamped to parent `timeout_s`. |
| Shared | `budget` | `ScopeBudget?` | `None` | Optional tighter `impromptu_core::protocol::ScopeBudget` slice (§2.3). |

<!-- mdformat on -->

Every hop executes inside a host-authoritative `CallContext` (never accepted
from model-writable tool arguments):

<!-- mdformat off -->

| Field | Type | Bounds | Propagation on Nested Hop (`derive_child`) |
|---|---|---|---|
| `remaining_depth` | `u32` | `0..=16` (default root `2`, `OD-AC-05`) | `0` fails closed with `DepthLimitExceeded`; else `parent - 1`. |
| `trace_id` | `string` | `1..=128` B, trimmed, no whitespace/control | Copied unchanged. |
| `parent_run_id` | `string?` | Same ID grammar when `Some` | Set to `Some(parent_hop_run_id)`. |
| `origin_automation_id` | `string?` | Same ID grammar when `Some` | Copied unchanged; children `MUST NOT` clear or overwrite it. |
| `allowed_tools` | `BTreeSet<string>` | Each `1..=128` B, no `"*"`, no whitespace/control | `requested \ parent != {}` fails closed with `CapabilityEscalation`; else `parent ∩ requested`. |
| `timeout_s` | `u64` | `1..=3600` (default `60`) | `min(parent.timeout_s, requested.unwrap_or(parent.timeout_s))`; runtime duration also clamped to remaining wall-clock deadline and `budget.deadline_ms`. |
| `budget` | `ScopeBudget?` | `ScopeBudget::validate()` (`i64 >= 0`) | Linearly split and settled per §2.3 (`INV-AC-11`). |

<!-- mdformat on -->

### 2.2 Symmetric Invocation

-   **`Program -> Agent` (`await agent.invoke(...)`):** When a `codemode`
    sandbox runs with an attached `CallContext` and `AgentInvoker`, it exposes a
    frozen, non-writable, non-configurable `agent` global with
    `agent.invoke({ prompt, input, output_schema, allowed_tools, timeout_s,
    budget, model, effort })` returning a `Promise` that resolves to the
    schema-validated JSON output, plus a shallow read-only `input` global
    binding (multi-statement top-level `await` scripts require an explicit
    `return`; otherwise they resolve to `null`). Plain
    `run_tool_execute` without a `CallContext` keeps only `search` and `call`
    (`typeof agent === "undefined"`).
    -   `call("agent.invoke", ...)` is rejected with `RecursiveCall` (alongside
        `tool_execute` and `tool_search`) so scripts cannot bypass the
        `agent.invoke` boundary.
    -   Inside a scoped `Program`, `call(name, args)` rejects any `name` outside
        `CallContext.allowed_tools` with `Forbidden`, and `search(...)` filters
        the returned catalog to `CallContext.allowed_tools`.
    -   Promise microtasks execute on a `BoundedJobExecutor` (FIFO `PromiseJob`
        only; zero timer/async jobs) capped at `max_loop_iterations` and
        checking `deadline` and `CancellationToken` on every job. Infinite
        microtask loops fail with `LoopLimitExceeded`; unsettled returned
        promises fail with `ScriptError`.
-   **`Agent -> Program` (tool / dispatcher):** An agent invokes a nested
    `Program` (or nested `Agent`) through `CallableExecutor::execute_child`, or
    through the standard `impromptu_core::Func` tools returned by
    `CallableExecutor::program_tool_func` (default `callable.run_program`,
    `DoorClass::TwoWay`) and `CallableExecutor::agent_invoke_tool_func`
    (`agent.invoke`, `DoorClass::TwoWay`). Both read a `TrustedCallEnvelope
    { run_id, context }` exclusively from `Context::trusted()["call_context"]`
    and fail closed with `Forbidden` if absent or `InvalidArguments` if
    malformed.
-   **Out-of-process `core::rpc` propagation:** `packages/turn` forwards
    `"call_context"`
    out-of-band via `FORWARDED_TRUSTED_KEYS` (never inside model-writable
    `args`). In `impromptu-codemode`, `PeerAgentInvoker` pre-checks
    `derive_child` locally (failing fast at depth `0` without an RPC) and sends
    only `AgentInvokeSpec` to the host `agent.invoke` tool over `tools/call`;
    the host re-derives the child context from its own `trusted["call_context"]`
    (zero double depth decrement, zero client-spoofable envelope). Both
    `CallableExecutor` (`packages/codemode`) and `CronRuntime`
    (`packages/automations`) maintain a shared mutable per-`(trace_id, run_id)`
    `RunBudgetLedger` so sequential or concurrent sibling `agent.invoke` and
    `callable.run_program` calls carrying the same immutable
    `trusted["call_context"]` snapshot reserve and settle linearly without
    double-spending (alongside `sandbox.rs`'s local sibling tracking).
    Out-of-process `PeerAgentInvoker` errors carry no `observed_usage`, so
    failed out-of-process calls
    conservatively hold their reserved slice on the plugin side.
-   **Non-reentrancy invariant:** `packages/turn`'s
    `ContextToolBridge::plugin_gate` holds a per-plugin mutex for the duration
    of an active out-of-process `tool_execute` call. A child `Agent` invoked
    from inside an out-of-process `tool_execute` that runs a nested `Program`
    `MUST` dispatch via
    `CallableExecutor` / `program_tool_func` or a fresh subagent
    `TurnRuntimeBridge` instance — never by re-entering the same parent
    `plugin_gate("codemode")`.

### 2.3 Fail-Closed Safety, Capabilities, and Linear Budget (`INV-AC-11`)

1.  **Depth:** `derive_child` checks `remaining_depth == 0` (and
    `budget.max_depth < 1` when `budget` is `Some`) and returns
    `DepthLimitExceeded` without calling the invoker.
2.  **Capabilities:** At the host ceiling boundary,
    `CallContext::intersect_tools(ceiling)` computes `allowed_tools ∩ ceiling`
    ($C \cap E_{\text{parent}}$). On every hop, `narrow_allowed_tools` rejects
    `"*"` and any tool in `requested \ parent` with `CapabilityEscalation`
    (reporting sorted `denied_tools`) rather than silently dropping requested
    capabilities; the effective child set is `parent ∩ requested`.
3.  **Linear `ScopeBudget`:**
    -   `Agent` hop: calls `ScopeBudget::try_split`, consuming `1` `agents` slot
        plus `child.agents`, requiring `child.max_depth <= min(parent.max_depth
        - 1, child_depth)` and `child.deadline_ms <= parent.deadline_ms`.
    -   `Program` hop: debits `1` `steps` slot via `ScopeBudget::try_debit` (0
        `agents` slots consumed) and reserves the child's additive slice with
        checked subtraction, tightening `max_depth` and `deadline_ms`.
    -   When `parent.budget` is `None` and `spec.budget` is `Some(b)`, the child
        tightens to `b` (requiring `b.max_depth <= child_depth`). A child can
        never widen `Some` to `None`.
    -   Settlement: on completion, `BudgetUsage { tokens, cost_micros, steps,
        agents, repairs }` is debited from the child reservation (overrun fails
        with `BudgetExceeded`) and unspent capacity is returned to the parent
        remainder with checked addition, keeping the spawned `1` agent (or `1`
        program step) debited. On errors with unknown usage (such as `Timeout`
        or `Cancelled`), the reserved slice remains conservatively un-reclaimed.
4.  **Timeout & cancellation:** Every hop creates a child `CancellationToken`
    cancelled immediately on timeout, parent cancellation, or drop.
    `Callable::Program` uses `CallContext.timeout_s` (so an automation program
    may wait on a `> 10 s` `agent.invoke`), while standalone `tool_execute`
    keeps `CodeModeConfig.timeout_ms` (further tightened to `ctx.timeout_s` when
    scoped).
5.  **Uncatchable JS errors:** `DepthLimitExceeded`, `CapabilityEscalation`,
    `BudgetExceeded`, `Timeout`, and `Cancelled` (alongside existing sandbox
    limit errors) raise `RuntimeLimit` and latch a fatal error that JS
    `try/catch` `MUST NOT` swallow. `InvalidSchema` and `SchemaValidationFailed`
    are structured catchable errors (carrying `.code` and `.message`) that fail
    the hop deterministically when uncaught.

### 2.4 Bounded `output_schema` Subset (`OD-AC-02`)

`output_schema` validation reuses
`impromptu_core::rpc::{validate_schema_definition, validate_json_schema}` with
zero new crate dependencies and zero regex-DoS:

-   Maximum serialized size `12_288` bytes; maximum nesting depth `16`.
-   Allowed validation keywords: `type` (non-empty when array), `enum`
    (non-empty array), `const`, `items`, `prefixItems`, `minItems`, `maxItems`,
    `properties`, `required`, `additionalProperties`, `$defs`, `definitions`,
    `$ref` (local `#` pointers only), `anyOf`, `oneOf`, `allOf`, `minimum`,
    `maximum`, `exclusiveMinimum`, `exclusiveMaximum`.
-   Allowed annotation keywords: `title`, `description`, `default`, `examples`,
    `$schema`, `$id`, `$comment`.
-   Any other keyword (e.g., `pattern`, `format`, `minLength`, `maxLength`,
    `not`, `if`/`then`/`else`) or malformed keyword shape fails closed with
    `InvalidSchema` **before** invoking the agent or spending budget.
-   Non-JSON raw agent text (`AgentInvokeOutput::from_json_text`) and values
    failing `validate_json_schema` fail closed with `SchemaValidationFailed`.

### 2.5 `CallResult`, `CallStatus`, and `CallErrorCode`

All kinds, statuses, decisions, and error codes are closed enums (never loose
strings):

-   `CallableKind`: `program | agent`
-   `CallStatus`: `succeeded | failed | timed_out | cancelled | skipped`
-   `CallErrorCode`: `invalid_arguments | depth_limit_exceeded |
    capability_escalation | budget_exceeded | invalid_schema |
    schema_validation_failed | forbidden | timeout | cancelled |
    invoker_unavailable | execution_failed`
-   `CallResult`: `{ run_id, parent_run_id, trace_id, origin_automation_id,
    kind, status, output, evidence_blobs, duration_ms, usage, remaining_budget,
    children: CallTraceEntry[] }`
-   `CallTraceEntry`: `{ run_id, parent_run_id, trace_id, origin_automation_id,
    kind, remaining_depth, status, duration_ms, error_code?, children }`

## 3. Primitive 2: `Automation` and `automation_run` Store Nodes

Both `NodeKind`s and the linking `EdgeKind` satisfy `GRAPH_KIND_PATTERN`
([`store.md`](./store.md) §1) and register as `TypedNode` / `EdgeSchema` schemas
on `GraphSchemaRegistry` in `[Slice B]`.

### 3.1 `Automation` (`NodeKind = "automation"`) `[Slice B]`

-   **Node ID:** `automation:<tenant_id>:<id>` (default tenant `"default"`).
-   **Projected tags:** `automation`, `tenant:<tenant_id>`,
    `source:<source_kind>`, `status:enabled | status:paused | status:deleted`
    (plus `one_shot` when `guardrails.one_shot == true`).
-   **Body (`deny_unknown_fields`):**
    -   `id: string` (`1..=128` B, `[A-Za-z0-9_.:-]`)
    -   `title: string` (non-empty, `<= 160` chars)
    -   `enabled: bool`
    -   `source: AutomationSource` (§3.2)
    -   `when: Callable` — `MUST` return a valid `WhenVerdict` (§3.3)
    -   `do: Callable` — any nested `Program` or `Agent`
    -   `guardrails: Guardrails` (§3.4)
    -   `allowed_tools: BTreeSet<string>` — root capability ceiling for this
        rule (intersected with host/principal ceiling at dispatch)
    -   `timeout_s: u64` (`1..=3600`, default `60`)
    -   `budget: ScopeBudget?` — optional per-run linear budget
    -   `next_check_at_ms: i64?` — daemon-managed adaptive backoff timestamp
        written when `when` returns `next_check_after_s`
    -   `consecutive_failures: u32` (default `0`)
    -   `created_at_ms: i64`, `updated_at_ms: i64`

### 3.2 `AutomationSource` `[Slice B]`

Tagged union (`kind`):

<!-- mdformat off -->

| Variant | Fields | Wake Mechanism |
|---|---|---|
| `cron` | `expr: string`, `tz?: string` (IANA, default `UTC`) | 5-field `CronExpr` timer in `packages/automations` (reuses `parse_iana_tz` + slot `Lease`). |
| `git_commit` | `repo: string`, `branch?: string`, `path_glob?: string` | Git post-commit hook or `packages/github` push event ingested into Store. |
| `store_event` | `event_kind: string`, `channel?: string`, `topic?: string` | Live Store SSE / `store/watch` subscription (includes in-band `store.emit` topics; `event_kind` avoids colliding with the `kind` tag). |
| `webhook` | `provider: string`, `event?: string` | Authenticated inbound webhook routed through `cron/signal_ingest` (payload nested, never flattened). |
| `conversation` | `hint?: string` (non-empty, `<= 240` chars), `channel?: string` (non-empty) | In-conversation agentic trigger (`[Slice D]`). Never cron-polled or event-dispatched by the daemon; `packages/turn` injects a compact, bounded, sanitized 1-line-per-rule index of active (`source:conversation` + `status:enabled`) rules into owner/trusted turn context (filtered by `channel` when set, omitted when empty, preserved across compaction), and the live chat agent invokes `automation.run_now(id, event)` mid-turn (or a user runs it via UI/CLI **Run now**). |
| `manual` | *(none)* | Explicit `automation.run_now` from Chat, UI, or CLI only. |

<!-- mdformat on -->

### 3.3 `WhenVerdict` `[Slice A]`

```json
{
  "fire": false,
  "reason": "Build is still processing; no state change.",
  "args": { "build_id": "42" },
  "next_check_after_s": 300
}
```

-   `fire: bool` (required).
-   `reason: string` (required, non-empty after trim).
-   `args: object?` (optional JSON object forwarded to `do` when `fire == true`).
-   `next_check_after_s: u64?` (optional adaptive backoff on `fire: false`;
    `1..=2_592_000` seconds, i.e., up to 30 days; ignored when `fire == true`).
-   Unknown fields are rejected (`additionalProperties: false`).
-   `CallableExecutor::execute_when_do` `[Slice A]` enforces `WhenVerdict`
    against `when_verdict_schema()` (in addition to any custom
    `when.output_schema`). When `fire == false`, `do` `MUST NOT` be invoked.
    When `fire == true`, `do` receives `{ "event": <payload>, "reason":
    <verdict.reason>, "args": <verdict.args ?? {}> }` (plus `"input":
    <do.input>` when `do.input` is `Some`), with `origin_automation_id` pinned
    to `Some(automation_id)` and `when`'s observed `usage` debited from the root
    `budget` (when `when` is an `Agent` without an explicit `output_schema`,
    `when_verdict_schema()` is supplied automatically). Both `when` and `do` run
    via `execute` (not `execute_child`), so `when` debits only its reported
    `when_result.usage` (no extra `1` agent/step slot) and, when `budget` is
    `None`, each phase receives a fresh `context.timeout_s` (up to
    `2 × timeout_s` total; `budget.deadline_ms` caps both phases together when
    present).

### 3.4 `Guardrails`

<!-- mdformat off -->

| Field | Type | Default | Semantics |
|---|---|---|---|
| `ignore_self_runs` | `bool` | `true` | Skip both `when` and `do` (`skipped_self_run`, 0 tokens) when incoming `event_origin_automation_id == automation.id`. |
| `one_shot` | `bool` | `false` | Auto-disable (`enabled = false`, `status:paused`) via CAS after the first run where `when` fires and `do` finishes `succeeded`. Failed/skipped runs stay armed. |
| `cooldown_s` | `u64` | `0` | Minimum seconds between consecutive `do` fires for this automation. |
| `max_fires_per_hour` | `u32` | `60` | Sliding 1-hour cap on `do` fires (`0` disables firing). |
| `max_depth` | `u32` | `2` (`0..=16`) | Initial `CallContext.remaining_depth` for `when` and `do`. |
| `dedup_key` | `string?` | `None` | Optional template/field path (e.g., commit SHA) enforced via Store `op_dedupe` / `Lease` so duplicate deliveries run at most once. |
| `max_consecutive_failures` | `u32` | `3` | Circuit breaker (`INV-AC-09` / `RT-05`): auto-pauses the rule and emits a durable alert event after N consecutive failed runs. |

<!-- mdformat on -->

### 3.5 `AutomationRun` (`NodeKind = "automation_run"`) and `Edge` `[Slice B]`

-   **Node ID:** `automation_run:<automation_id>:<run_id>`.
-   **Edge:** `EdgeKind = "automation.run"`, `from_kinds = {"automation"}`,
    `to_kinds = {"automation_run"}`, written atomically with the run `Node` in
    one `store/commit` batch.
-   **Projected tags:** `automation_run`, `automation:<id>` (hashed to
    `automation:sha256:<hex48>` when exceeding `MAX_TAG_LEN = 128`, prefixed
    with `sha256:`, or failing `normalize_tag`; `automation.run` edges and
    `body.automation_id` stay exact),
    `when:fired | when:skipped | when:skipped_self_run`,
    `status:succeeded | status:failed | status:timed_out | status:cancelled |
    status:skipped`.
-   **Body:** records **both** `when` and `do` so skipped triggers are
    auditable:
    -   `run_id`, `automation_id`, `trace_id`, `source_kind`, `trigger_payload`,
        `dedup_key?`, `started_at_ms`, `finished_at_ms`, `duration_ms`
    -   `when_decision: "fired" | "skipped" | "skipped_self_run"`
    -   `when_verdict: WhenVerdict?` (includes `fire`, `reason`, `args`,
        `next_check_after_s`)
    -   `when_result: CallResult?`, `when_error: CallError?`
    -   `do_status: CallStatus`, `do_output: JSON?`, `do_error: CallError?`
    -   `evidence_blobs: string[]` (content-addressed Store `Blob` handles)
    -   `usage: BudgetUsage`
    -   `children: CallTraceEntry[]` (nested child call trace across `when` and
        `do`)
    -   `disabled_after_run: bool` (`true` when `one_shot` or circuit breaker
        auto-paused the rule)

## 4. Push-Based Dispatch & Four Agentic-Trigger Modes

**Agents never poll or check for triggers.** The deterministic automation daemon
in `packages/automations` `[Slice B]` owns every timer, subscription, lease, and
wakeup; idle agents stay asleep at `0` tokens:

1.  **Ingest:** `packages/automations` holds (a) active `cron` timers (reconciled from
    `automation` `Node`s), (b) a live Store SSE / `store/watch` subscription
    for `store_event` and `git_commit` events (with bounded cursor catch-up on
    reconnect), and (c) `cron/signal_ingest` for authenticated `webhook` and git
    hook pushes.
2.  **Pre-gate (0 LLM tokens):** Check `enabled`, `ignore_self_runs` (against
    `origin_automation_id` stamped on every event/node emitted during a run),
    `next_check_at_ms`, `dedup_key`, `cooldown_s`, and `max_fires_per_hour`.
    Acquire a fenced Store slot `Lease` so multi-replica daemons execute each
    event once.
3.  **Evaluate `when`:** Run `when` under a fresh `CallContext` with
    `origin_automation_id = Some(automation.id)` and
    `remaining_depth = guardrails.max_depth`. For `fire: false`, persist the
    `automation_run` `Node` (and update `next_check_at_ms = now_ms +
    next_check_after_s * 1000` when returned) and stop.
4.  **Push / wake `do`:** Only when `fire: true`, invoke `do` directly (running
    the nested `Program` or spawning a scoped `agent.invoke` turn, or emitting a
    targeted wakeup event into an agent's inbox/channel). Persist the completed
    `automation_run` `Node` + `automation.run` `Edge`, and if `one_shot` and
    `do` succeeded, atomically CAS `enabled = false` (`status:paused`).

### 4.1 Four Agentic-Trigger Modes

<!-- mdformat off -->

| Mode | Source | `when` Shape | Polling? |
|---|---|---|---|
| **1. Event-driven push** | `store_event`, `git_commit`, `webhook` | Stateless, read-only `Agent` (typically `allowed_tools: []`) classifying each pushed event into `WhenVerdict`. | **None.** Daemon pushes on arrival. |
| **2. External / world-state check** | `cron` (daemon-scheduled tick) | Optional zero-token deterministic pre-filter `Program` (e.g., ETag/hash/status diff) that returns `{ fire: false, reason, next_check_after_s }` immediately or calls `await agent.invoke(...)` only when state changed. Pair with `next_check_after_s` for adaptive backoff and `guardrails.one_shot: true` for auto-disabling one-shot watches. | **Daemon timer only.** Zero long-lived polling agent. |
| **3. In-band agent-emitted event** | `store_event(topic)` | Any active agent calls `store.emit(topic, payload)` (`CommitOp::EmitEvent`, carrying its `origin_automation_id` when inside a run); the daemon receives it over SSE and evaluates subscribed automations. | **None.** Transactional-outbox push. |
| **4. In-conversation trigger** `[Slice D]` | `conversation` (`hint?`, `channel?`) | Any `Program` or `Agent` `when` predicate evaluated when a live chat agent matches the compact turn-context index and calls `automation.run_now(id, event)` mid-turn. | **None.** One bounded Store query per turn start (never cron-polled). |

<!-- mdformat on -->

Cross-automation chains (`A -> B -> A`) are bounded by `max_fires_per_hour`,
`cooldown_s`, and `dedup_key` (and `[Slice B]` `SHOULD` also propagate a
bounded `origin_chain` or hop counter on emitted events when chaining multiple
automations).

## 5. Chat, UI, and CLI CRUD Contract `[Slice B]`

Chat, the Automations UI view, and the CLI all read and mutate the exact same
`automation` and `automation_run` Store `Node`s with CAS `expected_version`
(`Precondition::NodeVersion`).

### 5.1 Chat Tools (`automation.*`)

<!-- mdformat off -->

| Tool | `DoorClass` | Key Inputs | Return |
|---|---|---|---|
| `automation.create` | `two_way` | `title`, `source`, `when`, `do`, `guardrails?`, `allowed_tools?`, `timeout_s?`, `budget?`, `enabled?` (default `true`), `id?` | `{ automation, version }` |
| `automation.list` | `read` | `status?` (`enabled\|paused\|all`), `source_kind?`, `query?`, `limit?` (default `50`, max `200`), `cursor?` | `{ items, next_cursor? }` |
| `automation.get` | `read` | `id`, `include_runs?` (default `false`), `runs_limit?` (default `20`) | `{ automation, version, runs? }` |
| `automation.update` | `two_way` | `id`, `expected_version?`, partial patch of `title`, `source`, `when`, `do`, `guardrails`, `allowed_tools`, `timeout_s`, `budget`, `enabled` | `{ automation, version }` (`409` on CAS mismatch) |
| `automation.pause` | `two_way` | `id`, `expected_version?` | `{ automation, version }` (idempotent) |
| `automation.resume` | `two_way` | `id`, `expected_version?` | `{ automation, version }` (clears `consecutive_failures` and `next_check_at_ms`) |
| `automation.delete` | `one_way` | `id`, `expected_version?` | `{ id, deleted: true }` (tombstones rule; retains historical `automation_run` audit nodes) |
| `automation.run_now` | `two_way` | `id`, `event?` (default `{}`), `skip_when?` (default `false`) | `{ run: AutomationRun }` (respects `allowed_tools`, `max_depth`, `timeout_s`, `budget`, `ignore_self_runs`, `max_consecutive_failures`, and `one_shot`; when invoked from a live agent turn on a `conversation` rule, records `source_kind: "conversation"` and also enforces `enabled`, `next_check_at_ms`, `cooldown_s`, `max_fires_per_hour`, and `dedup_key`, while UI/CLI **Run now** preserves manual override with `source_kind: "manual"`) |

<!-- mdformat on -->

Every `create`/`update` `MUST` validate `source` (including `CronExpr` and IANA
`tz`), `when` and `do` `Callable` specs (including `output_schema`), and
`when.allowed_tools ⊆ automation.allowed_tools` and
`do.allowed_tools ⊆ automation.allowed_tools` (and `automation.allowed_tools`
`MUST NOT` exceed the creating/updating caller's authorized tool ceiling).

**Natural-language authoring hint, scoping, and receipts:** `automation.*`
remains deferred in `DEFAULT_DEFERRED_TOOL_PATTERNS` when `codemode` is active.
So users never need to say "automation", `packages/turn` injects a compact
single-line `AUTOMATION_AUTHORING_HINT` (even when zero active
`source:conversation` rules exist) on owner/trusted, non-shared, untainted turns
with a resolvable `Store` when `automation.create` is registered, authorized by
the active `TurnToolAuthorizer` (and `call_context.allowed_tools` when present),
and reachable directly in `tool_specs` or via registered, authorized, visible
`tool_search` + `tool_execute` (also permitted by `call_context.allowed_tools`
when nested). When `>= 1` active `source:conversation` rules match (and
`automation.run_now` is permitted), the hint and rule index render together once
inside the shared `4096` B ceiling, survive mid-turn compaction, and clear a
stale injected-only leading `system` message when `base.prompt` is empty and a
later turn omits the section. The hint `MUST` fail closed (omitted) on shared or
malformed `turn_store` turns, tainted turns, unavailable/unresolvable `Store`s,
`remaining_depth == 0`, malformed `call_context`, disabled `automations` plugin,
or disallowed/unreachable `automation.create`.

-   **Intent:** Persist user-stated executable standing rules, habits, or
    recurring checks (e.g. *"every time"*, *"whenever"*, *"don't forget"*,
    *"from now on"*, *"always"*, *"every morning"*, *"on commit"*) via
    `automation.create` (`source.kind: "conversation"` for in-chat habits;
    `cron`/`git_commit`/`store_event`/`webhook` for background jobs) rather than
    only acknowledging in chat; use `automation.{list,update,pause,delete}` to
    view, modify, pause, or stop standing rules.
-   **Scoping:** Reserve Automations for executable habits and recurring checks
    (distinct from static architectural decisions/notes). Skip one-off in-thread
    reminders unless deferred (`guardrails.one_shot: true`). Default
    `source.kind: "conversation"` rules created inside a channel to
    `source.channel = <current channel>`, and use workspace-wide
    `source.channel = null` only when the user explicitly states a
    global/everywhere rule.
-   **Explicit user receipt:** Whenever calling
    `automation.{create,update,pause,delete}` from natural language, the agent
    `MUST` explicitly tell the user it was recorded in Automations, citing the
    automation ID and scope (e.g. `#channel` or `global`) and noting it can be
    edited or deleted in chat or `/?view=automations`.

### 5.2 Automations UI View

-   Mounted as a plugin-owned `[[ui.pages]]` view subscribed to live Store SSE
    for `automation` and `automation_run` `Node`s (zero cross-plugin TS imports,
    zero polling).
-   High-density list rows (`<= 40px` desktop single line, `<= 56px` mobile
    `<= 2` lines, `>= 44x44px` coarse hit targets per
    [`visual-style.md`](./visual-style.md)): title, source badge, status
    toggle, last `when`/`do` outcome, and inline **Run Now / Pause / Edit /
    Delete** actions.
-   `0 ms` optimistic toggle for `pause`/`resume` with rollback + error toast on
    failure/`409`; gate `delete` behind `<imp-confirm-gate>` (`one_way`).
-   On-demand detail drawer showing the rule editor (`source`, `when`, `do`,
    `guardrails` including `one_shot` and `next_check_at_ms`) and run history
    (both `fired` and `skipped` `when` verdicts with `reason`, `do` status,
    structured `output`, `evidence_blobs`, `duration_ms`, `usage`, and nested
    `CallTraceEntry` tree).
-   Chat `automation.create` / `automation.update` responses render a compact
    inline card with **Run Now · Pause · Edit · Delete** bound to the same
    Store `Node`.

### 5.3 CLI

```text
imp automation create --file <rule.json>
imp automation list [--status enabled|paused|all] [--source cron|git_commit|store_event|webhook|conversation|manual] [--json]
imp automation get <id> [--runs <n>] [--json]
imp automation update <id> --file <patch.json> [--expected-version <v>]
imp automation pause <id>
imp automation resume <id>
imp automation delete <id> [--yes]
imp automation run <id> [--event <json>] [--skip-when] [--json]
```

## 6. Package Boundaries & Rollout Slices

Per [`packages.md`](./packages.md) and `tools/verify/arch_ratchet.toml`
(`oss_l2_sibling_dep_edges = 0`, `oss_plugin_edges_to_turn = 0`),
`packages/codemode`, `packages/turn`, and `packages/automations` each depend strictly
on `impromptu_core` in `[dependencies]`:

-   **Slice A (this spec's initial landing):** `packages/codemode/src/callable.rs`
    (canonical `Callable`, `CallContext`, `WhenVerdict`, `CallResult`,
    `AgentInvoker`, `CallableExecutor`, `execute_when_do`,
    `program_tool_func`, `agent_invoke_tool_func`), `PeerAgentInvoker` in
    `packages/codemode/src/bridge.rs`, `await agent.invoke(...)` +
    `BoundedJobExecutor` in `packages/codemode/src/sandbox.rs`, and
    `"call_context"` forwarding in `packages/turn`'s `FORWARDED_TRUSTED_KEYS`.
    Zero `core/` or `imp/` edits and zero new sibling crate edges.
-   **Slice B:** Store `automation` / `automation_run` `TypedNode`s and
    `automation.run` `EdgeSchema`, push-based daemon dispatch in `packages/automations`
    (invoking `Callable`s over `core::rpc` or composed in `imp/`, keeping
    `oss_l2_sibling_dep_edges = 0`; any shared Rust-type lift into
    `core::protocol` or CLI wiring in `imp/` takes explicit protected-root
    approval), `automation.*` Chat tools, Automations UI view, and
    `imp automation` CLI.
-   **Slice D:** `AutomationSource::Conversation` (`hint?`, `channel?`) in
    `packages/automations` and `packages/automations/ui`, plus automatic compact, bounded
    (`<= 24` rules, `<= 4096` B, scan `<= 256`), sanitized, compaction-proof
    turn-context injection in `packages/turn` reading `automation` `Node`s
    directly via `impromptu_core::state` (`StoreBackend` / `TurnStoreResolver` /
    `PluginStoreHost` / `AttachedBackend`) with zero `core/` or `imp/` edits and
    zero new normal sibling crate edges.
-   **Slice E:** Promoted `packages/automations` (`impromptu_automations`,
    `pkg-automations`) as a first-class v2 `Protocol` package (`package.toml`,
    `protocol/PROTOCOL.md`, `ui/plugin.toml`,
    `state/schemas/{automation,automation_run}.schema.json`, providing
    `protocol:automations@1`, `schema:automations.automation@1`, and
    `schema:automations.run@1`) with `cron` preserved as one `AutomationSource`
    alongside `store_event`, `git_commit`, `webhook`, `conversation`, and
    `manual`, plus pre-lease `CallableDispatcher::can_dispatch_callable` gating
    so model-less or fallback-only daemons never steal `lease:cron:*` from a
    live `Model`-capable host.
