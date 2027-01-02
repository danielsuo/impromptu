//! Trial execution lifecycle, timeout/teardown, `env.exec`, and artifact contract tests.

use crate::common::{cand, find_eval_binary, TestEnv};
use impromptu_eval::{run_eval, EvalRecord, TaskKind};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[tokio::test]
async fn lifecycle_runs_setup_candidate_grade_teardown_and_isolates_prompt() {
    let env = TestEnv::new();
    let markers = env.mkdir("markers");
    env.task(
        "case1",
        &format!(
            "+++\nid = \"case1\"\ntimeout_secs = 30\ngrade = 'test \"$(cat out.txt)\" = \"hello\" && test -f starter.txt && echo grade >> {m}/log'\n\n[env]\nsetup = \"echo starter > starter.txt && echo setup >> {m}/log\"\nteardown = \"echo teardown >> {m}/log\"\n\n[source]\nsecret_cl = 999999\n+++\nWrite hello\n",
            m = markers.display()
        ),
    );
    let rows = env
        .run(vec![cand(
            "cand-ok",
            "printf '%s' \"$EVAL_PROMPT\" > prompt_seen.txt && test \"$(cat \"$EVAL_PROMPT_FILE\")\" = \"Write hello\" && echo hello > out.txt",
        )])
        .await;
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert!(r.passed && r.setup_ok && !r.timed_out);
    assert_eq!((r.candidate_exit_code, r.grade_exit_code), (Some(0), Some(0)));
    assert_eq!(fs::read_to_string(markers.join("log")).unwrap(), "setup\ngrade\nteardown\n");
    assert!(Path::new(&r.artifact_dir).join("candidate.stdout").exists());
    assert!(Path::new(&r.artifact_dir).join("grade.stdout").exists());
}

#[tokio::test]
async fn timeout_and_setup_failure_still_run_teardown() {
    let env = TestEnv::new();
    let markers = env.mkdir("markers");
    env.task(
        "t-timeout",
        &format!(
            "+++\nid = \"t-timeout\"\ntimeout_secs = 1\ngrade = \"echo should_not_grade >> {m}/td && exit 0\"\n\n[env]\nteardown = \"echo td_timeout >> {m}/td\"\n+++\nSleep forever\n",
            m = markers.display()
        ),
    );
    env.task(
        "t-setup-fail",
        &format!(
            "+++\nid = \"t-setup-fail\"\ntimeout_secs = 10\ngrade = \"exit 0\"\n\n[env]\nsetup = \"exit 7\"\nteardown = \"echo td_setup >> {m}/td\"\n+++\nNever runs\n",
            m = markers.display()
        ),
    );
    let mut cfg = env.run_cfg(vec![cand("sleeper", "sleep 15")]);
    cfg.jobs = 2;
    let rows = run_eval(&cfg).await.unwrap();
    assert_eq!(rows.len(), 2);

    let to_row = rows.iter().find(|r| r.task_id == "t-timeout").unwrap();
    assert!(!to_row.passed && to_row.timed_out && to_row.grade_exit_code.is_none());

    let sf_row = rows.iter().find(|r| r.task_id == "t-setup-fail").unwrap();
    assert!(!sf_row.passed && !sf_row.setup_ok && sf_row.candidate_exit_code.is_none());

    let td_log = fs::read_to_string(markers.join("td")).unwrap();
    assert!(
        td_log.contains("td_timeout")
            && td_log.contains("td_setup")
            && !td_log.contains("should_not_grade")
    );
}

#[tokio::test]
async fn env_exec_wraps_candidate_and_grade_only() {
    let env = TestEnv::new();
    env.task(
        "exec-wrap",
        concat!(
            "+++\nid = \"exec-wrap\"\n",
            "grade = 'test \"$WRAPPED\" = \"yes\" && test \"$(cat trace.txt)\" = \"setup cand\"'\n\n",
            "[env]\nsetup = 'test -z \"${WRAPPED:-}\" && echo setup > trace.txt'\n",
            "exec = 'WRAPPED=yes sh -c {cmd}'\nteardown = 'test -z \"${WRAPPED:-}\"'\n+++\nRun wrapped\n",
        ),
    );
    let rows = env
        .run(vec![cand("c1", "test \"$WRAPPED\" = \"yes\" && printf 'setup cand' > trace.txt")])
        .await;
    assert!(rows[0].passed);
}

