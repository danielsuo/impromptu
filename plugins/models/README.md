# `impromptu_models` (`plugins/models/`)

Self-contained OSS Store catalog/quota ORM (`models`, `quota`, `catalog`) and
minimal OOP `[models]` exec/echo server (`impromptu-models`) over
`impromptu_core` + `impromptu_store`.

## Contract & Architecture

-   **Store Model Catalog (`src/models.rs`)**: Typed `Model` (`store_table!`,
    `"models"` table), `EffectiveModelHealth`, `effective_model_health`,
    `ensure_model_tables`, keyset-paginated `list_active_models`,
    `has_active_models_for_provider`, `pick_default_model`,
    `upsert_models_for_provider`, `record_model_status`,
    `active_models_snapshot`, `model_from_json`, and `model_to_ui_json`.
-   **Quota Buckets & Samples (`src/quota.rs`)**: Typed `QuotaBucket` /
    `QuotaSample` tables, `ModelEndpoint` / `ModelMeta` / `ModelProbe`,
    `ensure_quota_tables`, `upsert_quota_bucket`, `list_quota_buckets`,
    `append_quota_sample`, `query_quota_history`, `prune_quota_samples`, and
    `compute_burn_pct_per_hr_1h`.
-   **Unified `CatalogDelta` Applier (`src/catalog.rs`)**:
    `apply_catalog_delta`, `apply_catalog_delta_value`, `CatalogApplyStats`,
    `CATALOG_DELTA_EVENT`, and `MODELS_REFRESH_EVENT`.
-   **Minimal OOP `[models]` Server (`src/oop_bin.rs`,
    `src/bin/impromptu_models.rs`, `plugin.toml`)**: Out-of-process
    `impromptu-models` plugin serving `[models].cmd` (`ExecModel`), `"echo"` /
    empty-config echo fallback, `catalog.delta` / `models.refresh` /
    `*.discovered` / `*.usage` Store callbacks, and `[[objects]]` omnibox
    projection for the `models` table (with zero `reqwest`/`url` or
    multi-provider `ModelRouter` stack).
-   **Build & Tests (`BUILD`, `Cargo.toml`, `tests/`)**: Library target
    `:impromptu_models`, binary `:impromptu-models`, Store catalog/quota tests
    (`tests/models_test.rs`, `tests/quota_test.rs`), and unit tests
    (`:models_unit_test`).
