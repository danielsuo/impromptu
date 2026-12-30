//! Sparse eval-grid runner, slice, and paired-comparison tests.

use crate::common::{sample_record, TestEnv};
use impromptu_eval::{
    compare_grid, format_grid_report, grid_cell_path, load_eval_grid, run_eval_grid,
    save_candidate_spec, slice_grid, validate_safe_id, write_grid_cell, CandidateSpec, GridCell,
    GridRunConfig, GridSliceQuery, GridTaskStatus, TaskKind,
};
use serde_json::Value;
use std::fs;

#[test] // allow_core_test
fn grid_slice_and_compare_paired_intersection_and_cli() {
    let env = TestEnv::new();
    for (id, kind) in [
        ("t-shared-1", "code"),
        ("t-shared-2", "code"),
        ("t-a-only", "response"),
        ("t-b-only", "code"),
        ("t-unrun", "code"),
    ] {
        env.grid_task(id, kind, "exit 0");
    }
    fs::write(env.grid_dir.join("retired.txt"), "t-retired\n").unwrap();

    for (id, runner, model, rev, skills) in [
        ("cand-a", "store-swarm", "model-a", "cl/100", vec!["google_skills".into(), "vcs".into()]),
        ("cand-b", "worker", "model-b", "pr/200", vec!["custom_skills".into()]),
    ] {
        save_candidate_spec(
            &env.grid_dir,
            &CandidateSpec {
                id: id.into(),
                runner: Some(runner.into()),
                model: Some(model.into()),
                revision: Some(rev.into()),
                skills,
                cmd: Some("true".into()),
                ..CandidateSpec::default()
            },
        )
        .unwrap();
    }

    for (task, kind, cand, passed, wall, ts) in [
        ("t-shared-1", TaskKind::Code, "cand-a", true, 100, "2026-11-24T10:00:00Z"),
        ("t-shared-2", TaskKind::Code, "cand-a", true, 200, "2026-11-24T12:00:00Z"),
        ("t-a-only", TaskKind::Response, "cand-a", false, 300, "2026-11-24T12:00:00Z"),
        ("t-retired", TaskKind::Code, "cand-a", false, 400, "2026-11-24T12:00:00Z"),
        ("t-shared-1", TaskKind::Code, "cand-b", false, 150, "2026-11-24T10:00:00Z"),
        ("t-shared-2", TaskKind::Code, "cand-b", true, 250, "2026-11-24T12:00:00Z"),
        ("t-b-only", TaskKind::Code, "cand-b", true, 350, "2026-11-24T12:00:00Z"),
    ] {
        let mut rec = sample_record(task, cand, passed, wall, (100, 20, 40, 2));
        rec.kind = kind;
        write_grid_cell(&env.grid_dir, &GridCell::from_eval_record(&rec, ts.into())).unwrap();
    }

    let grid = load_eval_grid(&env.grid_dir, None).unwrap();
    assert_eq!(grid.tasks["t-retired"].status, GridTaskStatus::Retired);

    let cmp = compare_grid(
        &grid,
        &GridSliceQuery {
            candidates: vec!["cand-a".into(), "cand-b".into()],
            active_only: true,
            ..GridSliceQuery::default()
        },
    )
    .unwrap();
    assert_eq!((cmp.grid.active_tasks, cmp.grid.retired_tasks), (5, 0));
    assert_eq!(cmp.grid.intersection_task_ids, vec!["t-shared-1", "t-shared-2"]);
    assert!((cmp.grid.full_summary[0].report.pass_at_1 - (2.0 / 3.0)).abs() < 1e-9);
    assert!((cmp.grid.full_summary[1].report.pass_at_1 - (2.0 / 3.0)).abs() < 1e-9);
    assert_eq!(
        (cmp.deltas.len(), cmp.deltas[0].shared_tasks, cmp.deltas[0].unchanged_tasks),
        (1, 2, 1)
    );
    assert!(
        (cmp.deltas[0].baseline_pass_at_1 - 1.0).abs() < 1e-9
            && (cmp.deltas[0].candidate_pass_at_1 - 0.5).abs() < 1e-9
            && (cmp.deltas[0].delta_pass_at_1 + 0.5).abs() < 1e-9
    );
    assert_eq!(cmp.deltas[0].regressed_tasks, vec!["t-shared-1"]);

    let resp_slice = slice_grid(
        &grid,
        &GridSliceQuery { kind: Some(TaskKind::Response), ..GridSliceQuery::default() },
    )
    .unwrap();
    assert_eq!((resp_slice.total_tasks, resp_slice.matrix[0].task_id.as_str()), (1, "t-a-only"));
    assert!(resp_slice.matrix[0].cells["cand-b"].is_none());

    let since_slice = slice_grid(
        &grid,
        &GridSliceQuery {
            since: Some("2026-11-24T11:00:00Z".into()),
            active_only: true,
            ..GridSliceQuery::default()
        },
    )
    .unwrap();
    assert_eq!(since_slice.intersection_task_ids, vec!["t-shared-2"]);

    let gdir = env.grid_dir.to_str().unwrap();
    let grid_txt = env.cli_ok(&["grid", gdir, "--candidates", "cand-a,cand-b"]);
    assert!(
        grid_txt.contains("Full Candidate Summary:")
            && grid_txt.contains("Paired Intersection (2 shared task(s)):")
            && grid_txt.contains("—")
    );

    let parsed: Value = serde_json::from_str(&env.cli_ok(&[
        "compare",
        gdir,
        "--candidates",
        "cand-a,cand-b",
        "--active-only",
        "--json",
    ]))
    .unwrap();
    assert_eq!(
        (&parsed["grid"]["intersection_task_ids"], &parsed["deltas"][0]["shared_tasks"]),
        (&serde_json::json!(["t-shared-1", "t-shared-2"]), &Value::from(2))
    );

    for (flag, val, expected_cand) in [
        ("--runner", "worker", "cand-b"),
        ("--model", "model-a", "cand-a"),
        ("--revision", "pr/200", "cand-b"),
        ("--skills", "vcs", "cand-a"),
    ] {
        let j: Value =
            serde_json::from_str(&env.cli_ok(&["grid", gdir, flag, val, "--json"])).unwrap();
        assert_eq!(j["candidates"], serde_json::json!([expected_cand]));
    }
}

