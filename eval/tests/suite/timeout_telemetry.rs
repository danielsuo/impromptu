//! Timeout grace/SIGKILL, telemetry deduplication, and early-failure short-circuit tests.

use crate::common::{cand, TestEnv};
use impromptu_eval::{run_command_async, run_eval, CommandEnv};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[tokio::test]
async fn timeout_zero_disables_timeout_for_task_and_run_config_override() {
    let env = TestEnv::new();
    for (id, t) in [("untimed-task", 0), ("overridden-task", 1)] {
        env.task(
            id,
            &format!(
                "+++\nid = \"{id}\"\ntimeout_secs = {t}\ngrade = 'test \"$(cat out.txt)\" = ok && test \"$(cat timeout.txt)\" = 0'\n+++\nRun {id}\n"
            ),
        );
    }
    let c = cand(
        "slow-ok",
        "sleep 1.2 && printf '%s' \"$EVAL_TIMEOUT_SECS\" > timeout.txt && echo ok > out.txt",
    );
    for (filter, timeout_secs, out_name) in [
        ("untimed-task", None, "task_results.jsonl"),
        ("overridden-task", Some(0), "override_results.jsonl"),
    ] {
        let mut cfg = env.run_cfg(vec![c.clone()]);
        cfg.filter = Some(filter.into());
        cfg.timeout_secs = timeout_secs;
        cfg.out_path = env.tmp.path().join(out_name);
        let rows = run_eval(&cfg).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].passed && !rows[0].timed_out && rows[0].candidate_exit_code == Some(0));
    }
}

#[tokio::test]
async fn timeout_sends_sigterm_grace_allowing_stdout_and_trajectory_flush() {
    let env = TestEnv::new();
    env.task("grace-flush", "+++\nid = \"grace-flush\"\ntimeout_secs = 1\ngrade = \"exit 0\"\n+++\nTrap SIGTERM and flush\n");
    let rows = env
        .run(vec![cand(
            "flusher",
            concat!(
                "trap 'printf \"{\\\"step\\\":\\\"flushed\\\"}\\n\" > \"$EVAL_WORKDIR/traj.jsonl\"; ",
                "printf \"flushed_stdout_on_sigterm\\n\"; ",
                "printf \"flushed_stderr_on_sigterm\\n\" >&2; ",
                "printf \"{\\\"event\\\":\\\"eval.telemetry\\\",\\\"tokens_in\\\":77,\\\"tokens_out\\\":11,\\\"trajectory_path\\\":\\\"traj.jsonl\\\"}\\n\" > \"$EVAL_TELEMETRY_FILE\"; ",
                "exit 0' TERM; sleep 30 & wait $!"
            ),
        )])
        .await;
    let rec = &rows[0];
    assert!(
        rec.timed_out && !rec.passed && rec.candidate_exit_code == Some(0) && rec.wall_ms < 4500
    );
    assert_eq!((rec.telemetry.tokens_in, rec.telemetry.tokens_out), (Some(77), Some(11)));
    let trial_dir = PathBuf::from(&rec.artifact_dir);
    assert!(fs::read_to_string(trial_dir.join("candidate.stdout"))
        .unwrap()
        .contains("flushed_stdout_on_sigterm"));
    assert!(fs::read_to_string(trial_dir.join("candidate.stderr"))
        .unwrap()
        .contains("flushed_stderr_on_sigterm"));
    assert!(fs::read_to_string(trial_dir.join("trajectory.jsonl"))
        .unwrap()
        .contains("\"flushed\""));
}

#[tokio::test]
async fn timeout_falls_back_to_sigkill_after_grace_when_sigterm_ignored() {
    let env = TestEnv::new();
    env.task("stubborn-term", "+++\nid = \"stubborn-term\"\ntimeout_secs = 1\ngrade = \"exit 0\"\n+++\nIgnore SIGTERM until SIGKILL\n");
    let rows = env
        .run(vec![cand("stubborn", "trap '' TERM; printf 'before_hang\\n'; sleep 30 & wait $!")])
        .await;
    let rec = &rows[0];
    assert!(rec.timed_out && !rec.passed && rec.candidate_exit_code.is_none());
    assert!(rec.wall_ms >= 5500 && rec.wall_ms < 10_000, "wall_ms={}", rec.wall_ms);
    assert!(fs::read_to_string(PathBuf::from(&rec.artifact_dir).join("candidate.stdout"))
        .unwrap()
        .contains("before_hang"));
}

