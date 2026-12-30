//! Multi-workload compaction strategy evaluation suite, quality/cache-hit scorecard, and
//! [`EvalRecord`] projection built atop `impromptu_compaction::strategies`.

use crate::{write_atomic_file, EvalRecord, TaskKind, TelemetrySummary};
use impromptu_compaction::strategies::{
    benchmark_compaction_strategies, default_benchmark_cases, CompactionBenchmarkCase,
    CompactionStrategy, StrategyBenchmarkMetrics,
};
use impromptu_compaction::CompactionConfig;
use impromptu_core::agent::{Message, ToolCall, ToolResult};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fmt::Write as _;
use std::path::Path;

/// Configuration and pass-gate thresholds for [`run_compaction_eval`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionEvalConfig {
    pub cases: Vec<CompactionBenchmarkCase>,
    pub base_cfg: CompactionConfig,
    /// Optional multiplier applied to each workload's `threshold_tokens` (e.g. `0.75` for tighter
    /// budgets). Values `<= 0.0` fall back to `1.0`.
    pub threshold_scale: f64,
    pub min_signal_recall: f64,
    pub min_prefix_cache_hit_rate: f64,
    pub require_budget_compliance: bool,
    pub require_tool_pairing: bool,
    pub require_system_and_tools: bool,
}

impl Default for CompactionEvalConfig {
    fn default() -> Self {
        Self {
            cases: compaction_eval_workloads(),
            base_cfg: CompactionConfig::default(),
            threshold_scale: 1.0,
            min_signal_recall: 0.5,
            min_prefix_cache_hit_rate: 0.0,
            require_budget_compliance: true,
            require_tool_pairing: true,
            require_system_and_tools: true,
        }
    }
}

/// Single `(strategy, workload)` outcome enriched with budget compliance and pass verdict.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionCaseOutcome {
    pub metrics: StrategyBenchmarkMetrics,
    pub threshold_tokens: u32,
    pub budget_compliant: bool,
    pub passed: bool,
    pub failure_reasons: Vec<String>,
}

/// Aggregated scorecard row for a single [`CompactionStrategy`] across all workloads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionStrategyScore {
    pub strategy: CompactionStrategy,
    pub cases: usize,
    pub passed: usize,
    pub pass_rate: f64,
    pub budget_compliance_rate: f64,
    pub avg_compression_ratio: f64,
    pub avg_prefix_cache_hit_rate: f64,
    pub avg_retained_signal_recall: f64,
    pub avg_output_tokens: f64,
    pub median_elapsed_us: u64,
    pub p95_elapsed_us: u64,
    pub all_tool_pairings_valid: bool,
    pub all_system_and_tools_preserved: bool,
}

/// Complete comparative evaluation scorecard across all [`CompactionStrategy::ALL`] strategies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionScorecard {
    pub workload_names: Vec<String>,
    pub threshold_scale: f64,
    pub outcomes: Vec<CompactionCaseOutcome>,
    pub strategies: Vec<CompactionStrategyScore>,
}

fn tc(id: &str, name: &str, args: serde_json::Value) -> ToolCall {
    ToolCall { id: id.into(), name: name.into(), args, signature: None }
}

fn tr_ok(id: &str, name: &str, out: impl Into<String>) -> ToolResult {
    ToolResult { id: id.into(), name: name.into(), output: Ok(out.into()), parts: Vec::new() }
}

fn tr_err(id: &str, name: &str, err: impl Into<String>) -> ToolResult {
    ToolResult { id: id.into(), name: name.into(), output: Err(err.into()), parts: Vec::new() }
}

fn model_call_msg(text: &str, calls: Vec<ToolCall>) -> Message {
    Message { role: "model".into(), content: text.into(), calls, ..Default::default() }
}

fn tool_res_msg(results: Vec<ToolResult>) -> Message {
    Message { role: "user".into(), results, ..Default::default() }
}