#[tokio::test]
async fn grid_runner_skips_existing_cells_unless_force_and_cli() {
    let env = TestEnv::new();
    let tasks_dir = env.grid_dir.join("tasks");
    let count_log = env.tmp.path().join("exec.log");
    for id in ["alpha", "beta"] {
        env.grid_task(id, "code", "exit 0");
    }

    let spec = CandidateSpec {
        id: "c1".into(),
        cmd: Some(format!("printf '%s\\n' \"$EVAL_TASK_ID\" >> {}", count_log.display())),
        ..CandidateSpec::default()
    };
    let mut cfg = GridRunConfig {
        grid_dir: env.grid_dir.clone(),
        tasks_dir: tasks_dir.clone(),
        candidates: vec![spec.clone()],
        trials: 1,
        jobs: 2,
        ..GridRunConfig::default()
    };

    assert_eq!(run_eval_grid(&cfg).await.unwrap().len(), 2);
    assert!(env.grid_dir.join("candidates/c1.toml").is_file());
    assert!(
        grid_cell_path(&env.grid_dir, "c1", "alpha", 1).is_file()
            && grid_cell_path(&env.grid_dir, "c1", "beta", 1).is_file()
    );
    assert_eq!(run_eval_grid(&cfg).await.unwrap().len(), 0);
    assert_eq!(fs::read_to_string(&count_log).unwrap().lines().count(), 2);

    env.grid_task("gamma", "code", "exit 0");
    let third = run_eval_grid(&cfg).await.unwrap();
    assert_eq!((third.len(), third[0].task_id.as_str()), (1, "gamma"));
    assert_eq!(fs::read_to_string(&count_log).unwrap().lines().count(), 3);

    cfg.trials = 2;
    let fourth = run_eval_grid(&cfg).await.unwrap();
    assert_eq!(fourth.len(), 3);
    assert!(fourth.iter().all(|r| r.trial == 2));
    assert_eq!(fs::read_to_string(&count_log).unwrap().lines().count(), 6);

    let gdir = env.grid_dir.to_str().unwrap();
    assert!(env
        .cli_ok(&["run", "--grid", gdir, "--candidate", "c1", "--filter", "alpha"])
        .contains("recorded 0 new trial(s)"));
    assert!(env
        .cli_ok(&["run", "--grid", gdir, "--candidate", "c1", "--filter", "alpha", "--force"])
        .contains("recorded 1 new trial(s)"));
    assert_eq!(fs::read_to_string(&count_log).unwrap().lines().count(), 7);

    let loaded = load_eval_grid(&env.grid_dir, None).unwrap();
    assert_eq!(loaded.cells.len(), 6);
    assert!(loaded
        .cells
        .iter()
        .all(|c| c.spec_hash.as_deref() == Some(spec.fingerprint().as_str())));

    let mut mutated = spec.clone();
    mutated.revision = Some("cl/999".into());
    mutated.skills = vec!["vcs".into()];
    cfg.candidates = vec![mutated.clone()];
    cfg.trials = 1;
    cfg.force = false;
    assert!(run_eval_grid(&cfg).await.unwrap_err().contains("spec_hash"));

    let c1_toml = env.grid_dir.join("candidates/c1.toml");
    let stripped =
        fs::read_to_string(&c1_toml)
            .unwrap()
            .lines()
            .filter(|l| !l.starts_with("spec_hash"))
            .map(|l| {
                if l.starts_with("id =") {
                    format!("{l}\nrevision = \"cl/999\"")
                } else {
                    l.into()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
    fs::write(&c1_toml, format!("{stripped}\n")).unwrap();
    let cli_fail = env.cli(&["run", "--grid", gdir, "--candidate", "c1"]);
    assert!(
        !cli_fail.status.success() && String::from_utf8_lossy(&cli_fail.stderr).contains("--force")
    );

    cfg.force = true;
    assert_eq!(run_eval_grid(&cfg).await.unwrap().len(), 3);
    let reloaded = load_eval_grid(&env.grid_dir, None).unwrap();
    let new_hash = mutated.fingerprint();
    assert_eq!(reloaded.candidates["c1"].spec_hash.as_deref(), Some(new_hash.as_str()));
    assert_eq!(
        reloaded
            .cells
            .iter()
            .find(|c| c.task_id == "alpha" && c.trial == 1)
            .unwrap()
            .spec_hash
            .as_deref(),
        Some(new_hash.as_str())
    );
}

#[test] // allow_core_test
fn format_grid_report_handles_colons_and_spaces_in_candidate_ids() {
    let env = TestEnv::new();
    env.grid_task("t1", "code", "exit 0");
    let cands = ["cand:", "provider:model-x", "cand with space"];
    for id in cands {
        validate_safe_id("candidate", id).unwrap();
        let rec = sample_record("t1", id, true, 120, (10, 5, 2, 1));
        write_grid_cell(
            &env.grid_dir,
            &GridCell::from_eval_record(&rec, "2026-11-29T00:00:00Z".into()),
        )
        .unwrap();
    }
    for bad in ["bad\tid", "bad\nid", "bad\0id", "../bad", "bad/id", " leading"] {
        assert!(validate_safe_id("candidate", bad).is_err(), "expected error for {bad:?}");
    }

    let grid = load_eval_grid(&env.grid_dir, None).unwrap();
    let report = slice_grid(
        &grid,
        &GridSliceQuery {
            candidates: cands.iter().map(|s| (*s).into()).collect(),
            ..GridSliceQuery::default()
        },
    )
    .unwrap();
    let rendered = format_grid_report(&report);
    for id in cands {
        assert!(rendered.contains(id), "missing full candidate id {id:?} in:\n{rendered}");
    }
}
