# `impromptu_models` (`plugins/models/`)

Consolidated OSS models plugin (`impromptu-models`, `plugin.toml`) with three
independently toggleable `[[groups]]` (`models`, `gemini`, and decoupled
`quota_guard`), normalized Store catalog/quota ORM (`models`, `quota`,
`catalog`), and `impromptu_models::gemini` provider support.

## Contract & Architecture

-   **Store Model Catalog (`src/models.rs`)**: Typed `Model` (`store_table!`,
    `"models"` table), `EffectiveModelHealth`, `effective_model_health`,
    `ensure_model_tables`, keyset-paginated `list_active_models`,
    `has_active_models_for_provider`, `pick_default_model`,
    `upsert_models_for_provider`, `record_model_status`,
    `active_models_snapshot`, `model_from_json`, and `model_to_ui_json`.
-   **Quota Buckets, Samples & `QuotaBucketMeta` (`src/quota.rs`)**: Typed
    `QuotaBucket` / `QuotaSample` tables, capability-driven `QuotaBucketMeta`
    (`regime`, `poolKind`, `staleAfterMs`, `hidden`, `circuitOpenUntilMs`,
    `rpmLimit`, `tpmLimit`, `utilizationPct15m`, `userQuota429Count1h`,
    `userQuota429Pct1h`, `capacity429Pct1h`, `errors429Tracked`, `guardrail`),
    `resolve_quota_regime`, `ModelEndpoint` / `ModelMeta` / `ModelProbe`,
    `ensure_quota_tables`, `upsert_quota_bucket`, `list_quota_buckets`,
    `append_quota_sample`, `query_quota_history`, `prune_quota_samples`, and
    `compute_burn_pct_per_hr_1h`.
-   **Unified `CatalogDelta` Applier (`src/catalog.rs`)**:
    `apply_catalog_delta`, `apply_catalog_delta_value`, `CatalogApplyStats`,
    `CATALOG_DELTA_EVENT`, and `MODELS_REFRESH_EVENT`.
-   **Gemini Provider Group (`src/gemini/`)**: `Gemini`, `GeminiRuntime`,
    `discover_gemini_models`, `gemini_discover` (`read` door) tool, wire codecs,
    sanitization, retry/duration parsing (`is_long_term_quota_exhausted`,
    `parse_go_duration`, `parse_quota_reset_delay`), and typed
    `GeminiGroupConfig` (`[plugins.gemini]`).
-   **Decoupled `QuotaGuard` Policy Group (`src/policy.rs`)**: Provider-neutral
    `QuotaGuard` (`[plugins.quota_guard]`) enforcing 429 cooldowns, reset-window
    expiry, proactive budget warnings/failover, `quota.cleared` wakeups, and
    normalized `trace.quota_{cooldown,warning}` telemetry.
-   **Consolidated OOP Server (`src/oop_bin.rs`, `src/bin/impromptu_models.rs`,
    `plugin.toml`)**: Out-of-process `impromptu-models` plugin serving `models`
    (`[models].cmd`, `"echo"`, virtual-model routing, `advisor`, `CatalogDelta`
    callbacks), `gemini` (`gemini/*` completions + `gemini_discover`), and
    `quota_guard`, plus `[[objects]]` omnibox projection for `models`.
-   **Build & Tests (`BUILD`, `Cargo.toml`, `tests/`)**: Library target
    `:impromptu_models`, binary `:impromptu-models`, integration/RPC/Store tests
    (`tests/models_test.rs`, `tests/gemini_test.rs`,
    `tests/rpc_contract_test.rs`), and unit tests (`:models_unit_test`,
    `:lib_test`).
