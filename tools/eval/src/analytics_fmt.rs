//! Markdown (Aux-ready) and CSV formatters for capability-routing and telemetry reports.

use crate::analytics::{CapabilityRoutingReport, ThroughputQualityReport};
use std::fmt::Write as _;

fn fmt_opt_secs(ms: Option<f64>) -> String {
    ms.map_or("-".into(), |v| format!("{:.1}s", v / 1000.0))
}

fn fmt_opt_num(v: Option<f64>, prec: usize) -> String {
    v.map_or("-".into(), |x| format!("{x:.prec$}"))
}

fn csv_escape(raw: &str) -> String {
    if raw.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", raw.replace('"', "\"\""))
    } else {
        raw.to_string()
    }
}

pub fn format_capability_matrix_markdown(r: &CapabilityRoutingReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Model Capability & Routing Report");
    let _ = writeln!(
        out,
        "\n- **Sample size:** {} record(s) across {} model(s) and {} task categor{}\n",
        r.total_records,
        r.models.len(),
        r.categories.len(),
        if r.categories.len() == 1 { "y" } else { "ies" }
    );
    let _ = writeln!(out, "## Routing Recommendations (What Model Should Do What)\n");
    let _ = writeln!(
        out,
        "| Category | Recommended Model | Fast/Budget Alt | Confidence | Trials | Rationale |"
    );
    let _ = writeln!(out, "|---|---|---|---|---:|---|");
    for rec in &r.recommendations {
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {} | {} | {} | {} |",
            rec.category,
            rec.recommended_model.as_deref().unwrap_or("none"),
            rec.fast_budget_model.as_deref().map_or("-".into(), |m| format!("`{m}`")),
            rec.confidence,
            rec.sample_trials,
            rec.rationale
        );
    }
    let _ = writeln!(out, "\n## Models x Task Categories Matrix\n");
    let _ = writeln!(
        out,
        "| Model | Category | Pass@1 | Passed/Trials | Med Wall | P95 Wall | Tok/Pass | Mean Cost | R1 Approve | Defects (P0/P1/P2/P3) |"
    );
    let _ = writeln!(out, "|---|---|---:|---:|---:|---:|---:|---:|---:|---|");
    for c in &r.matrix {
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {:.1}% | {}/{} | {:.1}s | {:.1}s | {} | {} | {} | {}/{}/{}/{} |",
            c.model,
            c.category,
            c.pass_at_1 * 100.0,
            c.passed,
            c.trials,
            c.wall_ms_median as f64 / 1000.0,
            c.wall_ms_p95 as f64 / 1000.0,
            fmt_opt_num(c.tokens_per_passed_task, 0),
            c.mean_cost_usd.map_or("-".into(), |v| format!("${v:.3}")),
            c.r1_approval_rate.map_or("-".into(), |v| format!("{:.0}%", v * 100.0)),
            c.defects_p0,
            c.defects_p1,
            c.defects_p2,
            c.defects_p3
        );
    }
    out
}

pub fn format_capability_matrix_csv(r: &CapabilityRoutingReport) -> String {
    let mut out = String::from(
        "model,category,candidate_ids,tasks,trials,passed,pass_at_1,pass_all_k,wall_ms_median,wall_ms_p95,mean_tokens_in,mean_tokens_cached,mean_tokens_out,mean_cost_usd,tokens_per_passed_task,reviewed_trials,mean_review_rounds,mean_rework_rounds,r1_approval_rate,defects_p0,defects_p1,defects_p2,defects_p3,weighted_defect_score\n",
    );
    let f = |o: Option<f64>, p: usize| o.map_or(String::new(), |v| format!("{v:.p$}"));
    for c in &r.matrix {
        let cands = c.candidate_ids.join(";");
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{:.4},{:.4},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            csv_escape(&c.model),
            csv_escape(c.category.as_str()),
            csv_escape(&cands),
            c.tasks,
            c.trials,
            c.passed,
            c.pass_at_1,
            c.pass_all_k,
            c.wall_ms_median,
            c.wall_ms_p95,
            f(c.mean_tokens_in, 1),
            f(c.mean_tokens_cached, 1),
            f(c.mean_tokens_out, 1),
            f(c.mean_cost_usd, 6),
            f(c.tokens_per_passed_task, 1),
            c.reviewed_trials,
            f(c.mean_review_rounds, 2),
            f(c.mean_rework_rounds, 2),
            f(c.r1_approval_rate, 4),
            c.defects_p0,
            c.defects_p1,
            c.defects_p2,
            c.defects_p3,
            f(c.weighted_defect_score, 2)
        );
    }
    out
}

