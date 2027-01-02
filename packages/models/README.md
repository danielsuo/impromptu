# `impromptu_models` (`packages/models/`)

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
-   **Compositional Quota Profiles, Snapshots & Scoping (`src/quota_io.rs`,
    `src/quota_scope.rs`)**: Store I/O for `QuotaProfile`
    (`Vec<QuotaConstraint>`) and `QuotaSnapshot`
    (`(bucket_key, constraint_id, ts_ms)` PK) with reset-epoch burn rate and
    `local_mine` / `account_mine` / `pool_total` guardrail separation, plus
    multi-user `QuotaScope` enforcement and `ModelEndpoint` / `ModelMeta` /
    `ModelProbe` in `src/models.rs` (provider rate-limit header/metric adapters
    live in `packages/telemetry/src/provider_quota.rs`).
-   **Unified `CatalogDelta` Applier (`src/catalog.rs`)**:
    `apply_catalog_delta`, `apply_catalog_delta_value`, `CatalogApplyStats`,
    `CATALOG_DELTA_EVENT`, and `MODELS_REFRESH_EVENT`.
-   **Wire Contracts (`src/wire/`)**: Pure serde/schemars quota
    (`QuotaProfile`, `QuotaConstraint`, `QuotaSnapshot`, `ProviderQuotaReport`,
    `QuotaTabMeta`), usage (`Usage`, `UsageEvent`, `TokenUsage`, `TokenJob`,
    `UsageSourceCursor`), and catalog (`CatalogDelta`, `CatalogModelEntry`,
    `CatalogHealthEvent`) schemas shared by peer provider and telemetry plugins.
-   **Decoupled `QuotaGuard` Policy Group (`src/policy.rs`)**: Provider-neutral
    `QuotaGuard` (`[plugins.quota_guard]`) enforcing 429 cooldowns, reset-window
    expiry, proactive budget warnings/failover, `quota.cleared` wakeups, and
    normalized `trace.quota_{cooldown,warning}` telemetry.
-   **Consolidated Out-of-Process Server (`src/oop_bin.rs`,
    `src/bin/impromptu_models.rs`,
    `plugin.toml`)**: Out-of-process `impromptu-models` plugin serving `models`
    (`[models].cmd`, `"echo"`, virtual-model routing, `advisor`, `CatalogDelta`
    callbacks) and `quota_guard`, plus `[[objects]]` omnibox projection for
    `models`. Gemini Developer API transport lives in peer `packages/gemini/`.
-   **Per-Provider Quota UI (`ui/`)**: `models.quota` (`/?view=quota`) renders
    one dedicated, full-width tab page per provider (no stacked cross-provider
    scroll and no "All" tab), hiding tab chrome when `0` or `1` tab is present
    (`tabs: null`, `0px` titlebar) and publishing inline scrollable
    `imp-workbench-view-actions` tabs in-shell (or standalone `<imp-tabs>`
    outside a shell) when `>= 2` tabs exist. Shared-slot tabs exclude non-slot
    `pool_kind = 'model'` pools and pair compact 5-metric slot cards with an
    interactive historical `<imp-plot>` (`5m`/`1h`/`6h`/`24h`/`7d`,
    `QPS`/`Input`/`Uncached`/`Output`/`Total`, lazily hydrated via
    `GET /api/usage/series?slots_only=1` only while a shared-slot tab is
    active), docked `models.quota_detail`, `models.quota_pill`, and `/model` +
    `models.set_default` (model routing stays in Settings). Multi-tab
    projection, provider-native rendering, custom widget mounting, and the
    drawer body live in lazy `ui/quota_providers.ts` so cold non-Quota boots do
    not load them.
-   **Build & Tests (`BUILD`, `Cargo.toml`, `tests/`)**: Library target
    `:impromptu_models`, binary `:impromptu-models`, integration/RPC/Store tests
    (`tests/models_test.rs`, `tests/quota_test.rs`, `tests/wire_test.rs`,
    `tests/rpc_contract_test.rs`), and unit tests (`:models_unit_test`,
    `:lib_test`).

## Provider-Owned Quota Tab Contract

Any provider plugin or adapter can supply its own Quota tab without a closed
enum or cross-plugin UI imports:

