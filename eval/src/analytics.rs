//! Model capability/routing analysis and quality/throughput telemetry reducers & formatters.

use crate::report::{avg_opt, wall_stats};
use crate::{
    CandidateSpec, EvalRecord, PhaseLatencyBreakdown, QualityTelemetry, Task, TaskCategory,
    TaskKind,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

#[derive(Debug, Clone, Default)]
pub struct EnrichedEvalRecord {
    pub record: EvalRecord,
    pub model: String,
    pub runner: Option<String>,
    pub category: TaskCategory,
    pub failure_category: String,
    pub boot_ms_hint: Option<u64>,
    pub tool_calls_hint: Option<u64>,
    pub tool_errors_hint: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CapabilityCell {
    pub model: String,
    pub category: TaskCategory,
    pub candidate_ids: Vec<String>,
    pub tasks: usize,
    pub trials: usize,
    pub passed: usize,
    pub pass_at_1: f64,
    pub pass_all_k: f64,
    pub wall_ms_median: u64,
    pub wall_ms_p95: u64,
    pub mean_tokens_in: Option<f64>,
    pub mean_tokens_cached: Option<f64>,
    pub mean_tokens_out: Option<f64>,
    pub mean_cost_usd: Option<f64>,
    pub tokens_per_passed_task: Option<f64>,
    pub reviewed_trials: usize,
    pub mean_review_rounds: Option<f64>,
    pub mean_rework_rounds: Option<f64>,
    pub r1_approval_rate: Option<f64>,
    pub defects_p0: u64,
    pub defects_p1: u64,
    pub defects_p2: u64,
    pub defects_p3: u64,
    pub weighted_defect_score: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingRecommendation {
    pub category: TaskCategory,
    pub recommended_model: Option<String>,
    pub fast_budget_model: Option<String>,
    pub confidence: String,
    pub sample_trials: usize,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapabilityRoutingReport {
    pub total_records: usize,
    pub models: Vec<String>,
    pub categories: Vec<TaskCategory>,
    pub matrix: Vec<CapabilityCell>,
    pub recommendations: Vec<RoutingRecommendation>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BottleneckAttribution {
    pub dominant_phase: String,
    pub dominant_quality_drag: String,
    pub summary: String,
    pub levers: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ThroughputGroupSummary {
    pub label: String,
    pub model: String,
    pub trials: usize,
    pub passed: usize,
    pub pass_at_1: f64,
    pub wall_ms_median: u64,
    pub wall_ms_p95: u64,
    pub wall_ms_mean: f64,
    pub boot_ms_mean: Option<f64>,
    pub llm_wait_ms_mean: Option<f64>,
    pub llm_wait_pct: Option<f64>,
    pub ttft_ms_median: Option<f64>,
    pub tool_ms_mean: Option<f64>,
    pub tool_ms_pct: Option<f64>,
    pub build_test_ms_mean: Option<f64>,
    pub review_ms_mean: Option<f64>,
    pub retry_rework_ms_mean: Option<f64>,
    pub retry_rework_pct: Option<f64>,
    pub queue_overhead_ms_mean: Option<f64>,
    pub queue_overhead_pct: Option<f64>,
    pub tokens_per_passed_task: Option<f64>,
    pub uncached_tokens_per_passed_task: Option<f64>,
    pub cache_hit_ratio: Option<f64>,
    pub thought_token_ratio: Option<f64>,
    pub mean_review_rounds: Option<f64>,
    pub rework_rate_pct: Option<f64>,
    pub defects_p0: u64,
    pub defects_p1: u64,
    pub defects_p2: u64,
    pub defects_p3: u64,
    pub tool_error_rate_pct: Option<f64>,
    pub mean_cas_errors: Option<f64>,
    pub mean_turn_denied: Option<f64>,
    pub mean_retry_loops: Option<f64>,
    pub failure_taxonomy: BTreeMap<String, usize>,
    pub bottleneck: BottleneckAttribution,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunBottleneckRow {
    pub task_id: String,
    pub candidate_id: String,
    pub trial: u32,
    pub model: String,
    pub category: TaskCategory,
    pub passed: bool,
    pub wall_ms: u64,
    pub failure_category: String,
    pub dominant_phase: String,
    pub llm_wait_ms: Option<u64>,
    pub tool_ms: Option<u64>,
    pub build_test_ms: Option<u64>,
    pub retry_rework_ms: Option<u64>,
    pub queue_overhead_ms: Option<u64>,
    pub review_rounds: u64,
    pub changes_requested_rounds: u64,
    pub tool_errors: u64,
    pub turn_denied: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThroughputQualityReport {
    pub total_records: usize,
    pub overall: ThroughputGroupSummary,
    pub by_candidate: Vec<ThroughputGroupSummary>,
    pub by_model: Vec<ThroughputGroupSummary>,
    pub top_bottleneck_runs: Vec<RunBottleneckRow>,
}

pub fn resolve_model_from_spec(spec: Option<&CandidateSpec>) -> Option<String> {
    let s = spec?;
    if let Some(m) = s.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        return Some(m.to_string());
    }
    for k in ["MODEL", "IMP_MODEL", "EVAL_MODEL"] {
        if let Some(m) = s.env.get(k).map(String::as_str).map(str::trim).filter(|m| !m.is_empty()) {
            return Some(m.to_string());
        }
    }
    let mut tokens = Vec::new();
    if let Some(cmd) = s.cmd.as_deref().or(s.command.as_deref()) {
        if let Some(parts) = shlex::split(cmd) {
            tokens.extend(parts);
        } else {
            tokens.extend(cmd.split_whitespace().map(str::to_string));
        }
    }
    tokens.extend(s.args.iter().cloned());
    for i in 0..tokens.len() {
        if let Some(val) = tokens[i].strip_prefix("--model=") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        } else if tokens[i] == "--model" {
            if let Some(next) = tokens.get(i + 1).map(String::as_str).map(str::trim) {
                if !next.is_empty() && !next.starts_with('-') {
                    return Some(next.to_string());
                }
            }
        }
    }
    None
}

pub fn classify_task_category(
    explicit_category: Option<&str>,
    kind: &TaskKind,
    tags: &[String],
    prompt_or_title: Option<&str>,
    channel: Option<&str>,
) -> TaskCategory {
    if let Some(raw) = explicit_category.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(cat) = TaskCategory::parse(raw) {
            return cat;
        }
    }
    for tag in tags {
        let t = tag.trim().to_ascii_lowercase();
        if let Some(rest) = t.strip_prefix("category:") {
            if let Ok(cat) = TaskCategory::parse(rest) {
                return cat;
            }
        }
    }
    let joined_tags = tags.iter().map(|s| s.to_ascii_lowercase()).collect::<Vec<_>>().join(" ");
    let text = format!(
        "{} {} {}",
        joined_tags,
        channel.unwrap_or("").to_ascii_lowercase(),
        prompt_or_title
            .unwrap_or("")
            .lines()
            .take(8)
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase()
    );
    let words: Vec<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    let has_any = |needles: &[&str]| {
        needles.iter().any(|n| {
            let nt = n.trim();
            if nt.len() <= 3 && !nt.contains(' ') {
                words.contains(&nt)
            } else {
                text.contains(nt)
            }
        })
    };
    if has_any(&["vision", "screenshot", "image", "multimodal", "cdp", "visual"]) {
        if has_any(&["ui", "widget", "css", "layout", "modal", "browser", "component"]) {
            return TaskCategory::Ui;
        }
        return TaskCategory::Vision;
    }
    if has_any(&["ui", "frontend", "widget", "css", "html", "component", "dashboard", "panel", "drawer", "tmux"]) {
        return TaskCategory::Ui;
    }
    if has_any(&["review", "pr-review", "code-review", "audit", "diff review"]) {
        return TaskCategory::Review;
    }
    if has_any(&["debug", "triage", "investigate", "diagnose", "incident", "failure", "error", "hook", "bug"]) {
        return TaskCategory::DebuggingTriage;
    }
    if has_any(&["architecture", "design", "rfc", "spec", "explain", "walkthrough", "docs", "syntax"]) {
        return TaskCategory::ArchitectureDocs;
    }
    match kind {
        TaskKind::Code => TaskCategory::Coding,
        TaskKind::Response => TaskCategory::ArchitectureDocs,
        TaskKind::Agentic => TaskCategory::DebuggingTriage,
        TaskKind::Other(s) => TaskCategory::parse(s).unwrap_or(TaskCategory::Coding),
    }
}

pub fn classify_eval_failure_category(rec: &EvalRecord) -> String {
    if rec.passed {
        return "none".into();
    }
    if let Some(cat) = rec
        .telemetry
        .quality
        .as_ref()
        .and_then(|q| q.failure_category.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return cat.to_string();
    }
    if rec.timed_out || rec.candidate_exit_code == Some(124) {
        return "timeout".into();
    }
    if !rec.setup_ok {
        return "env_error".into();
    }
    let err_l = rec.error.as_deref().unwrap_or("").to_ascii_lowercase();
    if err_l.contains("429") || err_l.contains("quota") || err_l.contains("model") {
        return "model_error".into();
    }
    if err_l.contains("early_failure") || rec.candidate_exit_code.is_some_and(|c| c != 0) {
        return "harness_or_candidate_error".into();
    }
    "grade_fail".into()
}

pub fn enrich_eval_records(
    records: &[EvalRecord],
    tasks: Option<&BTreeMap<String, Task>>,
    candidates: Option<&BTreeMap<String, CandidateSpec>>,
) -> Vec<EnrichedEvalRecord> {
    records
        .iter()
        .map(|rec| {
            let spec = candidates.and_then(|m| m.get(&rec.candidate_id));
            let model = resolve_model_from_spec(spec).unwrap_or_else(|| "unknown".into());
            let runner = spec.and_then(|s| s.runner.clone());
            let task = tasks.and_then(|m| m.get(&rec.task_id));
            let channel = task.and_then(|t| {
                t.fm.source
                    .as_ref()
                    .and_then(|s| s.get("channel"))
                    .and_then(|v| v.as_str())
            });
            let category = match task {
                Some(t) => classify_task_category(
                    t.fm.category.as_deref(),
                    &t.fm.kind,
                    &t.fm.tags,
                    Some(&t.prompt),
                    channel,
                ),
                None => classify_task_category(None, &rec.kind, &[], Some(&rec.task_id), None),
            };
            let failure_category = classify_eval_failure_category(rec);
            let boot_ms_hint = rec.telemetry.phases.as_ref().and_then(|p| p.boot_ms);
            let tool_calls_hint = rec.telemetry.quality.as_ref().map(|q| q.tool_calls);
            let tool_errors_hint = rec.telemetry.quality.as_ref().map(|q| q.tool_errors);
            EnrichedEvalRecord {
                record: rec.clone(),
                model,
                runner,
                category,
                failure_category,
                boot_ms_hint,
                tool_calls_hint,
                tool_errors_hint,
            }
        })
        .collect()
}

fn agg_capability_cell(
    model: &str,
    category: &TaskCategory,
    rows: &[&EnrichedEvalRecord],
) -> CapabilityCell {
    let mut by_task = BTreeMap::<&str, (usize, usize)>::new();
    let mut cands = BTreeSet::new();
    for r in rows {
        let e = by_task.entry(&r.record.task_id).or_default();
        e.0 += usize::from(r.record.passed);
        e.1 += 1;
        cands.insert(r.record.candidate_id.clone());
    }
    let rec_refs: Vec<&EvalRecord> = rows.iter().map(|r| &r.record).collect();
    let (wall_ms_median, wall_ms_p95, _) = wall_stats(&rec_refs);
    let passed = rows.iter().filter(|r| r.record.passed).count();
    let n = by_task.len().max(1) as f64;
    let pass_at_1 = by_task.values().map(|&(p, t)| p as f64 / t as f64).sum::<f64>() / n;
    let pass_all_k = by_task.values().filter(|&&(p, t)| t > 0 && p == t).count() as f64 / n;

    let mean_tokens_in = avg_opt(rows.iter().map(|r| r.record.telemetry.tokens_in.map(|v| v as f64)));
    let mean_tokens_cached =
        avg_opt(rows.iter().map(|r| r.record.telemetry.tokens_cached.map(|v| v as f64)));
    let mean_tokens_out =
        avg_opt(rows.iter().map(|r| r.record.telemetry.tokens_out.map(|v| v as f64)));
    let mean_cost_usd = avg_opt(rows.iter().map(|r| r.record.telemetry.cost_usd));

    let total_tok: u64 = rows
        .iter()
        .map(|r| {
            r.record.telemetry.tokens_in.unwrap_or(0) + r.record.telemetry.tokens_out.unwrap_or(0)
        })
        .sum();
    let tokens_per_passed_task =
        (passed > 0 && total_tok > 0).then_some(total_tok as f64 / passed as f64);

    let rev_rows: Vec<&QualityTelemetry> = rows
        .iter()
        .filter_map(|r| r.record.telemetry.quality.as_ref())
        .filter(|q| q.review_rounds > 0)
        .collect();
    let reviewed_trials = rev_rows.len();
    let (mean_review_rounds, mean_rework_rounds, r1_approval_rate, weighted_defect_score) =
        if reviewed_trials > 0 {
            let rn = reviewed_trials as f64;
            let mr = rev_rows.iter().map(|q| q.review_rounds as f64).sum::<f64>() / rn;
            let mw =
                rev_rows.iter().map(|q| q.changes_requested_rounds as f64).sum::<f64>() / rn;
            let r1 = rev_rows.iter().filter(|q| q.changes_requested_rounds == 0).count() as f64 / rn;
            let wd = rev_rows
                .iter()
                .map(|q| {
                    q.defects_p0 as f64 * 10.0
                        + q.defects_p1 as f64 * 4.0
                        + q.defects_p2 as f64 * 1.5
                        + q.defects_p3 as f64 * 0.5
                })
                .sum::<f64>()
                / rn;
            (Some(mr), Some(mw), Some(r1), Some(wd))
        } else {
            (None, None, None, None)
        };
    let (mut p0, mut p1, mut p2, mut p3) = (0, 0, 0, 0);
    for r in rows {
        if let Some(q) = &r.record.telemetry.quality {
            p0 += q.defects_p0;
            p1 += q.defects_p1;
            p2 += q.defects_p2;
            p3 += q.defects_p3;
        }
    }

    CapabilityCell {
        model: model.into(),
        category: category.clone(),
        candidate_ids: cands.into_iter().collect(),
        tasks: by_task.len(),
        trials: rows.len(),
        passed,
        pass_at_1,
        pass_all_k,
        wall_ms_median,
        wall_ms_p95,
        mean_tokens_in,
        mean_tokens_cached,
        mean_tokens_out,
        mean_cost_usd,
        tokens_per_passed_task,
        reviewed_trials,
        mean_review_rounds,
        mean_rework_rounds,
        r1_approval_rate,
        defects_p0: p0,
        defects_p1: p1,
        defects_p2: p2,
        defects_p3: p3,
        weighted_defect_score,
    }
}

fn cell_efficiency_metric(c: &CapabilityCell) -> f64 {
    c.mean_cost_usd
        .filter(|&cost| cost > 0.0)
        .or(c.tokens_per_passed_task.map(|t| t / 1_000_000.0))
        .unwrap_or(c.wall_ms_median as f64 / 1000.0)
}

fn build_routing_rec(cat: &TaskCategory, cells: &[&CapabilityCell]) -> RoutingRecommendation {
    let total_trials: usize = cells.iter().map(|c| c.trials).sum();
    let mut passing: Vec<&CapabilityCell> = cells.iter().copied().filter(|c| c.passed > 0).collect();
    if passing.is_empty() {
        return RoutingRecommendation {
            category: cat.clone(),
            recommended_model: None,
            fast_budget_model: None,
            confidence: "low".into(),
            sample_trials: total_trials,
            rationale: format!(
                "0 passing trials across {total_trials} attempt(s) in {cat}; inspect failure taxonomy before routing."
            ),
        };
    }
    passing.sort_by(|a, b| {
        b.pass_at_1
            .total_cmp(&a.pass_at_1)
            .then_with(|| {
                a.weighted_defect_score
                    .unwrap_or(f64::MAX)
                    .total_cmp(&b.weighted_defect_score.unwrap_or(f64::MAX))
            })
            .then_with(|| cell_efficiency_metric(a).total_cmp(&cell_efficiency_metric(b)))
            .then_with(|| a.wall_ms_median.cmp(&b.wall_ms_median))
            .then_with(|| a.model.cmp(&b.model))
    });
    let best = passing[0];
    let budget = passing
        .iter()
        .copied()
        .filter(|c| c.model != best.model && c.pass_at_1 >= best.pass_at_1 * 0.85)
        .filter(|c| {
            let cheaper = match (c.mean_cost_usd.filter(|&x| x > 0.0), best.mean_cost_usd.filter(|&x| x > 0.0)) {
                (Some(a), Some(b)) => a < b * 0.90,
                _ => match (c.tokens_per_passed_task, best.tokens_per_passed_task) {
                    (Some(a), Some(b)) => a < b * 0.90,
                    _ => false,
                },
            };
            let faster = best.wall_ms_median > 0 && c.wall_ms_median <= (best.wall_ms_median * 85) / 100;
            cheaper || faster
        })
        .min_by(|a, b| cell_efficiency_metric(a).total_cmp(&cell_efficiency_metric(b)));

    let confidence = if best.trials >= 10 {
        "high"
    } else if best.trials >= 3 {
        "medium"
    } else {
        "low"
    };
    let mut rationale = format!(
        "pass@1={:.1}% ({}/{}), med={:.1}s",
        best.pass_at_1 * 100.0,
        best.passed,
        best.trials,
        best.wall_ms_median as f64 / 1000.0
    );
    if let Some(r1) = best.r1_approval_rate {
        let _ = write!(rationale, ", R1-approve={:.0}%", r1 * 100.0);
    }
    if let Some(tok) = best.tokens_per_passed_task {
        let _ = write!(rationale, ", tok/pass={:.0}", tok);
    }
    if let Some(b) = budget {
        let _ = write!(
            rationale,
            "; budget alt `{}` ({:.1}% pass@1, med={:.1}s)",
            b.model,
            b.pass_at_1 * 100.0,
            b.wall_ms_median as f64 / 1000.0
        );
    }
    RoutingRecommendation {
        category: cat.clone(),
        recommended_model: Some(best.model.clone()),
        fast_budget_model: budget.map(|b| b.model.clone()),
        confidence: confidence.into(),
        sample_trials: total_trials,
        rationale,
    }
}

pub fn build_capability_routing_report(records: &[EnrichedEvalRecord]) -> CapabilityRoutingReport {
    let mut by_key: BTreeMap<(String, TaskCategory), Vec<&EnrichedEvalRecord>> = BTreeMap::new();
    let (mut models, mut cats) = (BTreeSet::new(), BTreeSet::new());
    for r in records {
        models.insert(r.model.clone());
        cats.insert(r.category.clone());
        by_key.entry((r.model.clone(), r.category.clone())).or_default().push(r);
    }
    let matrix: Vec<CapabilityCell> = by_key
        .into_iter()
        .map(|((m, c), rows)| agg_capability_cell(&m, &c, &rows))
        .collect();
    let mut by_cat: BTreeMap<TaskCategory, Vec<&CapabilityCell>> = BTreeMap::new();
    for cell in &matrix {
        by_cat.entry(cell.category.clone()).or_default().push(cell);
    }
    let recommendations = by_cat
        .iter()
        .map(|(c, cs)| build_routing_rec(c, cs))
        .collect();
    CapabilityRoutingReport {
        total_records: records.len(),
        models: models.into_iter().collect(),
        categories: cats.into_iter().collect(),
        matrix,
        recommendations,
    }
}

fn agg_bottleneck(s: &ThroughputGroupSummary, build_tool_pct: Option<f64>) -> BottleneckAttribution {
    let phase_shares = [
        ("llm_wait", s.llm_wait_pct.unwrap_or(0.0)),
        ("tool_exec", s.tool_ms_pct.unwrap_or(0.0)),
        ("queue_overhead", s.queue_overhead_pct.unwrap_or(0.0)),
        (
            "boot",
            match (s.boot_ms_mean, s.wall_ms_mean) {
                (Some(b), w) if w > 0.0 => (b / w) * 100.0,
                _ => 0.0,
            },
        ),
    ];
    let (dom_phase, dom_pct) = phase_shares
        .into_iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap_or(("unknown", 0.0));
    let dominant_phase = if dom_pct > 0.0 {
        format!("{dom_phase} ({dom_pct:.1}%)")
    } else {
        "uninstrumented".into()
    };

    let rework_pct = s.rework_rate_pct.unwrap_or(0.0);
    let err_pct = s.tool_error_rate_pct.unwrap_or(0.0);
    let top_fail = s
        .failure_taxonomy
        .iter()
        .filter(|(k, _)| k.as_str() != "none")
        .max_by_key(|(_, v)| *v)
        .map(|(k, v)| format!("{k} ({v})"));

    let dominant_quality_drag = if s.defects_p0 + s.defects_p1 > 0 && rework_pct >= 20.0 {
        format!("review_rework ({rework_pct:.1}% rework, {} P0+P1)", s.defects_p0 + s.defects_p1)
    } else if err_pct >= 10.0 || s.mean_cas_errors.unwrap_or(0.0) >= 0.5 {
        format!("tool_or_cas_errors ({err_pct:.1}% err)")
    } else if let Some(tf) = &top_fail {
        tf.clone()
    } else {
        "low_drag".into()
    };

    let mut levers = Vec::new();
    if s.queue_overhead_pct.unwrap_or(0.0) >= 35.0 {
        levers.push(format!(
            "Queue/coordination overhead is {:.1}% of wall time (mean {:.1}s) — reduce polling/handoff/wake delays.",
            s.queue_overhead_pct.unwrap_or(0.0),
            s.queue_overhead_ms_mean.unwrap_or(0.0) / 1000.0
        ));
    }
    if s.llm_wait_pct.unwrap_or(0.0) >= 45.0 {
        levers.push(format!(
            "LLM inference wait is {:.1}% of wall time (med TTFT {}) — tighten prompt/context or route simpler slices to faster models.",
            s.llm_wait_pct.unwrap_or(0.0),
            s.ttft_ms_median.map_or("-".into(), |t| format!("{:.1}s", t / 1000.0))
        ));
    }
    if let (Some(bt), Some(pct)) = (s.build_test_ms_mean, build_tool_pct) {
        if pct >= 50.0 {
            levers.push(format!(
                "Build/test commands drive {pct:.0}% of tool time ({:.1}s/run) — scope test targets or offload builds.",
                bt / 1000.0
            ));
        }
    }
    if rework_pct >= 15.0 {
        levers.push(format!(
            "{rework_pct:.1}% of reviewed runs hit rework ({} P0, {} P1) — strengthen pre-review worker self-checks.",
            s.defects_p0, s.defects_p1
        ));
    }
    if s.mean_turn_denied.unwrap_or(0.0) >= 1.0 {
        levers.push(format!(
            "Mean {:.1} turn.denied events/run — reduce spurious wakeups or lock contention.",
            s.mean_turn_denied.unwrap_or(0.0)
        ));
    }
    if let Some(ch) = s.cache_hit_ratio {
        if ch < 0.40 {
            levers.push(format!(
                "Prompt cache hit ratio is low ({:.1}%) — stabilize static prefix ordering.",
                ch * 100.0
            ));
        }
    }
    if levers.is_empty() {
        levers.push("Balanced profile; monitor pass@1 vs tokens/pass as task volume scales.".into());
    }
    let summary = format!("{dominant_phase}; drag={dominant_quality_drag}");
    BottleneckAttribution { dominant_phase, dominant_quality_drag, summary, levers }
}

struct TokenEffStats {
    tokens_per_passed_task: Option<f64>,
    uncached_tokens_per_passed_task: Option<f64>,
    cache_hit_ratio: Option<f64>,
    thought_token_ratio: Option<f64>,
}

fn agg_token_efficiency(rows: &[&EnrichedEvalRecord], passed: usize) -> TokenEffStats {
    let (mut sum_in, mut sum_cached, mut sum_out, mut sum_thought) = (0u64, 0u64, 0u64, 0u64);
    let (mut has_tok, mut has_thought) = (false, false);
    for r in rows {
        if let (Some(i), Some(o)) = (r.record.telemetry.tokens_in, r.record.telemetry.tokens_out) {
            has_tok = true;
            sum_in = sum_in.saturating_add(i);
            sum_out = sum_out.saturating_add(o);
            sum_cached = sum_cached.saturating_add(r.record.telemetry.tokens_cached.unwrap_or(0));
        }
        if let Some(th) = r.record.telemetry.quality.as_ref().and_then(|q| q.tokens_thought) {
            has_thought = true;
            sum_thought = sum_thought.saturating_add(th);
        }
    }
    TokenEffStats {
        tokens_per_passed_task: (passed > 0 && has_tok)
            .then(|| sum_in.saturating_add(sum_out) as f64 / passed as f64),
        uncached_tokens_per_passed_task: (passed > 0 && has_tok)
            .then(|| sum_in.saturating_sub(sum_cached).saturating_add(sum_out) as f64 / passed as f64),
        cache_hit_ratio: (sum_in > 0).then(|| (sum_cached as f64 / sum_in as f64).min(1.0)),
        thought_token_ratio: (has_thought && sum_out > 0)
            .then(|| (sum_thought as f64 / sum_out as f64).min(1.0)),
    }
}

struct QualityAggStats {
    mean_review_rounds: Option<f64>,
    rework_rate_pct: Option<f64>,
    p0: u64,
    p1: u64,
    p2: u64,
    p3: u64,
    tool_error_rate_pct: Option<f64>,
    mean_cas_errors: Option<f64>,
    mean_turn_denied: Option<f64>,
    mean_retry_loops: Option<f64>,
}

fn agg_quality_stats(rows: &[&EnrichedEvalRecord]) -> QualityAggStats {
    let q_rows: Vec<&QualityTelemetry> =
        rows.iter().filter_map(|r| r.record.telemetry.quality.as_ref()).collect();
    let rev_rows: Vec<&QualityTelemetry> =
        q_rows.iter().copied().filter(|q| q.review_rounds > 0).collect();
    let mean_review_rounds = (!rev_rows.is_empty())
        .then(|| rev_rows.iter().map(|q| q.review_rounds as f64).sum::<f64>() / rev_rows.len() as f64);
    let rework_rate_pct = (!rev_rows.is_empty()).then(|| {
        rev_rows.iter().filter(|q| q.changes_requested_rounds > 0).count() as f64 * 100.0
            / rev_rows.len() as f64
    });
    let (mut p0, mut p1, mut p2, mut p3) = (0, 0, 0, 0);
    for q in &q_rows {
        p0 += q.defects_p0;
        p1 += q.defects_p1;
        p2 += q.defects_p2;
        p3 += q.defects_p3;
    }
    let tc_sum: u64 = rows
        .iter()
        .map(|r| r.record.telemetry.quality.as_ref().map(|q| q.tool_calls).or(r.tool_calls_hint).unwrap_or(0))
        .sum();
    let te_sum: u64 = rows
        .iter()
        .map(|r| r.record.telemetry.quality.as_ref().map(|q| q.tool_errors).or(r.tool_errors_hint).unwrap_or(0))
        .sum();
    QualityAggStats {
        mean_review_rounds,
        rework_rate_pct,
        p0,
        p1,
        p2,
        p3,
        tool_error_rate_pct: (tc_sum > 0).then_some(te_sum as f64 * 100.0 / tc_sum as f64),
        mean_cas_errors: avg_opt(rows.iter().map(|r| r.record.telemetry.quality.as_ref().map(|q| q.cas_errors as f64))),
        mean_turn_denied: avg_opt(rows.iter().map(|r| r.record.telemetry.quality.as_ref().map(|q| q.turn_denied as f64))),
        mean_retry_loops: avg_opt(rows.iter().map(|r| r.record.telemetry.quality.as_ref().map(|q| q.retry_loops as f64))),
    }
}

fn agg_throughput_group(
    label: &str,
    model: &str,
    rows: &[&EnrichedEvalRecord],
) -> ThroughputGroupSummary {
    let rec_refs: Vec<&EvalRecord> = rows.iter().map(|r| &r.record).collect();
    let (wall_ms_median, wall_ms_p95, wall_ms_mean) = wall_stats(&rec_refs);
    let passed = rows.iter().filter(|r| r.record.passed).count();
    let mut by_task = BTreeMap::<&str, (usize, usize)>::new();
    let mut failure_taxonomy = BTreeMap::<String, usize>::new();
    for r in rows {
        let e = by_task.entry(&r.record.task_id).or_default();
        e.0 += usize::from(r.record.passed);
        e.1 += 1;
        *failure_taxonomy.entry(r.failure_category.clone()).or_default() += 1;
    }
    let pass_at_1 = by_task.values().map(|&(p, t)| p as f64 / t as f64).sum::<f64>()
        / by_task.len().max(1) as f64;
    let ph = |f: fn(&PhaseLatencyBreakdown) -> Option<u64>| {
        avg_opt(rows.iter().map(|r| r.record.telemetry.phases.as_ref().and_then(f).map(|v| v as f64)))
    };
    let boot_ms_mean = avg_opt(
        rows.iter()
            .map(|r| r.record.telemetry.phases.as_ref().and_then(|p| p.boot_ms).or(r.boot_ms_hint).map(|v| v as f64)),
    );
    let (llm_wait_ms_mean, tool_ms_mean, build_test_ms_mean, review_ms_mean, retry_rework_ms_mean, queue_overhead_ms_mean) = (
        ph(|p| p.llm_wait_ms),
        ph(|p| p.tool_ms),
        ph(|p| p.build_test_ms),
        ph(|p| p.review_ms),
        ph(|p| p.retry_rework_ms),
        ph(|p| p.queue_overhead_ms),
    );
    let mut ttfts: Vec<u64> = rows
        .iter()
        .filter_map(|r| r.record.telemetry.phases.as_ref())
        .filter(|p| p.ttft_count > 0)
        .filter_map(|p| p.ttft_ms_sum.map(|s| s / p.ttft_count))
        .collect();
    ttfts.sort_unstable();
    let ttft_ms_median = (!ttfts.is_empty()).then(|| ttfts[ttfts.len() / 2] as f64);
    let pct_for = |f: fn(&PhaseLatencyBreakdown) -> Option<u64>| -> Option<f64> {
        let (mut p_sum, mut w_sum) = (0.0f64, 0.0f64);
        for r in rows {
            if r.record.wall_ms > 0 {
                if let Some(val) = r.record.telemetry.phases.as_ref().and_then(f) {
                    p_sum += val as f64;
                    w_sum += r.record.wall_ms as f64;
                }
            }
        }
        (w_sum > 0.0).then_some((p_sum / w_sum) * 100.0)
    };
    let build_tool_pct = {
        let (mut b_sum, mut t_sum) = (0.0f64, 0.0f64);
        for r in rows {
            if let Some(p) = &r.record.telemetry.phases {
                if let Some(tl) = p.tool_ms.filter(|&v| v > 0) {
                    t_sum += tl as f64;
                    if let Some(bt) = p.build_test_ms {
                        b_sum += bt.min(tl) as f64;
                    }
                }
            }
        }
        (t_sum > 0.0).then_some((b_sum / t_sum) * 100.0)
    };
    let tok = agg_token_efficiency(rows, passed);
    let qual = agg_quality_stats(rows);

    let mut summary = ThroughputGroupSummary {
        label: label.into(),
        model: model.into(),
        trials: rows.len(),
        passed,
        pass_at_1,
        wall_ms_median,
        wall_ms_p95,
        wall_ms_mean,
        boot_ms_mean,
        llm_wait_ms_mean,
        llm_wait_pct: pct_for(|p| p.llm_wait_ms),
        ttft_ms_median,
        tool_ms_mean,
        tool_ms_pct: pct_for(|p| p.tool_ms),
        build_test_ms_mean,
        review_ms_mean,
        retry_rework_ms_mean,
        retry_rework_pct: pct_for(|p| p.retry_rework_ms),
        queue_overhead_ms_mean,
        queue_overhead_pct: pct_for(|p| p.queue_overhead_ms),
        tokens_per_passed_task: tok.tokens_per_passed_task,
        uncached_tokens_per_passed_task: tok.uncached_tokens_per_passed_task,
        cache_hit_ratio: tok.cache_hit_ratio,
        thought_token_ratio: tok.thought_token_ratio,
        mean_review_rounds: qual.mean_review_rounds,
        rework_rate_pct: qual.rework_rate_pct,
        defects_p0: qual.p0,
        defects_p1: qual.p1,
        defects_p2: qual.p2,
        defects_p3: qual.p3,
        tool_error_rate_pct: qual.tool_error_rate_pct,
        mean_cas_errors: qual.mean_cas_errors,
        mean_turn_denied: qual.mean_turn_denied,
        mean_retry_loops: qual.mean_retry_loops,
        failure_taxonomy,
        bottleneck: BottleneckAttribution::default(),
    };
    summary.bottleneck = agg_bottleneck(&summary, build_tool_pct);
    summary
}

pub fn build_throughput_quality_report(records: &[EnrichedEvalRecord]) -> ThroughputQualityReport {
    let refs: Vec<&EnrichedEvalRecord> = records.iter().collect();
    let overall = agg_throughput_group("ALL", "all", &refs);

    let mut by_cand_map: BTreeMap<&str, Vec<&EnrichedEvalRecord>> = BTreeMap::new();
    let mut by_model_map: BTreeMap<&str, Vec<&EnrichedEvalRecord>> = BTreeMap::new();
    for r in records {
        by_cand_map.entry(&r.record.candidate_id).or_default().push(r);
        by_model_map.entry(&r.model).or_default().push(r);
    }
    let by_candidate = by_cand_map
        .into_iter()
        .map(|(cid, rs)| {
            let m = rs.first().map_or("unknown", |r| r.model.as_str());
            agg_throughput_group(cid, m, &rs)
        })
        .collect();
    let by_model = by_model_map
        .into_iter()
        .map(|(m, rs)| agg_throughput_group(m, m, &rs))
        .collect();

    let mut run_rows: Vec<RunBottleneckRow> = records
        .iter()
        .map(|r| {
            let ph = r.record.telemetry.phases.as_ref();
            let ql = r.record.telemetry.quality.as_ref();
            let dominant_phase = [
                ("llm_wait", ph.and_then(|p| p.llm_wait_ms).unwrap_or(0)),
                ("tool_exec", ph.and_then(|p| p.tool_ms).unwrap_or(0)),
                ("queue_overhead", ph.and_then(|p| p.queue_overhead_ms).unwrap_or(0)),
                ("boot", ph.and_then(|p| p.boot_ms).or(r.boot_ms_hint).unwrap_or(0)),
            ]
            .into_iter()
            .max_by_key(|(_, v)| *v)
            .filter(|(_, v)| *v > 0)
            .map_or("uninstrumented".into(), |(k, _)| k.into());

            RunBottleneckRow {
                task_id: r.record.task_id.clone(),
                candidate_id: r.record.candidate_id.clone(),
                trial: r.record.trial,
                model: r.model.clone(),
                category: r.category.clone(),
                passed: r.record.passed,
                wall_ms: r.record.wall_ms,
                failure_category: r.failure_category.clone(),
                dominant_phase,
                llm_wait_ms: ph.and_then(|p| p.llm_wait_ms),
                tool_ms: ph.and_then(|p| p.tool_ms),
                build_test_ms: ph.and_then(|p| p.build_test_ms),
                retry_rework_ms: ph.and_then(|p| p.retry_rework_ms),
                queue_overhead_ms: ph.and_then(|p| p.queue_overhead_ms),
                review_rounds: ql.map_or(0, |q| q.review_rounds),
                changes_requested_rounds: ql.map_or(0, |q| q.changes_requested_rounds),
                tool_errors: ql.map(|q| q.tool_errors).or(r.tool_errors_hint).unwrap_or(0),
                turn_denied: ql.map_or(0, |q| q.turn_denied),
            }
        })
        .collect();
    run_rows.sort_by(|a, b| {
        b.changes_requested_rounds
            .cmp(&a.changes_requested_rounds)
            .then_with(|| b.wall_ms.cmp(&a.wall_ms))
    });
    run_rows.truncate(20);

    ThroughputQualityReport {
        total_records: records.len(),
        overall,
        by_candidate,
        by_model,
        top_bottleneck_runs: run_rows,
    }
}

