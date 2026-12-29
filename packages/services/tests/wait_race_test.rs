//! Hermetic tests for zero-token `wait_race` (shell commands vs Store event streams) and
//! clean PGID reaping via `core::process::run_command_pgid`.

use impromptu_turn::FuncToolExt;
use impromptu_core::Input;
use impromptu_turn::DoorClass;
use impromptu_services::{
    truncate_utf8_bytes, wait_race, wait_race_tool, wait_race_tool_with_spill, wait_store_tool,
    WaitRaceOutcome, WaitRaceRequest, WaitRaceWinner,
};
use impromptu_store::{Caller, CommitOp, Store, StoreWatchFilter};
use serde_json::json;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn test_store() -> Store {
    impromptu_store::in_memory_store()
}

fn test_caller() -> Caller {
    Caller {
        principal: "agent:worker".into(),
    }
}

#[tokio::test]
async fn wait_race_store_only_immediate_and_push_wake() {
    let store = test_store();
    let caller = test_caller();
    let base_seq = store.head_seq().unwrap();

    // Emit an event BEFORE calling wait_race with since_seq = base_seq -> immediate return.
    store
        .commit(
            &[],
            &[CommitOp::EmitEvent {
                kind: "task.assigned".into(),
                actor: "lead".into(),
                target: "agent:worker".into(),
                payload: json!({"task": "t1"}),
            }],
        )
        .unwrap();

    let out = wait_race(
        &store,
        &caller,
        WaitRaceRequest {
            since_seq: Some(base_seq),
            filter: StoreWatchFilter {
                targets: vec!["agent:worker".into()],
                kinds: vec!["task.".into()],
                ..Default::default()
            },
            timeout_secs: Some(5),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(out.winner, WaitRaceWinner::StoreEvents);
    assert_eq!(out.events.len(), 1);
    assert_eq!(out.events[0].kind, "task.assigned");

    // Push wake from a concurrent task at head_seq.
    let store2 = store.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        store2
            .commit(
                &[],
                &[CommitOp::EmitEvent {
                    kind: "task.ping".into(),
                    actor: "lead".into(),
                    target: "agent:worker".into(),
                    payload: json!({"n": 2}),
                }],
            )
            .unwrap();
    });
    let out2 = wait_race(
        &store,
        &caller,
        WaitRaceRequest {
            since_seq: Some(out.head_seq),
            filter: StoreWatchFilter {
                targets: vec!["agent:worker".into()],
                kinds: vec!["task.".into()],
                ..Default::default()
            },
            timeout_secs: Some(5),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(out2.winner, WaitRaceWinner::StoreEvents);
    assert_eq!(out2.events.len(), 1);
    assert_eq!(out2.events[0].kind, "task.ping");
}

/// Extracts the single-character process state from a Linux `/proc/<pid>/stat` line.
///
/// Field 2 (`comm`) is enclosed in parentheses and may contain spaces or `)`, so parsing
/// anchors on the last `)` via `rsplit_once(')')`.
fn proc_stat_state(stat: &str) -> Option<char> {
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.trim_start().chars().next())
}

/// Returns `true` when a `/proc/<pid>/stat` line represents a live process (anything other than
/// zombie `Z` or dead `X`; malformed lines stay alive so the caller fails closed).
fn is_proc_stat_alive(stat: &str) -> bool {
    !matches!(proc_stat_state(stat), Some('Z' | 'X'))
}

async fn wait_for_pid_dead(pid: i32, timeout: Duration) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let step = Duration::from_millis(20);
        let start = std::time::Instant::now();
        let proc_stat = format!("/proc/{pid}/stat");
        loop {
            let stat = match std::fs::read_to_string(&proc_stat) {
                Ok(s) => s,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                // ESRCH (3): process disappeared mid-read from /proc.
                Err(e) if e.raw_os_error() == Some(3) => return Ok(()),
                Err(e) => {
                    if start.elapsed() >= timeout {
                        return Err(format!(
                            "background grandchild pid {pid} still unreadable after {timeout:?}: {e}"
                        ));
                    }
                    tokio::time::sleep(step).await;
                    continue;
                }
            };
            if !is_proc_stat_alive(&stat) {
                return Ok(());
            }
            if start.elapsed() >= timeout {
                return Err(format!(
                    "background grandchild pid {pid} still alive after {timeout:?}: {}",
                    stat.trim_end()
                ));
            }
            tokio::time::sleep(step).await;
        }
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let step = Duration::from_millis(20);
        let start = std::time::Instant::now();
        loop {
            let alive = match std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .status()
            {
                Ok(s) => s.success(),
                Err(e) => {
                    if start.elapsed() >= timeout {
                        return Err(format!(
                            "failed to probe background grandchild pid {pid} with kill -0: {e}"
                        ));
                    }
                    true
                }
            };
            if !alive {
                return Ok(());
            }
            if start.elapsed() >= timeout {
                return Err(format!(
                    "background grandchild pid {pid} still alive after {timeout:?}"
                ));
            }
            tokio::time::sleep(step).await;
        }
    }

    #[cfg(not(unix))]
    {
        let _ = (pid, timeout);
        Ok(())
    }
}