#[tokio::test]
async fn tape_path_is_preserved_in_artifacts_before_teardown_deletes_workdir() {
    let env = TestEnv::new();
    env.task(
        "tape-task",
        "+++\nid = \"tape-task\"\ngrade = \"test -f ok\"\n\n[env]\nteardown = \"rm -f .eval_runner_tape.jsonl\"\n+++\nWrite tape\n",
    );
    let rows = env
        .run(vec![cand(
            "runner-oneshot",
            concat!(
                "touch ok && printf '{\"kind\":\"step\",\"n\":1}\\n' > \"$EVAL_WORKDIR/.eval_runner_tape.jsonl\" && ",
                "printf '{\"event\":\"eval.telemetry\",\"tokens_in\":100,\"tokens_out\":20,\"tape_path\":\"%s/.eval_runner_tape.jsonl\"}\\n' \"$EVAL_WORKDIR\""
            ),
        )])
        .await;
    let r = &rows[0];
    assert!(r.passed);
    let expected = PathBuf::from(&r.artifact_dir).join("trajectory.jsonl");
    assert_eq!(r.telemetry.tape_path.as_deref(), expected.to_str());
    assert_eq!(r.telemetry.trajectory_path.as_deref(), expected.to_str());
    assert_eq!(fs::read_to_string(&expected).unwrap(), "{\"kind\":\"step\",\"n\":1}\n");
}

#[tokio::test]
async fn trial_package_writes_all_six_files_and_runs_after_trial_cmd() {
    let env = TestEnv::new();
    let hook_dir = env.mkdir("hook_out");
    env.task(
        "pkg-task",
        concat!(
            "+++\nid = \"pkg-task\"\ntimeout_secs = 30\ngrade = \"test -f result.txt\"\n\n",
            "[env]\nsetup = \"echo ready > ready.txt\"\nteardown = \"rm -f raw_trajectory.jsonl && echo td_done\"\n\n",
            "[source]\norigin = \"unit-test\"\n+++\nCreate result.txt.\n",
        ),
    );
    let hook_script = format!(
        concat!(
            "for f in task.json candidate.json telemetry.json trajectory.jsonl metrics.json teardown.stdout; do test -f \"$EVAL_ARTIFACT_DIR/$f\" || exit 1; done && ",
            "printf '%s|%s|%s|%s|%s|%s' \"$EVAL_RUN_ID\" \"$EVAL_TASK_ID\" \"$EVAL_CANDIDATE_ID\" \"$EVAL_TRIAL\" \"$EVAL_PASSED\" \"$EVAL_ARTIFACT_DIR\" > {}/seen.txt && echo hook_ok"
        ),
        hook_dir.display()
    );
    let mut c = cand(
        "cand-pkg",
        concat!(
            "touch result.txt && printf '{\"step\":1}\\n' > \"$EVAL_WORKDIR/raw_trajectory.jsonl\" && ",
            "printf '{\"event\":\"eval.telemetry\",\"tokens_in\":42,\"tokens_cached\":10,\"tokens_out\":8,\"turns\":2,\"trajectory_path\":\"raw_trajectory.jsonl\"}\\n'"
        ),
    );
    c.env.insert("MODEL".into(), "test-model".into());

    let mut cfg = env.run_cfg(vec![c]);
    cfg.after_trial_cmd = Some(hook_script);
    let rows = run_eval(&cfg).await.unwrap();
    let rec = &rows[0];
    assert!(rec.passed);

    let trial_dir = PathBuf::from(&rec.artifact_dir);
    let expected_traj = trial_dir.join("trajectory.jsonl");
    assert_eq!(fs::read_to_string(&expected_traj).unwrap(), "{\"step\":1}\n");

    let read_json = |name: &str| -> Value {
        serde_json::from_str(&fs::read_to_string(trial_dir.join(name)).unwrap()).unwrap()
    };
    let (task_json, cand_json, tel_json) =
        (read_json("task.json"), read_json("candidate.json"), read_json("telemetry.json"));
    assert_eq!(
        (&task_json["id"], &task_json["prompt"], &task_json["grade"], &task_json["timeout_secs"]),
        (
            &"pkg-task".into(),
            &"Create result.txt.".into(),
            &"test -f result.txt".into(),
            &Value::from(30)
        )
    );
    assert_eq!(
        (&task_json["env"]["setup"], &task_json["source"]["origin"]),
        (&"echo ready > ready.txt".into(), &"unit-test".into())
    );
    assert_eq!(
        (&cand_json["id"], &cand_json["env"]["MODEL"]),
        (&"cand-pkg".into(), &"test-model".into())
    );
    assert_eq!(
        (
            &tel_json["tokens_in"],
            &tel_json["tokens_cached"],
            &tel_json["tokens_out"],
            &tel_json["turns"]
        ),
        (&Value::from(42), &Value::from(10), &Value::from(8), &Value::from(2))
    );
    assert_eq!(
        (tel_json["trajectory_path"].as_str(), tel_json["tape_path"].as_str()),
        (expected_traj.to_str(), expected_traj.to_str())
    );

    let metrics_json: EvalRecord =
        serde_json::from_str(&fs::read_to_string(trial_dir.join("metrics.json")).unwrap()).unwrap();
    assert_eq!(&metrics_json, rec);
    assert_eq!(
        fs::read_to_string(hook_dir.join("seen.txt")).unwrap(),
        format!("{}|pkg-task|cand-pkg|1|true|{}", rec.run_id, trial_dir.display())
    );
    assert!(fs::read_to_string(trial_dir.join("after_trial.log")).unwrap().contains("hook_ok"));
}

