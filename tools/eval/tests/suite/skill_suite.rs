//! Behavioral tests for paired `SKILL.md`/`AGENT.md` ablation, zero-regression gating,
//! frontmatter validation, and repo-wide instruction size budgets.

use crate::common::TestEnv;
use impromptu_eval::{
    check_instruction_budgets, diff_instruction_budgets, discover_instruction_roots,
    format_skill_ablation_report, parse_instruction_frontmatter, run_skill_ablation,
    score_skill_ablation, stage_instruction_overlay, AblationGatePolicy, AblationVerdict,
    BudgetFindingKind, BudgetSeverity, EvalRecord, InstructionBudgets, QualityTelemetry,
    SkillAblationConfig, TaskAblationOutcome, TaskKind, TelemetrySummary,
};
use std::fs;
use std::path::{Path, PathBuf};

fn write(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn skill_doc(name: &str, desc: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: {desc}\n---\n\n{body}\n")
}

fn mk_rec(
    task_id: &str,
    candidate_id: &str,
    passed: bool,
    tokens: (u64, u64),
    steps_turns: (u64, u64),
) -> EvalRecord {
    let (tok_in, tok_out) = tokens;
    let (steps, turns) = steps_turns;
    EvalRecord {
        run_id: "r1".into(),
        task_id: task_id.into(),
        kind: TaskKind::Code,
        candidate_id: candidate_id.into(),
        trial: 1,
        passed,
        setup_ok: true,
        candidate_exit_code: Some(0),
        grade_exit_code: Some(i32::from(!passed)),
        timed_out: false,
        wall_ms: 100,
        artifact_dir: String::new(),
        error: None,
        telemetry: TelemetrySummary {
            tokens_in: Some(tok_in),
            tokens_out: Some(tok_out),
            turns: Some(turns),
            quality: Some(QualityTelemetry {
                steps: Some(steps),
                tool_calls: steps,
                ..Default::default()
            }),
            ..Default::default()
        },
        ..EvalRecord::default()
    }
}

fn locate_repo_root() -> Option<PathBuf> {
    if let Ok(m) = std::env::var("CARGO_MANIFEST_DIR") {
        if let Some(parent) = Path::new(&m).parent().and_then(Path::parent) {
            if parent.join("skills/review/SKILL.md").is_file()
                && parent.join("agent/profiles/cos/AGENT.md").is_file()
            {
                return Some(parent.to_path_buf());
            }
        }
    }
    fn walk(dir: &Path, depth: usize) -> Option<PathBuf> {
        if dir.join("skills/review/SKILL.md").is_file() && dir.join("agent/profiles/cos/AGENT.md").is_file()
        {
            return Some(dir.to_path_buf());
        }
        if depth == 0 {
            return None;
        }
        for entry in fs::read_dir(dir).ok()?.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if let Some(found) = walk(&p, depth - 1) {
                    return Some(found);
                }
            }
        }
        None
    }
    std::env::var_os("TEST_SRCDIR").and_then(|s| walk(Path::new(&s), 8))
}

