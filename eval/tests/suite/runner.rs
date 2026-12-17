//! Trial execution lifecycle, timeout/teardown, `env.exec`, and artifact contract tests.

use crate::common::{cand, TestEnv};
use impromptu_eval::{run_eval, EvalRecord, TaskKind};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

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
