# `impromptu_turn` (`packages/turn/`)

Turn-execution plugin (`Turn`, `TurnConfig`, `TurnRuntime`) and
out-of-process `core::rpc` server (`impromptu-turn`, `plugin.toml`) built
atop `impromptu_core::kernel` (`dispatch_event`, `invoke_model_attempt`,
`invoke_tools_checked`, `await_queue_event`, `race_preempt`).

-   **In-process driver (`src/lib.rs`)**: `Turn::register` (installs the
    `core::TurnDriver` onto `Context` + registers in-process lifecycle handlers
    when `oop.turn` is not already loaded), `run_turn_loop`,
    `run_turn_loop_with`, `run_single_turn_prompt`, and
    `repair_unmatched_tool_calls` (synthesizing `[preempted: ...]`
    `ToolResult`s on mid-turn preemption or early abort), owning `step_model`
    (`DEFAULT_MAX_MODEL_RETRIES`, `model.error` retry hooks), `step_tools`
    (through un-bypassable `Context::invoke_tools_checked`), `finish_turn`
    (`turn.done` + bounded `turn.error` signal with consecutive-error cooldown
    and cancellable backoff), `steer`, and `Preempted` handling.
-   **Typed schema contract (`src/contract.rs`)**: single source of truth for
    `PLUGIN_NAME`, `PLUGIN_VERSION`, `RPC_VERSION`, `TURN_CONSUMED_EVENTS`,
    `TURN_EMITTED_EVENTS`, `TurnState` (`deny_unknown_fields`),
    `TurnErrorPayload` (`deny_unknown_fields`), `config_schema()` (`TurnConfig`
    `JsonSchema`), and `methods() -> Vec<MethodSpec>` verified 1:1 against both
    `plugin_builder(TurnRuntime::default()).method_specs()` and the live
    `impromptu-turn` NDJSON `rpc/methods` response.
-   **Out-of-process server (`src/bin/turn.rs`, `plugin.toml`)**:
    `impromptu-turn`
    exposing `TurnRuntime` over `core::plugin::PluginBuilder` (`turn.start`,
    `steer`, `turn.done` callbacks with `StateView::Meta` and `TurnConfig`
    `config_schema`).
-   **Targets (`BUILD`, `Cargo.toml`)**: `:impromptu_turn`, `:impromptu-turn`,
    `:turn_test`, `:turn_plugin_test`.