#[tokio::test]
async fn proc_stat_state_distinguishes_live_from_zombie_and_dead() {
    for (stat, expected_state, expected_alive) in [
        ("9440 (sleep) R 1 9439 9439 0 -1", Some('R'), true),
        ("9440 (sleep 20) S 1 9439 9439 0 -1", Some('S'), true),
        ("9440 (weird))) D 1 9439 9439 0 -1", Some('D'), true),
        ("9440 (foo) bar) R 1 9439 9439 0 -1", Some('R'), true),
        ("9440 (my )proc) Z 1 9439 9439 0 -1", Some('Z'), false),
        ("9440 (a (b) c) X 1 9439 9439 0 -1", Some('X'), false),
        ("9440 malformed_no_paren", None, true),
        ("9440 (empty_tail)   ", None, true),
    ] {
        assert_eq!(proc_stat_state(stat), expected_state, "stat={stat:?}");
        assert_eq!(is_proc_stat_alive(stat), expected_alive, "stat={stat:?}");
    }

    #[cfg(target_os = "linux")]
    {
        // Live-PID sanity check: our own process must remain classified as alive and include
        // the raw `/proc/<pid>/stat` line in the error message.
        let self_pid = std::process::id() as i32;
        let err = wait_for_pid_dead(self_pid, Duration::from_millis(40))
            .await
            .expect_err("current process must be detected as alive");
        assert!(
            err.contains(&format!("pid {self_pid}")) && err.contains(')'),
            "expected pid and raw /proc/<pid>/stat in error, got: {err}"
        );

        // Un-reaped zombie proof: an exited direct child that has not been `wait()`ed sits in
        // state `Z` (where `kill -0` still succeeds) and must be classified as terminated.
        let mut zombie = std::process::Command::new("true")
            .spawn()
            .expect("spawn short-lived child");
        let zombie_pid = zombie.id() as i32;
        wait_for_pid_dead(zombie_pid, Duration::from_secs(2))
            .await
            .expect("un-reaped zombie child must be treated as dead");
        let raw_res = std::fs::read_to_string(format!("/proc/{zombie_pid}/stat"));
        let _ = zombie.wait();
        let raw = raw_res.expect("un-reaped child should still have a /proc/<pid>/stat entry");
        assert_eq!(
            proc_stat_state(&raw),
            Some('Z'),
            "expected un-reaped child in Z state: {raw}"
        );
    }
}

