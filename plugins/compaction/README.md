# `impromptu_compaction` (`plugins/compaction/`)

Self-contained non-native `plugin.toml` context-compaction plugin
(`impromptu-compaction`) using `step.start` / `step.done` proactive compaction
and `model.error` reactive HTTP 400 retry via `StatePatch` over `core::plugin`
NDJSON.

## Capabilities

-   **`plugin.toml` (`impromptu-compaction`, `src/runtime.rs`)**: Registers
    blocking callbacks (`include_state = true`) for `step.start`, `step.done`,
    and `model.error`:
    -   Proactive history compaction (`StatePatch { replace_messages,
        plugin_state_patch }`), `ModelReply.meta["tokens_in"]` anchor
        calibration in `State.plugin_state["compaction"]`, selectable
        strategies (`cache_preserving` default with dynamic + locked
        `prefix_anchor`, `structured_checkpoint`, `observational_memory`,
        `token_budget_eviction`), 2-tier tool-output elision + secret-redacted
        `<checkpoint_summary>`, and `.segments.jsonl` archival (including
        `*.d<depth>.segments.jsonl` for spawned children).
    -   Deterministic strategy benchmark harness
        (`benchmark_compaction_strategies`, `default_benchmark_cases`) measuring
        compression ratio, retained task signal recall, tool-pairing validity,
        and KV prefix-cache hit rate (`messages[0]` + `tools[]` + prefix).
    -   Reactive context-overflow retry (`CTX_ERRS`) on `model.error` returning
        `StatePatch` + `retry: true` so `core` retries with compacted messages.
    -   Tracks `compaction_count` against optional `compaction_limit`, writing
        `RotationSignal` to `plugin_state["compaction.rotation"]` and emitting
        `compaction.limit_reached` when `events.emit` is granted.
    -   Provides ephemeral read-only `/btw` side-questions (`src/btw.rs`:
        `parse_btw_command`, `build_btw_model_request`, `run_btw`) with zero
        tools and zero state or `.segments.jsonl` mutation.
    -   Loads `[compaction]` from `IMP_CONFIG_PATH` / `--config`, overlaid by
        `plugin_state["compaction.config"]` and `plugin_state["model_hint"]`.

## Configuration (`config.toml`)

```toml
[plugins]
paths = ["/path/to/plugins/compaction"]

[plugins.compaction]
allow = ["events.blocking", "events.emit"]

[compaction]
model = "default"
threshold_tokens = 256000
compaction_limit = 3
strategy = "cache_preserving"
```

## Typed Schema Contract & Build/Test

-   Typed schema contract (`src/contract.rs`): single source of truth for
    `PLUGIN_NAME`, `PLUGIN_VERSION`, `RPC_VERSION`,
    `COMPACTION_CONSUMED_EVENTS`, `COMPACTION_EMITTED_EVENTS`,
    `METHOD_COMPACTION_CONTEXT`, `CompactionPluginState`
    (`deny_unknown_fields`), `config_schema()` (`CompactionConfig`
    `JsonSchema`), and `methods() -> Vec<MethodSpec>` verified 1:1 against
    `plugin_builder(...).method_specs()` and the live `impromptu-compaction`
    NDJSON `rpc/methods` response.
-   Library & binary targets: `:impromptu_compaction`, `:impromptu-compaction`
-   Behavioral, E2E & live contract tests: `:compaction_test`,
    `:compaction_plugin_test`, `:rpc_contract_test`
    (`tests/rpc_contract_test.rs`)
