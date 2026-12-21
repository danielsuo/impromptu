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

#[tokio::test]
async fn wait_race_command_wins_and_reaps_losing_sibling_pgid() {
    let store = test_store();
    let caller = test_caller();
    let tmp = tempfile::tempdir().unwrap();
    let late_marker = tmp.path().join("late_sibling.txt");
    let pid_file = tmp.path().join("sibling_pid.txt");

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
                    "(sleep 20) & echo $! > {}; sleep 20 && touch {}",
                    pid_file.display(),
                    late_marker.display()
                ),
                "echo fast-winner".to_string(),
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

    if let Ok(pid_raw) = std::fs::read_to_string(&pid_file) {
        if let Ok(pid) = pid_raw.trim().parse::<i32>() {
            let status = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .status()
                .unwrap();
            assert!(
                !status.success(),
                "background grandchild pid {pid} must be reaped"
            );
        }
    }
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