#[tokio::test]
async fn wait_race_command_wins_and_reaps_losing_sibling_pgid() {
    let store = test_store();
    let caller = test_caller();
    let tmp = tempfile::tempdir().unwrap();
    let late_marker = tmp.path().join("late_sibling.txt");
    let pid_file = tmp.path().join("sibling_pid.txt");
    let pid_tmp = tmp.path().join("sibling_pid.txt.tmp");

    let out = wait_race(
        &store,
        &caller,
        WaitRaceRequest {
            filter: StoreWatchFilter {
                targets: vec!["agent:worker".into()],
                kinds: vec!["never.".into()],
                ..Default::default()
            },
            commands: vec![
                format!(
                    "(sleep 20) & echo $! > '{}' && mv '{}' '{}'; sleep 20 && touch '{}'",
                    pid_tmp.display(),
                    pid_tmp.display(),
                    pid_file.display(),
                    late_marker.display()
                ),
                format!(
                    "i=0; while [ ! -f '{}' ] && [ \"$i\" -lt 200 ]; do i=$((i + 1)); sleep 0.02; done; echo fast-winner",
                    pid_file.display()
                ),
            ],
            timeout_secs: Some(10),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();

    assert_eq!(out.winner, WaitRaceWinner::CommandExited);
    let cmd_res = out.command.expect("winning command result");
    assert_eq!(cmd_res.index, 1);
    assert_eq!(cmd_res.exit_code, 0);
    assert_eq!(cmd_res.stdout.trim(), "fast-winner");
    assert_eq!(out.reaped_commands, 1);
    assert!(
        !late_marker.exists(),
        "losing command must be killed before completion"
    );

    let pid_raw = std::fs::read_to_string(&pid_file)
        .expect("losing sibling must atomically write sibling_pid.txt before winner exits");
    let pid: i32 = pid_raw
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("invalid sibling_pid.txt content {pid_raw:?}: {e}"));
    assert!(pid > 0, "background grandchild pid must be > 0, got {pid}");
    wait_for_pid_dead(pid, Duration::from_secs(3))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
}

#[tokio::test]
async fn wait_race_store_event_wins_and_reaps_running_commands() {
    let store = test_store();
    let caller = test_caller();
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("should_not_exist.txt");

    let store2 = store.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        store2
            .commit(
                &[],
                &[CommitOp::EmitEvent {
                    kind: "inbox.responded".into(),
                    actor: "human:owner".into(),
                    target: "agent:worker".into(),
                    payload: json!({"approved": true}),
                }],
            )
            .unwrap();
    });

    let out = wait_race(
        &store,
        &caller,
        WaitRaceRequest {
            filter: StoreWatchFilter {
                targets: vec!["agent:worker".into()],
                kinds: vec!["inbox.".into()],
                ..Default::default()
            },
            commands: vec![
                format!("sleep 20 && touch {}", marker.display()),
                "sleep 20".to_string(),
            ],
            timeout_secs: Some(10),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();

    assert_eq!(out.winner, WaitRaceWinner::StoreEvents);
    assert_eq!(out.events.len(), 1);
    assert_eq!(out.events[0].kind, "inbox.responded");
    assert_eq!(out.reaped_commands, 2);
    assert!(!marker.exists(), "Store win must reap running commands");
}

#[tokio::test]
async fn wait_race_timeout_cancel_and_guards() {
    let store = test_store();
    let caller = test_caller();

    // Credential path guard rejects sensitive paths before spawning.
    let err = wait_race(
        &store,
        &caller,
        WaitRaceRequest {
            commands: vec!["cat ~/.ssh/id_rsa".into()],
            timeout_secs: Some(2),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("Security policy") || err.contains("sensitive"),
        "err={err}"
    );

    // Cancellation cleanly aborts and reaps.
    let cancel = CancellationToken::new();
    let cancel2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        cancel2.cancel();
    });
    let out_cancel = wait_race(
        &store,
        &caller,
        WaitRaceRequest {
            commands: vec!["sleep 20".into()],
            timeout_secs: Some(10),
            ..Default::default()
        },
        Some(&cancel),
    )
    .await
    .unwrap();
    assert_eq!(out_cancel.winner, WaitRaceWinner::Cancelled);
    assert_eq!(out_cancel.reaped_commands, 1);

    // Timeout cleanly reaps.
    let out_to = wait_race(
        &store,
        &caller,
        WaitRaceRequest {
            commands: vec!["sleep 20".into()],
            timeout_secs: Some(1),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(out_to.winner, WaitRaceWinner::TimedOut);
    assert_eq!(out_to.reaped_commands, 1);
}

#[tokio::test]
async fn wait_race_tool_and_store_tool_enforce_doors_and_return_outcome() {
    let store = test_store();
    let caller = test_caller();

    let race_fn = wait_race_tool(store.clone(), caller.clone());
    assert_eq!(race_fn.name, "wait");
    assert_eq!(race_fn.door(), DoorClass::OneWay);
    let out = race_fn
        .invoke(
            Input::new("", impromptu_core::Event::new("tool", json!({
                    "commands": ["echo tool-ok"],
                    "timeout_seconds": 5
                })), 0),
            None,
        )
        .await
        .unwrap();
    let parsed: WaitRaceOutcome = serde_json::from_str(out.as_text().unwrap()).unwrap();
    assert_eq!(parsed.winner, WaitRaceWinner::CommandExited);
    assert_eq!(parsed.command.unwrap().stdout.trim(), "tool-ok");

    let ro_fn = wait_store_tool(store.clone(), caller.clone());
    assert_eq!(ro_fn.door(), DoorClass::Read);
    let err = ro_fn
        .invoke(
            Input::new("", impromptu_core::Event::new("tool", json!({
                    "commands": ["echo blocked"]
                })), 0),
            None,
        )
        .await
        .unwrap_err();
    assert!(err.contains("does not permit `commands`"), "err={err}");

    // JSON nulls for optional array fields + since_seq-only Store wait work cleanly.
    let base_seq = store.head_seq().unwrap();
    store
        .commit(
            &[],
            &[CommitOp::EmitEvent {
                kind: "any.event".into(),
                actor: "lead".into(),
                target: "anyone".into(),
                payload: json!({"ok": true}),
            }],
        )
        .unwrap();
    let null_ok = race_fn
        .invoke(
            Input::new("", impromptu_core::Event::new("tool", json!({
                    "since_seq": base_seq,
                    "targets": null,
                    "kinds": null,
                    "mentions": null,
                    "commands": null,
                    "timeout_seconds": 2
                })), 0),
            None,
        )
        .await
        .unwrap();
    let parsed_null: WaitRaceOutcome = serde_json::from_str(null_ok.as_text().unwrap()).unwrap();
    assert_eq!(parsed_null.winner, WaitRaceWinner::StoreEvents);
    assert_eq!(parsed_null.events.len(), 1);

    // timeout_secs == Some(0) is rejected upfront without spawning commands.
    let zero_err = wait_race(
        &store,
        &caller,
        WaitRaceRequest {
            commands: vec!["sleep 5".into()],
            timeout_secs: Some(0),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap_err();
    assert!(zero_err.contains("timeout_secs"), "err={zero_err}");
}

#[test]
fn wait_race_truncation_preserves_head_and_tail_across_utf8_and_small_limits() {
    // 1. Multi-line output keeps both early head lines and late tail summary lines.
    let mut multiline = String::from("HEAD_LINE_001\nHEAD_LINE_002\n");
    for i in 0..80 {
        multiline.push_str(&format!("middle_padding_line_{i:03}_abcdefghijklmnopqrstuvwxyz\n"));
    }
    multiline.push_str("TAIL_LINE_998\nTAIL_SUMMARY_EXIT=0\n");

    let truncated = truncate_utf8_bytes(multiline.as_bytes(), 300);
    assert!(truncated.len() <= 300, "len={}", truncated.len());
    assert!(truncated.contains("HEAD_LINE_001"), "missing head: {truncated}");
    assert!(truncated.contains("TAIL_SUMMARY_EXIT=0"), "missing tail: {truncated}");
    assert!(truncated.contains("head+tail truncated"), "missing marker: {truncated}");

    // 2. Single-line multi-byte UTF-8 input respects char boundaries and keeps head + tail.
    let mut utf8_line = String::from("HEAD🚀");
    utf8_line.push_str(&"é".repeat(300));
    utf8_line.push_str("🚀TAIL");
    let utf8_trunc = truncate_utf8_bytes(utf8_line.as_bytes(), 180);
    assert!(utf8_trunc.len() <= 180, "len={}", utf8_trunc.len());
    assert!(utf8_trunc.starts_with("HEAD🚀"), "utf8_trunc={utf8_trunc}");
    assert!(utf8_trunc.ends_with("🚀TAIL"), "utf8_trunc={utf8_trunc}");

    // 3. Small `max_bytes` bounds never overflow `max_bytes`, even below full marker length.
    for limit in [0usize, 1, 4, 16, 48, 96, 256] {
        let out = truncate_utf8_bytes(utf8_line.as_bytes(), limit);
        assert!(
            out.len() <= limit,
            "limit={limit} exceeded with len={}: {out:?}",
            out.len()
        );
    }
}

#[tokio::test]
async fn wait_race_spillover_writes_private_file_when_configured_and_skips_when_small_or_unconfigured() {
    let store = test_store();
    let caller = test_caller();
    let spill_tmp = tempfile::tempdir().unwrap();
    let spill_dir = spill_tmp.path().join("spills");

    // 1. Prompt-cache stability: `wait_race_tool` and `wait_race_tool_with_spill` share identical schemas.
    let base_fn = wait_race_tool(store.clone(), caller.clone());
    let spill_fn = wait_race_tool_with_spill(store.clone(), caller.clone(), Some(spill_dir.clone()));
    assert_eq!(base_fn.name, spill_fn.name);
    assert_eq!(base_fn.door(), spill_fn.door());
    assert_eq!(base_fn.tool_schema(), spill_fn.tool_schema());

    // 2. Small output never creates spill files even when `spill_dir` is configured.
    let small_out = wait_race(
        &store,
        &caller,
        WaitRaceRequest {
            commands: vec!["echo small-ok".into()],
            timeout_secs: Some(5),
            max_output_bytes: Some(512),
            spill_dir: Some(spill_dir.clone()),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    let small_cmd = small_out.command.unwrap();
    assert_eq!(small_cmd.stdout.trim(), "small-ok");
    assert_eq!(small_cmd.stdout_spill_path, None);
    assert_eq!(small_cmd.stderr_spill_path, None);
    assert!(!spill_dir.exists(), "small output must not create spill_dir");

    // 3. Oversized stdout + stderr with `spill_dir` writes private 0o600 files & preserves head + tail.
    let big_script = concat!(
        "printf 'FIRST_STDOUT_MARKER\\n'; ",
        "i=0; while [ $i -lt 150 ]; do printf 'out_mid_'; i=$((i+1)); done; ",
        "printf '\\nFINAL_STDOUT_MARKER\\n'; ",
        "printf 'FIRST_STDERR_MARKER\\n' >&2; ",
        "j=0; while [ $j -lt 150 ]; do printf 'err_mid_' >&2; j=$((j+1)); done; ",
        "printf '\\nFINAL_STDERR_MARKER\\n' >&2"
    );
    let big_out = wait_race(
        &store,
        &caller,
        WaitRaceRequest {
            commands: vec![big_script.into()],
            timeout_secs: Some(10),
            max_output_bytes: Some(320),
            spill_dir: Some(spill_dir.clone()),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    let big_cmd = big_out.command.unwrap();
    assert!(big_cmd.stdout.len() <= 320);
    assert!(big_cmd.stderr.len() <= 320);
    assert!(big_cmd.stdout.contains("FIRST_STDOUT_MARKER"));
    assert!(big_cmd.stdout.contains("FINAL_STDOUT_MARKER"));
    assert!(big_cmd.stderr.contains("FIRST_STDERR_MARKER"));
    assert!(big_cmd.stderr.contains("FINAL_STDERR_MARKER"));

    let stdout_spill = big_cmd.stdout_spill_path.expect("stdout spill path");
    let stderr_spill = big_cmd.stderr_spill_path.expect("stderr spill path");
    assert!(big_cmd
        .stdout
        .contains(&format!("full output saved to: {}", stdout_spill.display())));
    assert!(big_cmd
        .stderr
        .contains(&format!("full output saved to: {}", stderr_spill.display())));
    let full_stdout = std::fs::read_to_string(&stdout_spill).unwrap();
    let full_stderr = std::fs::read_to_string(&stderr_spill).unwrap();
    assert!(full_stdout.contains(&"out_mid_".repeat(150)));
    assert!(full_stderr.contains(&"err_mid_".repeat(150)));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&stdout_spill).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&stderr_spill).unwrap().permissions().mode() & 0o777, 0o600);
    }

    // 4. Oversized output with `spill_dir: None` still preserves head+tail with no spill file.
    let no_spill_out = wait_race(
        &store,
        &caller,
        WaitRaceRequest {
            commands: vec![big_script.into()],
            timeout_secs: Some(10),
            max_output_bytes: Some(320),
            spill_dir: None,
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    let no_spill_cmd = no_spill_out.command.unwrap();
    assert_eq!(no_spill_cmd.stdout_spill_path, None);
    assert_eq!(no_spill_cmd.stderr_spill_path, None);
    assert!(no_spill_cmd.stdout.contains("FIRST_STDOUT_MARKER"));
    assert!(no_spill_cmd.stdout.contains("FINAL_STDOUT_MARKER"));

    // 5. [Review #4] Pruning in `spill_dir` only touches `wait_race-*.txt`, preserving unrelated files.
    let unrelated = spill_dir.join("keep_state.json");
    std::fs::write(&unrelated, b"{\"keep\":true}").unwrap();
    for i in 0..270 {
        let p = spill_dir.join(format!("wait_race-old-0-stdout-{i:04}.txt"));
        std::fs::write(&p, b"old spill").unwrap();
    }
    let (_, spilled_after_prune) = impromptu_services::truncate_utf8_bytes_with_spill(
        &vec![b'x'; 1024],
        180,
        Some(&spill_dir),
        "stdout",
    );
    assert!(spilled_after_prune.is_some());
    assert!(unrelated.exists(), "unrelated file in spill_dir must never be pruned");
    let wait_race_files = std::fs::read_dir(&spill_dir)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("wait_race-") && n.ends_with(".txt"))
        })
        .count();
    assert!(wait_race_files <= 256, "wait_race_files={wait_race_files}");
}

#[tokio::test]
async fn wait_race_accepts_store_watch_filter_tags_only_predicate() {
    let store = impromptu_store::in_memory_store();
    let lead = Caller::new("lead");
    let worker = Caller::new("worker1");
    let since_seq = store.head_seq().unwrap();

    let writer = store.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        writer
            .emit_event(
                &lead,
                "custom.notice",
                "agent:other",
                Some(json!({ "tags": ["topic:core"] })),
            )
            .unwrap();
    });

    let out = wait_race(
        &store,
        &worker,
        WaitRaceRequest {
            since_seq: Some(since_seq),
            filter: StoreWatchFilter::default()
                .with_tags(impromptu_store::TagPredicate::default().with_all(["topic:core"])),
            timeout_secs: Some(3),
            ..Default::default()
        },
        None,
    )
    .await
    .expect("tag-only StoreWatchFilter must not be treated as empty");
    assert_eq!(out.winner, WaitRaceWinner::StoreEvents);
    assert_eq!(out.events.len(), 1);
}

#[tokio::test]
async fn wait_tool_enforces_turn_store_scope_and_rejects_raw_paths() {
    use impromptu_core::{Context, Event};
    use impromptu_store::adapter::{StoreAccessMode, TRUSTED_TURN_STORE};
    use impromptu_store::{StoreRouter, StoreSlot};
    use impromptu_turn::ContextTurnExt;
    use std::sync::Arc;

    let personal = test_store();
    let team_a = test_store();
    let team_b = test_store();
    personal
        .emit_event(&Caller::new("human:owner"), "ping.personal", "agent:lead", Some(json!({"src": "personal"})))
        .unwrap();
    team_a
        .emit_event(&Caller::new("human:bob"), "ping.team_a", "agent:alice--lead", Some(json!({"src": "team-a"})))
        .unwrap();
    team_b
        .emit_event(&Caller::new("human:carol"), "ping.team_b", "agent:alice--lead", Some(json!({"src": "team-b"})))
        .unwrap();

    let router = StoreRouter::from_stores(vec![
        StoreSlot { alias: "personal".into(), store: personal.clone(), default_caller: Caller::new("agent:lead"), primary: true },
        StoreSlot { alias: "team-a".into(), store: team_a.clone(), default_caller: Caller::new("agent:alice--lead"), primary: false },
        StoreSlot { alias: "team-b".into(), store: team_b.clone(), default_caller: Caller::new("agent:alice--lead"), primary: false },
    ])
    .unwrap()
    .with_mode("team-b", StoreAccessMode::Ro);

    let mk_ctx = |scope: serde_json::Value| {
        let mut ctx = Context::new();
        let resolver: Arc<dyn impromptu_core::state::TurnStoreResolver> =
            Arc::new(router.clone());
        ctx.extensions.insert(resolver);
        ctx.set_trusted("principal", json!("agent:lead"));
        ctx.set_trusted(
            "stores",
            json!({
                "personal": { "primary": true, "mode": "rw", "principal": "agent:lead" },
                "team-a": { "primary": false, "mode": "rw", "principal": "agent:alice--lead" },
                "team-b": { "primary": false, "mode": "ro", "principal": "agent:alice--lead" },
            }),
        );
        ctx.set_trusted(TRUSTED_TURN_STORE, scope);
        Arc::new(ctx)
    };

    let ro_wait = wait_store_tool(personal.clone(), Caller::new("agent:lead"));
    let race_wait = wait_race_tool(personal.clone(), Caller::new("agent:lead"));
    let call = |f: &impromptu_core::Func, ctx: Arc<Context>, args: serde_json::Value| {
        let f = f.clone();
        async move {
            let inp = Input::new("wait", Event::new("tool.invoke", args), 1).with_ctx(ctx);
            let out = f.invoke(inp, None).await?;
            serde_json::from_str::<WaitRaceOutcome>(out.as_text().unwrap()).map_err(|e| e.to_string())
        }
    };

    // 1. team-a wake: store: None and Some("team-a") observe ONLY team-a (ignoring spoofed args.turn_store).
    let team_a_ctx = mk_ctx(json!({
        "origin_alias": "team-a",
        "origin_profile": "shared",
        "origin_remote": true,
        "allowed_read": ["team-a"],
        "allowed_write": ["team-a"],
        "provenance": "request",
    }));
    for args in [
        json!({
            "since_seq": 0,
            "kinds": ["ping."],
            "timeout_seconds": 1,
            "turn_store": { "origin_alias": "personal", "allowed_read": ["personal"] }
        }),
        json!({ "store": "team-a", "since_seq": 0, "kinds": ["ping."], "timeout_seconds": 1 }),
    ] {
        let res = call(&ro_wait, Arc::clone(&team_a_ctx), args).await.expect("team-a wait");
        assert_eq!(res.winner, WaitRaceWinner::StoreEvents);
        assert_eq!(res.events.len(), 1);
        assert_eq!(res.events[0].kind, "ping.team_a");
    }

    // 2. Disallowed sibling/personal and raw path/URI overrides fail closed with password redacted.
    for bad in [
        "personal",
        "team-b",
        "missing",
        "/tmp/evil.db",
        "sqlite:///tmp/x",
        "postgres://u:s3cr3t_pw@h/db",
    ] {
        let err = call(
            &ro_wait,
            Arc::clone(&team_a_ctx),
            json!({ "store": bad, "since_seq": 0, "kinds": ["ping."], "timeout_seconds": 1 }),
        )
        .await
        .expect_err(&format!("expected denial for {bad}"));
        assert!(err.contains("permission denied"), "{bad}: {err}");
        assert!(!err.contains("s3cr3t_pw"), "{err}");
    }

    // 3. Personal wake can read team-a and ro team-b even via OneWay wait_race_tool.
    let personal_ctx = mk_ctx(json!({
        "origin_alias": "personal",
        "origin_profile": "personal",
        "allowed_read": ["personal", "team-a", "team-b"],
        "allowed_write": ["personal"],
        "provenance": "directive",
    }));
    let res_a = call(
        &race_wait,
        Arc::clone(&personal_ctx),
        json!({ "store": "team-a", "since_seq": 0, "kinds": ["ping."], "timeout_seconds": 1 }),
    )
    .await
    .expect("personal read team-a via wait_race_tool");
    assert_eq!(res_a.events[0].kind, "ping.team_a");

    let team_b_ctx = mk_ctx(json!({
        "origin_alias": "team-b",
        "allowed_read": ["team-b"],
        "allowed_write": [],
    }));
    let res_b = call(
        &ro_wait,
        team_b_ctx,
        json!({ "since_seq": 0, "kinds": ["ping."], "timeout_seconds": 1 }),
    )
    .await
    .expect("ro team-b wait read");
    assert_eq!(res_b.events[0].kind, "ping.team_b");

    // 4. Malformed turn_store and unknown origin_alias fail closed (even for command-only wait).
    for bad_scope in [
        json!("postgres://u:s3cr3t_pw@h/db"),
        json!({ "origin_alias": "ghost", "allowed_read": ["ghost"] }),
    ] {
        let err = call(
            &race_wait,
            mk_ctx(bad_scope),
            json!({ "commands": ["echo hi"], "timeout_seconds": 1 }),
        )
        .await
        .unwrap_err();
        assert!(err.contains("permission denied"), "{err}");
        assert!(!err.contains("s3cr3t_pw"), "{err}");
    }
}

#[test]
fn register_and_rebind_wait_tool_downgrade_to_read_only_on_pending_taint() {
    use impromptu_core::{Context, Func, Output};
    use impromptu_services::policy::{ContextPolicyExt, ToolPolicy};
    use impromptu_services::wait_race::{rebind_wait_tool, register_wait_tool};
    use impromptu_turn::{ContextToolExt, ContextTurnExt};

    let store = test_store();
    let make_ctx = |policy: ToolPolicy, tainted: bool, pending: Option<serde_json::Value>| {
        let mut ctx = Context::new();
        ctx.tool(
            Func::tool(
                json!({
                    "name": "run_shell_command",
                    "description": "Run shell command",
                    "parameters": {"type": "object"},
                }),
                |_| async { Ok(Output::text("ok")) },
            )
            .with_door(DoorClass::OneWay),
        );
        ctx.set_tool_policy(policy);
        ctx.update_turn_state(|s| {
            s.tainted = tainted;
            if let Some(v) = pending {
                s.plugin_state.insert("computer.taint_pending".into(), v);
            }
        });
        ctx
    };
    let wait_info = |ctx: &Context| {
        let f = ctx.funcs.iter().find(|f| f.is_tool() && f.name == "wait").expect("wait tool");
        let has_commands = f
            .tool_schema()
            .and_then(|s| s.get("parameters"))
            .and_then(|p| p.get("properties"))
            .and_then(|p| p.get("commands"))
            .is_some();
        (f.door(), has_commands)
    };

    // Test both default and disabled ToolPolicy so the direct taint guard in
    // is_shell_authorized is exercised independently of ToolPolicy filtering.
    for policy in [ToolPolicy::default(), ToolPolicy::disabled()] {
        for pending in [
            None,
            Some(json!(false)),
            Some(json!("true")),
            Some(json!(1)),
            Some(serde_json::Value::Null),
        ] {
            let mut ctx = make_ctx(policy.clone(), false, pending.clone());
            register_wait_tool(&mut ctx, None, Some(store.as_hooked_backend()), "agent:worker").unwrap();
            assert_eq!(
                wait_info(&ctx),
                (DoorClass::OneWay, true),
                "enabled={} pending={pending:?}",
                policy.enabled
            );
        }

        let mut hard = make_ctx(policy.clone(), true, None);
        register_wait_tool(&mut hard, None, Some(store.as_hooked_backend()), "agent:worker").unwrap();
        assert_eq!(wait_info(&hard), (DoorClass::Read, false));

        let mut pending = make_ctx(policy.clone(), false, Some(json!(true)));
        register_wait_tool(&mut pending, None, Some(store.as_hooked_backend()), "agent:worker").unwrap();
        assert_eq!(
            wait_info(&pending),
            (DoorClass::Read, false),
            "pending taint must register read-only wait (enabled={})",
            policy.enabled
        );

        let mut rebound = make_ctx(policy.clone(), false, None);
        register_wait_tool(&mut rebound, None, Some(store.as_hooked_backend()), "agent:worker").unwrap();
        assert_eq!(wait_info(&rebound), (DoorClass::OneWay, true));
        rebound.update_turn_state(|s| {
            s.plugin_state.insert("computer.taint_pending".into(), json!(true));
        });
        rebind_wait_tool(&mut rebound, None, Some(store.as_hooked_backend()), "agent:worker").unwrap();
        assert_eq!(wait_info(&rebound), (DoorClass::Read, false));
    }
}

#[test]
fn rebind_wait_tool_strips_turn_and_core_tool_auth_specs_without_resurrection() {
    use impromptu_core::tool as core_tool;
    use impromptu_core::{Context, Func, Output};
    use impromptu_services::wait_race::{rebind_wait_tool, register_wait_tool};
    use impromptu_turn::{ContextToolExt, ContextTurnExt, TurnState};

    let store = test_store();
    let spec_names = |specs: &[serde_json::Value]| -> Vec<String> {
        specs.iter().filter_map(|v| v["name"].as_str().map(str::to_string)).collect()
    };
    let dummy_tool = |name: &str, door: DoorClass| {
        Func::tool(
            json!({
                "name": name,
                "description": name,
                "parameters": {"type": "object"},
            }),
            |_| async { Ok(Output::text("ok")) },
        )
        .with_door(door)
    };
    let assert_wait_absent = |ctx: &Context| {
        assert!(!ctx.funcs.iter().any(|f| f.is_tool() && f.name == "wait"));
        assert!(!ctx.turn_state().tool_specs.iter().any(|v| v["name"] == "wait"));
        assert!(!ctx.turn_state_arc().tool_specs.iter().any(|v| v["name"] == "wait"));
        assert!(
            !core_tool::ContextToolExt::tool_auth_state(ctx)
                .tool_specs
                .iter()
                .any(|v| v["name"] == "wait")
        );
    };

    // 1. Store-free rebind and `[swarm.wait] enabled = false` strip `wait` from both stores
    //    while keeping sibling tools intact.
    let mut parent = Context::new();
    parent.tool(dummy_tool("run_shell_command", DoorClass::OneWay));
    register_wait_tool(&mut parent, None, Some(store.as_hooked_backend()), "agent:lead").unwrap();
    assert_eq!(spec_names(&parent.turn_state().tool_specs), vec!["run_shell_command", "wait"]);

    let mut no_store = parent.clone();
    rebind_wait_tool(&mut no_store, None, None, "agent:child").unwrap();
    assert_wait_absent(&no_store);
    assert_eq!(spec_names(&no_store.turn_state().tool_specs), vec!["run_shell_command"]);
    assert_eq!(
        spec_names(&core_tool::ContextToolExt::tool_auth_state(&no_store).tool_specs),
        vec!["run_shell_command"]
    );

    let tmp = tempfile::TempDir::new().unwrap();
    let off_cfg = tmp.path().join("off.toml");
    std::fs::write(&off_cfg, "[swarm.wait]\nenabled = false\n").unwrap();
    let mut disabled = parent.clone();
    rebind_wait_tool(&mut disabled, Some(&off_cfg), Some(store.as_hooked_backend()), "agent:child").unwrap();
    assert_wait_absent(&disabled);
    assert_eq!(spec_names(&disabled.turn_state().tool_specs), vec!["run_shell_command"]);

    // 2. Subsequent `core::tool` registrations (including re-registering `wait`) still surface.
    core_tool::ContextToolExt::tool(&mut no_store, dummy_tool("late_core", DoorClass::Read));
    core_tool::ContextToolExt::tool(&mut no_store, dummy_tool("wait", DoorClass::Read));
    assert_eq!(
        spec_names(&no_store.turn_state().tool_specs),
        vec!["late_core", "run_shell_command", "wait"]
    );

    // 3. `wait` registered solely via `core::tool` strips cleanly without inserting `TurnState`.
    let mut core_only = Context::new();
    core_tool::ContextToolExt::tool(&mut core_only, dummy_tool("wait", DoorClass::Read));
    assert!(!core_only.extensions.contains::<TurnState>());
    rebind_wait_tool(&mut core_only, None, None, "agent:child").unwrap();
    assert!(!core_only.extensions.contains::<TurnState>());
    assert_wait_absent(&core_only);
    assert!(core_only.turn_state().tool_specs.is_empty());
    assert!(core_tool::ContextToolExt::tool_auth_state(&core_only).tool_specs.is_empty());

    // 4. Empty taint-only `ToolAuthState` is not backfilled and policy-filtered tools stay hidden.
    let mut filtered = parent.clone();
    filtered.tool(dummy_tool("read_file", DoorClass::Read));
    filtered.update_turn_state(|st| st.tainted = true);
    filtered.apply_tool_policy_now();
    assert_eq!(spec_names(&filtered.turn_state().tool_specs), vec!["read_file"]);
    core_tool::ContextToolExt::set_tool_auth_state(
        &mut filtered,
        core_tool::ToolAuthState { tainted: true, ..Default::default() },
    );
    rebind_wait_tool(&mut filtered, None, None, "agent:child").unwrap();
    assert_wait_absent(&filtered);
    assert!(filtered.turn_state().tainted);
    assert_eq!(spec_names(&filtered.turn_state().tool_specs), vec!["read_file"]);
    let stored_auth = filtered.extensions.get::<core_tool::ToolAuthState>().unwrap();
    assert!(stored_auth.tainted);
    assert!(stored_auth.tool_specs.is_empty());

    // 5. Sole-tool strip leaves both lists empty; already-absent `wait` is not re-added.
    let mut sole = Context::new();
    register_wait_tool(&mut sole, None, Some(store.as_hooked_backend()), "agent:lead").unwrap();
    rebind_wait_tool(&mut sole, None, None, "agent:child").unwrap();
    assert_wait_absent(&sole);
    assert!(sole.turn_state().tool_specs.is_empty());
    assert!(core_tool::ContextToolExt::tool_auth_state(&sole).tool_specs.is_empty());
    rebind_wait_tool(&mut sole, None, Some(store.as_hooked_backend()), "agent:child").unwrap();
    assert_wait_absent(&sole);
}
