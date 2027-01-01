# Automations Protocol (`automations@1`)

Default-enabled, user-authored, Store-driven `Protocol` package for persistent
`Automation` rules (`when: Callable<WhenVerdict>`, `do: Callable`) and scheduled
`cron` / `cron_trigger` listeners (`specs/automations.md`,
`specs/agentic-calculus.md`). `packages/automations` lives strictly above
`core/` with zero sibling crate dependencies (`l2_sibling_dep_edges = 0`).

## 1. `bind` & `on` Semantics

-   **`bind` (trigger sources):** Reconciles enabled `automation` `Node`s from
    the `Store` across six `AutomationSource` kinds:
    -   `cron` — 5-field `CronExpr` timer with IANA timezone (`parse_iana_tz`).
    -   `store_event` — live `Store::subscribe_all` + bounded `events_since`
        catch-up (including in-band `store.emit` topics).
    -   `git_commit` and `webhook` — inbound signals via `cron/signal_ingest`
        with payloads strictly nested.
    -   `conversation` — compact, compaction-proof turn-context index injected
        by `packages/turn` and invoked mid-chat via `automation.run_now`.
    -   `manual` — explicit `automation.run_now` tool, command, or
        `imp automation run` invocation.
-   **`on(event)` (dispatch):** Evaluates deterministic pre-gates (`enabled`,
    `ignore_self_runs`, `origin_chain` bound, caller tool ceiling,
    `next_check_at_ms` backoff, `max_fires_per_hour`, `cooldown_s`, and
    `CallableDispatcher::can_dispatch_callable` readiness), claims fenced
    `lease:cron:*` dedup/slot leases, runs `when` and (when `fire == true`) `do`
    under a monotonically shrinking `CallContext` and shared `RunBudgetLedger`,
    and atomically commits an immutable `automation_run` `Node` linked by an
    `automation.run` `Edge`.

## 2. Preserved Store State, Commands & Compatibility

Existing Store schemas, tags, leases, events, and tool names stay unchanged so
existing Stores upgrade with zero data loss:

-   **Node kinds & ID prefixes:** `automation` (`automation:<tenant_id>:<id>`),
    `automation_run` (`automation_run:<automation_id>:<run_id>`), and legacy
    `cron_trigger` (`cron_trigger:<tenant_id>:<name>`).
-   **Edge kinds & tags:** `automation.run` edge; `automation:`, `source:*`,
    `status:*`, and `when:*` tags.
-   **Leases & events:** `lease:cron:*` slot/dedup leases; `cron.tick`,
    `cron._fire`, `cron.signal`, and `cron.automation_alert` events.
-   **Commands & tools:** In-process `CommandHandler` owns `automation.run_now`
    (singular `automation.*` prefix preserved for callers; omitted from
    `package.toml` `[slots.protocol].owns_commands` because `core::pkg` enforces
    `<namespace>.*` under `namespace = "automations"`). Chat tools are
    `automation.{create,list,get,update,pause,resume,delete,run_now}` and
    `cron_trigger_{upsert,pause,resume,delete,get,list}`.
-   **Configuration:** `plugin.toml` declares `name = "automations"` and retains
    `[[groups]] name = "cron"` so both `[plugins.automations]` and legacy
    `[plugins.cron]` toggles disable the runtime cleanly; `[[cron]]` entries
    continue to load unchanged.

## 3. Daemon Readiness & Lease Safety

Autonomous (non-manual) triggers check
`CallableDispatcher::can_dispatch_callable` on `when` and `do` before claiming
any `lease:cron:*` dedup or slot lease, and release held leases (returning
`GateReason::InvokerUnavailable`) if a non-manual phase still hits
`invoker_unavailable`. Model-less or fallback-only daemons (such as standalone
`imp agent` without a bound `AutomationHostContext`, or a host before model
binding completes) therefore never steal leases for `Agent` automations or
`Program` automations needing `agent.invoke` or unavailable host tools from a
live `Model`-capable host (`imp run --ui`).

## 4. Natural-Language Authoring, Scoping & Receipts

Because `automation.*` stays deferred behind `DEFAULT_DEFERRED_TOOL_PATTERNS`
when `codemode` is active, `packages/turn` injects a single-line standing hint
(`AUTOMATION_AUTHORING_HINT`) on owner/trusted, non-shared, untainted turns with
a resolvable `Store` whenever `automation.create` is registered, authorized,
and reachable (directly in `tool_specs` or via registered, authorized, visible
`tool_search` + `tool_execute`) — even when zero active `source:conversation`
rules exist. It renders once alongside any active-rule index inside the shared
`4096 B` cap, survives mid-turn compaction, clears a stale injected-only leading
system message when `base.prompt` is empty and a later turn omits the section,
and fails closed on shared or malformed `turn_store` turns, tainted turns,
missing/unresolvable `Store`, `remaining_depth == 0`, malformed `call_context`,
or disabled/disallowed `automation.create`.

-   **Intent:** When the user states an executable standing rule, habit, or
    recurring check (e.g. *"every time"*, *"whenever"*, *"don't forget"*,
    *"from now on"*, *"always"*, *"every morning"*, *"on commit"*), persist it
    via `automation.create` (`source.kind: "conversation"` for in-chat habits;
    `cron`/`git_commit`/`store_event`/`webhook` for background jobs) instead of
    only acknowledging it in chat. Use `automation.{list,update,pause,delete}`
    when the user asks to view, modify, pause, or stop a standing rule.
-   **Scoping:** Reserve Automations for executable habits and recurring checks
    (distinct from static architectural decisions or notes). Skip one-off
    in-thread reminders unless deferred with `guardrails.one_shot: true`.
    Default `source.kind: "conversation"` rules created inside a channel to the
    current channel (`source.channel = <current channel>`); use workspace-wide
    `source.channel = null` only when the user explicitly requests a
    global/everywhere rule.
-   **Explicit user receipt:** After calling
    `automation.{create,update,pause,delete}` from natural language, always tell
    the user explicitly that it was recorded in Automations, citing the
    automation ID and scope (e.g. `#channel` or `global`) and noting that it can
    be edited or deleted in chat or `/?view=automations`.
