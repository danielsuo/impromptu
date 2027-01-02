# `impromptu_services` (`packages/services/`)

Shared Layer-3 runtime services crate used by both `imp` and `ui`, keeping
`state/store` strictly focused on generic coordination graph + ORM primitives.

## Modules

- **`auto_update`** (`src/auto_update.rs`): OSS-first 3-stage auto-update &
  hot-reload pipeline (`UpdateDetector` -> `Updater` -> `Autoreloader`,
  orchestrated by `AutoUpdateRunner`), providing `IntervalDetector`,
  `GitRepoDetector`, `DirWatchDetector`, `CommandDetector`,
  `SourceBuildUpdater`, `PrecompiledBinaryUpdater` (atomic `*.prev` swap &
  `rollback_binaries`), `HeadSyncLock`, `ExecAutoreloader`,
  `SystemdAutoreloader`, `CommandAutoreloader`, and `probe_busy_live_agents`
  without any downstream/internal build-system coupling.
- **`blocks`** (`src/blocks.rs`): Headless Unified Blocks trust-ring model
  (`TrustRing` -> two-tier `BrowserTrust`, `OD-5(A)`), shared
  `CapabilityManifest` and taint-clamping helpers (`is_valid_ui_capability`,
  `is_taint_safe_capability`, `clamp_tainted_manifest`), strict
  `deny_unknown_fields` `[[ui.blocks]]` parser/validator (`BlockKindDecl`,
  `RepresentationOffer`, `BlockMethodDecl`, `BlockAffordanceDecl`, using
  `impromptu_core::tool::DoorClass`), read-only `sandboxed` legacy `[[widgets]]`
  adapter (`adapt_legacy_widget`, `adapt_legacy_widgets`), and fail-closed
  Stage-A filter (`StageAFilter`, `filter_block_stage_a`,
  `filter_blocks_stage_a`).
- **`services`** (`src/services.rs`): Unified headless startup initialization
  (`AgentServices::init`, `AgentServicesInitOpts`, `StartupDiagnostic`,
  `DiagnosticSeverity`, `validate_models_config_from_path`) that loads config,
  seeds out-of-process plugin manifests and model tables into `Store`, and
  collects
  non-fatal startup diagnostics.
- **`plugin_bridge`** (`src/plugin_bridge.rs`): Store-backed out-of-process
  plugin
  registry (`PluginRecord` `"plugins"`, `"oop_widgets"`, `"oop_layouts"`),
  retired-builtin pruning (`is_retired_builtin_record`,
  `prune_retired_builtin_plugins`), `StorePluginBridge` implementing
  `impromptu_core::plugin::PluginStoreBridge`, RPC table helpers, and
  `spawn_plugins_table_watcher`.
- **`inbox`** (`src/inbox.rs`): Shared `Store` `inbox`-tagged node creation,
  atomic event emission, and subscription-backed wait helper shared across
  `tool_access_aod` and `input_bridge`.
- **`input_bridge`** (`src/input_bridge.rs`): Generic `Store`-backed
  [`GetInput`] handler (`store_get_input_handler`) bridging `input.requested`
  <-> `input.responded` over `Inbox` nodes for non-TTY agents.
- **`rbac`** (`src/rbac.rs`): Unified RBAC & provenance (`StoreRoster`,
  `PrincipalRole`, `InstructionProvenance`, `TrustedContext`), persisted
  per-channel ACLs (`ChannelAcl` `"channel_acls"`), and higher-layer
  `ScopedStoreGuard` gating Store operations outside `state/store/`.
- **`contracts`** (`src/contracts/mod.rs`, `src/contracts/check.rs`,
  `src/contracts/arch.rs`, `src/contracts/arch_gates.rs`): Static plugin
  contract graph (`ContractGraph`) and monotonic architecture health ratchet
  (`G1-G11` via `run_arch_check`, `HealthReport`, `HealthMetric`,
  `HealthViolation`, `render_arch_text`) reusing `PluginManifest` and
  `ContractGraph` with zero duplicate parsers.
- **`elevations` & `elevations_capability`** (`src/elevations.rs`,
  `src/elevations_capability.rs`):
  Audited, time-boxed `Elevation` grants (`"elevations"`) and agent-scope
  `Elevations` capability group (`elevation_request`, `elevation_drop`,
  `elevation_list`, trusted-clock `cron.tick` expiry sweep) with message-cited
  requests (`<= 4h`), owner-only `self_serve_groups` for configured lead roles,
  human-owner-only `approve_elevation`, single-use `<= 30m`
  `(target_agent, target_host, action)` delegation, atomic `elevation.*` Store
  audit events, and `rbac_runtime_allow`.
- **`tool_access` & `tool_access_aod`** (`src/tool_access.rs`,
  `src/tool_access_aod.rs`): Store-backed tool catalog projection
  (`tool:<name>`), immutable `DoorClass` / Tier 3 baselines
  (`compile_tool_access`), `ToolGrant` persistence, dynamic Access-on-Demand
  (`request_tool_access`), and pure, side-effect-free policy preflight
  (`ToolAccessPolicy`, `ToolAccessRuntime`, `PreflightVerdict`, `would_refuse`,
  `preflight_tool`, `preflight_tools`) sharing the live policy evaluation path.
- **`wait_race`** (`src/wait_race.rs`): Zero-token `wait_race` engine and
  `wait_race_tool` / `wait_race_tool_with_spill` / `wait_store_tool` racing
  shell commands (crate-local `local_io::child::run_command_pgid`) against
  `Store::subscribe`
  + `watch_since` streams while cleanly killing & reaping losing child PGIDs
  and preserving UTF-8-safe head+tail output with optional `0o600` temp-file
  spillover.

## Boundaries

- Depends only on `impromptu_core` and `impromptu_ui_manifest`
  (`impromptu_store`, `impromptu_postgres_store`, and `impromptu_turn` are
  dev-only for integration tests).
- Must never depend on `rusqlite`, `impromptu_models`, `impromptu_shell`, `impromptu_turn` (normal), `impromptu_ui`, or `impromptu`.