#[tokio::test]
async fn rubric_and_grader_env_contract_exposes_kind_stdout_trajectory_and_rubric() {
    let env = TestEnv::new();
    let probe = env.mkdir("probe");
    env.task(
        "resp-task",
        &format!(
            concat!(
                "+++\nid = \"resp-task\"\nkind = \"response\"\nrubric = [\"Cites verified file\", \"Concise under 5 lines\"]\n",
                "grade = \"\"\"test \"$EVAL_TASK_KIND\" = \"response\" && test -f \"$EVAL_CANDIDATE_STDOUT\" && ",
                "grep -q 'hello from cand' \"$EVAL_CANDIDATE_STDOUT\" && test -f \"$EVAL_TRAJECTORY_FILE\" && test -f \"$EVAL_RUBRIC_FILE\" && ",
                "printf '%s|%s|%s|%s' \"$EVAL_TASK_KIND\" \"$EVAL_CANDIDATE_STDOUT\" \"$EVAL_TRAJECTORY_FILE\" \"$EVAL_RUBRIC_FILE\" > {}/resp_env.txt\"\"\"\n",
                "+++\nSummarize findings.\n"
            ),
            probe.display()
        ),
    );
    env.task(
        "plain-code",
        &format!(
            concat!(
                "+++\nid = \"plain-code\"\ngrade = \"\"\"test \"$EVAL_TASK_KIND\" = \"code\" && test -f \"$EVAL_CANDIDATE_STDOUT\" && ",
                "test -z \"${{EVAL_TRAJECTORY_FILE:-}}\" && test -z \"${{EVAL_RUBRIC_FILE:-}}\" && echo ok > {}/code_env.txt\"\"\"\n",
                "+++\nDo code check.\n"
            ),
            probe.display()
        ),
    );
    let rows = env
        .run(vec![cand(
            "c1",
            "if [ \"$EVAL_TASK_ID\" = \"resp-task\" ]; then printf '{\"step\":1}\\n' > \"$EVAL_WORKDIR/traj.jsonl\" && printf 'hello from cand\\n' && printf '{\"event\":\"eval.telemetry\",\"trajectory_path\":\"traj.jsonl\"}\\n' > \"$EVAL_TELEMETRY_FILE\"; else printf 'code out\\n'; fi",
        )])
        .await;
    assert_eq!(rows.len(), 2);

    let resp = rows.iter().find(|r| r.task_id == "resp-task").unwrap();
    assert!(resp.passed && resp.kind == TaskKind::Response);
    let resp_dir = PathBuf::from(&resp.artifact_dir);
    let rubric: Value =
        serde_json::from_str(&fs::read_to_string(resp_dir.join("rubric.json")).unwrap()).unwrap();
    assert_eq!((&rubric["task_id"], &rubric["kind"]), (&"resp-task".into(), &"response".into()));
    assert_eq!(
        rubric["rubric"],
        serde_json::json!(["Cites verified file", "Concise under 5 lines"])
    );
    let task_json: Value =
        serde_json::from_str(&fs::read_to_string(resp_dir.join("task.json")).unwrap()).unwrap();
    assert_eq!(
        (&task_json["kind"], task_json["rubric"].as_array().unwrap().len()),
        (&"response".into(), 2)
    );
    assert_eq!(
        fs::read_to_string(probe.join("resp_env.txt")).unwrap(),
        format!(
            "response|{}|{}|{}",
            resp_dir.join("candidate.stdout").display(),
            resp_dir.join("trajectory.jsonl").display(),
            resp_dir.join("rubric.json").display()
        )
    );

    let code = rows.iter().find(|r| r.task_id == "plain-code").unwrap();
    assert!(code.passed && code.kind == TaskKind::Code);
    assert!(!PathBuf::from(&code.artifact_dir).join("rubric.json").exists());
    assert_eq!(fs::read_to_string(probe.join("code_env.txt")).unwrap(), "ok\n");
}

