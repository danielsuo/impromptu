use impromptu_core::agent::models_wire::usage::CostSource;
use impromptu_core::agent::wire::UsageCostSource;
use impromptu_eval::{
    attribute_record_cost, compare_records, compute_pareto_frontier_2d, compute_pareto_frontier_3d,
    exact_mcnemar_from_counts, holm_bonferroni, paired_cluster_bootstrap_mean, unbiased_pass_at_k,
    unbiased_pass_pow_k, CompareGatePolicy, CompareOptions, CriterionResult, EvalRecord,
    FaultDomain, GateVerdict, MeteringSource, ParetoPoint, PriceSchedule, TelemetrySummary,
    TrialOutcome,
};
use std::collections::BTreeMap;
use std::fs;

#[test]
fn eval_e1_stats_unbiased_pass_at_k_and_pass_pow_k() {
    assert_eq!(unbiased_pass_at_k(3, 0, 1), Some(0.0));
    assert_eq!(unbiased_pass_at_k(3, 3, 3), Some(1.0));
    assert_eq!(unbiased_pass_at_k(3, 1, 3), Some(1.0));
    assert!((unbiased_pass_at_k(5, 2, 3).unwrap() - 0.9).abs() < 1e-12); // 1 - C(3,3)/C(5,3)
    assert!((unbiased_pass_pow_k(5, 4, 3).unwrap() - 0.4).abs() < 1e-12); // C(4,3)/C(5,3)
    assert_eq!(unbiased_pass_pow_k(3, 2, 3), Some(0.0));
    assert_eq!(unbiased_pass_pow_k(3, 3, 3), Some(1.0));
    assert_eq!(unbiased_pass_at_k(2, 1, 3), None);
    assert_eq!(unbiased_pass_pow_k(3, 1, 0), None);
}

#[test]
fn eval_e1_stats_exact_mcnemar_and_holm_bonferroni() {
    // Zero discordant pairs -> p = 1.0, no NaN.
    let zero = exact_mcnemar_from_counts(10, 0, 0, 5);
    assert_eq!(zero.exact_p, 1.0);
    assert_eq!(zero.mid_p, 1.0);
    assert_eq!(zero.discordant, 0);

    // All-pass and all-fail.
    assert_eq!(exact_mcnemar_from_counts(20, 0, 0, 0).exact_p, 1.0);
    assert_eq!(exact_mcnemar_from_counts(0, 0, 0, 20).exact_p, 1.0);

    // Reference exact two-sided binomial tail values.
    assert!((exact_mcnemar_from_counts(80, 5, 23, 36).exact_p - 0.00091).abs() < 1e-4);
    assert!((exact_mcnemar_from_counts(85, 18, 4, 37).exact_p - 0.00434).abs() < 1e-4);
    assert!((exact_mcnemar_from_counts(71, 14, 18, 41).exact_p - 0.5966).abs() < 1e-4);
    assert!((exact_mcnemar_from_counts(30, 2, 4, 10).exact_p - 0.6875).abs() < 1e-12);
    assert!((exact_mcnemar_from_counts(0, 0, 6, 0).exact_p - 0.03125).abs() < 1e-12);
    assert_eq!(exact_mcnemar_from_counts(5, 7, 7, 5).exact_p, 1.0);

    // Large discordant counts do not overflow or produce NaN.
    let large = exact_mcnemar_from_counts(0, 5000, 5000, 0);
    assert_eq!(large.exact_p, 1.0);
    assert!(large.mid_p.is_finite() && large.mid_p < 1.0);

    // Holm-Bonferroni monotonicity and order preservation.
    let adj = holm_bonferroni(&[0.04, 0.01, 0.03]);
    assert!((adj[1] - 0.03).abs() < 1e-12); // 0.01 * 3
    assert!((adj[2] - 0.06).abs() < 1e-12); // 0.03 * 2
    assert!((adj[0] - 0.06).abs() < 1e-12); // max(0.06, 0.04 * 1)
}

