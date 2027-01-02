# `impromptu_automations` (`packages/automations/`)

Self-contained first-class v2 `Protocol` package (`package.toml`,
`protocol/PROTOCOL.md`, `ui/plugin.toml`, `state/schemas/`) and runtime plugin
(`plugin.toml` + `impromptu-cron` `core::rpc` binary) for Store-backed
automations and periodic/cron triggers in `impromptu`.

## Capability

`packages/automations/plugin.toml` declares `cmd = ["impromptu-cron"]`,
`handshake =
true`, and blocking callbacks on `turn.start` and `cron._fire` with
`include_state = true`.

`impromptu-cron` reads `[[cron]]` entries (`name`, `every_secs`, `cron`,
`prompt`, `cmd`, `max_ticks`, `filter`, `dedup_key`, `digest_window_ms`,
`max_digest_items`, `max_digest_bytes`, `signal_only`, `presence_aware`,
`urgent`, `idle_backoff_multiplier`, `max_idle_backoff_secs`,
`stale_presence_ms`, `auto_title`, `emit_to_store`) from `IMP_CONFIG_PATH`
(or `--config <path>`) via `impromptu_core::pkg::runtime`:

-   Background tasks drive `every_secs` intervals and 5-field `cron`
    expressions (`src/schedule.rs`), running `bash -c <cmd>` inside an isolated
    process group (`run_command_pgid` in `src/runner.rs`).
-   Deterministic pre-filters (`src/filter.rs`) drop non-matching outputs or
    inbound `cron.signal` events before buffering or waking an LLM turn.
-   `dedup_key` + `digest_window_ms` (`src/digest.rs`) coalesce matching signals
    and flush one bounded `cron._fire` -> `cron.tick` digest turn per window.
-   Presence-aware backoff (`presence_aware = true`, `urgent = false`) scales
    idle intervals exponentially on absent/stale `cron.signal`
    `kind = "presence"` state and resets immediately when active presence
    returns (`urgent = true` jobs never back off).
-   Cheap auto-titling (`generate_cheap_title`, `auto_title`, and
    `auto_title = true`) generates bounded titles without overwriting manual
    non-empty titles.
-   Store-backed runtime trigger nodes (`src/trigger.rs`,
    `kind = "cron_trigger"`, `id = "cron_trigger:<tenant_id>:<name>"`) and
    per-tenant `Source` listeners (`schedule`, `webhook`, `queue`,
    `websocket`, `mail`, `cdc`, `signal`, `quota_reset`) persisted in
    `impromptu_core::state` (`Store` backend)
    and reconciled live via `Store::subscribe_all` + `Notify` (`src/runner.rs`)
    so schedule, filter, digest, and pause/resume updates take effect without
    restarting `impromptu-cron`.
-   Out-of-process RPC methods (`cron/trigger_upsert`, `cron/trigger_pause`,
    `cron/trigger_resume`, `cron/trigger_delete`, `cron/trigger_get`,
    `cron/trigger_list`, `cron/signal_ingest`) and matching `[[tools]]`
    (`cron_trigger_upsert`, `cron_trigger_pause`, `cron_trigger_resume`,
    `cron_trigger_delete`, `cron_trigger_get`, `cron_trigger_list`) scoped per
    `(tenant_id, name)` across `DigestBuffer`, tick counters, and signal
    routing.
-   Store-backed `Automation` and `AutomationRun` persistence
    (`src/automation/`, `specs/automations.md`): `TypedNode`s `automation`
    (`automation:<tenant_id>:<id>`) and `automation_run`
    (`automation_run:<automation_id>:<run_id>`) linked atomically by the
    `automation.run` `EdgeSchema` (`register_automation_graph_schemas`),
    push-based daemon dispatch across `cron`, `store_event` (live
    `Store::subscribe_all` + bounded `events_since` catch-up, including in-band
    `store.emit` topics), `git_commit`, `webhook` (via `cron/signal_ingest`,
    payload strictly nested), `conversation` (in-turn agentic trigger indexed by
    `packages/turn` and invoked via `automation.run_now`, never cron-polled),
    and `manual` (`run_now`), deterministic guardrails
    (`ignore_self_runs`, `one_shot`, `cooldown_s`, `max_fires_per_hour`,
    `max_depth`, `dedup_key` Store `Lease`, `max_consecutive_failures` emitting
    `cron.automation_alert`, `next_check_after_s` adaptive backoff, bounded
    `origin_chain`), and a shared mutable per-`(trace_id, run_id)`
    `RunBudgetLedger`.
-   Chat/agent tools `automation.{create,list,get,update,pause,resume,delete,run_now}`,
    matching `cron/automation_*` RPCs, Direct-Store `CommandHandler`
    (`register_automation_command_handlers` for `op = "automation.run_now"`),
    and CLI subcommands `impromptu-cron automation` (`create`, `list`, `get`,
    `update`, `pause`, `resume`, `delete`, `run-now`, `runs`)
    (connecting to `impromptu-store` over `core::rpc` + `BridgeStoreBackend`
    with zero `impromptu_store` crate dependency).
-   `turn.start` fails closed if `[cron]` config or `cron` expression syntax is
    malformed and seeds `plugin_state["automations"]` (`CronState`) via
    `Result.next`.
-   `cron._fire` updates `CronState` in `plugin_state["automations"]` via
    `Result.next` and emits `"cron.tick"` with `turn = true`.

## Configuration

```toml
[plugins]
paths = ["/path/to/impromptu/packages/automations"]

[plugins.cron]
allow = ["events.blocking", "events.observe", "events.emit", "tools"]

[[cron]]
name = "heartbeat"
every_secs = 60
prompt = "Check status:"
cmd = "date"
```

## Build & Test

-   Library target: `:impromptu_automations` (`impromptu_core`, `schemars`,
    `serde`,
    `serde_json`, `tokio`, `tokio-util`; `impromptu_store` is dev-only)
-   Binary target: `:impromptu-cron` (`src/bin/cron.rs`)
-   Behavioral tests: `:cron_test` (`tests/cron_test.rs`), `:trigger_test`
    (`tests/trigger_test.rs`), `:rpc_contract_test`
    (`tests/rpc_contract_test.rs`), and `:automation_test`
    (`tests/automation_test.rs`)
