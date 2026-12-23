# `impromptu_telemetry` (`plugins/telemetry/`)

Standalone non-native `telemetry` plugin (`plugin.toml` + `impromptu-telemetry`
NDJSON binary) alongside `Console`, `Telemetry`, `JsonlOutput`, typed [`usage`]
helpers, and `stats()` JSONL telemetry summary for `impromptu`.

## Capabilities

-   **`plugin.toml` + `impromptu-telemetry` (`src/bin/telemetry.rs`)**:
    Handshake-enabled `core::plugin` NDJSON observer subscribing to `["*"]`
    with `delivery = "reliable"` (`consumes = ["app.*", "turn.*", "step.*",`
    `"tool.*", "model.*"]`). Reads `[telemetry]` from `IMP_CONFIG_PATH` and
    env overrides (`IMP_TELEMETRY_PATH`, `IMP_TELEMETRY_DEFAULT_PATH`,
    `IMP_TELEMETRY_CONSOLE`, `IMP_TELEMETRY_DEFAULT_CONSOLE`,
    `IMP_TELEMETRY_PREFIX`, `IMP_TELEMETRY_DEFAULT_PREFIX`,
    `IMP_TELEMETRY_VERBOSE`, `IMP_TELEMETRY_JSONL`, `IMP_TRACE_ID`), forwarding
    `Console` / `JsonlOutput` lines via capability-gated `io.stdout` frames and
    flushing `telemetry.jsonl` on `Shutdown`.
-   **`Console`**: Formats prefixed turn headers, accumulated thoughts, optional
    streamed chunks (`verbose: true`), and reply previews.
-   **`Telemetry`**: Tracks per-turn/session [`UsageAccumulator`] totals and
    appends JSONL records (`step.done`, `model.error`, `tool.done`,
    `turn.done`, `turn.denied`) scrubbed via
    `impromptu_core::config::redact_json`, falling back to `reply.model` /
    `IMP_AGENT_ID` / `SWARM_AGENT_ID` / `IMP_PRINCIPAL` and `IMP_MODEL` /
    `IMP_TAPE_MODEL` when step payloads omit `agent` / `model`.
-   **`JsonlOutput`**: Formats per-event JSONL records (`event`, `turn`, `step`,
    `payload`, optional `trace_id`).
-   **`usage` (`Usage`, `CostSource`, `CostSnapshot`, `UsageAccumulator`)**:
    Canonical typed token usage, cache write buckets, cost source attribution,
    and `ModelReply.meta` codec helpers (`set_reply_usage`, `reply_usage`,
    `usage_from_value`).
-   **`ingest` (`collect_usage_samples_incremental`, `UsageBackfillCursor`,
    `BackfillSample`, `UsageSample`)**: Store-scoped token & request usage
    ingestion across trace records, `trajectories/*/*.jsonl`, and
    `telemetry.jsonl` with cross-source dedup and watermarked incremental
    backfill.
-   **`usage_events_store` (`UsageEvent`, `UsageEventQuery`,
    `ensure_usage_events_tables`, `ingest_usage`, `query_usage_events_filtered`,
    `prune_usage_events`, `migrate_legacy_usage_to_events`)**:
    Plugin-owned time-indexed `"usage_events"` + `"usage_source_cursors"`
    `Store` ORM tables in sibling `telemetry.db` (declared via `[[tables]]` in
    `plugin.toml` and auto-migrated on `PluginHost::attach_store`) with
    `dedup_key` uniqueness and `precedence` upgrades (`LiveTurn = 3` >
    `HarnessTranscript = 2` > `Orchestrator = 1` > `LegacyBackfill = 0`).
-   **`query` (`UsageGroupBy`, `ModelMetaLookup`, `QAst`, `parse_q_ast`,
    `eval_q_ast`)**: Boolean/facet query AST, model/slot/regime index, and
    record-grouping primitives.
-   **`rollups` (`build_slot_and_endpoint_rollups`,
    `build_slot_and_endpoint_rollups_with_buckets`,
    `project_quota_bucket_rollups`, `RollupBundle`,
    `DEFAULT_QUOTA_STALE_AFTER_MS`, `COARSE_QUOTA_STALE_AFTER_MS`)**:
    Pure vendor-neutral `slot_family`, endpoint/surface, and normalized
    `quota_buckets` (`QuotaBucketMeta`: `regime`, `poolKind`, `staleAfterMs`,
    `guardrail`, `errors429Tracked`, post-reset expiry) rollup builder
    comparing local (`mine`) vs aggregate (`all_users_1h`) metrics without
    alias double-counting.
-   **`views` (`QuotaWindow`, `UsageQuery`, `UsageReport`,
    `query_usage_summary`, `query_usage_series`, `agent_model_map`)**:
    Store-usage aggregation, `per_store_agent` recent-rate windows, and
    time-series grid projection.
-   **`stats(path)`**: Aggregates a `Telemetry` JSONL log into token totals,
    total cost, model/tool/turn error rates, average/p95 model latency, and
    average TTFT.

## Build & Test

-   Library target: `:impromptu_telemetry` (depends on `:impromptu_core`,
    `:impromptu_store`, `chrono`, `serde`, `serde_json`, `tokio`)
-   Binary target: `:impromptu-telemetry` (`src/bin/telemetry.rs`)
-   Behavioral tests: `:telemetry_test` (`tests/telemetry_test.rs`) and
    `:usage_test` (`tests/usage_test.rs`)