#[tokio::test]
async fn default_timeout_is_900_and_early_failure_skips_redundant_grade() {
    assert_eq!(impromptu_eval::DEFAULT_TIMEOUT_SECS, 900);
    let env = TestEnv::new();
    let markers = env.mkdir("markers");
    env.task(
        "early-deadlock",
        &format!("+++\nid = \"early-deadlock\"\ngrade = \"echo graded >> {m}/log_$EVAL_CANDIDATE_ID && exit 0\"\n\n[env]\nteardown = \"echo td >> {m}/log_$EVAL_CANDIDATE_ID\"\n+++\nTest early deadlock\n", m = markers.display()),
    );
    env.task(
        "nonzero-with-work",
        &format!("+++\nid = \"nonzero-with-work\"\ngrade = \"echo graded_work >> {m}/work_$EVAL_CANDIDATE_ID && exit 0\"\n+++\nTest nonzero\n", m = markers.display()),
    );
    let mut cfg = env.run_cfg(vec![
        cand("deadlocked", "printf '{\"event\":\"eval.telemetry\",\"skip_grade\":true,\"done_reason\":\"early_deadlock\",\"tokens_in\":100,\"tokens_out\":10}\\n'"),
        cand("partial-worker", "printf '{\"event\":\"eval.telemetry\",\"tokens_in\":100,\"tokens_out\":10,\"turns\":1}\\n' && exit 1"),
    ]);
    cfg.jobs = 2;
    let rows = run_eval(&cfg).await.unwrap();

    let dl = rows
        .iter()
        .find(|r| r.task_id == "early-deadlock" && r.candidate_id == "deadlocked")
        .unwrap();
    assert!(!dl.passed && dl.grade_exit_code.is_none());
    assert!(dl.error.as_deref().is_some_and(|e| e.contains("early_deadlock")));
    let dl_log = fs::read_to_string(markers.join("log_deadlocked")).unwrap();
    assert!(!dl_log.contains("graded") && dl_log.contains("td"));

    let pw = rows
        .iter()
        .find(|r| r.task_id == "nonzero-with-work" && r.candidate_id == "partial-worker")
        .unwrap();
    assert!(pw.passed && pw.grade_exit_code == Some(0));
}

#[tokio::test]
async fn grade_timeout_catching_sigterm_never_marks_passed() {
    let env = TestEnv::new();
    env.task(
        "grade-term-zero",
        "+++\nid = \"grade-term-zero\"\ntimeout_secs = 1\ngrade = \"trap 'exit 0' TERM; sleep 30 & wait $!\"\n+++\nFast candidate, hanging grade\n",
    );
    let rows = env.run(vec![cand("fast-cand", "true")]).await;
    assert_eq!(rows.len(), 1);
    let rec = &rows[0];
    assert!(!rec.passed, "timed-out grade exiting 0 during grace must not mark passed=true");
    assert!(!rec.timed_out);
    assert_eq!(rec.grade_exit_code, Some(0));
    assert_eq!(rec.error.as_deref(), Some("grade timed out"));
}

#[tokio::test]
async fn timeout_kills_detached_grandchild_when_child_exits_gracefully() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("grandchild.pid");
    let script = concat!(
        "trap 'exit 0' TERM; ",
        "sh -c 'trap \"\" TERM; echo $$ > \"$1\"; sleep 30' _ \"$1\" </dev/null >/dev/null 2>&1 & ",
        "while [ ! -s \"$1\" ]; do sleep 0.05; done; ",
        "wait",
    );
    let env = CommandEnv { cwd: Some(tmp.path()), env: Some(&BTreeMap::new()), env_clear: false };
    let out = run_command_async(
        Path::new("sh"),
        &["-c", script, "_", pid_file.to_str().unwrap()],
        env,
        1,
        5,
        None,
    )
    .await
    .unwrap();
    assert!(out.timed_out);
    assert_eq!(out.exit_code, Some(0));

    let pid_str = fs::read_to_string(&pid_file).unwrap().trim().to_string();
    assert!(!pid_str.is_empty(), "grandchild pid was not recorded");

    let is_running = || -> bool {
        if !Command::new("kill").args(["-0", &pid_str]).status().is_ok_and(|s| s.success()) {
            return false;
        }
        // Treat reparented zombie ('Z') waiting on init/subreaper as dead.
        fs::read_to_string(format!("/proc/{pid_str}/stat"))
            .map(|s| !s.rsplit(") ").next().is_some_and(|rest| rest.starts_with('Z')))
            .unwrap_or(false)
    };
    let dl = Instant::now() + Duration::from_millis(500);
    while is_running() && Instant::now() < dl {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let survived = is_running();
    if survived {
        let _ = Command::new("kill").args(["-9", &pid_str]).status();
    }
    assert!(!survived, "detached grandchild pid {pid_str} survived timeout teardown");
}

#[cfg(unix)]
#[tokio::test]
async fn dropping_run_command_async_reaps_process_group_descendants() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("drop_grandchild.pid");
    let script = format!("trap '' TERM; sleep 60 </dev/null >/dev/null 2>&1 & echo $! > '{}' && wait", pid_file.display());
    let args = ["-c", script.as_str()];
    let mut fut = Box::pin(impromptu_eval::run_command_async(
        std::path::Path::new("sh"),
        &args,
        impromptu_eval::CommandEnv::default(),
        60,
        5,
        None,
    ));
    let wait_pid = async {
        let dl = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(raw) = fs::read_to_string(&pid_file) {
                let s = raw.trim().to_string();
                if !s.is_empty() {
                    return s;
                }
            }
            assert!(Instant::now() < dl, "timed out waiting for grandchild pid");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let pid_str = tokio::select! {
        p = wait_pid => p,
        res = &mut fut => panic!("command exited early: {res:?}"),
    };
    drop(fut);

    let is_running = || -> bool {
        if !Command::new("kill").args(["-0", &pid_str]).status().is_ok_and(|s| s.success()) {
            return false;
        }
        fs::read_to_string(format!("/proc/{pid_str}/stat"))
            .map(|s| !s.rsplit(") ").next().is_some_and(|rest| rest.starts_with('Z')))
            .unwrap_or(true)
    };
    let dl = Instant::now() + Duration::from_millis(500);
    while is_running() && Instant::now() < dl {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let survived = is_running();
    if survived {
        let _ = Command::new("kill").args(["-9", &pid_str]).status();
    }
    assert!(!survived, "dropped run_command_async grandchild pid {pid_str} must be reaped");
}