pub fn format_telemetry_report_markdown(r: &ThroughputQualityReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Quality & Throughput Telemetry Report");
    let _ = writeln!(
        out,
        "\n- **Total runs:** {} | **Passed:** {} ({:.1}% pass@1) | **Med wall:** {:.1}s | **P95 wall:** {:.1}s",
        r.total_records,
        r.overall.passed,
        r.overall.pass_at_1 * 100.0,
        r.overall.wall_ms_median as f64 / 1000.0,
        r.overall.wall_ms_p95 as f64 / 1000.0
    );
    let _ = writeln!(out, "- **Overall bottleneck:** {}\n", r.overall.bottleneck.summary);

    let _ = writeln!(out, "## Candidate Phase & Efficiency Breakdown\n");
    let _ = writeln!(
        out,
        "| Candidate | Model | Pass@1 (P/N) | Med Wall | Boot | LLM Wait | Tool (Build/Test) | Rework | Queue/Coord | Tok/Pass | Cache Hit | Tool Err | Rework Rate | Dominant Bottleneck |"
    );
    let _ = writeln!(out, "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|");
    for s in &r.by_candidate {
        let tool_s = match (s.tool_ms_mean, s.build_test_ms_mean) {
            (Some(t), Some(b)) => format!("{:.1}s ({:.1}s)", t / 1000.0, b / 1000.0),
            (Some(t), None) => format!("{:.1}s", t / 1000.0),
            _ => "-".into(),
        };
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {:.1}% ({}/{}) | {:.1}s | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            s.label,
            s.model,
            s.pass_at_1 * 100.0,
            s.passed,
            s.trials,
            s.wall_ms_median as f64 / 1000.0,
            fmt_opt_secs(s.boot_ms_mean),
            fmt_opt_secs(s.llm_wait_ms_mean),
            tool_s,
            fmt_opt_secs(s.retry_rework_ms_mean),
            fmt_opt_secs(s.queue_overhead_ms_mean),
            fmt_opt_num(s.tokens_per_passed_task, 0),
            s.cache_hit_ratio.map_or("-".into(), |v| format!("{:.0}%", v * 100.0)),
            s.tool_error_rate_pct.map_or("-".into(), |v| format!("{v:.1}%")),
            s.rework_rate_pct.map_or("-".into(), |v| format!("{v:.0}%")),
            s.bottleneck.dominant_phase
        );
    }

    let _ = writeln!(out, "\n## Actionable Improvement Levers\n");
    for s in &r.by_candidate {
        let _ = writeln!(out, "- **`{}`** (`{}`): {}", s.label, s.model, s.bottleneck.summary);
        for l in &s.bottleneck.levers {
            let _ = writeln!(out, "  - {l}");
        }
    }

    if !r.overall.failure_taxonomy.is_empty() {
        let _ = writeln!(out, "\n## Failure & Outcome Taxonomy\n");
        let _ = writeln!(out, "| Outcome / Failure Category | Count | Share |");
        let _ = writeln!(out, "|---|---:|---:|");
        let n = r.total_records.max(1) as f64;
        for (k, v) in &r.overall.failure_taxonomy {
            let _ = writeln!(out, "| `{k}` | {v} | {:.1}% |", (*v as f64 * 100.0) / n);
        }
    }

    if !r.top_bottleneck_runs.is_empty() {
        let _ = writeln!(out, "\n## Top Slowest / Highest-Rework Runs\n");
        let _ = writeln!(
            out,
            "| Task | Candidate | Pass | Wall | Phase | LLM | Tool | Rework | Queue | Rev/Rew | ToolErr | TurnDenied | Outcome |"
        );
        let _ = writeln!(out, "|---|---|---|---:|---|---:|---:|---:|---:|---|---:|---:|---|");
        for row in &r.top_bottleneck_runs {
            let _ = writeln!(
                out,
                "| `{}` | `{}` | {} | {:.1}s | `{}` | {} | {} | {} | {} | {}/{} | {} | {} | `{}` |",
                row.task_id,
                row.candidate_id,
                if row.passed { "pass" } else { "fail" },
                row.wall_ms as f64 / 1000.0,
                row.dominant_phase,
                fmt_opt_secs(row.llm_wait_ms.map(|v| v as f64)),
                fmt_opt_secs(row.tool_ms.map(|v| v as f64)),
                fmt_opt_secs(row.retry_rework_ms.map(|v| v as f64)),
                fmt_opt_secs(row.queue_overhead_ms.map(|v| v as f64)),
                row.review_rounds,
                row.changes_requested_rounds,
                row.tool_errors,
                row.turn_denied,
                row.failure_category
            );
        }
    }
    out
}

