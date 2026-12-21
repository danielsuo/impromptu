# `plugins/pulse` (`impromptu_pulse`)

Minimal, standalone, zero-LLM signal aggregation plugin (`pub struct Pulse`
implementing `impromptu_core::Plugin`) with Vim-style optional inter-plugin
pull and push hooks.

Neither `Pulse` nor contributor plugins depend on each other at compile time or
load order. Both sides compose exclusively through existing `impromptu_core`
`Func` and `Event` conventions.

## Optional Contributor Protocol

### 1. Pull contributors (`pulse.collect.<source>`)

On every `pulse_sources`, `pulse_check`, `pulse_run`, or `pulse.tick`, `Pulse`
dynamically scans `Context::funcs` for contributors matching
`pulse.collect.<source>` (where `<source>` matches `[a-z0-9][a-z0-9_-]{0,63}`).
Late-loaded or reloaded plugins are picked up automatically; duplicate providers
claiming the same `<source>` fail closed as an isolated error on that source.

Three registration forms work out of the box:

-   **In-process `Func` (recommended for Rust plugins, hidden from LLM tools):**
    register `Func::on("pulse.collect.chat", ["pulse.collect.chat"], ...)` (or
    with an empty `on` list) returning `Output { value: json!(resp), .. }`.
-   **Out-of-process `plugin.toml` blocking `[[callbacks]]` (hidden from LLM
    tools):** declare `pattern = "pulse.collect.code_review"`,
    `mode = "blocking"`, `on_timeout = "fail_closed"`, and
    `emit_allow = ["pulse.collected"]`. Because `EventHandleResult` has no
    `value` field, emit a single `pulse.collected` event whose payload is the
    response object. `Pulse` invokes the `Func` directly and captures
    `Output.emit` without leaking `pulse.collected` onto the global queue.
-   **Out-of-process `plugin.toml` `[[tools]]`:** declare
    `name = "pulse.collect.chat"` with `door = "read"` returning a JSON-encoded
    response string. Non-`read` tool doors are rejected per source.

Request payload (`CollectRequest`):

```json
{ "since_ms": 1700000000000, "cursor": "tok-1", "config": {} }
```

Response payload (`CollectResponse`):

```json
{
  "items": [
    {
      "dedup_key": "review-42",
      "title": "Review requested on PR #42",
      "summary": "2 files changed",
      "tier": "digest",
      "url": "https://example.invalid/reviews/42",
      "timestamp_ms": 1700000005000
    }
  ],
  "cursor": "tok-2",
  "next_hint_ms": 60000
}
```

-   `items[].source` is optional; if supplied it must equal `<source>`.
-   `cursor: null` preserves the prior cursor; `cursor: ""` clears it.
-   `since_ms` advances monotonically to the run start timestamp only when a
    source succeeds in a non-dry-run execution.
-   Errors, panics, malformed payloads, and timeouts (`source_timeout_ms`) are
    isolated per source, recorded in source health, and never block peers or
    advance the failing source's watermark/cursor.

### 2. Push signals (`pulse.signal`)

Any in-process or OOP plugin can emit `pulse.signal` with a `PulseSignal`
payload (`source`, `dedup_key`, `title`, optional `summary`, `tier`, `url`,
`timestamp_ms`, `meta`). When `Pulse` is not installed, the event is a harmless
no-op. When installed, `Pulse` suppresses dismissed/snoozed keys, deduplicates
by `(source, dedup_key)` (allowing `digest -> urgent` escalation), drops
`silent` and below-`min_tier` signals, batches `digest` items for the next
committing run, and immediately emits `pulse.urgent` for `urgent` items.

### 3. Outbound events & silence-by-default

-   `pulse.urgent` (priority `1`) and `pulse.digest` (priority `0`) carry
    `{ emitted_at_ms, tier, count, items }`.
-   Nothing is emitted when zero items clear filtering, deduplication, and
    suppression, or during `dry_run`.
-   `turn` is intentionally omitted so `impromptu_turn` does not start an LLM
    turn automatically; downstream subscribers choose whether to wake an agent.

## Tools, Cadence & Persistence

-   `pulse_sources` (`read`): list discovered sources, bindings, and health
    (`include_inactive = true` also shows push-only/unloaded persisted sources).
-   `pulse_check` (`read`): dry-run poll and filter preview (no mutations, no
    emitted events).
-   `pulse_run` (`two_way`): poll enabled sources, merge pending pushed signals,
    commit cursors/health/seen state, and emit non-empty `pulse.urgent` /
    `pulse.digest` (supports `dry_run = true`).
-   `pulse_dismiss` (`two_way`): permanently dismiss, snooze (`snooze_ms` or
    `until_ms`), or `clear` a `(source, dedup_key)` suppression. Snoozing or
    clearing also clears the `seen` marker so the item can resurface later.
-   **Cadence:** opt-in (`PulseConfig::enabled = false` by default). When
    `true`, registers a background `Source` pushing coalesced `pulse.tick`
    events every `interval_ms` (default 15 minutes).
-   **Persistence:** pure in-memory by default; attach an `Arc<Store>` via
    `Pulse::with_store` (zero-SQLite `impromptu_store` default features) for
    CAS-guarded persistence in the `pulse:state` node (`pulse_state` tag).

## Status & Packaging Note

`plugins/pulse` is intentionally shipped as a standalone workspace crate without
editing protected `core/` or `imp/` roots. It omits `plugin.toml` in v1 because
`imp/tests/settings_schema_parity_test.rs` checks an exact built-in
`plugins/*/plugin.toml` list; adding an OOP `impromptu-pulse` binary and
`imp/` assembly wiring is deferred pending the inter-plugin protocol review.