#[test]
fn eval_e1_stats_single_stage_bootstrap_edge_cases_and_determinism() {
    assert_eq!(paired_cluster_bootstrap_mean(&[], 1000, 0.05, 42).unwrap(), None);

    // All-pass and all-fail collapse cleanly to [0, 0].
    let all_pass = vec![(1.0, 1.0); 10];
    let ci_p = paired_cluster_bootstrap_mean(&all_pass, 1000, 0.05, 42).unwrap().unwrap();
    assert_eq!((ci_p.delta, ci_p.ci_low, ci_p.ci_high), (0.0, 0.0, 0.0));

    let all_fail = vec![(0.0, 0.0); 10];
    let ci_f = paired_cluster_bootstrap_mean(&all_fail, 1000, 0.05, 42).unwrap().unwrap();
    assert_eq!((ci_f.delta, ci_f.ci_low, ci_f.ci_high), (0.0, 0.0, 0.0));

    // Deterministic reproducibility across 10,000 resamples.
    let mut pairs = vec![(0.0, 1.0); 12];
    pairs.extend(vec![(1.0, 1.0); 8]);
    pairs.extend(vec![(1.0, 0.0); 1]);
    let a = paired_cluster_bootstrap_mean(&pairs, 10_000, 0.05, 777).unwrap().unwrap();
    let b = paired_cluster_bootstrap_mean(&pairs, 10_000, 0.05, 777).unwrap().unwrap();
    assert_eq!(a, b);
    assert!(a.ci_low > 0.0 && a.ci_low <= a.delta && a.delta <= a.ci_high);

    // Single-stage k=3 unbiased pass@3: 1/3 passes on every task gives exact pass@3 = 1.0
    // with zero downward duplicate-draw bias (two-stage resampling would drop ~29.6% of draws).
    let mut recs = Vec::new();
    for t in 0..10 {
        for trial in 1..=3 {
            recs.push(EvalRecord {
                task_id: format!("t{t}"),
                candidate_id: "base".into(),
                trial,
                passed: false,
                wall_ms: 1000,
                ..Default::default()
            });
            recs.push(EvalRecord {
                task_id: format!("t{t}"),
                candidate_id: "cand".into(),
                trial,
                passed: trial == 1,
                wall_ms: 900,
                ..Default::default()
            });
        }
    }
    let rep = compare_records(
        &recs,
        &CompareOptions {
            k: 3,
            seed: 123,
            gate: CompareGatePolicy { bootstrap_resamples: 1000, ..Default::default() },
            recompute_from_artifacts: false,
            ..Default::default()
        },
    )
    .unwrap();
    let cmp = &rep.comparisons[0];
    let pk = cmp.delta_pass_at_k.unwrap();
    assert_eq!(
        (pk.baseline, pk.candidate, pk.delta, pk.ci_low, pk.ci_high),
        (0.0, 1.0, 1.0, 1.0, 1.0)
    );
    let ppk = cmp.delta_pass_pow_k.unwrap();
    assert_eq!((ppk.baseline, ppk.candidate, ppk.delta), (0.0, 0.0, 0.0));
    assert_eq!(cmp.mcnemar_basis, "pass_all_trials");
    assert_eq!(cmp.verdict, GateVerdict::Promote);
}

