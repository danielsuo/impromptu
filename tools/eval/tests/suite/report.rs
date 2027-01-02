//! Resume, report, and `eval` CLI binary integration tests.

use crate::common::{cand, sample_record, TestEnv};
use impromptu_eval::{
    build_report, load_candidates, read_records, run_eval, TaskCandidateStatus, TaskKind,
};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

#[tokio::test]
async fn resume_skips_completed_trials_and_report_computes_metrics() {
    let env = TestEnv::new();
    for id in ["t1", "t2"] {
        env.task(id, &format!("+++\nid = \"{id}\"\ngrade = \"test -f ok\"\n+++\nCreate ok\n"));
    }
    let mut pre = sample_record("t1", "good", true, 100, (10, 2, 5, 1));
    pre.run_id = "prior".into();
    pre.artifact_dir = "/tmp/prior_art".into();
    fs::write(&env.out_path, format!("{}\n", serde_json::to_string(&pre).unwrap())).unwrap();

    let mut cfg = env.run_cfg(vec![cand("good", "touch ok"), cand("bad", "true")]);
    (cfg.trials, cfg.jobs, cfg.resume) = (2, 2, true);
    assert_eq!(run_eval(&cfg).await.unwrap().len(), 7);

    let all = read_records(&env.out_path).unwrap();
    assert_eq!(all.len(), 8);
    let reports = build_report(&all).candidates;
    let good = reports.iter().find(|r| r.candidate_id == "good").unwrap();
    assert_eq!((good.tasks, good.trials, good.passed), (2, 4, 4));
    assert!((good.pass_at_1 - 1.0).abs() < 1e-9 && (good.pass_all_k - 1.0).abs() < 1e-9);
    let bad = reports.iter().find(|r| r.candidate_id == "bad").unwrap();
    assert!(bad.passed == 0 && bad.pass_at_1.abs() < 1e-9);
}

#[test] // allow_core_test
fn report_and_compare_show_each_criterion_on_its_own() {
    use impromptu_eval::compare::{compare_records, format_paired_compare_report, CompareOptions};
    use impromptu_eval::types::CriterionResult;
    let rec = |task: &str, cand: &str, scores: &[(&str, bool)]| {
        let mut r = sample_record(task, cand, false, 100, (10, 2, 5, 1));
        r.criteria = scores.iter().map(|&(id, ok)| CriterionResult::binary(id, ok)).collect();
        r
    };
    let records = vec![
        rec("t1", "a", &[("finished", true), ("proven", false)]),
        rec("t2", "a", &[("finished", true)]),
        rec("t1", "b", &[("finished", false), ("proven", true)]),
        rec("t2", "b", &[("finished", false)]),
    ];
    let report = build_report(&records);
    assert_eq!(report.candidates[0].criteria["finished"], (2, 2));
    assert_eq!(report.candidates[0].criteria["proven"], (0, 1));
    let text = impromptu_eval::report::format_report(&report);
    assert!(text.contains("CRITERION"), "{text}");

    let paired = compare_records(&records, &CompareOptions::default()).unwrap();
    let text = format_paired_compare_report(&paired);
    assert!(text.contains("finished: 2/2") && text.contains("proven: 0/1"), "{text}");
}

#[test] // allow_core_test
fn cli_binary_runs_report_json() {
    let env = TestEnv::new();
    env.task("a", "+++\nid = \"a\"\ngrade = \"test -f pass\"\n+++\npass\n");
    let cands_path = env.tmp.path().join("candidates.toml");
    fs::write(
        &cands_path,
        concat!(
            "[[candidates]]\nid = \"pass_cand\"\ncmd = \"test \\\"${CAND_FLAG:-}\\\" = \\\"1\\\" && touch pass\"\n",
            "[candidates.env]\nCAND_FLAG = \"1\"\n\n[[candidates]]\nid = \"fail_cand\"\ncmd = \"true\"\n",
        ),
    )
    .unwrap();
    let loaded = load_candidates(Some(&cands_path), &[]).unwrap();
    assert_eq!((loaded.len(), loaded[0].env.get("CAND_FLAG").map(String::as_str)), (2, Some("1")));

    let (t, c, o) = (
        env.tasks_dir.to_str().unwrap(),
        cands_path.to_str().unwrap(),
        env.out_path.to_str().unwrap(),
    );
    env.cli_ok(&[
        "run",
        "--tasks",
        t,
        "--candidates",
        c,
        "--trials",
        "1",
        "--jobs",
        "2",
        "--out",
        o,
    ]);
    let report_json: Value = serde_json::from_str(&env.cli_ok(&["report", o, "--json"])).unwrap();
    assert_eq!(report_json["candidates"].as_array().unwrap().len(), 2);
    assert_eq!(report_json["per_task"].as_array().unwrap().len(), 2);
}