/// Builds 5 deterministic multi-turn workloads exercising coding debugging, long-session
/// directive preservation, large-prompt prefix cache pinning, error recovery & tool pairing,
/// and tight token-budget compression stress.
pub fn compaction_eval_workloads() -> Vec<CompactionBenchmarkCase> {
    let mut cases = default_benchmark_cases();
    let std_tools = vec![
        json!({"name": "read_file", "parameters": {"type": "object"}}),
        json!({"name": "edit_file", "parameters": {"type": "object"}}),
        json!({"name": "run_shell_command", "parameters": {"type": "object"}}),
        json!({"name": "grep", "parameters": {"type": "object"}}),
    ];

    // 2. Directive preservation under heavy multi-turn tool noise.
    let mut dir_msgs = vec![
        Message::user(
            "CRITICAL DIRECTIVE: Never edit core/src/lib.rs, keep zero new crates, and preserve \
             exact public symbol `eval_compaction_gate`.",
        ),
        model_call_msg(
            "Acknowledged. Inspecting packages/compaction/src/strategies.rs.",
            vec![tc(
                "d1",
                "read_file",
                json!({"file_path": "packages/compaction/src/strategies.rs"}),
            )],
        ),
        tool_res_msg(vec![tr_ok(
            "d1",
            "read_file",
            "pub fn eval_compaction_gate() -> bool { true }",
        )]),
    ];
    for i in 0..9 {
        dir_msgs.push(model_call_msg(
            &format!("Scanning log shard {i}"),
            vec![tc(&format!("dl{i}"), "grep", json!({"pattern": format!("shard_{i}")}))],
        ));
        dir_msgs.push(tool_res_msg(vec![tr_ok(
            &format!("dl{i}"),
            "grep",
            if i < 6 {
                format!("shard_{i} matches: {}", "log_entry_ok ".repeat(180))
            } else {
                format!("shard_{i} matches: 2 hits (clean)")
            },
        )]));
    }
    dir_msgs.push(Message::user("Summarize plan while obeying all directives above."));
    cases.push(CompactionBenchmarkCase {
        name: "directive_preservation_long_session".into(),
        system_prompt: "You are a disciplined autonomous engineer who obeys owner directives."
            .into(),
        tools: std_tools.clone(),
        messages: dir_msgs,
        // Keep below the Tier-1-elided size (~1012 tokens) so all strategies exercise Tier-2.
        threshold_tokens: 950,
        pinned_prefix: 1,
        expected_signals: vec![
            "Never edit core/src/lib.rs".into(),
            "eval_compaction_gate".into(),
            "obeying all directives".into(),
        ],
    });

    // 3. Large system prompt + pinned multi-turn prefix for KV prefix cache stability.
    let large_sys = format!(
        "You are an autonomous coding agent. Operating handbook:\n{}",
        "Rule: verify every invariant deterministically before advancing stages.\n".repeat(45)
    );
    let mut cache_msgs = vec![
        Message::user("Audit cache stability across 10 tool calls in tools/eval/src/report.rs."),
        model_call_msg(
            "Reading tools/eval/src/report.rs baseline.",
            vec![tc("k0", "read_file", json!({"file_path": "tools/eval/src/report.rs"}))],
        ),
        tool_res_msg(vec![tr_ok("k0", "read_file", "pub fn build_report() { /* baseline */ }")]),
        Message::user("Confirmed baseline. Now run the 10-step sweep without breaking prefix."),
    ];
    for i in 0..10 {
        cache_msgs.push(model_call_msg(
            &format!("Sweep step {i}"),
            vec![tc(
                &format!("kc{i}"),
                "run_shell_command",
                json!({"command": format!("verify --step {i}")}),
            )],
        ));
        cache_msgs.push(tool_res_msg(vec![tr_ok(
            &format!("kc{i}"),
            "run_shell_command",
            if i < 7 {
                format!("step {i} ok: {}", "metric=ok ".repeat(220))
            } else {
                format!("step {i} ok: pass")
            },
        )]));
    }
    cache_msgs.push(Message::user("Report prefix cache-hit rate and final status."));
    cases.push(CompactionBenchmarkCase {
        name: "cache_prefix_pinning_large_prompt".into(),
        system_prompt: large_sys,
        tools: std_tools.clone(),
        messages: cache_msgs,
        // Keep below the Tier-1-elided size (~2004 tokens) so all strategies exercise Tier-2.
        threshold_tokens: 1800,
        pinned_prefix: 4,
        expected_signals: vec![
            "tools/eval/src/report.rs".into(),
            "build_report".into(),
            "prefix cache-hit rate".into(),
        ],
    });

    // 4. Error recovery & multi-call tool pairing integrity.
    let mut err_msgs =
        vec![Message::user("Fix failing `sanitize_test` without mutating caller messages.")];
    for i in 0..6 {
        err_msgs.push(model_call_msg(
            &format!("Batching parallel inspect & test {i}"),
            vec![
                tc(&format!("ea{i}"), "read_file", json!({"file_path": format!("src/mod_{i}.rs")})),
                tc(
                    &format!("eb{i}"),
                    "run_shell_command",
                    json!({"command": format!("cargo test mod_{i}")}),
                ),
            ],
        ));
        let res_b = if i == 2 {
            tr_err(
                &format!("eb{i}"),
                "run_shell_command",
                "error[E0308]: mismatched types in wire_sanitizer_fix_42",
            )
        } else if i < 3 {
            tr_ok(&format!("eb{i}"), "run_shell_command", format!("ok {i}: {}", "z".repeat(2200)))
        } else {
            tr_ok(&format!("eb{i}"), "run_shell_command", format!("ok {i}: 0 failures"))
        };
        err_msgs.push(tool_res_msg(vec![
            tr_ok(
                &format!("ea{i}"),
                "read_file",
                if i < 3 {
                    format!("fn mod_{i}() {{ /* {} */ }}", "y".repeat(600))
                } else {
                    format!("fn mod_{i}() {{ /* clean */ }}")
                },
            ),
            res_b,
        ]));
    }
    err_msgs.push(Message::user("Confirm `wire_sanitizer_fix_42` passes and ship."));
    cases.push(CompactionBenchmarkCase {
        name: "error_recovery_and_tool_pairing".into(),
        system_prompt: "You are a Rust verification agent.".into(),
        tools: std_tools.clone(),
        messages: err_msgs,
        // Keep below the Tier-1-elided size (~1247 tokens) so all strategies exercise Tier-2.
        threshold_tokens: 1100,
        pinned_prefix: 1,
        expected_signals: vec![
            "sanitize_test".into(),
            "wire_sanitizer_fix_42".into(),
            "passes and ship".into(),
        ],
    });

    // 5. Tight token-budget stress workload.
    let mut tight_msgs = vec![Message::user(
        "Compress a huge build log under a strict 950-token ceiling while retaining root cause `ERR_OOM_991`.",
    )];
    for i in 0..10 {
        tight_msgs.push(model_call_msg(
            &format!("Checking build shard {i}"),
            vec![tc(
                &format!("tb{i}"),
                "run_shell_command",
                json!({"command": format!("cargo test shard_{i}")}),
            )],
        ));
        let out = if i == 4 {
            "FATAL: ERR_OOM_991 in worker_pool.rs:204".to_string()
        } else if i < 7 {
            format!("INFO shard {i}: {}", "passed_target ".repeat(240))
        } else {
            format!("INFO shard {i}: ok")
        };
        tight_msgs.push(tool_res_msg(vec![tr_ok(&format!("tb{i}"), "run_shell_command", out)]));
    }
    tight_msgs.push(Message::user("Emit concise root-cause patch summary for ERR_OOM_991."));
    cases.push(CompactionBenchmarkCase {
        name: "tight_token_budget_stress".into(),
        system_prompt: "You are a concise build-triage agent.".into(),
        tools: std_tools,
        messages: tight_msgs,
        threshold_tokens: 950,
        pinned_prefix: 1,
        expected_signals: vec!["ERR_OOM_991".into(), "root-cause patch summary".into()],
    });

    cases
}

