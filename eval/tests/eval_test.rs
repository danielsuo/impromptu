//! Behavioral tests for `impromptu_eval` (`TASK.md`, trial lifecycle, timeout/teardown,
//! `env.exec`, `--resume`, telemetry parsing, `report`, `grid`, and the `eval` CLI binary).

mod common;

mod suite {
    mod analytics;
    mod compaction;
    mod grid;
    mod loader;
    mod report;
    mod runner;
    mod skill_suite;
    mod timeout_telemetry;
}