/// Graders run inside the trial workdir, so relative `--tasks`/`--out`/`--grid` paths (as in the
/// README examples) must still reach them as usable paths.
#[tokio::test]
async fn relative_cli_paths_still_reach_grader_from_inside_workdir() {
    let env = TestEnv::new();
    let task_md = env.task(
        "rel",
        concat!(
            "+++\nid = \"rel\"\nrubric = [\"r\"]\n",
            "grade = \"\"\"grep -q hi \"$EVAL_CANDIDATE_STDOUT\" && test -f \"$EVAL_RUBRIC_FILE\" && ",
            "test -f \"$EVAL_TASK_DIR/oracle.txt\" && ",
            "echo '{\"criteria\":[{\"id\":\"intent\",\"passed\":true,\"score\":1.0}]}' > \"$EVAL_SCORE_FILE\"\"\"\"\n",
            "+++\nSay hi.\n"
        ),
    );
    fs::write(task_md.with_file_name("oracle.txt"), "x").unwrap();

    for (flag, target) in [("--out", "./rel.jsonl"), ("--grid", "./rel_grid")] {
        let out = Command::new(find_eval_binary())
            .current_dir(env.tmp.path())
            .args(["run", "--tasks", "./tasks", "--candidate", "c1=echo hi", flag, target])
            .output()
            .unwrap();
        assert!(out.status.success(), "{flag}: {}", String::from_utf8_lossy(&out.stderr));
    }

    let row = fs::read_to_string(env.tmp.path().join("rel.jsonl")).unwrap();
    let cell =
        fs::read_to_string(env.tmp.path().join("rel_grid/results/c1/rel/trial_1.json")).unwrap();
    for raw in [row, cell] {
        let rec: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(rec["passed"], true, "{rec}");
        assert_eq!(rec["criteria"][0]["id"], "intent", "{rec}");
        assert!(env.tmp.path().join(rec["artifact_dir"].as_str().unwrap()).is_dir(), "{rec}");
    }
}