pub fn format_telemetry_report_csv(r: &ThroughputQualityReport) -> String {
    let mut out = String::from(
        "label,model,trials,passed,pass_at_1,wall_ms_median,wall_ms_p95,boot_ms_mean,llm_wait_ms_mean,llm_wait_pct,ttft_ms_median,tool_ms_mean,tool_ms_pct,build_test_ms_mean,review_ms_mean,retry_rework_ms_mean,queue_overhead_ms_mean,queue_overhead_pct,tokens_per_passed_task,uncached_tokens_per_passed_task,cache_hit_ratio,mean_review_rounds,rework_rate_pct,defects_p0,defects_p1,defects_p2,defects_p3,tool_error_rate_pct,mean_cas_errors,mean_turn_denied,dominant_phase,dominant_quality_drag\n",
    );
    let f = |o: Option<f64>, p: usize| o.map_or(String::new(), |v| format!("{v:.p$}"));
    for s in std::iter::once(&r.overall).chain(r.by_candidate.iter()) {
        let _ = writeln!(
            out,
            "{},{},{},{},{:.4},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            csv_escape(&s.label),
            csv_escape(&s.model),
            s.trials,
            s.passed,
            s.pass_at_1,
            s.wall_ms_median,
            s.wall_ms_p95,
            f(s.boot_ms_mean, 1),
            f(s.llm_wait_ms_mean, 1),
            f(s.llm_wait_pct, 2),
            f(s.ttft_ms_median, 1),
            f(s.tool_ms_mean, 1),
            f(s.tool_ms_pct, 2),
            f(s.build_test_ms_mean, 1),
            f(s.review_ms_mean, 1),
            f(s.retry_rework_ms_mean, 1),
            f(s.queue_overhead_ms_mean, 1),
            f(s.queue_overhead_pct, 2),
            f(s.tokens_per_passed_task, 1),
            f(s.uncached_tokens_per_passed_task, 1),
            f(s.cache_hit_ratio, 4),
            f(s.mean_review_rounds, 2),
            f(s.rework_rate_pct, 2),
            s.defects_p0,
            s.defects_p1,
            s.defects_p2,
            s.defects_p3,
            f(s.tool_error_rate_pct, 2),
            f(s.mean_cas_errors, 2),
            f(s.mean_turn_denied, 2),
            csv_escape(&s.bottleneck.dominant_phase),
            csv_escape(&s.bottleneck.dominant_quality_drag)
        );
    }
    out
}