#[test] // allow_core_test
fn summarize_task_records_groups_n_candidates_and_classifies_statuses() {
    let mut r_timeout_exit =
        sample_record("task-b", "swarm-agent", false, 540_000, (1000, 800, 100, 2));
    r_timeout_exit.candidate_exit_code = Some(124);
    let mut r_setup_fail = sample_record("task-b", "runner-oneshot", false, 1200, (0, 0, 0, 0));
    (r_setup_fail.setup_ok, r_setup_fail.candidate_exit_code, r_setup_fail.grade_exit_code) =
        (false, None, None);
    let mut r_t2 = sample_record("task-a", "runner-board", false, 4000, (600, 400, 60, 4));
    r_t2.trial = 2;
    let mut r_timed_out =
        sample_record("task-a", "runner-oneshot", false, 600_000, (300, 100, 20, 1));
    (r_timed_out.candidate_exit_code, r_timed_out.grade_exit_code, r_timed_out.timed_out) =
        (None, None, true);

    let records = vec![
        r_timeout_exit,
        r_setup_fail,
        sample_record("task-b", "runner-board", true, 1000, (500, 300, 50, 3)),
        sample_record("task-a", "runner-board", true, 2000, (400, 200, 40, 2)),
        r_t2,
        r_timed_out,
        sample_record("task-a", "swarm-agent", false, 3500, (900, 700, 90, 5)),
    ];
    let report = build_report(&records);
    assert_eq!((report.candidates.len(), report.per_task.len()), (3, 6));
    let pt = &report.per_task;

    assert_eq!((pt[0].trials, pt[0].passed, pt[0].wall_ms_median), (2, 1, 3000));
    assert!((pt[0].wall_ms_mean - 3000.0).abs() < 1e-9);
    assert!((pt[0].mean_tokens_in.unwrap() - 500.0).abs() < 1e-9);
    assert!((pt[0].mean_turns.unwrap() - 3.0).abs() < 1e-9);
    for (i, t, c, st, ce, ge) in [
        (0, "task-a", "runner-board", TaskCandidateStatus::Partial, Some(0), Some(1)),
        (1, "task-a", "runner-oneshot", TaskCandidateStatus::Timeout, None, None),
        (2, "task-a", "swarm-agent", TaskCandidateStatus::Fail, Some(0), Some(1)),
        (3, "task-b", "runner-board", TaskCandidateStatus::Pass, Some(0), Some(0)),
        (4, "task-b", "runner-oneshot", TaskCandidateStatus::SetupFail, None, None),
        (5, "task-b", "swarm-agent", TaskCandidateStatus::Timeout, Some(124), Some(1)),
    ] {
        let r = &pt[i];
        assert_eq!((&r.task_id, &r.candidate_id, r.status), (&t.into(), &c.into(), st));
        assert_eq!((r.candidate_exit_code, r.grade_exit_code), (ce, ge));
    }
}

#[test] // allow_core_test
fn cli_report_renders_per_task_table_and_json_for_three_candidates() {
    let env = TestEnv::new();
    let mut r_to =
        sample_record("task-1901", "runner-oneshot", false, 540_000, (2200, 1800, 310, 1));
    r_to.candidate_exit_code = Some(124);
    let records = [
        sample_record("task-1901", "runner-board", true, 12_345, (1500, 1200, 250, 3)),
        r_to,
        sample_record("task-1901", "swarm-agent", false, 98_000, (4100, 3500, 420, 4)),
        sample_record("task-1902", "runner-board", false, 45_000, (3000, 2500, 180, 2)),
        sample_record("task-1902", "runner-oneshot", true, 22_000, (1800, 1400, 140, 2)),
        sample_record("task-1902", "swarm-agent", true, 31_000, (2900, 2400, 210, 3)),
    ];
    let body: Vec<_> = records.iter().map(|r| serde_json::to_string(r).unwrap()).collect();
    fs::write(&env.out_path, format!("{}\n", body.join("\n"))).unwrap();

    let o = env.out_path.to_str().unwrap();
    let txt = env.cli_ok(&["report", o]);
    for needle in [
        "CANDIDATE",
        "PASS@1",
        "TASK",
        "STATUS",
        "TURNS",
        "task-1901",
        "task-1902",
        "PASS",
        "TIMEOUT",
        "FAIL",
        "124/1",
        "0/0",
        "0/1",
    ] {
        assert!(txt.contains(needle), "missing {needle:?} in {txt}");
    }

    let parsed: Value = serde_json::from_str(&env.cli_ok(&["report", o, "--json"])).unwrap();
    assert_eq!(parsed["candidates"].as_array().unwrap().len(), 3);
    let pt = parsed["per_task"].as_array().unwrap();
    assert_eq!(pt.len(), 6);
    assert_eq!(
        (&pt[0]["task_id"], &pt[0]["candidate_id"], &pt[0]["status"], &pt[0]["mean_turns"]),
        (&json!("task-1901"), &json!("runner-board"), &json!("PASS"), &json!(3.0))
    );
    assert_eq!(
        (&pt[1]["candidate_id"], &pt[1]["status"]),
        (&json!("runner-oneshot"), &json!("TIMEOUT"))
    );
    assert_eq!((&pt[2]["candidate_id"], &pt[2]["status"]), (&json!("swarm-agent"), &json!("FAIL")));
}

