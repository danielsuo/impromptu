//! Behavioral tests for the multi-workload compaction evaluation suite & scorecard.

use impromptu_compaction::strategies::CompactionStrategy;
use impromptu_eval::{
    build_report, compaction_eval_workloads, format_compaction_scorecard, format_report,
    read_records, run_compaction_eval, write_compaction_eval_artifacts, CompactionEvalConfig,
    CompactionScorecard,
};
use std::process::Command;

#[test]
fn compaction_suite_evaluates_all_strategies_and_verifies_cache_and_quality_invariants() {
    let workloads = compaction_eval_workloads();
    assert_eq!(workloads.len(), 5, "expected 5 deterministic compaction eval workloads");

    let sc = run_compaction_eval(&CompactionEvalConfig::default());
    assert_eq!(sc.strategies.len(), CompactionStrategy::ALL.len());
    assert_eq!(sc.outcomes.len(), workloads.len() * CompactionStrategy::ALL.len());

    for s in &sc.strategies {
        assert!(
            s.all_tool_pairings_valid,
            "strategy {} produced invalid tool pairing",
            s.strategy.as_str()
        );
        assert!(
            s.all_system_and_tools_preserved,
            "strategy {} mutated system prompt or tools prefix",
            s.strategy.as_str()
        );
        assert!(
            s.avg_compression_ratio > 0.0 && s.avg_compression_ratio <= 1.0,
            "strategy {} compression ratio out of range: {}",
            s.strategy.as_str(),
            s.avg_compression_ratio
        );
    }

    let score_for = |st: CompactionStrategy| {
        sc.strategies
            .iter()
            .find(|s| s.strategy == st)
            .expect("missing strategy")
    };
    let cache_pres = score_for(CompactionStrategy::CachePreserving);
    let checkpoint = score_for(CompactionStrategy::StructuredCheckpoint);
    let obs_mem = score_for(CompactionStrategy::ObservationalMemory);
    let evict = score_for(CompactionStrategy::TokenBudgetEviction);

    // CachePreserving must beat non-prefix-preserving strategies on prefix cache-hit rate.
    assert!(
        cache_pres.avg_prefix_cache_hit_rate > evict.avg_prefix_cache_hit_rate,
        "expected CachePreserving cache hit ({:.3}) > TokenBudgetEviction ({:.3})",
        cache_pres.avg_prefix_cache_hit_rate,
        evict.avg_prefix_cache_hit_rate
    );
    assert!(
        cache_pres.avg_prefix_cache_hit_rate > checkpoint.avg_prefix_cache_hit_rate,
        "expected CachePreserving cache hit ({:.3}) > StructuredCheckpoint ({:.3})",
        cache_pres.avg_prefix_cache_hit_rate,
        checkpoint.avg_prefix_cache_hit_rate
    );

    // Structured/observational summarization must preserve at least as much (and on coding/
    // directive workloads strictly more) signal than naive truncation/eviction.
    assert!(
        checkpoint.avg_retained_signal_recall >= evict.avg_retained_signal_recall,
        "StructuredCheckpoint recall ({:.3}) < TokenBudgetEviction ({:.3})",
        checkpoint.avg_retained_signal_recall,
        evict.avg_retained_signal_recall
    );
    assert!(
        obs_mem.avg_retained_signal_recall >= evict.avg_retained_signal_recall,
        "ObservationalMemory recall ({:.3}) < TokenBudgetEviction ({:.3})",
        obs_mem.avg_retained_signal_recall,
        evict.avg_retained_signal_recall
    );

    let table = format_compaction_scorecard(&sc);
    for st in CompactionStrategy::ALL {
        assert!(table.contains(st.as_str()), "table missing strategy {}", st.as_str());
    }
    for name in &sc.workload_names {
        assert!(table.contains(name), "table missing workload {name}");
    }
}

#[test]
fn compaction_scorecard_round_trips_through_eval_records_and_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let sc = run_compaction_eval(&CompactionEvalConfig::default());
    write_compaction_eval_artifacts(dir.path(), "run-compaction-test", &sc).unwrap();

    let results_path = dir.path().join("results.jsonl");
    let scorecard_json = dir.path().join("scorecard.json");
    let scorecard_txt = dir.path().join("scorecard.txt");
    assert!(results_path.exists());
    assert!(scorecard_json.exists());
    assert!(scorecard_txt.exists());

    // Standard `eval report` pipeline consumes emitted results.jsonl cleanly.
    let recs = read_records(&results_path).unwrap();
    assert_eq!(recs.len(), sc.outcomes.len());
    assert!(recs.iter().all(|r| r.telemetry.tokens_in.unwrap_or(0) > 0));
    assert!(recs.iter().all(|r| r.telemetry.tokens_out.unwrap_or(0) > 0));
    assert!(recs.iter().all(|r| r.telemetry.tokens_cached.is_some()));

    let report = build_report(&recs);
    assert_eq!(report.candidates.len(), CompactionStrategy::ALL.len());
    let rendered = format_report(&report);
    assert!(rendered.contains("cache_preserving"));
    assert!(rendered.contains("structured_checkpoint"));

    let parsed_sc: CompactionScorecard =
        serde_json::from_str(&std::fs::read_to_string(&scorecard_json).unwrap()).unwrap();
    assert_eq!(parsed_sc.strategies.len(), CompactionStrategy::ALL.len());
}

#[test]
fn eval_cli_compaction_bench_emits_json_and_artifacts() {
    let bin = crate::common::find_eval_binary();
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(bin)
        .args([
            "compaction-bench",
            "--json",
            "--out",
            dir.path().to_str().unwrap(),
        ])
        .output()
        .expect("spawn eval compaction-bench");
    assert!(
        out.status.success(),
        "eval compaction-bench failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: CompactionScorecard =
        serde_json::from_slice(&out.stdout).expect("valid JSON scorecard");
    assert_eq!(parsed.strategies.len(), 4);
    assert_eq!(parsed.workload_names.len(), 5);
    assert!(dir.path().join("results.jsonl").exists());
    assert!(dir.path().join("scorecard.json").exists());
    assert!(dir.path().join("scorecard.txt").exists());
}
