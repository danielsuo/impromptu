//! Behavioral tests for `impromptu_eval` (`TASK.md`, trial lifecycle, timeout/teardown,
//! `env.exec`, `--resume`, telemetry parsing, `report`, `grid`, and the `eval` CLI binary).

mod common;

mod suite {
    mod ablate;
    mod analytics;
    mod compaction;
    mod grid;
    mod harbor;
    mod loader;
    mod protocol_spec;
    mod report;
    mod runner;
    mod skill_suite;
    mod stats;
    mod timeout_telemetry;
}