fn percentile_u64(sorted: &[u64], pct: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (((sorted.len() - 1) as f64) * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Runs all 4 [`CompactionStrategy`] candidates across `cfg.cases` and computes the comparative
/// quality, cache-hit, budget-compliance, and latency scorecard.
pub fn run_compaction_eval(cfg: &CompactionEvalConfig) -> CompactionScorecard {
    let scale = if cfg.threshold_scale.is_finite() && cfg.threshold_scale > 0.0 {
        cfg.threshold_scale
    } else {
        1.0
    };
    let scaled_cases: Vec<CompactionBenchmarkCase> = cfg
        .cases
        .iter()
        .cloned()
        .map(|mut c| {
            c.threshold_tokens = ((c.threshold_tokens as f64) * scale).round().max(128.0) as u32;
            c
        })
        .collect();
    let workload_names: Vec<String> = scaled_cases.iter().map(|c| c.name.clone()).collect();
    let thresholds: std::collections::HashMap<&str, u32> =
        scaled_cases.iter().map(|c| (c.name.as_str(), c.threshold_tokens)).collect();

    let raw_report = benchmark_compaction_strategies(&scaled_cases, &cfg.base_cfg);
    let mut outcomes = Vec::with_capacity(raw_report.results.len());
    for m in raw_report.results {
        let threshold_tokens = *thresholds.get(m.case_name.as_str()).unwrap_or(&u32::MAX);
        let budget_compliant = m.output_tokens <= threshold_tokens;
        let mut failures = Vec::new();
        if cfg.require_tool_pairing && !m.tool_pairing_valid {
            failures.push("invalid_tool_pairing".into());
        }
        if cfg.require_system_and_tools && !m.system_and_tools_preserved {
            failures.push("system_or_tools_mutated".into());
        }
        if cfg.require_budget_compliance && !budget_compliant {
            failures.push(format!("over_budget({}>{threshold_tokens})", m.output_tokens));
        }
        if m.retained_signal_recall + f64::EPSILON < cfg.min_signal_recall {
            failures.push(format!(
                "low_signal_recall({:.2}<{:.2})",
                m.retained_signal_recall, cfg.min_signal_recall
            ));
        }
        if m.prefix_cache_hit_rate + f64::EPSILON < cfg.min_prefix_cache_hit_rate {
            failures.push(format!(
                "low_cache_hit({:.2}<{:.2})",
                m.prefix_cache_hit_rate, cfg.min_prefix_cache_hit_rate
            ));
        }
        let passed = failures.is_empty();
        outcomes.push(CompactionCaseOutcome {
            metrics: m,
            threshold_tokens,
            budget_compliant,
            passed,
            failure_reasons: failures,
        });
    }

    let mut strategies = Vec::with_capacity(CompactionStrategy::ALL.len());
    for strategy in CompactionStrategy::ALL {
        let rows: Vec<&CompactionCaseOutcome> =
            outcomes.iter().filter(|o| o.metrics.strategy == strategy).collect();
        let cases = rows.len();
        let n = cases.max(1) as f64;
        let passed = rows.iter().filter(|r| r.passed).count();
        let budget_ok = rows.iter().filter(|r| r.budget_compliant).count();
        let mut lat: Vec<u64> = rows.iter().map(|r| r.metrics.elapsed_us).collect();
        lat.sort_unstable();
        strategies.push(CompactionStrategyScore {
            strategy,
            cases,
            passed,
            pass_rate: passed as f64 / n,
            budget_compliance_rate: budget_ok as f64 / n,
            avg_compression_ratio: rows.iter().map(|r| r.metrics.compression_ratio).sum::<f64>()
                / n,
            avg_prefix_cache_hit_rate: rows
                .iter()
                .map(|r| r.metrics.prefix_cache_hit_rate)
                .sum::<f64>()
                / n,
            avg_retained_signal_recall: rows
                .iter()
                .map(|r| r.metrics.retained_signal_recall)
                .sum::<f64>()
                / n,
            avg_output_tokens: rows.iter().map(|r| r.metrics.output_tokens as f64).sum::<f64>() / n,
            median_elapsed_us: percentile_u64(&lat, 0.50),
            p95_elapsed_us: percentile_u64(&lat, 0.95),
            all_tool_pairings_valid: rows.iter().all(|r| r.metrics.tool_pairing_valid),
            all_system_and_tools_preserved: rows
                .iter()
                .all(|r| r.metrics.system_and_tools_preserved),
        });
    }

    CompactionScorecard { workload_names, threshold_scale: scale, outcomes, strategies }
}

impl CompactionScorecard {
    /// Projects every `(strategy, workload)` measurement into a standard [`EvalRecord`] so
    /// compaction benchmarks plug directly into `eval report`, `eval grid`, and `eval compare`.
    pub fn to_eval_records(&self, run_id: &str) -> Vec<EvalRecord> {
        self.outcomes
            .iter()
            .map(|o| {
                let m = &o.metrics;
                let cached_tok = ((m.input_tokens as f64) * m.prefix_cache_hit_rate).round() as u64;
                EvalRecord {
                    run_id: run_id.to_string(),
                    task_id: m.case_name.clone(),
                    kind: TaskKind::default(),
                    candidate_id: m.strategy.as_str().to_string(),
                    trial: 1,
                    passed: o.passed,
                    setup_ok: true,
                    candidate_exit_code: Some(0),
                    grade_exit_code: Some(if o.passed { 0 } else { 1 }),
                    timed_out: false,
                    wall_ms: m.elapsed_us.div_ceil(1000),
                    artifact_dir: String::new(),
                    error: if o.failure_reasons.is_empty() {
                        None
                    } else {
                        Some(o.failure_reasons.join("; "))
                    },
                    telemetry: TelemetrySummary {
                        tokens_in: Some(m.input_tokens as u64),
                        tokens_cached: Some(cached_tok),
                        tokens_out: Some(m.output_tokens as u64),
                        cost_usd: None,
                        turns: Some(m.input_messages as u64),
                        tape_path: None,
                        trajectory_path: None,
                        ..Default::default()
                    },
                    ..EvalRecord::default()
                }
            })
            .collect()
    }
}

/// Renders a comparative human-readable scorecard table across all strategies and workloads.
pub fn format_compaction_scorecard(sc: &CompactionScorecard) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Compaction Strategy Scorecard ({} workloads, threshold_scale={:.2})",
        sc.workload_names.len(),
        sc.threshold_scale
    );
    let _ = writeln!(
        out,
        "{:<22} {:>6} {:>7} {:>8} {:>9} {:>8} {:>8} {:>9} {:>6}",
        "Strategy",
        "Pass",
        "Budget",
        "CompRat",
        "CacheHit",
        "SigRec",
        "OutTok",
        "Med/P95us",
        "Valid"
    );
    let _ = writeln!(out, "{}", "-".repeat(93));
    for s in &sc.strategies {
        let valid = if s.all_tool_pairings_valid && s.all_system_and_tools_preserved {
            "ok"
        } else {
            "FAIL"
        };
        let _ = writeln!(
            out,
            "{:<22} {:>2}/{:<3} {:>6.0}% {:>7.2}x {:>8.1}% {:>7.1}% {:>8.0} {:>4}/{:<4} {:>6}",
            s.strategy.as_str(),
            s.passed,
            s.cases,
            s.budget_compliance_rate * 100.0,
            s.avg_compression_ratio,
            s.avg_prefix_cache_hit_rate * 100.0,
            s.avg_retained_signal_recall * 100.0,
            s.avg_output_tokens,
            s.median_elapsed_us,
            s.p95_elapsed_us,
            valid,
        );
    }
    let _ = writeln!(out, "\nPer-Workload Breakdown:");
    let _ = writeln!(
        out,
        "{:<36} {:<22} {:>7} {:>8} {:>8} {:>7} {:>5}",
        "Workload", "Strategy", "Out/Thr", "CacheHit", "SigRec", "Elapsed", "Pass"
    );
    let _ = writeln!(out, "{}", "-".repeat(99));
    for o in &sc.outcomes {
        let m = &o.metrics;
        let _ = writeln!(
            out,
            "{:<36} {:<22} {:>3}/{:<3} {:>7.1}% {:>7.1}% {:>5}us {:>5}",
            m.case_name,
            m.strategy.as_str(),
            m.output_tokens,
            o.threshold_tokens,
            m.prefix_cache_hit_rate * 100.0,
            m.retained_signal_recall * 100.0,
            m.elapsed_us,
            if o.passed { "PASS" } else { "FAIL" },
        );
    }
    out
}

/// Atomically writes `results.jsonl` (standard [`EvalRecord`]s), `scorecard.json`, and
/// `scorecard.txt` into `out_dir`.
pub fn write_compaction_eval_artifacts(
    out_dir: &Path,
    run_id: &str,
    scorecard: &CompactionScorecard,
) -> Result<(), String> {
    let records = scorecard.to_eval_records(run_id);
    let mut jsonl = String::new();
    for rec in &records {
        let line = serde_json::to_string(rec).map_err(|e| e.to_string())?;
        jsonl.push_str(&line);
        jsonl.push('\n');
    }
    write_atomic_file(&out_dir.join("results.jsonl"), jsonl.as_bytes())?;
    let sc_json = serde_json::to_string_pretty(scorecard).map_err(|e| e.to_string())?;
    write_atomic_file(&out_dir.join("scorecard.json"), sc_json.as_bytes())?;
    let sc_txt = format_compaction_scorecard(scorecard);
    write_atomic_file(&out_dir.join("scorecard.txt"), sc_txt.as_bytes())?;
    Ok(())
}