#[test] // allow_core_test
fn zero_regression_gate_rejects_single_bug_overfit_even_when_net_pass_rate_is_flat() {
    let records = vec![
        mk_rec("t-improved", "baseline", false, (1000, 200), (4, 2)),
        mk_rec("t-improved", "candidate", true, (1200, 250), (5, 2)),
        mk_rec("t-regressed", "baseline", true, (1000, 200), (4, 2)),
        mk_rec("t-regressed", "candidate", false, (1300, 250), (7, 3)),
        mk_rec("t-stable", "baseline", true, (1000, 200), (4, 2)),
        mk_rec("t-stable", "candidate", true, (1100, 200), (4, 2)),
    ];
    let rep =
        score_skill_ablation(&records, "baseline", "candidate", &AblationGatePolicy::default())
            .unwrap();
    assert_eq!(rep.paired_tasks, 3);
    assert!((rep.delta_pass_at_1).abs() < 1e-9);
    assert_eq!(rep.improved_tasks, vec!["t-improved"]);
    assert_eq!(rep.regressed_tasks, vec!["t-regressed"]);
    assert_eq!(rep.unchanged_tasks, vec!["t-stable"]);
    assert!(rep.overfit_suspected);
    assert!(!rep.gate_passed);
    assert_eq!(rep.verdict, AblationVerdict::Reject);
    assert!(rep.gate_reasons.iter().any(|r| r.contains("overfitting")));

    // Paired token & step overhead: base total=1200, cand mean=(1450+1550+1300)/3=1433.33.
    let d_tok = rep.overhead.delta_mean_total_tokens.unwrap();
    assert!((d_tok - (700.0 / 3.0)).abs() < 1e-6, "got {d_tok}");
    let d_steps = rep.overhead.delta_mean_steps.unwrap();
    assert!((d_steps - (4.0 / 3.0)).abs() < 1e-6, "got {d_steps}");
    let md = format_skill_ablation_report(&rep);
    assert!(md.contains("REJECT") && md.contains("REGRESSED") && md.contains("IMPROVED"));
}

#[test] // allow_core_test
fn ablation_gate_enforces_overhead_caps_missing_pairs_and_promotes_clean_wins() {
    let win = vec![
        mk_rec("t1", "baseline", false, (1000, 0), (4, 2)),
        mk_rec("t1", "candidate", true, (1200, 0), (6, 3)),
        mk_rec("t2", "baseline", true, (1000, 0), (4, 2)),
        mk_rec("t2", "candidate", true, (1200, 0), (6, 3)),
    ];
    let ok = score_skill_ablation(&win, "baseline", "candidate", &AblationGatePolicy::default())
        .unwrap();
    assert!(ok.gate_passed);
    assert_eq!(ok.verdict, AblationVerdict::Promote);
    assert_eq!(ok.per_task[0].outcome, TaskAblationOutcome::Improved);

    let strict_tok = AblationGatePolicy {
        max_token_overhead_pct: Some(10.0),
        max_step_overhead_pct: Some(25.0),
        ..AblationGatePolicy::default()
    };
    let rejected = score_skill_ablation(&win, "baseline", "candidate", &strict_tok).unwrap();
    assert!(!rejected.gate_passed);
    assert!(rejected.gate_reasons.iter().any(|r| r.contains("token overhead")));
    assert!(rejected.gate_reasons.iter().any(|r| r.contains("step overhead")));

    // Missing candidate arm and empty records both fail closed.
    let unpaired =
        score_skill_ablation(&win[..3], "baseline", "candidate", &AblationGatePolicy::default())
            .unwrap();
    assert!(!unpaired.gate_passed);
    assert_eq!(unpaired.missing_in_candidate, vec!["t2"]);

    let empty =
        score_skill_ablation(&[], "baseline", "candidate", &AblationGatePolicy::default()).unwrap();
    assert!(!empty.gate_passed);
    assert_eq!(empty.verdict, AblationVerdict::Reject);
}