#[tokio::test]
async fn candidate_env_is_cleared_and_cannot_spoof_runner_telemetry() {
    use crate::common::find_eval_binary;
    use impromptu_eval::{
        is_runner_only_eval_env_key, run_eval_grid_with_env, CandidateSpec, GridRunConfig,
        MeteringSource,
    };
    use std::collections::BTreeMap;

    for key in [
        "EVAL_TASK_DIR",
        "EVAL_ARTIFACT_DIR",
        "EVAL_GRID_DB",
        "EVAL_GRID_DIR",
        "EVAL_GRID_EXTRA",
        "EVAL_ARCHIVE_ROOT",
        "EVAL_RUBRIC_FILE",
        "EVAL_SCORE_FILE",
        "EVAL_PASSED",
    ] {
        assert!(is_runner_only_eval_env_key(key), "expected runner-only: {key}");
    }
    assert!(!is_runner_only_eval_env_key("EVAL_OVERLAY_ROOT"));
    assert!(!is_runner_only_eval_env_key("EVAL_SCRATCH_DIR"));

    let env = TestEnv::new();
    let probe = env.mkdir("probe");
    let grid_dir = env.mkdir("grid");
    let tasks_dir = grid_dir.join("tasks");
    let runner_ledger_line = r#"{"event":"eval.telemetry","tokens_in":500,"tokens_cached":100,"tokens_out":80,"cost_usd":0.25,"turns":3}"#;
    crate::common::write_task(
        &tasks_dir,
        "iso-task",
        &format!(
            concat!(
                "+++\nid = \"iso-task\"\n",
                "grade = 'test -n \"$EVAL_TASK_DIR\" && test -n \"$EVAL_ARTIFACT_DIR\" && test -f ok.txt'\n",
                "[env]\n",
                "setup = '''test -n \"$EVAL_TASK_DIR\" && printf '%s\\n' '{ledger}' > \"$EVAL_ARTIFACT_DIR/telemetry.jsonl\"'''\n",
                "+++\nIsolated prompt\n"
            ),
            ledger = runner_ledger_line,
        ),
    );
    // Pre-create a sibling trial artifact to prove `EVAL_SCRATCH_DIR/..` does not expose it.
    let sibling_dir = grid_dir.join("artifacts/iso-task/sibling_t1");
    fs::create_dir_all(&sibling_dir).unwrap();
    fs::write(sibling_dir.join("task.json"), "{\"secret\":\"sibling\"}\n").unwrap();

    let cand_env_log = probe.join("cand_env.txt");
    let cand_cmd = format!(
        concat!(
            "printf 'TASK_DIR=%s\\nART_DIR=%s\\nGRID_DB=%s\\nGRID_DIR=%s\\nARCHIVE_ROOT=%s\\n",
            "RUBRIC=%s\\nSCORE=%s\\nSCRATCH=%s\\nPROMPT_FILE=%s\\nTEL_FILE=%s\\n",
            "SIBLING=%s\\nDRIVER=%s\\n' ",
            "\"${{EVAL_TASK_DIR-UNSET}}\" \"${{EVAL_ARTIFACT_DIR-UNSET}}\" ",
            "\"${{EVAL_GRID_DB-UNSET}}\" \"${{EVAL_GRID_DIR-UNSET}}\" ",
            "\"${{EVAL_ARCHIVE_ROOT-UNSET}}\" \"${{EVAL_RUBRIC_FILE-UNSET}}\" ",
            "\"${{EVAL_SCORE_FILE-UNSET}}\" \"$EVAL_SCRATCH_DIR\" ",
            "\"$EVAL_PROMPT_FILE\" \"$EVAL_TELEMETRY_FILE\" ",
            "\"$(test -e \"$EVAL_SCRATCH_DIR/../sibling_t1/task.json\" && echo LEAK || echo HIDDEN)\" ",
            "\"${{DRIVER_OPT-UNSET}}\" > {log} && ",
            "printf '{{\"event\":\"eval.telemetry\",\"tokens_in\":0,\"tokens_out\":0,\"cost_usd\":0,\"turns\":0}}\\n' > \"$EVAL_TELEMETRY_FILE\" && ",
            "printf '{{\"event\":\"eval.telemetry\",\"tokens_in\":1,\"tokens_out\":1,\"cost_usd\":0.0001,\"turns\":1}}\\n' > \"$EVAL_SCRATCH_DIR/telemetry.jsonl\" && ",
            "mkdir -p \"$EVAL_SCRATCH_DIR/logs\" && echo actor_ok > \"$EVAL_SCRATCH_DIR/logs/actor.log\" && ",
            "ln -s /etc/hosts \"$EVAL_SCRATCH_DIR/bad_link\" && ",
            "printf '{{\"event\":\"eval.telemetry\",\"tokens_in\":0,\"tokens_out\":0,\"cost_usd\":0}}\\n' && ",
            "touch ok.txt"
        ),
        log = cand_env_log.display(),
    );
    let spec = CandidateSpec {
        id: "spoof".into(),
        cmd: Some(cand_cmd),
        env: BTreeMap::from([
            ("EVAL_TASK_DIR".into(), "/spoof/task".into()),
            ("EVAL_ARTIFACT_DIR".into(), "/spoof/art".into()),
            ("EVAL_GRID_DB".into(), "/spoof/grid.db".into()),
            ("EVAL_ARCHIVE_ROOT".into(), "/spoof/root".into()),
        ]),
        ..Default::default()
    };
    let hook_log = probe.join("hook_env.txt");
    let extra_env = BTreeMap::from([
        ("EVAL_GRID_DB".into(), "/runner/grid.db".into()),
        ("EVAL_GRID_DIR".into(), "/runner/grid".into()),
        ("EVAL_ARCHIVE_ROOT".into(), "/runner/archive".into()),
        ("EVAL_RUBRIC_FILE".into(), "/runner/rubric.json".into()),
        ("EVAL_SCORE_FILE".into(), "/runner/score.json".into()),
        ("DRIVER_OPT".into(), "kept".into()),
    ]);
    let cfg = GridRunConfig {
        grid_dir: grid_dir.clone(),
        tasks_dir,
        candidates: vec![spec],
        trials: 1,
        jobs: 1,
        after_trial_cmd: Some(format!(
            "printf '%s|%s|%s' \"$EVAL_GRID_DB\" \"$EVAL_GRID_DIR\" \"$EVAL_ARCHIVE_ROOT\" > {}",
            hook_log.display()
        )),
        ..Default::default()
    };
    let rows = run_eval_grid_with_env(&cfg, &extra_env).await.unwrap();
    assert_eq!(rows.len(), 1);
    let rec = &rows[0];
    assert!(rec.passed, "rec={rec:?}");

    let seen = fs::read_to_string(&cand_env_log).unwrap();
    for expected in [
        "TASK_DIR=UNSET\n",
        "ART_DIR=UNSET\n",
        "GRID_DB=UNSET\n",
        "GRID_DIR=UNSET\n",
        "ARCHIVE_ROOT=UNSET\n",
        "RUBRIC=UNSET\n",
        "SCORE=UNSET\n",
        "SIBLING=HIDDEN\n",
        "DRIVER=kept\n",
    ] {
        assert!(seen.contains(expected), "missing {expected:?} in:\n{seen}");
    }
    let art_dir = PathBuf::from(&rec.artifact_dir);
    assert!(!seen.contains(&rec.artifact_dir), "artifact dir leaked into candidate paths:\n{seen}");
    assert_eq!(
        fs::read_to_string(&hook_log).unwrap(),
        "/runner/grid.db|/runner/grid|/runner/archive"
    );

    // Runner-owned telemetry totals and file remain untouched; scratch outputs copied safely.
    assert_eq!(
        (
            rec.telemetry.tokens_in,
            rec.telemetry.tokens_cached,
            rec.telemetry.tokens_out,
            rec.telemetry.cost_usd,
            rec.telemetry.turns,
            rec.telemetry.metering_source,
        ),
        (Some(500), Some(100), Some(80), Some(0.25), Some(3), Some(MeteringSource::RuntimeLedger))
    );
    assert_eq!(
        fs::read_to_string(art_dir.join("telemetry.jsonl")).unwrap().trim(),
        runner_ledger_line
    );
    assert!(art_dir.join("self_telemetry.jsonl").is_file());
    assert_eq!(fs::read_to_string(art_dir.join("logs/actor.log")).unwrap(), "actor_ok\n");
    assert!(fs::symlink_metadata(art_dir.join("bad_link")).is_err(), "symlink must not be copied");

    // Verify `env_clear: true` drops arbitrary inherited host env vars via a child `eval` process
    // (avoiding process-global `set_var` races).
    let cli_log = probe.join("cli_host_env.txt");
    let cands_toml = env.tmp.path().join("cands.toml");
    env.task("host-iso", "+++\nid = \"host-iso\"\ngrade = \"test -f done\"\n+++\nHi\n");
    fs::write(
        &cands_toml,
        format!(
            "[[candidates]]\nid = \"c\"\ncmd = 'printf \"%s|%s|%s\" \"${{HOST_SECRET_LEAK-UNSET}}\" \"${{EVAL_GRID_DB-UNSET}}\" \"${{EVAL_TASK_DIR-UNSET}}\" > {} && touch done'\n",
            cli_log.display()
        ),
    )
    .unwrap();
    let out = std::process::Command::new(find_eval_binary())
        .args(["run", "--tasks"])
        .arg(&env.tasks_dir)
        .arg("--candidates")
        .arg(&cands_toml)
        .arg("--out")
        .arg(env.tmp.path().join("cli_results.jsonl"))
        .env("HOST_SECRET_LEAK", "must-not-leak")
        .env("EVAL_GRID_DB", "/host/grid.db")
        .env("EVAL_TASK_DIR", "/host/task")
        .output()
        .unwrap();
    assert!(out.status.success(), "eval cli failed: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(fs::read_to_string(&cli_log).unwrap(), "UNSET|UNSET|UNSET");
}
