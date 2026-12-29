# `impromptu_tape` (`packages/tape/`)

Self-contained execution trace [`Tape`] recorder (with top-level `model` on
`TapeHeader`/`TapeRecord`), tree-structured branch
reconstruction, deterministic zero-I/O [`replay`], and retention pruning for
`impromptu`.

## Capabilities

-   **Non-Native `plugin.toml` (`impromptu-tape`)**: Out-of-process NDJSON
    plugin (`plugin.toml` + `src/bin/tape.rs` + `src/stdio_plugin.rs`) with
    `delivery = "reliable"` (`non_lossy = true`) recording JSONL tapes +
    `TraceDb` (`traces.db`) and emitting `StatePatch { replace_messages }` on
    first `turn.start` during branch resume/fork.
-   **`Tape` & `TapeRecorder` Helpers**: Shared recording state machine
    (`attach` for direct `Context` tests, `Tape::session`, `Tape::new`,
    `Tape::append` with `.parent(...)`, `.parent_node(...)`, `.run(...)`,
    `.prompt(...)`), secret-redacted append-only JSONL (`id`/`parent_id`),
    parent-relative `plugin_state_delta` (`set`/`removed`) and branch-local
    `input_messages_prefix` (`base`/`len`) deduplication (with self-contained
    keyframes on open/append/rewind and full backwards compatibility with legacy
    inline JSONL tapes), and flat content-addressed `blobs/` spills for
    payloads, `plugin_state` values, and `model` input messages/tools > 2 KiB.
-   **Branching & Inspection**: `read_tape_log`, `reconstruct_branch_from_path`,
    `resume_branch` (`BranchResume`), and `trace()`.
-   **Deterministic Replay & Script Export**: Zero-I/O `replay` and
    `run_replay` with per-plugin callback rerun verification, plus
    `export_tape_to_script_json` / `export_tape_path_to_script_json` to export
    recorded branches into declarative `script:<path>` JSON fixtures.
-   **Retention, CLI & Pruning**: `TapeRetentionConfig` (loads `[tape]` from
    `.toml`, `.json`, or `.jsonc` via
    `impromptu_core::pkg::runtime::parse_config_str`), `prune_tapes`, and
    `prune_tapes_on_startup`. Proactive insights (`Lightbulb`, friction
    diagnosis, dream distillation, and skill telemetry/prune-audit) live in
    `packages/insights/` (`impromptu_insights`, querying `tape/*` JSON-RPC).
-   **Opt-In Live Agent Traces (`sqlite`: `TraceDb` & `TapeTrajectory`)**:
    `default = []` keeps `impromptu_tape` 100% `rusqlite`-free and
    `impromptu_store`-free while exporting pure `tape/*` wire DTOs
    (`TraceEntry`, `SkillUsageItem`, `SkillUsageRecord`, `SkillUsageSummary`,
    `format_skill_usage`, `traces_db_path_for_store`, `truncate_utf8_bytes`).
    With `features = ["sqlite"]`, exposes `impromptu_tape::trace_db::{TraceDb,
    TapeTrajectory, TrajectoryRecorder, MAX_TRACES_PER_AGENT,
    MAX_SUMMARY_TRACES_PER_AGENT}` (`traces.db`, SQLite WAL `agent_traces` with
    `latest_seq` / `since_seq` / `since` / `tail`, two-tier per-agent retention
    of `2000` streaming/detail rows vs. `20_000` summary rows, and
    telemetry-preserving `step.done` payload compaction + indexed `skill_usage`
    tables) alongside the coalescing `TapeTrajectory` runtime observer
    (`src/trace_db.rs`, priority `i32::MAX`) decoupled from `packages/skills` and
    coordination `store.db`, plus the `trajectory` UI widget
    (`assets/widget.ts`) with `All` / `Errors & Tools` / `Responses` trace
    filter chips.

## Usage

```rust
use impromptu::{spawn, Context, Turn};
use impromptu_tape::{replay, Tape};
use std::path::Path;
use std::sync::Arc;

let mut ctx = Context::new(model)
    .with_system_prompt("Recorded run");
Turn::default().register(&mut ctx);
Tape::new("/tmp/session.jsonl").attach(&mut ctx);
let _out: String = spawn(&ctx, "hello").await?;
let tape = Path::new("/tmp/session.jsonl");
let mut rctx = Context::default();
impromptu_turn::Turn::default().register(&mut rctx);
let report = replay(&mut rctx, tape, None).await?;
assert!(report.mismatches.is_empty());
```

## Build & Test

-   Library & binary targets: `:impromptu_tape` + `:impromptu-tape`
    (`plugin.toml`, `impromptu_core`, `impromptu_store`, `rusqlite`, `chrono`,
    `hex`, `serde`, `serde_json`, `sha2`, `tokio`, `tokio_util`, `walkdir`)
-   Behavioral tests: `:tape_test` (`tests/tape_test.rs`,
    `tests/friction_test.rs`, `tests/oop_tape_test.rs`,
    `tests/replay_events_test.rs`, `tests/retention_test.rs`,
    `tests/spawn_replay_test.rs`, `tests/trace_db_test.rs`,
    `tests/trace_test.rs`)