#[test] // allow_core_test
fn frontmatter_and_budget_checks_cover_all_roots_and_malformed_cases() {
    let valid_folded = "---\nname: demo-skill\ndescription: >-\n  First line\n  second line.\nmodel_generation: gen-3\n---\nBody\n";
    let fm = parse_instruction_frontmatter(valid_folded).unwrap();
    assert_eq!(fm.name, "demo-skill");
    assert_eq!(fm.description, "First line second line.");
    assert_eq!(fm.model_generation.as_deref(), Some("gen-3"));

    for bad in [
        "# No frontmatter\n",
        "---\nname: unclosed\ndescription: oops\n",
        "---\n# only comment\n---\n",
        "---\nname: only-name\n---\n",
        "---\ndescription: only-desc\n---\n",
        "---\nname: bad name!\ndescription: ok\n---\n",
        "---\nname: dup\nname: dup2\ndescription: ok\n---\n",
        "---\nname: quote\ndescription: \"unterminated\n---\n",
        "---\nname: tab\n\tdescription: nope\n---\n",
        "---\nname: list\ndescription: [a, b]\n---\n",
        "---\nnot_a_kv_line\n---\n",
    ] {
        assert!(parse_instruction_frontmatter(bad).is_err(), "expected error for: {bad:?}");
    }

    let env = TestEnv::new();
    let repo = env.mkdir("repo");
    write(&repo.join("skills/alpha/SKILL.md"), &skill_doc("alpha", "Alpha skill.", "ok"));
    write(&repo.join("clients/web/skills/beta/SKILL.md"), &skill_doc("beta", "Beta skill.", "ok"));
    write(&repo.join("packages/p1/skills/gamma/SKILL.md"), &skill_doc("gamma", "Gamma.", "ok"));
    write(&repo.join("packages/tasks/skills/tasks/SKILL.md"), &skill_doc("tasks", "Tasks.", "ok"));
    write(&repo.join("agent/profiles/helper/AGENT.md"), &skill_doc("helper", "Helper agent.", "ok"));
    write(&repo.join("vendor/skills/delta/SKILL.md"), &skill_doc("delta", "Downstream.", "ok"));
    write(&repo.join("vendor/agents/ops/AGENT.md"), &skill_doc("ops", "Downstream agent.", "ok"));
    write(
        &repo.join("vendor/plugins/vp/skills/eps/SKILL.md"),
        &skill_doc("eps", "Downstream plugin skill.", "ok"),
    );

    let roots = discover_instruction_roots(&repo, &[], true);
    let rels: Vec<&str> = roots.iter().map(|r| r.rel_path.as_str()).collect();
    assert_eq!(
        rels,
        vec![
            "agent/profiles",
            "clients/web/skills",
            "packages/p1/skills",
            "packages/tasks/skills",
            "skills",
            "vendor/agents",
            "vendor/plugins/vp/skills",
            "vendor/skills",
        ]
    );
    let oss_roots = discover_instruction_roots(&repo, &[], false);
    assert_eq!(oss_roots.len(), 5);

    // Add one byte-oversized skill, one many-line skill within the byte budget, one
    // warning-level agent, and one malformed skill.
    let big_body = "x".repeat(1050);
    let many_lines_body = "a\n".repeat(350);
    let warn_agent_body = "a\n".repeat(200);
    write(&repo.join("skills/too-big/SKILL.md"), &skill_doc("too-big", "Big.", &big_body));
    write(
        &repo.join("skills/many-lines/SKILL.md"),
        &skill_doc("many-lines", "Many.", &many_lines_body),
    );
    write(
        &repo.join("agent/profiles/warn-agent/AGENT.md"),
        &skill_doc("warn-agent", "Warn.", &warn_agent_body),
    );
    write(&repo.join("skills/broken/SKILL.md"), "# missing frontmatter\n");

    let budgets = InstructionBudgets {
        skill_warn_bytes: 900,
        skill_max_bytes: 1000,
        agent_warn_bytes: 300,
        agent_max_bytes: 600,
        ..InstructionBudgets::default()
    };
    let rep = check_instruction_budgets(&repo, &[], true, &budgets).unwrap();
    assert!(!rep.passed);
    assert_eq!(rep.docs.len(), 12);
    assert!(rep.findings.iter().any(|f| {
        f.rel_path == "skills/too-big/SKILL.md"
            && f.severity == BudgetSeverity::Error
            && f.kind == BudgetFindingKind::BytesExceeded
    }));
    assert!(
        !rep.findings.iter().any(|f| f.rel_path == "skills/many-lines/SKILL.md"),
        "line count alone must not trigger budget findings: {:?}",
        rep.findings
    );
    assert!(rep.findings.iter().any(|f| {
        f.rel_path == "agent/profiles/warn-agent/AGENT.md"
            && f.severity == BudgetSeverity::Warning
            && f.kind == BudgetFindingKind::BytesExceeded
    }));
    assert!(rep.findings.iter().any(|f| {
        f.rel_path == "skills/broken/SKILL.md"
            && f.severity == BudgetSeverity::Error
            && f.kind == BudgetFindingKind::InvalidFrontmatter
    }));
}

