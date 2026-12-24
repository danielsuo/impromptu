# `impromptu_models` (`plugins/models/`)

L1 model/quota/usage substrate and provider-neutral catalog plugin
(`impromptu-models`, `plugin.toml`, zero `reqwest` and zero runtime
`impromptu_telemetry` dependency) with `impromptu_models::wire`, two
independently toggleable `[[groups]]` (`models` and decoupled `quota_guard`),
and normalized Store catalog/quota ORM (`models`, `quota_profiles`,
`quota_snapshots`).

## Contract & Architecture

-   **Store Model Catalog (`src/models.rs`)**: Typed `Model` (`store_table!`,
    `"models"` table), `EffectiveModelHealth`, `effective_model_health`,
    `ensure_model_tables`, keyset-paginated `list_active_models`,
    `has_active_models_for_provider`, `pick_default_model`,
    `upsert_models_for_provider`, `record_model_status`,
    `active_models_snapshot`, `model_from_json`, and `model_to_ui_json`.
-   **Compositional Quota Profiles, Snapshots & Adapters (`src/quota_io.rs`,
    `src/provider_quota.rs`)**: Store I/O for `QuotaProfile`
    (`Vec<QuotaConstraint>`) and `QuotaSnapshot`
    (`(bucket_key, constraint_id, ts_ms)` PK) with reset-epoch burn rate and
    `local_mine` / `account_mine` / `pool_total` guardrail separation, plus
    `ModelEndpoint` / `ModelMeta` / `ModelProbe` and provider adapters (OpenAI
    `x-ratelimit-*`, Anthropic `anthropic-ratelimit-*` + `5m`/`1h` cache +
    `>200k`, Gemini API, OpenRouter, vLLM/Ollama/SGLang `/metrics` & `/api/ps`).
-   **Unified `CatalogDelta` Applier (`src/catalog.rs`)**:
    `apply_catalog_delta`, `apply_catalog_delta_value`, `CatalogApplyStats`,
    `CATALOG_DELTA_EVENT`, and `MODELS_REFRESH_EVENT`.
-   **Wire Contracts (`src/wire/`)**: Pure serde/schemars quota
    (`QuotaProfile`, `QuotaConstraint`, `QuotaSnapshot`), usage (`Usage`,
    `UsageEvent`, `TokenUsage`, `TokenJob`, `UsageSourceCursor`), and catalog
    (`CatalogDelta`, `CatalogModelEntry`, `CatalogHealthEvent`) schemas shared
    by peer provider and telemetry plugins.
-   **Decoupled `QuotaGuard` Policy Group (`src/policy.rs`)**: Provider-neutral
    `QuotaGuard` (`[plugins.quota_guard]`) enforcing 429 cooldowns, reset-window
    expiry, proactive budget warnings/failover, `quota.cleared` wakeups, and
    normalized `trace.quota_{cooldown,warning}` telemetry.
-   **Consolidated OOP Server (`src/oop_bin.rs`, `src/bin/impromptu_models.rs`,
    `plugin.toml`)**: Out-of-process `impromptu-models` plugin serving `models`
    (`[models].cmd`, `"echo"`, virtual-model routing, `advisor`, `CatalogDelta`
    callbacks) and `quota_guard`, plus `[[objects]]` omnibox projection for
    `models`. Gemini Developer API transport lives in peer `plugins/gemini/`.
-   **Build & Tests (`BUILD`, `Cargo.toml`, `tests/`)**: Library target
    `:impromptu_models`, binary `:impromptu-models`, integration/RPC/Store tests
    (`tests/models_test.rs`, `tests/quota_test.rs`, `tests/wire_test.rs`,
    `tests/rpc_contract_test.rs`), and unit tests (`:models_unit_test`,
    `:lib_test`).