#[test] // allow_core_test
fn cli_after_trial_cmd_nonzero_exit_warns_without_dropping_record() {
    let env = TestEnv::new();
    env.task("t-hook", "+++\nid = \"t-hook\"\ngrade = \"test -f ok\"\n+++\nok\n");
    let (t, o) = (env.tasks_dir.to_str().unwrap(), env.out_path.to_str().unwrap());
    let out = env.cli(&[
        "run",
        "--tasks",
        t,
        "--candidate",
        "c1=touch ok",
        "--out",
        o,
        "--after-trial-cmd",
        "echo hook_stdout && echo hook_stderr >&2 && exit 17",
    ]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stderr)
        .contains("warning: after-trial-cmd exited with Some(17)"));

    let records = read_records(&env.out_path).unwrap();
    assert!(records.len() == 1 && records[0].passed);
    let trial_dir = PathBuf::from(&records[0].artifact_dir);
    assert!(trial_dir.join("metrics.json").is_file());
    let log = fs::read_to_string(trial_dir.join("after_trial.log")).unwrap();
    assert!(
        log.contains("hook_stdout")
            && log.contains("hook_stderr")
            && log.contains("warning: after-trial-cmd exited with Some(17)")
    );
}

#[test] // allow_core_test
fn by_kind_reporting_aggregates_and_renders_when_multiple_kinds_present() {
    let env = TestEnv::new();
    let mut records = vec![
        sample_record("t-code-1", "cand-a", true, 100, (100, 50, 20, 1)),
        sample_record("t-resp-1", "cand-a", false, 200, (300, 150, 40, 2)),
        sample_record("t-ops-1", "cand-a", true, 300, (500, 250, 60, 3)),
    ];
    (records[0].kind, records[1].kind, records[2].kind) =
        (TaskKind::Code, TaskKind::Response, TaskKind::Other("ops".into()));

    let report = build_report(&records);
    let by_kind = &report.by_kind;
    assert_eq!(by_kind.len(), 3);
    assert_eq!(
        (&by_kind[0].kind, &by_kind[1].kind, &by_kind[2].kind),
        (&TaskKind::Code, &TaskKind::Response, &TaskKind::Other("ops".into()))
    );
    assert!(
        (by_kind[0].pass_at_1 - 1.0).abs() < 1e-9
            && by_kind[1].pass_at_1.abs() < 1e-9
            && (by_kind[2].pass_at_1 - 1.0).abs() < 1e-9
    );
    assert_eq!(
        (&report.per_task[0].kind, &report.per_task[1].kind, &report.per_task[2].kind),
        (&TaskKind::Code, &TaskKind::Other("ops".into()), &TaskKind::Response)
    );

    let body =
        records.iter().map(|r| serde_json::to_string(r).unwrap()).collect::<Vec<_>>().join("\n");
    fs::write(&env.out_path, format!("{body}\n")).unwrap();
    let o = env.out_path.to_str().unwrap();
    let txt = env.cli_ok(&["report", o]);
    assert!(txt.contains("KIND") && txt.contains("response") && txt.contains("ops"));

    let parsed: Value = serde_json::from_str(&env.cli_ok(&["report", o, "--json"])).unwrap();
    assert_eq!(parsed["by_kind"].as_array().unwrap().len(), 3);
    assert_eq!(
        (
            &parsed["by_kind"][0]["kind"],
            &parsed["by_kind"][1]["kind"],
            &parsed["by_kind"][2]["kind"]
        ),
        (&json!("code"), &json!("response"), &json!("ops"))
    );
    assert_eq!(
        (&parsed["per_task"][0]["kind"], &parsed["per_task"][2]["kind"]),
        (&json!("code"), &json!("response"))
    );
}
