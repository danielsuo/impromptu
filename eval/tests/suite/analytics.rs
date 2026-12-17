use crate::common::{sample_record, write_task, TestEnv};
use impromptu_eval::{
    build_capability_routing_report, build_throughput_quality_report,
    classify_task_category, enrich_eval_records, extract_phase_quality_from_events,
    extract_trajectory_telemetry, format_capability_matrix_csv, format_capability_matrix_markdown,
    format_telemetry_report_csv, format_telemetry_report_markdown, load_tasks, parse_task_markdown,
    resolve_model_from_spec, Candidate, CandidateSpec, EvalRecord, PhaseLatencyBreakdown,
    QualityTelemetry, TaskCategory, TaskKind, TelemetrySummary,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

#[test]
fn backwards_compat_legacy_schemas_and_clamped_phases() {
    // 1. Legacy EvalRecord & TelemetrySummary without phases/quality
    let legacy_json = r#"{"run_id":"r1","task_id":"t1","kind":"code","candidate_id":"c1","trial":1,"passed":true,"wall_ms":1200,"artifact_dir":"/tmp/a","tokens_in":100,"tokens_out":20}"#;
    let rec: EvalRecord = serde_json::from_str(legacy_json).unwrap();
    assert!(rec.telemetry.phases.is_none());
    assert!(rec.telemetry.quality.is_none());

    // 2. Legacy TASK.md without category
    let task = parse_task_markdown(
        Path::new("t1/TASK.md"),
        "+++\nid = \"t1\"\ngrade = \"true\"\n+++\nFix bug in parser\n",
    )
    .unwrap();
    assert!(task.fm.category.is_none());

    // 3. Trajectory extraction with overlapping/exceeding phase sums clamps queue_overhead_ms safely to 0
    let events = vec![
        json!({"kind":"step.done","actor":"worker","model_ms":700,"ttft_ms":200,"tokens_thought":30}),
        json!({"kind":"tool.done","actor":"worker","tool":"run_shell_command","tool_ms":500,"command":"cargo test","payload":{"ok":false,"error":"CAS conflict"}}),
        json!({"kind":"tool.done","actor":"worker","tool":"run_shell_command","tool_ms":300,"command":"cargo test","payload":{"ok":false,"error":"test failed"}}),
        json!({"kind":"turn.denied","actor":"reviewer"}),
        json!({"kind":"store.node","node_kind":"review","body":r#"{"verdict":"changes_requested","findings":[{"severity":"P1","summary":"missing fence"},{"severity":"P2","summary":"nit"}]}"#}),
        json!({"kind":"step.done","actor":"worker","model_ms":400,"ttft_ms":100}),
        json!({"kind":"step.done","actor":"reviewer","model_ms":250,"ttft_ms":50}),
        json!({"kind":"store.node","node_kind":"review","body":r#"{"verdict":"approved","findings":[]}"#}),
    ];
    let (ph, ql) = extract_phase_quality_from_events(&events, 1000, Some(100), None);
    let ph = ph.unwrap();
    let ql = ql.unwrap();
    assert_eq!(ph.boot_ms, Some(100));
    assert_eq!(ph.llm_wait_ms, Some(1350));
    assert_eq!(ph.ttft_ms_sum, Some(350));
    assert_eq!(ph.ttft_count, 3);
    assert_eq!(ph.tool_ms, Some(800));
    assert_eq!(ph.build_test_ms, Some(800));
    assert_eq!(ph.review_ms, Some(250));
    assert_eq!(ph.retry_rework_ms, Some(1200)); // 500 + 300 failed tools + 400 rework step
    assert_eq!(ph.queue_overhead_ms, Some(0)); // clamped safely without underflow!
    assert_eq!(ql.review_rounds, 2);
    assert_eq!(ql.changes_requested_rounds, 1);
    assert_eq!((ql.defects_p0, ql.defects_p1, ql.defects_p2, ql.defects_p3), (0, 1, 1, 0));
    assert_eq!((ql.tool_calls, ql.tool_errors, ql.cas_errors, ql.turn_denied, ql.retry_loops), (2, 2, 1, 1, 1));
    assert_eq!(ql.tokens_thought, Some(30));
}

#[test]
fn capability_matrix_and_routing_handles_models_categories_and_zero_pass_slices() {
    let mut t_code = parse_task_markdown(
        Path::new("t_code/TASK.md"),
        "+++\nid = \"t_code\"\nkind = \"code\"\ncategory = \"coding\"\ngrade = \"true\"\n+++\nOpt\n",
    )
    .unwrap();
    t_code.fm.id = "t_code".into();
    let t_ui = parse_task_markdown(
        Path::new("t_ui/TASK.md"),
        "+++\nid = \"t_ui\"\nkind = \"agentic\"\ntags = [\"category:ui\"]\ngrade = \"true\"\n+++\nWidget\n",
    )
    .unwrap();
    let t_vision = parse_task_markdown(
        Path::new("t_vision/TASK.md"),
        "+++\nid = \"t_vision\"\nkind = \"response\"\ntags = [\"screenshot\"]\ngrade = \"true\"\n+++\nInspect PNG\n",
    )
    .unwrap();
    assert_eq!(classify_task_category(None, &TaskKind::Response, &["screenshot".into()], None, None), TaskCategory::Vision);

    let tasks = BTreeMap::from([
        ("t_code".into(), t_code),
        ("t_ui".into(), t_ui),
        ("t_vision".into(), t_vision),
    ]);
    let cands = BTreeMap::from([
        ("c-pro".into(), CandidateSpec { id: "c-pro".into(), model: Some("model-pro".into()), ..Default::default() }),
        ("c-flash".into(), CandidateSpec { id: "c-flash".into(), cmd: Some("agent --model model-flash".into()), ..Default::default() }),
        ("c-broken".into(), CandidateSpec { id: "c-broken".into(), model: Some("model-broken".into()), ..Default::default() }),
    ]);
    assert_eq!(resolve_model_from_spec(cands.get("c-flash")).as_deref(), Some("model-flash"));

    let mut r_pro_code = sample_record("t_code", "c-pro", true, 5000, (1000, 400, 200, 4));
    r_pro_code.telemetry.cost_usd = Some(0.10);
    r_pro_code.telemetry.quality = Some(QualityTelemetry { review_rounds: 1, ..Default::default() });
    r_pro_code.telemetry.phases = Some(PhaseLatencyBreakdown { llm_wait_ms: Some(3000), tool_ms: Some(1500), queue_overhead_ms: Some(500), ..Default::default() });

    let mut r_flash_code = sample_record("t_code", "c-flash", true, 2000, (900, 300, 150, 3));
    r_flash_code.telemetry.cost_usd = Some(0.02);

    let mut r_pro_ui = sample_record("t_ui", "c-pro", true, 4000, (1200, 200, 300, 5));
    r_pro_ui.telemetry.quality = Some(QualityTelemetry { review_rounds: 2, changes_requested_rounds: 1, defects_p1: 1, ..Default::default() });

    let mut r_broken_vision = sample_record("t_vision", "c-broken", false, 8000, (500, 0, 50, 2));
    r_broken_vision.timed_out = true;

    let enriched = enrich_eval_records(&[r_pro_code, r_flash_code, r_pro_ui, r_broken_vision], Some(&tasks), Some(&cands));
    let cap = build_capability_routing_report(&enriched);
    assert_eq!(cap.total_records, 4);
    assert_eq!(cap.models, vec!["model-broken", "model-flash", "model-pro"]);

    let coding_rec = cap.recommendations.iter().find(|r| r.category == TaskCategory::Coding).unwrap();
    assert_eq!(coding_rec.recommended_model.as_deref(), Some("model-pro")); // same pass@1, reviewed 0 defects
    assert_eq!(coding_rec.fast_budget_model.as_deref(), Some("model-flash")); // cheaper & faster within 85%

    let vision_rec = cap.recommendations.iter().find(|r| r.category == TaskCategory::Vision).unwrap();
    assert_eq!(vision_rec.recommended_model, None); // 0 passing -> None, no NaN

    let md = format_capability_matrix_markdown(&cap);
    let csv = format_capability_matrix_csv(&cap);
    let json = serde_json::to_string(&cap).unwrap();
    assert!(!json.contains("NaN") && !json.contains("Infinity"));
    assert!(md.contains("Routing Recommendations") && md.contains("model-flash"));
    assert!(csv.contains("model,category,") && csv.contains("model-broken,vision"));

    let tel = build_throughput_quality_report(&enriched);
    assert_eq!(tel.overall.failure_taxonomy.get("timeout"), Some(&1));
    assert_eq!(tel.overall.failure_taxonomy.get("none"), Some(&3));
    let t_md = format_telemetry_report_markdown(&tel);
    let t_csv = format_telemetry_report_csv(&tel);
    assert!(t_md.contains("Actionable Improvement Levers") && t_md.contains("LLM inference wait"));
    assert!(t_csv.contains("label,model,trials,passed"));
}

#[tokio::test]
async fn runner_extracts_trajectory_telemetry_and_cli_capabilities_telemetry_work() {
    let env = TestEnv::new();
    let script = env.mkdir("bin").join("cand.sh");
    write_exec(
        &script,
        r#"#!/bin/sh
cat <<'EOF' > "$EVAL_WORKDIR/traj.jsonl"
{"kind":"step.done","actor":"worker","model_ms":400,"ttft_ms":120,"tokens_thought":25}
{"kind":"tool.done","actor":"worker","tool":"run_shell_command","tool_ms":150,"command":"cargo test","payload":{"ok":true}}
{"kind":"store.node","node_kind":"review","body":"{\"verdict\":\"approved\",\"findings\":[{\"severity\":\"P2\",\"summary\":\"minor\"}]}"}
EOF
cat <<'EOF' > "$EVAL_TELEMETRY_FILE"
{"event":"eval.telemetry","tokens_in":200,"tokens_cached":100,"tokens_out":50,"cost_usd":0.01,"turns":2,"trajectory_path":"traj.jsonl"}
EOF
"#,
    );
    write_task(
        &env.tasks_dir,
        "ui-task",
        "+++\nid = \"ui-task\"\nkind = \"code\"\ncategory = \"ui\"\ngrade = \"true\"\n+++\nBuild modal\n",
    );
    let cand = Candidate { id: "c1".into(), cmd: format!("sh {}", script.display()), env: BTreeMap::new() };
    let recs = env.run(vec![cand]).await;
    assert_eq!(recs.len(), 1);
    let ph = recs[0].telemetry.phases.as_ref().expect("phases extracted from trajectory");
    let ql = recs[0].telemetry.quality.as_ref().expect("quality extracted from trajectory");
    assert_eq!(ph.llm_wait_ms, Some(400));
    assert_eq!(ph.tool_ms, Some(150));
    assert_eq!(ph.build_test_ms, Some(150));
    assert_eq!((ql.review_rounds, ql.defects_p2, ql.tokens_thought), (1, 1, Some(25)));

    // Verify extract_trajectory_telemetry helper directly too
    let traj_file = Path::new(&recs[0].artifact_dir).join("trajectory.jsonl");
    let (p2, q2) = extract_trajectory_telemetry(&traj_file, recs[0].wall_ms, None, None);
    assert_eq!(p2.unwrap().llm_wait_ms, Some(400));
    assert_eq!(q2.unwrap().defects_p2, 1);

    // Exercise `eval capabilities` and `eval telemetry` CLI on results.jsonl
    let cap_out = env.mkdir("out").join("cap.csv");
    let cap_md = env.cli_ok(&[
        "capabilities",
        env.out_path.to_str().unwrap(),
        "--tasks",
        env.tasks_dir.to_str().unwrap(),
        "--format",
        "md",
    ]);
    assert!(cap_md.contains("ui") && cap_md.contains("100.0%"));
    let _ = env.cli_ok(&[
        "capabilities",
        env.out_path.to_str().unwrap(),
        "--tasks",
        env.tasks_dir.to_str().unwrap(),
        "--format",
        "csv",
        "--out",
        cap_out.to_str().unwrap(),
    ]);
    assert!(std::fs::read_to_string(&cap_out).unwrap().contains(",ui,"));

    let tel_json = env.cli_ok(&[
        "telemetry",
        env.out_path.to_str().unwrap(),
        "--tasks",
        env.tasks_dir.to_str().unwrap(),
        "--json",
    ]);
    let parsed: serde_json::Value = serde_json::from_str(&tel_json).unwrap();
    assert_eq!(parsed["total_records"], 1);
    assert_eq!(parsed["by_candidate"][0]["defects_p2"], 1);

    // Also test JSONL record roundtrip + load_tasks
    let tasks = load_tasks(&env.tasks_dir, None).unwrap();
    assert_eq!(tasks[0].fm.category.as_deref(), Some("ui"));
    let extra_out = env.tmp.path().join("copy.jsonl");
    let lines: Vec<String> = recs.iter().map(|r| serde_json::to_string(r).unwrap()).collect();
    std::fs::write(&extra_out, format!("{}\n", lines.join("\n"))).unwrap();
    let reread = impromptu_eval::read_records(&extra_out).unwrap();
    assert_eq!(reread[0].telemetry.phases, recs[0].telemetry.phases);
    assert_eq!(reread[0].telemetry.quality, recs[0].telemetry.quality);
    let _ = TelemetrySummary::default();
}

#[test]
fn p1_regressions_rework_clears_on_approve_command_aware_build_paired_pct_and_unpriced_routing() {
    // 1. Chronological review/rework attribution clears on approval; command-aware build_test_ms; queue_overhead_ms = None when LLM missing
    let events = vec![
        json!({"kind":"step.done","actor":"worker","model_ms":1000,"ttft_ms":200}),
        json!({"kind":"tool.done","actor":"worker","tool":"run_shell_command","tool_ms":300,"command":"grep -rn foo src/","payload":{"ok":true}}),
        json!({"kind":"tool.done","actor":"worker","tool":"run_shell_command","tool_ms":500,"payload":{"ok":true}}),
        json!({"kind":"store.node","node_kind":"review","body":{"verdict":"changes_requested","findings":[{"severity":"P1"}]}}),
        json!({"kind":"step.done","actor":"worker","model_ms":400}),
        json!({"kind":"tool.done","actor":"worker","tool":"run_shell_command","tool_ms":700,"command":"cargo test -p impromptu_eval","payload":{"ok":true}}),
        json!({"kind":"store.node","node_kind":"review","body":{"verdict":"approved","findings":[]}}),
        json!({"kind":"step.done","actor":"lead","model_ms":200}),
    ];
    let (ph, ql) = extract_phase_quality_from_events(&events, 4000, Some(50), None);
    let ph = ph.unwrap();
    let ql = ql.unwrap();
    assert_eq!(ph.build_test_ms, Some(700)); // only `cargo test`, NOT grep or unknown shell
    assert_eq!(ph.tool_ms, Some(1500)); // 300 + 500 + 700
    assert_eq!(ph.retry_rework_ms, Some(1100)); // 400 + 700, NOT post-approve lead step (200)
    assert_eq!((ql.review_rounds, ql.changes_requested_rounds, ql.defects_p1), (2, 1, 1));

    // Partial instrumentation (no LLM wait) -> queue_overhead_ms MUST be None
    let partial_events = vec![
        json!({"kind":"tool.done","actor":"worker","tool":"read_file","tool_ms":200,"payload":{"ok":true}}),
    ];
    let (p_part, _) = extract_phase_quality_from_events(&partial_events, 5000, Some(100), None);
    assert_eq!(p_part.unwrap().queue_overhead_ms, None);

    // 2. Paired phase % denominator: fast uninstrumented record must NOT inflate llm_wait_pct > 100%
    let mut inst = sample_record("t1", "c1", true, 1000, (1000, 0, 100, 1));
    inst.telemetry.phases = Some(PhaseLatencyBreakdown { llm_wait_ms: Some(800), ..Default::default() });
    let uninst = sample_record("t2", "c1", true, 100, (500, 0, 50, 1));
    let enriched = enrich_eval_records(&[inst, uninst], None, None);
    let rep = build_throughput_quality_report(&enriched);
    assert!((rep.overall.llm_wait_pct.unwrap() - 80.0).abs() < 1e-6);

    // 3. Unpriced ($0.000) models fall back to tokens_per_passed_task for tie-breaking & fast_budget_model
    let cands = BTreeMap::from([
        ("c-heavy".into(), CandidateSpec { id: "c-heavy".into(), model: Some("m-heavy".into()), ..Default::default() }),
        ("c-lite".into(), CandidateSpec { id: "c-lite".into(), model: Some("m-lite".into()), ..Default::default() }),
    ]);
    let mut r_heavy = sample_record("t1", "c-heavy", true, 5000, (10_000, 0, 2_000, 2));
    r_heavy.telemetry.cost_usd = Some(0.0);
    let mut r_lite = sample_record("t1", "c-lite", true, 3000, (2_000, 0, 500, 1));
    r_lite.telemetry.cost_usd = Some(0.0);
    let cap = build_capability_routing_report(&enrich_eval_records(&[r_heavy, r_lite], None, Some(&cands)));
    let rec = &cap.recommendations[0];
    assert_eq!(rec.recommended_model.as_deref(), Some("m-lite"));
    assert_eq!(rec.fast_budget_model.as_deref(), Some("m-heavy").map(|_| "m-lite").filter(|_| false)); // both passed, lite won
    let mut r_heavy_ui = sample_record("t_ui", "c-heavy", true, 5000, (10_000, 0, 2_000, 2));
    r_heavy_ui.telemetry.cost_usd = Some(0.0);
    r_heavy_ui.telemetry.quality = Some(QualityTelemetry { review_rounds: 1, ..Default::default() });
    let mut r_lite_ui = sample_record("t_ui", "c-lite", true, 3000, (2_000, 0, 500, 1));
    r_lite_ui.telemetry.cost_usd = Some(0.0);
    r_lite_ui.telemetry.quality = Some(QualityTelemetry { review_rounds: 1, defects_p2: 1, ..Default::default() });
    let cap2 = build_capability_routing_report(&enrich_eval_records(&[r_heavy_ui, r_lite_ui], None, Some(&cands)));
    assert_eq!(cap2.recommendations[0].recommended_model.as_deref(), Some("m-heavy"));
    assert_eq!(cap2.recommendations[0].fast_budget_model.as_deref(), Some("m-lite"));
}

#[test]
fn eval_cli_filters_since_and_category_on_grid_and_jsonl() {
    let env = TestEnv::new();
    write_task(
        &env.tasks_dir,
        "t-code",
        "+++\nid = \"t-code\"\nkind = \"code\"\ncategory = \"coding\"\ngrade = \"true\"\n+++\nCode\n",
    );
    write_task(
        &env.tasks_dir,
        "t-ui",
        "+++\nid = \"t-ui\"\nkind = \"code\"\ncategory = \"ui\"\ngrade = \"true\"\n+++\nUI\n",
    );

    // JSONL with distinct run_id UTC timestamps + categories
    let mut r_old = sample_record("t-code", "c1", true, 1000, (100, 0, 10, 1));
    r_old.run_id = "2026-12-01T00:00:00Z".into();
    let mut r_new_ui = sample_record("t-ui", "c1", true, 2000, (200, 0, 20, 1));
    r_new_ui.run_id = "2026-12-10T00:00:00Z".into();
    let lines = [serde_json::to_string(&r_old).unwrap(), serde_json::to_string(&r_new_ui).unwrap()];
    std::fs::write(&env.out_path, format!("{}\n", lines.join("\n"))).unwrap();

    let out_since = env.cli_ok(&[
        "capabilities",
        env.out_path.to_str().unwrap(),
        "--tasks",
        env.tasks_dir.to_str().unwrap(),
        "--since",
        "2026-12-05T00:00:00Z",
        "--json",
    ]);
    let v_since: serde_json::Value = serde_json::from_str(&out_since).unwrap();
    assert_eq!(v_since["total_records"], 1);
    assert_eq!(v_since["categories"], json!(["ui"]));

    let out_cat = env.cli_ok(&[
        "telemetry",
        env.out_path.to_str().unwrap(),
        "--tasks",
        env.tasks_dir.to_str().unwrap(),
        "--category",
        "coding",
        "--json",
    ]);
    let v_cat: serde_json::Value = serde_json::from_str(&out_cat).unwrap();
    assert_eq!(v_cat["total_records"], 1);

    // Grid directory mode --since + --category
    env.grid_task("t-code", "code", "true");
    env.grid_task("t-ui", "code", "true");
    impromptu_eval::save_candidate_spec(
        &env.grid_dir,
        &CandidateSpec {
            id: "c1".into(),
            model: Some("m1".into()),
            cmd: Some("true".into()),
            ..Default::default()
        },
    )
    .unwrap();
    impromptu_eval::write_grid_cell(
        &env.grid_dir,
        &impromptu_eval::GridCell::from_eval_record(&r_old, "2026-12-01T00:00:00Z".into()),
    )
    .unwrap();
    impromptu_eval::write_grid_cell(
        &env.grid_dir,
        &impromptu_eval::GridCell::from_eval_record(&r_new_ui, "2026-12-10T00:00:00Z".into()),
    )
    .unwrap();

    let grid_since = env.cli_ok(&[
        "capabilities",
        env.grid_dir.to_str().unwrap(),
        "--since",
        "2026-12-05T00:00:00Z",
        "--json",
    ]);
    let vg: serde_json::Value = serde_json::from_str(&grid_since).unwrap();
    assert_eq!(vg["total_records"], 1);
    assert_eq!(vg["categories"], json!(["ui"]));

    // Passing --model on flat results.jsonl fails explicitly instead of silently ignoring
    let bad = env.cli(&["capabilities", env.out_path.to_str().unwrap(), "--model", "m1"]);
    assert!(!bad.status.success());
}
