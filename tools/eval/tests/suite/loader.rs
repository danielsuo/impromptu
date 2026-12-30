//! Task frontmatter, `TaskKind` serde, and telemetry parsing tests.

use crate::common::TestEnv;
use impromptu_eval::{
    candidate_spec_to_candidate, load_candidate_specs, load_eval_grid, parse_task_markdown,
    save_candidate_spec, write_grid_cell, CandidateSpec, EvalRecord, GridCell, GridTaskStatus,
    TaskKind,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[test] // allow_core_test
fn parse_task_markdown_validates_frontmatter_and_paths() {
    let raw = concat!(
        "+++\nid = \"task-alpha\"\ntimeout_secs = 45\ngrade = \"test -f ok.txt\"\n\n",
        "[env]\nsetup = \"echo setup\"\nteardown = \"echo td\"\n\n",
        "[source]\nsubmitted_cl = 12345\n+++\nFix the bug.\n\nKeep changes minimal.\n",
    );
    let task = parse_task_markdown(Path::new("/tmp/t/TASK.md"), raw).unwrap();
    assert_eq!(
        (
            task.id.as_str(),
            task.timeout_secs,
            task.env.setup.as_deref(),
            task.env.teardown.as_deref()
        ),
        ("task-alpha", Some(45), Some("echo setup"), Some("echo td"))
    );
    assert_eq!(
        (task.grade.as_str(), task.prompt.as_str(), task.source.is_some()),
        ("test -f ok.txt", "Fix the bug.\n\nKeep changes minimal.", true)
    );

    for bad in [
        "no frontmatter",
        "+++\nid = \"../bad\"\ngrade = \"true\"\n+++\nhi",
        "+++\nid = \"empty-grade\"\ngrade = \"\"\n+++\nhi",
        "---\nid: yaml-rejected\ngrade: \"true\"\n---\nhi",
    ] {
        assert!(parse_task_markdown(Path::new("TASK.md"), bad).is_err());
    }
}

#[test] // allow_core_test
fn task_kind_serde_defaults_built_in_and_custom_variants() {
    for (body, expected_kind, expected_rubric) in [
        ("+++\nid = \"t0\"\ngrade = \"true\"\n+++\nhi\n", TaskKind::Code, vec![]),
        ("+++\nid = \"t1\"\nkind = \"response\"\ngrade = \"true\"\nrubric = [\"be concise\"]\n+++\nhi\n", TaskKind::Response, vec!["be concise".to_string()]),
        ("+++\nid = \"t2\"\nkind = \"agentic\"\ngrade = \"true\"\n+++\nhi\n", TaskKind::Agentic, vec![]),
        ("+++\nid = \"t3\"\nkind = \"custom_eval\"\ngrade = \"true\"\n+++\nhi\n", TaskKind::Other("custom_eval".into()), vec![]),
    ] {
        let t = parse_task_markdown(Path::new("t/TASK.md"), body).unwrap();
        assert_eq!((&t.kind, &t.rubric), (&expected_kind, &expected_rubric));
        let rt: TaskKind = serde_json::from_str(&serde_json::to_string(&t.kind).unwrap()).unwrap();
        assert_eq!(rt, expected_kind);
    }
    assert_eq!(TaskKind::Other("custom_eval".into()).as_str(), "custom_eval");
    assert!(parse_task_markdown(
        Path::new("t/TASK.md"),
        "+++\nid = \"t-bad\"\nkind = \"   \"\ngrade = \"true\"\n+++\nhi\n"
    )
    .is_err());

    let legacy_json = r#"{"run_id":"r0","task_id":"legacy","candidate_id":"c1","trial":1,"passed":true,"setup_ok":true,"candidate_exit_code":0,"grade_exit_code":0,"timed_out":false,"wall_ms":10,"artifact_dir":"/tmp/a"}"#;
    let legacy_rec: EvalRecord = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(legacy_rec.kind, TaskKind::Code);
}

#[test] // allow_core_test
fn grid_candidate_spec_and_cell_roundtrip_and_retired_tasks() {
    let env = TestEnv::new();
    env.grid_task("t-active", "code", "exit 0");
    env.grid_task("t-new", "response", "exit 0");

    let mut cand_env = BTreeMap::new();
    cand_env.insert("FOO".into(), "bar".into());
    let spec = CandidateSpec {
        id: "cand-alpha".into(),
        runner: Some("imp".into()),
        model: Some("gpt-5.4".into()),
        revision: Some("cl/102900000".into()),
        skills: vec!["google_skills".into()],
        command: Some("echo".into()),
        args: vec!["hello world".into()],
        notes: Some("baseline".into()),
        env: cand_env,
        ..CandidateSpec::default()
    };
    let h_orig = spec.fingerprint();
    let cand_toml_path = save_candidate_spec(&env.grid_dir, &spec).unwrap();
    let mut toml_body = fs::read_to_string(&cand_toml_path).unwrap();
    toml_body.push_str("\n[config]\ncontext_tokens = 128000\n\n[meta]\nnote_tag = \"v1\"\n");
    fs::write(&cand_toml_path, toml_body).unwrap();

    let loaded_specs = load_candidate_specs(&env.grid_dir.join("candidates")).unwrap();
    assert_eq!(loaded_specs.len(), 1);
    assert!(
        loaded_specs[0].meta.contains_key("note_tag")
            && loaded_specs[0].config.contains_key("context_tokens")
    );
    assert_eq!(
        (
            loaded_specs[0].revision.as_deref(),
            &loaded_specs[0].skills,
            loaded_specs[0].spec_hash.as_deref()
        ),
        (Some("cl/102900000"), &vec!["google_skills".into()], Some(h_orig.as_str()))
    );
    assert_ne!(loaded_specs[0].fingerprint(), h_orig);
    let mut notes_only = spec.clone();
    notes_only.notes = Some("changed note".into());
    assert_eq!(notes_only.fingerprint(), h_orig);

    let runnable = candidate_spec_to_candidate(&loaded_specs[0]).unwrap();
    assert_eq!(
        (runnable.cmd.as_str(), runnable.env.get("FOO").map(String::as_str)),
        ("echo 'hello world'", Some("bar"))
    );
    assert_eq!(impromptu_eval::shell_quote("plain"), "plain");
    assert_eq!(impromptu_eval::shell_quote(""), "''");
    assert_eq!(impromptu_eval::shell_quote("a'b c"), "\"a'b c\"");

    let backfilled_json = r#"{"run_id":"20261124T120518Z_100tasks","task_id":"t-active","kind":"code","candidate_id":"cand-alpha","trial":1,"passed":true,"setup_ok":true,"candidate_exit_code":0,"grade_exit_code":0,"timed_out":false,"wall_ms":0,"wall_secs":1.25,"artifact_dir":"/tmp/art","error":null,"tokens_in":1200,"tokens_cached":null,"tokens_out":80,"cost_usd":null,"turns":3,"boot_ms":200,"ready_ms":350,"steps":4,"tool_calls":5,"tool_errors":0,"done_reason":"completed","experiment_id":"002-store-swarm-vs-worker","timestamp":"2026-11-24T12:05:18Z"}"#;
    let active_cell: GridCell = serde_json::from_str(backfilled_json).unwrap();
    assert_eq!(
        (active_cell.effective_wall_ms(), active_cell.eval_id.as_deref()),
        (1250, Some("002-store-swarm-vs-worker"))
    );
    write_grid_cell(&env.grid_dir, &active_cell).unwrap();

    let mut retired_cell = active_cell.clone();
    retired_cell.task_id = "t-retired".into();
    retired_cell.passed = false;
    write_grid_cell(&env.grid_dir, &retired_cell).unwrap();

    let grid = load_eval_grid(&env.grid_dir, None).unwrap();
    let trials: Vec<u32> = grid
        .cells
        .iter()
        .filter(|c| c.candidate_id == "cand-alpha" && c.task_id == "t-active")
        .map(|c| c.trial)
        .collect();
    assert_eq!(trials, vec![1]);
    assert_eq!(grid.candidates["cand-alpha"].model.as_deref(), Some("gpt-5.4"));
    assert_eq!(
        (
            grid.tasks["t-active"].status,
            grid.tasks["t-new"].status,
            grid.tasks["t-retired"].status,
            grid.cells.len()
        ),
        (GridTaskStatus::Active, GridTaskStatus::Active, GridTaskStatus::Retired, 2)
    );

    let mut bad = active_cell;
    bad.candidate_id = "other".into();
    fs::write(
        env.grid_dir.join("results/cand-alpha/t-active/trial_2.json"),
        serde_json::to_string(&bad).unwrap(),
    )
    .unwrap();
    assert!(load_eval_grid(&env.grid_dir, None).is_err());
}
