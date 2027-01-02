//! Recompute-from-raw paired statistical comparison engine (`eval compare`).

use crate::harbor::parse_harbor_reward;
use crate::stats::{
    attribute_record_cost, compute_pareto_frontier_2d, compute_pareto_frontier_3d, exact_mcnemar,
    holm_bonferroni, paired_cluster_bootstrap_mean, paired_cluster_bootstrap_median,
    sorted_quantile, task_flake_index, unbiased_pass_at_k, unbiased_pass_pow_k, BootstrapCi,
    CompareGatePolicy, GateVerdict, McNemarResult, ParetoEntry, ParetoPoint, PriceSchedule,
    DEFAULT_STATS_SEED,
};
use crate::types::{parse_score_file, summarize_criteria, TrialOutcome};
use crate::{EvalGrid, EvalRecord, GridSliceQuery, MeteringSource};
use impromptu_core::agent::wire::UsageCostSource;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

/// Runs with `infra_censor_rate > 0.10` are marked `degraded`.
pub const DEGRADED_CENSOR_RATE_THRESHOLD: f64 = 0.10;

#[derive(Debug, Clone)]
pub struct CompareOptions {
    pub baseline_id: Option<String>,
    pub candidates: Vec<String>,
    pub k: usize,
    pub seed: u64,
    pub gate: CompareGatePolicy,
    pub price_schedule: Option<PriceSchedule>,
    pub model_by_candidate: BTreeMap<String, String>,
    /// When `true`, re-reads raw `score.json` or Harbor `logs/verifier/` outputs from each
    /// record's `artifact_dir` (when present on disk) and always recomputes dense scores from raw
    /// `CriterionResult`s rather than trusting cached summary fields.
    pub recompute_from_artifacts: bool,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            baseline_id: None,
            candidates: Vec::new(),
            k: 1,
            seed: DEFAULT_STATS_SEED,
            gate: CompareGatePolicy::default(),
            price_schedule: None,
            model_by_candidate: BTreeMap::new(),
            recompute_from_artifacts: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArmSummary {
    pub arm_id: String,
    pub tasks: usize,
    pub valid_trials: usize,
    pub passed_trials: usize,
    pub censored_trials: usize,
    pub infra_censor_rate: f64,
    pub degraded: bool,
    pub pass_at_1: f64,
    pub pass_at_k: Option<f64>,
    pub pass_pow_k: Option<f64>,
    pub dense_score_macro: Option<f64>,
    pub criterion_rate_pooled: Option<f64>,
    pub criterion_rate_macro: Option<f64>,
    pub criteria_passed: u64,
    pub criteria_total: u64,
    pub mean_cost_usd: Option<f64>,
    pub total_cost_usd: Option<f64>,
    pub cost_per_accepted_task: Option<f64>,
    pub tokens_per_accepted_task: Option<f64>,
    pub wall_ms_median: Option<f64>,
    pub mean_wall_s: Option<f64>,
    pub mean_tokens_total: Option<f64>,
    pub mean_uncached_tokens: Option<f64>,
    pub mean_turns: Option<f64>,
    pub mean_flake_index: Option<f64>,
    pub cost_sources: Vec<UsageCostSource>,
    pub metering_sources: Vec<MeteringSource>,
    /// Trials passed and graded per criterion id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub criteria: BTreeMap<String, (usize, usize)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairedArmComparison {
    pub baseline_id: String,
    pub candidate_id: String,
    pub shared_tasks: usize,
    pub k: usize,
    /// `"single_trial"` when every shared task has `n == 1` on both arms; otherwise
    /// `"pass_all_trials"` (bootstrap CIs are authoritative for `k > 1`).
    pub mcnemar_basis: String,
    pub mcnemar: McNemarResult,
    pub delta_pass_at_1: Option<BootstrapCi>,
    pub delta_pass_at_k: Option<BootstrapCi>,
    pub delta_pass_pow_k: Option<BootstrapCi>,
    pub delta_dense_score: Option<BootstrapCi>,
    pub delta_cost_usd: Option<BootstrapCi>,
    pub delta_wall_s: Option<BootstrapCi>,
    pub delta_wall_ms_median: Option<BootstrapCi>,
    pub delta_tokens_total: Option<BootstrapCi>,
    pub delta_uncached_tokens: Option<BootstrapCi>,
    pub delta_turns: Option<BootstrapCi>,
    pub improved_tasks: Vec<String>,
    pub regressed_tasks: Vec<String>,
    pub unchanged_tasks: usize,
    pub verdict: GateVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metering_asymmetry_warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairedCompareReport {
    pub baseline_id: String,
    pub k: usize,
    pub alpha: f64,
    pub bootstrap_resamples: usize,
    pub seed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_schedule_sha256: Option<String>,
    pub shared_task_ids: Vec<String>,
    pub arms: Vec<ArmSummary>,
    pub comparisons: Vec<PairedArmComparison>,
    pub pareto_cost: Vec<ParetoEntry>,
    pub pareto_wall_s: Vec<ParetoEntry>,
    pub pareto_3d: Vec<ParetoEntry>,
}

#[derive(Debug, Clone)]
struct TaskStats {
    n: usize,
    c: usize,
    pass_at_1: f64,
    pass_at_k: Option<f64>,
    pass_pow_k: Option<f64>,
    dense_score: Option<f64>,
    criterion_rate: Option<f64>,
    criteria_passed: u64,
    criteria_total: u64,
    mean_cost_usd: Option<f64>,
    mean_wall_s: f64,
    median_wall_ms: f64,
    mean_tokens_total: Option<f64>,
    mean_uncached_tokens: Option<f64>,
    mean_turns: Option<f64>,
    flake_index: Option<f64>,
}

struct PreparedTrial {
    rec: EvalRecord,
    censored: bool,
    cost_usd: Option<f64>,
    cost_source: UsageCostSource,
    criteria_passed: u64,
    criteria_total: u64,
    dense_score: Option<f64>,
    tokens_total: Option<u64>,
    uncached_tokens: Option<u64>,
}

fn hydrate_from_raw_artifacts(mut rec: EvalRecord, recompute: bool) -> Result<EvalRecord, String> {
    if recompute && !rec.artifact_dir.trim().is_empty() {
        let dir = Path::new(&rec.artifact_dir);
        let score_path = dir.join("score.json");
        let vdir = dir.join("logs/verifier");
        if score_path.is_file() {
            let sf = parse_score_file(&score_path)?;
            rec.criteria = sf.criteria;
            if let Some(o) = sf.outcome {
                rec.outcome = Some(o);
            }
            if let Some(fd) = sf.fault_domain {
                rec.fault_domain = Some(fd);
            }
        } else if vdir.join("reward.txt").is_file() || vdir.join("reward.json").is_file() {
            let exit = rec.grade_exit_code.or(Some(0));
            let v = parse_harbor_reward(&vdir, exit, false);
            rec.passed = v.passed;
            rec.outcome = Some(v.outcome);
            rec.fault_domain = Some(v.fault_domain);
            if !v.criteria.is_empty() {
                rec.criteria = v.criteria;
            }
            rec.criteria_passed = v.criteria_passed;
            rec.criteria_total = v.criteria_total;
            rec.dense_score = v.dense_score;
        }
    }
    Ok(rec)
}

fn prepare_trial(raw: &EvalRecord, opts: &CompareOptions) -> Result<PreparedTrial, String> {
    let rec = hydrate_from_raw_artifacts(raw.clone(), opts.recompute_from_artifacts)?;
    let censored = rec.outcome == Some(TrialOutcome::Censored);
    let model_hint = opts.model_by_candidate.get(&rec.candidate_id).map(String::as_str);
    let attr = attribute_record_cost(&rec, model_hint, opts.price_schedule.as_ref());

    // Always recompute dense scores from raw `CriterionResult`s when present.
    let (criteria_passed, criteria_total, dense_score) = if !rec.criteria.is_empty() {
        for c in &rec.criteria {
            c.validate()?;
        }
        summarize_criteria(&rec.criteria)
    } else {
        let cp = rec.criteria_passed.unwrap_or(0);
        let ct = rec.criteria_total.unwrap_or(0);
        let d = if ct > 0 {
            Some((cp as f64 / ct as f64).clamp(0.0, 1.0))
        } else {
            rec.dense_score.filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
        };
        (cp, ct, d)
    };

    let tel = &rec.telemetry;
    let thought =
        tel.tokens_thought.or_else(|| tel.quality.as_ref().and_then(|q| q.tokens_thought));
    let has_tok = tel.tokens_in.is_some() || tel.tokens_out.is_some() || thought.is_some();
    let tokens_total = has_tok.then(|| {
        tel.tokens_in
            .unwrap_or(0)
            .saturating_add(tel.tokens_out.unwrap_or(0))
            .saturating_add(thought.unwrap_or(0))
    });
    let uncached_tokens = tel.tokens_in.map(|ti| ti.saturating_sub(tel.tokens_cached.unwrap_or(0)));

    Ok(PreparedTrial {
        rec,
        censored,
        cost_usd: attr.cost_usd,
        cost_source: attr.usage_cost_source,
        criteria_passed,
        criteria_total,
        dense_score,
        tokens_total,
        uncached_tokens,
    })
}

fn mean_opt(vals: impl Iterator<Item = f64>) -> Option<f64> {
    let (mut sum, mut n) = (0.0f64, 0usize);
    for v in vals {
        sum += v;
        n += 1;
    }
    if n > 0 {
        Some(sum / (n as f64))
    } else {
        None
    }
}

fn build_task_stats(trials: &[&PreparedTrial], k: usize) -> Option<TaskStats> {
    if trials.is_empty() {
        return None;
    }
    let n = trials.len();
    let c = trials.iter().filter(|t| t.rec.passed).count();
    let cp: u64 = trials.iter().map(|t| t.criteria_passed).sum();
    let ct: u64 = trials.iter().map(|t| t.criteria_total).sum();
    let mut walls: Vec<f64> = trials.iter().map(|t| t.rec.wall_ms as f64).collect();
    walls.sort_by(f64::total_cmp);
    Some(TaskStats {
        n,
        c,
        pass_at_1: (c as f64) / (n as f64),
        pass_at_k: unbiased_pass_at_k(n, c, k),
        pass_pow_k: unbiased_pass_pow_k(n, c, k),
        dense_score: mean_opt(trials.iter().filter_map(|t| t.dense_score)),
        criterion_rate: (ct > 0).then(|| (cp as f64 / ct as f64).clamp(0.0, 1.0)),
        criteria_passed: cp,
        criteria_total: ct,
        mean_cost_usd: mean_opt(trials.iter().filter_map(|t| t.cost_usd)),
        mean_wall_s: walls.iter().sum::<f64>() / (n as f64) / 1000.0,
        median_wall_ms: sorted_quantile(&walls, 0.5),
        mean_tokens_total: mean_opt(trials.iter().filter_map(|t| t.tokens_total.map(|x| x as f64))),
        mean_uncached_tokens: mean_opt(
            trials.iter().filter_map(|t| t.uncached_tokens.map(|x| x as f64)),
        ),
        mean_turns: mean_opt(trials.iter().filter_map(|t| t.rec.telemetry.turns.map(|x| x as f64))),
        flake_index: task_flake_index(n, c),
    })
}

fn summarize_arm(
    arm_id: &str,
    all_trials: &[PreparedTrial],
    task_map: &BTreeMap<String, TaskStats>,
) -> ArmSummary {
    let censored_trials = all_trials.iter().filter(|t| t.censored).count();
    let valid: Vec<&PreparedTrial> = all_trials.iter().filter(|t| !t.censored).collect();
    let valid_trials = valid.len();
    let passed_trials = valid.iter().filter(|t| t.rec.passed).count();
    let total_attempts = valid_trials + censored_trials;
    let infra_censor_rate =
        if total_attempts == 0 { 0.0 } else { censored_trials as f64 / total_attempts as f64 };

    let cp: u64 = task_map.values().map(|s| s.criteria_passed).sum();
    let ct: u64 = task_map.values().map(|s| s.criteria_total).sum();
    let costs: Vec<f64> = valid.iter().filter_map(|t| t.cost_usd).collect();
    let total_cost_usd = (!costs.is_empty()).then(|| costs.iter().sum::<f64>());
    let mean_cost_usd = total_cost_usd.map(|s| s / (costs.len() as f64));
    let toks: Vec<u64> = valid.iter().filter_map(|t| t.tokens_total).collect();
    let total_tokens = (!toks.is_empty()).then(|| toks.iter().sum::<u64>() as f64);
    let cost_per_accepted_task =
        total_cost_usd.filter(|_| passed_trials > 0).map(|s| s / (passed_trials as f64));
    let tokens_per_accepted_task =
        total_tokens.filter(|_| passed_trials > 0).map(|s| s / (passed_trials as f64));

    let mut walls: Vec<f64> = valid.iter().map(|t| t.rec.wall_ms as f64).collect();
    walls.sort_by(f64::total_cmp);
    let wall_ms_median = (!walls.is_empty()).then(|| sorted_quantile(&walls, 0.5));
    let mean_wall_s = mean_opt(walls.iter().map(|w| w / 1000.0));

    let mut cost_sources = Vec::new();
    let mut metering_sources = Vec::new();
    for t in &valid {
        if !cost_sources.contains(&t.cost_source) {
            cost_sources.push(t.cost_source);
        }
        if let Some(ms) = t.rec.telemetry.metering_source {
            if !metering_sources.contains(&ms) {
                metering_sources.push(ms);
            }
        }
    }
    cost_sources.sort_by_key(|s| format!("{s:?}"));
    metering_sources.sort_by_key(|s| format!("{s:?}"));

    ArmSummary {
        arm_id: arm_id.to_string(),
        tasks: task_map.len(),
        valid_trials,
        passed_trials,
        censored_trials,
        infra_censor_rate,
        degraded: infra_censor_rate > DEGRADED_CENSOR_RATE_THRESHOLD,
        pass_at_1: mean_opt(task_map.values().map(|s| s.pass_at_1)).unwrap_or(0.0),
        pass_at_k: mean_opt(task_map.values().filter_map(|s| s.pass_at_k)),
        pass_pow_k: mean_opt(task_map.values().filter_map(|s| s.pass_pow_k)),
        dense_score_macro: mean_opt(task_map.values().filter_map(|s| s.dense_score)),
        criterion_rate_pooled: (ct > 0).then(|| (cp as f64 / ct as f64).clamp(0.0, 1.0)),
        criterion_rate_macro: mean_opt(task_map.values().filter_map(|s| s.criterion_rate)),
        criteria_passed: cp,
        criteria_total: ct,
        mean_cost_usd,
        total_cost_usd,
        cost_per_accepted_task,
        tokens_per_accepted_task,
        wall_ms_median,
        mean_wall_s,
        mean_tokens_total: mean_opt(valid.iter().filter_map(|t| t.tokens_total.map(|x| x as f64))),
        mean_uncached_tokens: mean_opt(
            valid.iter().filter_map(|t| t.uncached_tokens.map(|x| x as f64)),
        ),
        mean_turns: mean_opt(valid.iter().filter_map(|t| t.rec.telemetry.turns.map(|x| x as f64))),
        mean_flake_index: mean_opt(task_map.values().filter_map(|s| s.flake_index)),
        cost_sources,
        metering_sources,
        criteria: crate::report::count_criteria(valid.iter().map(|t| &t.rec)),
    }
}

/// Recomputes a full [`PairedCompareReport`] deterministically from raw [`EvalRecord`]s.
pub fn compare_records(
    records: &[EvalRecord],
    opts: &CompareOptions,
) -> Result<PairedCompareReport, String> {
    if opts.k == 0 {
        return Err("compare k must be >= 1".into());
    }
    if !opts.gate.alpha.is_finite() || opts.gate.alpha <= 0.0 || opts.gate.alpha >= 1.0 {
        return Err(format!("compare alpha must be finite in (0, 1), got {}", opts.gate.alpha));
    }
    let mut arm_order: Vec<String> = if !opts.candidates.is_empty() {
        opts.candidates.clone()
    } else {
        let set: BTreeSet<String> = records.iter().map(|r| r.candidate_id.clone()).collect();
        set.into_iter().collect()
    };
    if let Some(ref base) = opts.baseline_id {
        if let Some(pos) = arm_order.iter().position(|id| id == base) {
            let b = arm_order.remove(pos);
            arm_order.insert(0, b);
        } else {
            return Err(format!("baseline candidate '{base}' not found in records"));
        }
    }
    if arm_order.len() < 2 {
        return Err("paired compare requires at least 2 candidates".into());
    }
    let baseline_id = arm_order[0].clone();
    let wanted: BTreeSet<&str> = arm_order.iter().map(String::as_str).collect();

    let mut by_arm: BTreeMap<String, Vec<PreparedTrial>> =
        arm_order.iter().map(|id| (id.clone(), Vec::new())).collect();
    for rec in records {
        if wanted.contains(rec.candidate_id.as_str()) {
            by_arm
                .get_mut(&rec.candidate_id)
                .expect("initialized arm")
                .push(prepare_trial(rec, opts)?);
        }
    }

    let mut task_maps: BTreeMap<String, BTreeMap<String, TaskStats>> = BTreeMap::new();
    for arm in &arm_order {
        let mut grouped: BTreeMap<&str, Vec<&PreparedTrial>> = BTreeMap::new();
        for t in &by_arm[arm] {
            if !t.censored {
                grouped.entry(t.rec.task_id.as_str()).or_default().push(t);
            }
        }
        let mut tm = BTreeMap::new();
        for (tid, ts) in grouped {
            if let Some(st) = build_task_stats(&ts, opts.k) {
                tm.insert(tid.to_string(), st);
            }
        }
        task_maps.insert(arm.clone(), tm);
    }

    let shared_task_ids: Vec<String> = task_maps[&baseline_id]
        .keys()
        .filter(|tid| arm_order[1..].iter().all(|a| task_maps[a].contains_key(*tid)))
        .cloned()
        .collect();

    let arms: Vec<ArmSummary> =
        arm_order.iter().map(|a| summarize_arm(a, &by_arm[a], &task_maps[a])).collect();
    let base_summary = &arms[0];
    let base_tasks = &task_maps[&baseline_id];

    let mut comparisons = Vec::with_capacity(arm_order.len() - 1);
    for (idx, cand_id) in arm_order[1..].iter().enumerate() {
        let cand_tasks = &task_maps[cand_id];
        let cand_summary = &arms[idx + 1];
        let pair_ids: Vec<&String> =
            base_tasks.keys().filter(|tid| cand_tasks.contains_key(*tid)).collect();
        let cmp = build_pair_comparison(
            base_summary,
            cand_summary,
            base_tasks,
            cand_tasks,
            &pair_ids,
            opts,
            opts.seed ^ ((idx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)),
        )?;
        comparisons.push(cmp);
    }

    if comparisons.len() > 1 {
        let raw_ps: Vec<f64> = comparisons.iter().map(|c| c.mcnemar.exact_p).collect();
        let adj_ps = holm_bonferroni(&raw_ps);
        for (cmp, adj) in comparisons.iter_mut().zip(adj_ps) {
            cmp.mcnemar.adjusted_p = Some(adj);
        }
    }

    let points: Vec<ParetoPoint> = arms
        .iter()
        .map(|a| ParetoPoint {
            arm_id: a.arm_id.clone(),
            score: a.pass_at_1,
            cost_usd: a.mean_cost_usd,
            wall_s: a.mean_wall_s,
            cost_per_accepted_task: a.cost_per_accepted_task,
            tokens_per_accepted_task: a.tokens_per_accepted_task,
        })
        .collect();
    let pareto_cost = compute_pareto_frontier_2d(&points, |p| p.cost_usd);
    let pareto_wall_s = compute_pareto_frontier_2d(&points, |p| p.wall_s);
    let pareto_3d = compute_pareto_frontier_3d(&points);

    Ok(PairedCompareReport {
        baseline_id,
        k: opts.k,
        alpha: opts.gate.alpha,
        bootstrap_resamples: opts.gate.bootstrap_resamples,
        seed: opts.seed,
        price_schedule_sha256: opts.price_schedule.as_ref().and_then(|s| s.sha256.clone()),
        shared_task_ids,
        arms,
        comparisons,
        pareto_cost,
        pareto_wall_s,
        pareto_3d,
    })
}

fn build_pair_comparison(
    base_summary: &ArmSummary,
    cand_summary: &ArmSummary,
    base_tasks: &BTreeMap<String, TaskStats>,
    cand_tasks: &BTreeMap<String, TaskStats>,
    pair_ids: &[&String],
    opts: &CompareOptions,
    seed: u64,
) -> Result<PairedArmComparison, String> {
    let (b_res, alpha) = (opts.gate.bootstrap_resamples, opts.gate.alpha);
    let collect_opt = |f: fn(&TaskStats) -> Option<f64>| -> Vec<(f64, f64)> {
        pair_ids.iter().filter_map(|tid| f(&base_tasks[*tid]).zip(f(&cand_tasks[*tid]))).collect()
    };
    let all_single = pair_ids.iter().all(|tid| base_tasks[*tid].n == 1 && cand_tasks[*tid].n == 1);
    let mcnemar_basis = if all_single { "single_trial" } else { "pass_all_trials" }.to_string();
    let bin_pairs: Vec<(bool, bool)> = pair_ids
        .iter()
        .map(|tid| {
            let (b, c) = (&base_tasks[*tid], &cand_tasks[*tid]);
            (b.c == b.n, c.c == c.n)
        })
        .collect();
    let mcnemar = exact_mcnemar(&bin_pairs);

    let (mut improved, mut regressed, mut unchanged) = (Vec::new(), Vec::new(), 0usize);
    for tid in pair_ids {
        let d = cand_tasks[*tid].pass_at_1 - base_tasks[*tid].pass_at_1;
        if d > 1e-9 {
            improved.push((*tid).clone());
        } else if d < -1e-9 {
            regressed.push((*tid).clone());
        } else {
            unchanged += 1;
        }
    }

    let delta_pass_at_1 =
        paired_cluster_bootstrap_mean(&collect_opt(|s| Some(s.pass_at_1)), b_res, alpha, seed ^ 1)?;
    let delta_pass_at_k =
        paired_cluster_bootstrap_mean(&collect_opt(|s| s.pass_at_k), b_res, alpha, seed ^ 2)?;
    let delta_pass_pow_k =
        paired_cluster_bootstrap_mean(&collect_opt(|s| s.pass_pow_k), b_res, alpha, seed ^ 3)?;
    let delta_dense_score =
        paired_cluster_bootstrap_mean(&collect_opt(|s| s.dense_score), b_res, alpha, seed ^ 4)?;
    let delta_cost_usd =
        paired_cluster_bootstrap_mean(&collect_opt(|s| s.mean_cost_usd), b_res, alpha, seed ^ 5)?;
    let delta_wall_s = paired_cluster_bootstrap_mean(
        &collect_opt(|s| Some(s.mean_wall_s)),
        b_res,
        alpha,
        seed ^ 6,
    )?;
    let delta_wall_ms_median = paired_cluster_bootstrap_median(
        &collect_opt(|s| Some(s.median_wall_ms)),
        b_res,
        alpha,
        seed ^ 7,
    )?;
    let delta_tokens_total = paired_cluster_bootstrap_mean(
        &collect_opt(|s| s.mean_tokens_total),
        b_res,
        alpha,
        seed ^ 8,
    )?;
    let delta_uncached_tokens = paired_cluster_bootstrap_mean(
        &collect_opt(|s| s.mean_uncached_tokens),
        b_res,
        alpha,
        seed ^ 9,
    )?;
    let delta_turns =
        paired_cluster_bootstrap_mean(&collect_opt(|s| s.mean_turns), b_res, alpha, seed ^ 10)?;

    let verdict = opts.gate.evaluate(
        delta_pass_at_1.as_ref(),
        delta_cost_usd.as_ref(),
        delta_wall_s.as_ref(),
        regressed.len(),
    );
    let metering_asymmetry_warning = (!base_summary.metering_sources.is_empty()
        && !cand_summary.metering_sources.is_empty()
        && base_summary.metering_sources != cand_summary.metering_sources)
        .then(|| {
            format!(
                "metering asymmetry: '{}' uses {:?} while '{}' uses {:?}; interpret tight cost/token Pareto dominance with caution",
                base_summary.arm_id,
                base_summary.metering_sources,
                cand_summary.arm_id,
                cand_summary.metering_sources
            )
        });

    Ok(PairedArmComparison {
        baseline_id: base_summary.arm_id.clone(),
        candidate_id: cand_summary.arm_id.clone(),
        shared_tasks: pair_ids.len(),
        k: opts.k,
        mcnemar_basis,
        mcnemar,
        delta_pass_at_1,
        delta_pass_at_k,
        delta_pass_pow_k,
        delta_dense_score,
        delta_cost_usd,
        delta_wall_s,
        delta_wall_ms_median,
        delta_tokens_total,
        delta_uncached_tokens,
        delta_turns,
        improved_tasks: improved,
        regressed_tasks: regressed,
        unchanged_tasks: unchanged,
        verdict,
        metering_asymmetry_warning,
    })
}

/// Builds a [`PairedCompareReport`] from a sliced sparse [`EvalGrid`], inheriting candidate
/// `model` metadata for [`PriceSchedule`] attribution.
pub fn compare_grid_paired(
    grid: &EvalGrid,
    query: &GridSliceQuery,
    mut opts: CompareOptions,
) -> Result<PairedCompareReport, String> {
    let sliced = crate::slice_grid(grid, query)?;
    if opts.candidates.is_empty() {
        opts.candidates = sliced.candidates.clone();
    }
    let allowed_tasks: BTreeSet<&str> = sliced.matrix.iter().map(|r| r.task_id.as_str()).collect();
    let allowed_cands: BTreeSet<&str> = opts.candidates.iter().map(String::as_str).collect();
    for (id, spec) in &grid.candidates {
        if let Some(ref m) = spec.model {
            opts.model_by_candidate.entry(id.clone()).or_insert_with(|| m.clone());
        }
    }
    let records: Vec<EvalRecord> = grid
        .cells
        .iter()
        .filter(|c| {
            allowed_cands.contains(c.candidate_id.as_str())
                && allowed_tasks.contains(c.task_id.as_str())
        })
        .map(|c| {
            let mut r = c.record.clone();
            r.wall_ms = c.effective_wall_ms();
            r
        })
        .collect();
    compare_records(&records, &opts)
}

fn fmt_ci(ci: Option<&BootstrapCi>, scale: f64, prec: usize, suffix: &str) -> String {
    match ci {
        None => "-".into(),
        Some(c) => format!(
            "{:+.prec$}{suffix} [{:+.prec$}, {:+.prec$}]",
            c.delta * scale,
            c.ci_low * scale,
            c.ci_high * scale
        ),
    }
}

/// Renders a concise human-readable paired comparison report with CIs, McNemar, and Pareto rows.
pub fn format_paired_compare_report(rep: &PairedCompareReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Paired Comparison (baseline={}, k={}, alpha={:.3}, B={}, seed={}, shared={})",
        rep.baseline_id,
        rep.k,
        rep.alpha,
        rep.bootstrap_resamples,
        rep.seed,
        rep.shared_task_ids.len()
    );
    if let Some(ref sha) = rep.price_schedule_sha256 {
        let _ = writeln!(out, "PriceSchedule sha256: {sha}");
    }
    out.push_str("\nArms:\n");
    for a in &rep.arms {
        let cost = a.mean_cost_usd.map_or_else(|| "-".into(), |v| format!("${v:.4}"));
        let wall = a.mean_wall_s.map_or_else(|| "-".into(), |v| format!("{v:.2}s"));
        let dense = a.dense_score_macro.map_or_else(|| "-".into(), |v| format!("{v:.4}"));
        let deg = if a.degraded { " [DEGRADED]" } else { "" };
        let _ = writeln!(
            out,
            "  {}: pass@1={:.1}% ({}/{} trials, {} censored, {:.1}%), dense={dense}, cost={cost}, wall={wall}, metering={:?}, cost_src={:?}{deg}",
            a.arm_id,
            a.pass_at_1 * 100.0,
            a.passed_trials,
            a.valid_trials,
            a.censored_trials,
            a.infra_censor_rate * 100.0,
            a.metering_sources,
            a.cost_sources,
        );
        for (id, (p, t)) in &a.criteria {
            let _ = writeln!(out, "    {id}: {p}/{t}");
        }
    }
    out.push_str("\nPaired Deltas:\n");
    for c in &rep.comparisons {
        let adj = c.mcnemar.adjusted_p.map_or_else(String::new, |p| format!(", holm_p={p:.4}"));
        let _ = writeln!(
            out,
            "  {} vs {} (n={}, verdict={}): d_pass@1={}, d_pass@{}={}, d_pass^{}={}, d_dense={}, d_cost={}, d_wall={}, mcnemar[{}] p={:.4}{adj} (b={}, c={})",
            c.candidate_id,
            c.baseline_id,
            c.shared_tasks,
            c.verdict.as_str(),
            fmt_ci(c.delta_pass_at_1.as_ref(), 100.0, 2, "pp"),
            c.k,
            fmt_ci(c.delta_pass_at_k.as_ref(), 100.0, 2, "pp"),
            c.k,
            fmt_ci(c.delta_pass_pow_k.as_ref(), 100.0, 2, "pp"),
            fmt_ci(c.delta_dense_score.as_ref(), 1.0, 4, ""),
            fmt_ci(c.delta_cost_usd.as_ref(), 1.0, 4, "$"),
            fmt_ci(c.delta_wall_s.as_ref(), 1.0, 2, "s"),
            c.mcnemar_basis,
            c.mcnemar.exact_p,
            c.mcnemar.n10,
            c.mcnemar.n01,
        );
        if let Some(ref w) = c.metering_asymmetry_warning {
            let _ = writeln!(out, "    warning: {w}");
        }
    }
    out.push_str("\nPareto Frontier (score vs cost_usd):\n");
    for e in &rep.pareto_cost {
        let status = if !e.ranked {
            "unranked".to_string()
        } else if e.pareto_optimal {
            "OPTIMAL".to_string()
        } else {
            format!("dominated by [{}]", e.dominated_by.join(", "))
        };
        let _ = writeln!(out, "  {}: {status}", e.arm_id);
    }
    out.push_str("\nPareto Frontier (score vs wall_s):\n");
    for e in &rep.pareto_wall_s {
        let status = if !e.ranked {
            "unranked".to_string()
        } else if e.pareto_optimal {
            "OPTIMAL".to_string()
        } else {
            format!("dominated by [{}]", e.dominated_by.join(", "))
        };
        let _ = writeln!(out, "  {}: {status}", e.arm_id);
    }
    out
}