#[tokio::test] // allow_core_test
async fn run_skill_ablation_stages_overlays_across_roots_and_gates_regressions() {
    let env = TestEnv::new();
    let repo = env.mkdir("repo");
    write(&repo.join("skills/alpha/SKILL.md"), &skill_doc("alpha", "Alpha.", "MODE=base"));
    write(&repo.join("clients/web/skills/ui-a/SKILL.md"), &skill_doc("ui-a", "UI A.", "keep"));
    write(&repo.join("packages/p/skills/ps/SKILL.md"), &skill_doc("ps", "PS.", "keep"));
    write(&repo.join("agent/profiles/cos/AGENT.md"), &skill_doc("cos", "Cos.", "AGENT=base"));
    write(&repo.join("downstream/skills/ds/SKILL.md"), &skill_doc("ds", "DS.", "DS=base"));
    write(&repo.join("downstream/agents/da/AGENT.md"), &skill_doc("da", "DA.", "DA=base"));

    let overlay = env.mkdir("overlay");
    write(&overlay.join("skills/alpha/SKILL.md"), &skill_doc("alpha", "Alpha.", "MODE=cand"));
    write(&overlay.join("downstream/skills/ds/SKILL.md"), &skill_doc("ds", "DS.", "DS=cand"));

    // Stray overlay doc outside recognized roots is rejected.
    let bad_ov = env.mkdir("bad_overlay");
    write(&bad_ov.join("SKILL.md"), &skill_doc("stray", "Stray.", "nope"));
    assert!(stage_instruction_overlay(
        &repo,
        Some(&bad_ov),
        &[],
        &[],
        true,
        &InstructionBudgets::default(),
        &env.tmp.path().join("stage_bad"),
    )
    .is_err());

    // Subtraction removal diff works cleanly.
    let base_st = stage_instruction_overlay(
        &repo,
        None,
        &[],
        &[],
        true,
        &InstructionBudgets::default(),
        &env.tmp.path().join("st_base"),
    )
    .unwrap();
    let cand_st = stage_instruction_overlay(
        &repo,
        Some(&overlay),
        &[PathBuf::from("clients/web/skills/ui-a")],
        &[],
        true,
        &InstructionBudgets::default(),
        &env.tmp.path().join("st_cand"),
    )
    .unwrap();
    let diff = diff_instruction_budgets(&base_st.budget, &cand_st.budget);
    assert_eq!(diff.modified, vec!["downstream/skills/ds/SKILL.md", "skills/alpha/SKILL.md"]);
    assert_eq!(diff.removed, vec!["clients/web/skills/ui-a/SKILL.md"]);
    assert_eq!(diff.unchanged_count, 3);

    // Three tasks: trigger task (excluded), held-out t-fix (improved), held-out t-keep (regressed).
    env.task("t-trigger", "+++\nid = \"t-trigger\"\ngrade = \"test -f ok\"\n+++\ntrigger\n");
    env.task("t-fix", "+++\nid = \"t-fix\"\ngrade = \"test -f ok\"\n+++\nfix\n");
    env.task("t-keep", "+++\nid = \"t-keep\"\ngrade = \"test -f ok\"\n+++\nkeep\n");

    let cmd = r#"sh -c '
set -e
test -f "$EVAL_SKILLS_MANIFEST"
test -f "$EVAL_AGENTS_MANIFEST"
if grep -q "MODE=cand" "$EVAL_OVERLAY_ROOT/skills/alpha/SKILL.md" && grep -q "DS=cand" "$EVAL_OVERLAY_ROOT/downstream/skills/ds/SKILL.md"; then
  if [ "$EVAL_TASK_ID" = "t-fix" ]; then touch ok; fi
  printf "{\"tokens_in\":120,\"tokens_out\":30,\"turns\":2,\"steps\":5}\n" > "$EVAL_TELEMETRY_FILE"
else
  if [ "$EVAL_TASK_ID" = "t-keep" ]; then touch ok; fi
  printf "{\"tokens_in\":100,\"tokens_out\":20,\"turns\":2,\"steps\":4}\n" > "$EVAL_TELEMETRY_FILE"
fi
'"#;

    let out_dir = env.tmp.path().join("ablate_out");
    let rep = run_skill_ablation(&SkillAblationConfig {
        repo_root: repo.clone(),
        tasks_dir: env.tasks_dir.clone(),
        cmd: cmd.into(),
        candidate_overlay: Some(overlay),
        exclude_task_ids: vec!["t-trigger".into()],
        out_dir: out_dir.clone(),
        ..SkillAblationConfig::default()
    })
    .await
    .unwrap();
    assert_eq!(rep.excluded_task_ids, vec!["t-trigger"]);
    assert_eq!(rep.paired_tasks, 2);
    assert_eq!(rep.improved_tasks, vec!["t-fix"]);
    assert_eq!(rep.regressed_tasks, vec!["t-keep"]);
    assert!(rep.overfit_suspected);
    assert!(!rep.gate_passed);
    assert_eq!(rep.overhead.delta_mean_total_tokens, Some(30.0));
    assert_eq!(rep.overhead.delta_mean_steps, Some(1.0));
    assert!(out_dir.join("ablation_report.json").is_file());
    assert!(out_dir.join("ablation_report.md").is_file());

    // CLI check-skill-budgets passes on valid fixture and ablate-skills --results exits non-zero on reject.
    let ok_out = env.cli_ok(&["check-skill-budgets", "--repo", repo.to_str().unwrap(), "--json"]);
    assert!(ok_out.contains("\"passed\": true"), "{ok_out}");
    let rej_out =
        env.cli(&["ablate-skills", "--results", out_dir.join("results.jsonl").to_str().unwrap()]);
    assert!(!rej_out.status.success());

    // Malformed candidate overlay fails loudly before running tasks.
    let broken_ov = env.mkdir("broken_ov");
    write(&broken_ov.join("skills/alpha/SKILL.md"), "---\nname: alpha\n---\n");
    let err = run_skill_ablation(&SkillAblationConfig {
        repo_root: repo,
        tasks_dir: env.tasks_dir.clone(),
        cmd: "true".into(),
        candidate_overlay: Some(broken_ov),
        out_dir: env.tmp.path().join("ablate_broken"),
        ..SkillAblationConfig::default()
    })
    .await
    .unwrap_err();
    assert!(err.contains("candidate overlay contains invalid instruction file"), "{err}");
}

#[test] // allow_core_test
fn checked_in_repo_instruction_docs_satisfy_budgets() {
    let repo = locate_repo_root().expect("locate repo root with skills/ and agent/profiles/");
    let rep = check_instruction_budgets(&repo, &[], true, &InstructionBudgets::default()).unwrap();
    assert!(
        rep.passed,
        "repo instruction budget failures: {:?}",
        rep.findings.iter().filter(|f| f.severity == BudgetSeverity::Error).collect::<Vec<_>>()
    );
    assert!(rep.docs.iter().any(|d| d.rel_path == "skills/review/SKILL.md"));
    assert!(rep.docs.iter().any(|d| d.rel_path == "packages/flywheel/skills/flywheel/SKILL.md"));
    assert!(rep.docs.iter().any(|d| d.rel_path == "agent/profiles/cos/AGENT.md"));
}