-   **Data-driven tabs & `meta.quota_tab` (`QuotaTabMeta`)**: Visible, enabled
    `ProviderQuotaReport` v1 profiles (`meta["provider_quota"]`) get one tab per
    `meta.quota_tab.id` (falling back to `provider_id`), and shared-slot pools
    (`scopeCategory === 'shared-slot'`) group by `meta.quota_tab.id` (defaulting
    to `id: "slots"`, `label: "Slots"`, `sort_order: 0`). Shared-slot buckets
    never merge into a `ProviderQuotaReport` tab of the same `provider` unless
    they explicitly share `meta.quota_tab.id`. Attach and validate
    `QuotaProfile.meta["quota_tab"]` (`QUOTA_TAB_META_KEY`) with
    `QuotaTabMeta::attach_to_profile` / `from_profile`:
    -   `id`: lowercase `^[a-z0-9][a-z0-9_-]{0,47}$` (rejects prototype keys
        `__proto__`, `constructor`, `prototype`; UI routing also reserves legacy
        tab aliases).
    -   `label`: sanitized display label (defaults to `id` when blank).
    -   `sort_order` (optional `u32`): deterministic ordering by
        `(sort_order, label, id)` (unlabeled shared-slot tabs default to `0`).
    -   `widget` (optional `<plugin>.<name>`): matches
        `^[a-z][a-z0-9_-]{0,31}\.[a-z][a-z0-9_-]{0,47}$`, rejecting prototype
        key segments and self-recursive `models.quota`, `models.quota_pill`, and
        `models.quota_detail`.
-   **Custom `WidgetRegistry` tab pages (`models.quota.tab[:<id>]`)**: Register
    a widget (`mode: 'module'` for first-party, or `'spec'` / `'frame'` for
    sandboxed) on `slot: 'models.quota.tab:<id>'` or `slot: 'models.quota.tab'`
    (`QUOTA_TAB_WIDGET_SLOT_PREFIX`, deriving `<id>` from the suffix after `:`
    or the `<plugin>` prefix of `kind`). A matching widget overrides—never
    duplicates—the provider's default data-driven tab.
-   **Lazy activation, gating & lifecycle**: `registerWidgets(registry, host)`
    forwards `host.disabledPlugins` and `host.ensurePlugin`. Plugins listed in
    `disabledPlugins` are skipped and never loaded. Unregistered
    `meta.quota_tab.widget` entries invoke `host.ensurePlugin(plugin)` only when
    that tab is activated (never on cold boot or for inactive tabs); if the
    widget remains unregistered, the tab falls back to its data-driven
    `ProviderQuotaReport` or shared-slot panel. Mounted widgets receive
    `tainted` (from `readOnly` / host taint) and
    `params: { view: 'quota', tab, provider, window, q }`, update in place via
    `setParams` / `setTainted` on `q`/`window`/taint changes, abort and unmount
    on tab switch or disconnect (isolated per-mount host node so stale async
    mounts cannot clobber the active tab), and display a calm `<imp-state-card>`
    error with `Retry` on mount failure.
-   **Routing & default tab (`?view=quota&tab=<id>`, `/quota <id>`)**: When
    `tab` is omitted, selection resolves `snap.pill.dialSource` (matching tab
    `id` or bucket `dial.source`) -> primary shared-slot tab when
    `hasSharedSlotDefault(snap)` -> first tab by `(sort_order, label, id)`.
    Deep-linked `tab` values are held until the initial snapshot and lazy
    `quota_providers.js` load; unknown, disabled, or invalid/prototype `tab`
    values then `replace`-normalize once to the resolved default tab.
    `tab=slots` and legacy aliases (`models`, `guardrails`, `all`, `rules`,
    `buckets`, `endpoints`, `user`, etc.) map to the primary shared-slot tab
    (or first tab when no slots exist). Leaving a slot tab closes the detail
    drawer and clears `focus`, `pool`, `model`, `metric`, `series`, and `slot`;
    `focus=`/`pool=`/`model=` deep links and omnibox `?` selection switch to the
    owning tab, while per-tab `q` filtering keeps all provider tabs visible.