#[test]
fn eval_e1_stats_price_schedule_and_pareto_frontier() {
    let sched = PriceSchedule::parse_str(
        r#"
schema_version = 1
currency = "USD"

[models."model-x"]
input_per_million_usd = 2.0
cached_input_per_million_usd = 0.5
output_per_million_usd = 10.0
thought_per_million_usd = 8.0
"#,
    )
    .unwrap();

    // 1M input (600k cached -> 400k uncached), 100k output, 50k thought:
    // 0.4*2 + 0.6*0.5 + 0.1*10 + 0.05*8 = 0.8 + 0.3 + 1.0 + 0.4 = 2.50
    let est = sched.estimate_cost_usd("model-x", 1_000_000, 600_000, 100_000, 50_000).unwrap();
    assert!((est - 2.50).abs() < 1e-12);

    // Zero-reported provider cost with non-zero tokens gets attributed via PriceSchedule.
    let zero_cost_rec = EvalRecord {
        model_id: Some("model-x".into()),
        telemetry: TelemetrySummary {
            tokens_in: Some(1_000_000),
            tokens_cached: Some(600_000),
            tokens_out: Some(100_000),
            tokens_thought: Some(50_000),
            cost_usd: Some(0.0),
            ..Default::default()
        },
        ..Default::default()
    };
    let attr = attribute_record_cost(&zero_cost_rec, None, Some(&sched));
    assert!((attr.cost_usd.unwrap() - 2.50).abs() < 1e-12);
    assert_eq!(attr.usage_cost_source, UsageCostSource::PriceSchedule);
    assert_eq!(attr.cost_source, CostSource::Estimated);

    // Positive provider-reported cost stays RuntimeReported.
    let mut paid = zero_cost_rec.clone();
    paid.telemetry.cost_usd = Some(1.23);
    let paid_attr = attribute_record_cost(&paid, None, Some(&sched));
    assert_eq!(paid_attr.cost_usd, Some(1.23));
    assert_eq!(paid_attr.usage_cost_source, UsageCostSource::RuntimeReported);

    // Pareto 2D and 3D (including unranked missing-cost arm).
    let pts = vec![
        ParetoPoint {
            arm_id: "cheap".into(),
            score: 0.70,
            cost_usd: Some(1.0),
            wall_s: Some(20.0),
            cost_per_accepted_task: None,
            tokens_per_accepted_task: None,
        },
        ParetoPoint {
            arm_id: "best".into(),
            score: 0.90,
            cost_usd: Some(3.0),
            wall_s: Some(30.0),
            cost_per_accepted_task: None,
            tokens_per_accepted_task: None,
        },
        ParetoPoint {
            arm_id: "fast_mid".into(),
            score: 0.70,
            cost_usd: Some(2.0),
            wall_s: Some(5.0),
            cost_per_accepted_task: None,
            tokens_per_accepted_task: None,
        },
        ParetoPoint {
            arm_id: "dom".into(),
            score: 0.65,
            cost_usd: Some(2.5),
            wall_s: Some(40.0),
            cost_per_accepted_task: None,
            tokens_per_accepted_task: None,
        },
        ParetoPoint {
            arm_id: "nocost".into(),
            score: 0.99,
            cost_usd: None,
            wall_s: Some(10.0),
            cost_per_accepted_task: None,
            tokens_per_accepted_task: None,
        },
    ];
    let p2: BTreeMap<_, _> = compute_pareto_frontier_2d(&pts, |p| p.cost_usd)
        .into_iter()
        .map(|e| (e.arm_id.clone(), e))
        .collect();
    assert!(p2["cheap"].pareto_optimal);
    assert!(p2["best"].pareto_optimal);
    assert!((p2["best"].marginal_per_pp.unwrap() - 0.10).abs() < 1e-12); // $2 / 20 pp
    assert!(!p2["fast_mid"].pareto_optimal && p2["fast_mid"].dominated_by == vec!["cheap"]);
    assert!(!p2["dom"].pareto_optimal);
    assert!(!p2["nocost"].ranked && !p2["nocost"].pareto_optimal);

    let p3: BTreeMap<_, _> =
        compute_pareto_frontier_3d(&pts).into_iter().map(|e| (e.arm_id.clone(), e)).collect();
    // fast_mid is non-dominated in 3D because wall_s=5.0 beats cheap and best.
    assert!(p3["fast_mid"].pareto_optimal);
    assert!(!p3["dom"].pareto_optimal);
}

#[test]
fn eval_e1_compare_recomputes_from_raw_artifacts_and_censors_infra() {
    let tmp = tempfile::tempdir().unwrap();
    let art = tmp.path().join("art_cand_t1");
    fs::create_dir_all(&art).unwrap();
    fs::write(
        art.join("score.json"),
        r#"{"criteria":[
            {"id":"c1","passed":true,"score":1.0,"weight":3.0,"fault_domain":"none"},
            {"id":"c2","passed":false,"score":0.0,"weight":1.0,"fault_domain":"model"}
        ]}"#,
    )
    .unwrap();

    let recs = vec![
        EvalRecord {
            task_id: "t1".into(),
            candidate_id: "base".into(),
            trial: 1,
            passed: false,
            dense_score: Some(0.99), // stale cached value; must be ignored in favor of criteria
            criteria: vec![
                CriterionResult::binary("c1", false),
                CriterionResult::binary("c2", false),
            ],
            telemetry: TelemetrySummary {
                metering_source: Some(MeteringSource::RuntimeLedger),
                ..Default::default()
            },
            ..Default::default()
        },
        EvalRecord {
            task_id: "t1".into(),
            candidate_id: "cand".into(),
            trial: 1,
            passed: true,
            artifact_dir: art.display().to_string(),
            dense_score: Some(0.11), // stale; score.json gives 3/4 = 0.75
            telemetry: TelemetrySummary {
                metering_source: Some(MeteringSource::SelfReported),
                ..Default::default()
            },
            ..Default::default()
        },
        EvalRecord {
            task_id: "t2".into(),
            candidate_id: "cand".into(),
            trial: 1,
            passed: false,
            outcome: Some(TrialOutcome::Censored),
            fault_domain: Some(FaultDomain::GraderOracle),
            ..Default::default()
        },
    ];
    let rep = compare_records(
        &recs,
        &CompareOptions {
            gate: CompareGatePolicy { bootstrap_resamples: 200, ..Default::default() },
            recompute_from_artifacts: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rep.arms[0].dense_score_macro, Some(0.0));
    assert_eq!(rep.arms[1].dense_score_macro, Some(0.75));
    assert_eq!(rep.arms[1].pass_at_1, 1.0); // censored t2 excluded from denominator
    assert_eq!(rep.arms[1].censored_trials, 1);
    assert!(rep.arms[1].degraded); // 50% > 10%
    assert!(rep.comparisons[0].metering_asymmetry_warning.is_some());
}
