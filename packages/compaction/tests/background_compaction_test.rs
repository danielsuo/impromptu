//! Behavioral and failure-mode oracle tests for two-threshold non-blocking background
//! compaction (`Step 5`, `specs/multiplayer-and-durable-turns.md` §4.2 & §4.3).

use impromptu_compaction::{
    capture_prefix_snapshot, summarize_prefix_snapshot, tool_pairing_is_valid,
    BackgroundJobStatus, CompactionConfig, CompactionRuntime, CompactionStrategy,
    PrefixSnapshotRequest, COMPACTION_DONE_EVENT,
};
use impromptu_compaction::TurnState as State;
use impromptu_core::agent::{Message, ToolCall, ToolResult};
use impromptu_core::plugin::StateMeta;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;

fn make_paired_turn_messages(count: usize) -> (Vec<Message>, Vec<String>, Vec<u64>) {
    let mut msgs = Vec::with_capacity(count);
    let mut ids = Vec::with_capacity(count);
    let mut seqs = Vec::with_capacity(count);
    for i in 1..=count {
        let m = if i % 2 == 1 {
            Message::user(format!("User turn {i}: context payload {}", "A".repeat(200)))
        } else {
            Message::assistant(format!("Assistant reply {i}: summary payload {}", "B".repeat(200)))
        };
        msgs.push(m);
        ids.push(format!("rec_{i}"));
        seqs.push(i as u64);
    }
    (msgs, ids, seqs)
}

#[test]
fn compaction_config_two_tier_ratio_validation_and_thresholds() {
    let def = CompactionConfig::default();
    assert!((def.background_threshold_ratio - 0.70).abs() < 1e-9);
    assert!((def.blocking_threshold_ratio - 0.88).abs() < 1e-9);
    assert!(def.validate().is_ok());

    let t_win = def.resolve_two_tier_thresholds(512_000, Some(100_000));
    assert_eq!(t_win.background_tokens, 70_000);
    assert_eq!(t_win.blocking_tokens, 88_000);

    let cfg_thresh = CompactionConfig {
        threshold_tokens: Some(10_000),
        ..Default::default()
    };
    let t_cfg = cfg_thresh.resolve_two_tier_thresholds(10_000, None);
    assert!(t_cfg.background_tokens < t_cfg.blocking_tokens);
    assert_eq!(t_cfg.blocking_tokens, 10_000);
    assert!(t_cfg.background_tokens >= 7_900 && t_cfg.background_tokens <= 8_000);

    for bad in [
        json!({ "background_threshold_ratio": 0.05 }),
        json!({ "background_threshold_ratio": 0.96 }),
        json!({ "background_threshold_ratio": 0.88, "blocking_threshold_ratio": 0.88 }),
        json!({ "background_threshold_ratio": 0.90, "blocking_threshold_ratio": 0.80 }),
        json!({ "blocking_threshold_ratio": 1.05 }),
    ] {
        assert!(
            CompactionConfig::from_plugin_value(&bad).is_err(),
            "expected config validation error for {bad}"
        );
    }
}

#[tokio::test]
async fn background_compaction_non_blocking_concurrent_tail() {
    let rt = CompactionRuntime::from_config(CompactionConfig {
        threshold_tokens: Some(500),
        strategy: CompactionStrategy::CachePreserving,
        ..Default::default()
    });
    let (msgs, ids, seqs) = make_paired_turn_messages(10);
    let snap = capture_prefix_snapshot(PrefixSnapshotRequest {
        session_id: "sess-bg",
        branch_id: "main",
        messages: &msgs,
        record_ids: &ids,
        record_seqs: &seqs,
        sys_len: 32,
        system_sections: BTreeMap::from([("system".into(), "sys".into())]),
        tool_digests: Vec::new(),
        pre_tokens: 1200,
        desired_cut: 10,
        focus: None,
        cfg: &rt.config,
    })
    .unwrap()
    .expect("snapshot");
    assert_eq!(snap.cut_record_id, "rec_10");
    assert_eq!(snap.cut_seq, 10);

    let gate = Arc::new(Notify::new());
    let started = Arc::new(Notify::new());
    let gate_c = gate.clone();
    let started_c = started.clone();

    let spawned = rt
        .spawn_background_compaction_with(snap.clone(), move |s| async move {
            started_c.notify_one();
            gate_c.notified().await;
            summarize_prefix_snapshot(&s)
        })
        .unwrap();
    assert!(spawned);
    started.notified().await;
    assert!(rt.is_background_job_in_flight("sess-bg", "main"));

    // Duplicate background spawn for the same `(session_id, branch_id)` must be a no-op.
    assert!(!rt.spawn_background_compaction(snap).unwrap());

    // Simulate concurrent tail appends (`rec_11..rec_14`) while background summarizer runs.
    for seq in 11..=14u64 {
        let rec_id = format!("rec_{seq}");
        rt.record_branch_progress("sess-bg", "main", seq, Some(&rec_id));
    }

    // Release summarizer and await completion.
    gate.notify_one();
    let status = rt
        .await_in_flight_background("sess-bg", "main")
        .await
        .expect("background status");
    let BackgroundJobStatus::Committed(ckpt) = status else {
        panic!("expected committed background checkpoint, got {status:?}");
    };
    assert_eq!(ckpt.boundary_record_id, "rec_10");
    assert_eq!(ckpt.boundary_seq, 10);
    assert!(tool_pairing_is_valid(std::slice::from_ref(&ckpt.summary_message)));

    let emits = rt.drain_pending_background_emits();
    assert_eq!(emits.len(), 1);
    assert_eq!(emits[0].kind, COMPACTION_DONE_EVENT);
    assert_eq!(
        emits[0].payload.pointer("/checkpoint/boundary_record_id"),
        Some(&json!("rec_10"))
    );
    assert!(!rt.is_background_job_in_flight("sess-bg", "main"));
}

#[tokio::test]
async fn background_compaction_aborts_on_rewind_and_concurrent_boundary_and_retries_cleanly() {
    let rt = CompactionRuntime::default();
    let (msgs, ids, seqs) = make_paired_turn_messages(10);
    let snap = capture_prefix_snapshot(PrefixSnapshotRequest {
        session_id: "sess-race",
        branch_id: "main",
        messages: &msgs,
        record_ids: &ids,
        record_seqs: &seqs,
        sys_len: 16,
        system_sections: BTreeMap::new(),
        tool_digests: Vec::new(),
        pre_tokens: 900,
        desired_cut: 10,
        focus: None,
        cfg: &rt.config,
    })
    .unwrap()
    .unwrap();

    // Case A: branch rewinds past `cut_record_id` (`rec_10`) before summarizer finishes.
    let gate_a = Arc::new(Notify::new());
    let started_a = Arc::new(Notify::new());
    let gate_ac = gate_a.clone();
    let started_ac = started_a.clone();
    assert!(rt
        .spawn_background_compaction_with(snap.clone(), move |s| async move {
            started_ac.notify_one();
            gate_ac.notified().await;
            summarize_prefix_snapshot(&s)
        })
        .unwrap());
    started_a.notified().await;

    rt.record_branch_rewind("sess-race", "main", 6);
    gate_a.notify_one();
    let status_a = rt
        .await_in_flight_background("sess-race", "main")
        .await
        .unwrap();
    assert!(
        matches!(
            status_a,
            BackgroundJobStatus::AbortedStale(_) | BackgroundJobStatus::Cancelled
        ),
        "expected AbortedStale or Cancelled after rewind, got {status_a:?}"
    );
    assert!(rt.drain_pending_background_emits().is_empty());
    assert!(rt.committed_background_checkpoints().is_empty());

    // After rewind clears (switching/advancing new branch), a retry succeeds cleanly.
    rt.record_branch_progress("sess-race", "branch-2", 10, Some("rec_10"));
    let mut snap_b2 = snap.clone();
    snap_b2.branch_id = "branch-2".into();
    assert!(rt.spawn_background_compaction(snap_b2).unwrap());
    let status_b2 = rt
        .await_in_flight_background("sess-race", "branch-2")
        .await
        .unwrap();
    assert!(matches!(status_b2, BackgroundJobStatus::Committed(_)));
    let _ = rt.drain_pending_background_emits();

    // Case B: a newer CompactionCheckpointRecord (`boundary_seq = 12 > cut_seq = 10`) lands
    // concurrently before the older background job completes.
    let gate_b = Arc::new(Notify::new());
    let started_b = Arc::new(Notify::new());
    let gate_bc = gate_b.clone();
    let started_bc = started_b.clone();
    let mut snap_b3 = snap.clone();
    snap_b3.branch_id = "branch-3".into();
    assert!(rt
        .spawn_background_compaction_with(snap_b3, move |s| async move {
            started_bc.notify_one();
            gate_bc.notified().await;
            summarize_prefix_snapshot(&s)
        })
        .unwrap());
    started_b.notified().await;

    rt.record_committed_compaction_boundary("sess-race", "branch-3", 12, "rec_12");
    gate_b.notify_one();
    let status_b = rt
        .await_in_flight_background("sess-race", "branch-3")
        .await
        .unwrap();
    assert!(
        matches!(status_b, BackgroundJobStatus::AbortedStale(_)),
        "expected AbortedStale when newer boundary landed concurrently, got {status_b:?}"
    );
    assert!(rt.drain_pending_background_emits().is_empty());

    // Case C: shutdown_background_compactions cancels any in-flight job cleanly.
    let rt_sd = CompactionRuntime::default();
    let gate_sd = Arc::new(Notify::new());
    let started_sd = Arc::new(Notify::new());
    let gate_sdc = gate_sd.clone();
    let started_sdc = started_sd.clone();
    assert!(rt_sd
        .spawn_background_compaction_with(snap, move |s| async move {
            started_sdc.notify_one();
            gate_sdc.notified().await;
            summarize_prefix_snapshot(&s)
        })
        .unwrap());
    started_sd.notified().await;
    rt_sd.shutdown_background_compactions();
    let status_sd = rt_sd
        .await_in_flight_background("sess-race", "main")
        .await
        .unwrap();
    assert!(
        matches!(status_sd, BackgroundJobStatus::Cancelled),
        "expected Cancelled on shutdown, got {status_sd:?}"
    );
}

#[tokio::test]
async fn blocking_threshold_awaits_in_flight_job_without_duplicate_summarizer() {
    let rt = CompactionRuntime::default();
    let (msgs, ids, seqs) = make_paired_turn_messages(8);
    let snap = capture_prefix_snapshot(PrefixSnapshotRequest {
        session_id: "sess-dedupe",
        branch_id: "main",
        messages: &msgs,
        record_ids: &ids,
        record_seqs: &seqs,
        sys_len: 16,
        system_sections: BTreeMap::new(),
        tool_digests: Vec::new(),
        pre_tokens: 1000,
        desired_cut: 8,
        focus: None,
        cfg: &rt.config,
    })
    .unwrap()
    .unwrap();

    let summarizer_calls = Arc::new(AtomicUsize::new(0));
    let fallback_calls = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Notify::new());
    let started = Arc::new(Notify::new());

    let sc = summarizer_calls.clone();
    let gc = gate.clone();
    let stc = started.clone();
    assert!(rt
        .spawn_background_compaction_with(snap.clone(), move |s| async move {
            sc.fetch_add(1, Ordering::SeqCst);
            stc.notify_one();
            gc.notified().await;
            summarize_prefix_snapshot(&s)
        })
        .unwrap());
    started.notified().await;

    // Blocking threshold / overflow arrives while background job is still in flight.
    let rt_wait = rt.clone();
    let fc = fallback_calls.clone();
    let wait_fut = tokio::spawn(async move {
        rt_wait
            .await_in_flight_or_compact("sess-dedupe", "main", || {
                fc.fetch_add(1, Ordering::SeqCst);
                summarize_prefix_snapshot(&snap)
            })
            .await
    });

    tokio::task::yield_now().await;
    gate.notify_one();

    let (ckpt, reused) = wait_fut.await.unwrap().unwrap();
    assert!(reused, "must reuse in-flight background job");
    assert_eq!(ckpt.boundary_record_id, "rec_8");
    assert_eq!(summarizer_calls.load(Ordering::SeqCst), 1);
    assert_eq!(fallback_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn prefix_snapshot_refuses_to_split_tool_call_and_tool_result_pairs() {
    let msgs = vec![
        Message::user("Turn 1"),
        Message::assistant("Reply 1"),
        Message {
            role: "model".into(),
            content: "Calling tool".into(),
            calls: vec![ToolCall {
                id: "call_1".into(),
                name: "read_file".into(),
                args: json!({"path": "a.rs"}),
                signature: None,
            }],
            ..Default::default()
        },
        Message {
            role: "user".into(),
            content: String::new(),
            results: vec![ToolResult {
                id: "call_1".into(),
                name: "read_file".into(),
                output: Ok("file data".into()),
                parts: vec![],
            }],
            ..Default::default()
        },
        Message::assistant("Reply 2"),
    ];
    let ids: Vec<String> = (1..=5).map(|i| format!("rec_{i}")).collect();
    let seqs: Vec<u64> = (1..=5).collect();

    // `desired_cut = 3` sits directly between `ToolCall` (idx 2) and `ToolResult` (idx 3).
    let snap = capture_prefix_snapshot(PrefixSnapshotRequest {
        session_id: "sess-pair",
        branch_id: "main",
        messages: &msgs,
        record_ids: &ids,
        record_seqs: &seqs,
        sys_len: 10,
        system_sections: BTreeMap::new(),
        tool_digests: Vec::new(),
        pre_tokens: 500,
        desired_cut: 3,
        focus: None,
        cfg: &CompactionConfig::default(),
    })
    .unwrap()
    .expect("aligned snapshot");

    assert_eq!(snap.cut_message_index, 2);
    assert_eq!(snap.cut_record_id, "rec_2");
    assert_eq!(snap.head_record_id.as_deref(), Some("rec_3"));
    assert!(tool_pairing_is_valid(&snap.prefix_messages));
    assert!(tool_pairing_is_valid(&msgs[snap.cut_message_index..]));

    let payload = summarize_prefix_snapshot(&snap).unwrap();
    assert!(tool_pairing_is_valid(std::slice::from_ref(&payload.summary_message)));
}

#[tokio::test]
async fn step_done_event_triggers_non_blocking_background_compaction_via_runtime() {
    let rt = CompactionRuntime::from_config(CompactionConfig {
        threshold_tokens: Some(1_000),
        background_threshold_ratio: 0.70,
        blocking_threshold_ratio: 0.88,
        ..Default::default()
    });
    let (msgs, ids, seqs) = make_paired_turn_messages(6);
    let st = State {
        system_prompt: "System base.".into(),
        messages: Arc::new(msgs),
        ..Default::default()
    };

    // At 820 tokens (>= ~795 background threshold, < 1000 blocking threshold), step.done spawns
    // background compaction without blocking and emits `compaction.done` once ready.
    let res = rt
        .handle_event(
            "step.done",
            json!({
                "session_id": "sess-ev",
                "branch_id": "main",
                "tip_seq": 6,
                "est_tokens": 820,
                "record_ids": ids,
                "record_seqs": seqs,
                "desired_cut": 4
            }),
            Some(serde_json::to_value(&st).unwrap()),
        )
        .unwrap();
    assert!(
        res.patch.as_ref().is_none_or(|p| p.replace_messages.is_none()),
        "background compaction must not block or rewrite active messages synchronously"
    );

    let status = rt
        .await_in_flight_background("sess-ev", "main")
        .await
        .expect("spawned background job");
    assert!(matches!(status, BackgroundJobStatus::Committed(_)));

    // Events for another session (or unscoped events) must NOT drain `sess-ev`'s queued emit.
    let other_res = rt
        .handle_event(
            "step.done",
            json!({ "session_id": "sess-other" }),
            Some(serde_json::to_value(&st).unwrap()),
        )
        .unwrap();
    assert!(other_res.emit.is_empty(), "cross-session emit leak: {:?}", other_res.emit);

    let unscoped_res = rt
        .handle_event("step.done", json!({}), Some(serde_json::to_value(&st).unwrap()))
        .unwrap();
    assert!(unscoped_res.emit.is_empty(), "unscoped event drained sess-ev emit");

    let next_res = rt
        .handle_event(
            "step.done",
            json!({ "session_id": "sess-ev" }),
            Some(serde_json::to_value(&st).unwrap()),
        )
        .unwrap();
    assert!(
        next_res
            .emit
            .iter()
            .any(|e| e.kind == COMPACTION_DONE_EVENT
                && e.payload.pointer("/checkpoint/boundary_record_id") == Some(&json!("rec_4"))),
        "expected emitted compaction.done carrying checkpoint payload, got: {:?}",
        next_res.emit
    );
}

#[test]
fn spawn_background_compaction_without_tokio_runtime_fails_cleanly_without_panic() {
    let rt = CompactionRuntime::from_config(CompactionConfig {
        threshold_tokens: Some(1_000),
        background_threshold_ratio: 0.70,
        blocking_threshold_ratio: 0.88,
        ..Default::default()
    });
    let (msgs, ids, seqs) = make_paired_turn_messages(6);
    let snap = capture_prefix_snapshot(PrefixSnapshotRequest {
        session_id: "sess-no-rt",
        branch_id: "main",
        messages: &msgs,
        record_ids: &ids,
        record_seqs: &seqs,
        sys_len: 10,
        system_sections: BTreeMap::new(),
        tool_digests: Vec::new(),
        pre_tokens: 900,
        desired_cut: 4,
        focus: None,
        cfg: &CompactionConfig::default(),
    })
    .unwrap()
    .unwrap();

    let err = rt
        .spawn_background_compaction(snap)
        .expect_err("must return Err instead of panicking outside Tokio runtime");
    assert!(err.contains("tokio runtime"), "unexpected error: {err}");
    assert!(!rt.is_background_job_in_flight("sess-no-rt", "main"));
}

#[tokio::test]
async fn state_meta_fast_path_drains_only_matching_session_background_emits() {
    let rt = CompactionRuntime::from_config(CompactionConfig {
        threshold_tokens: Some(1_000),
        background_threshold_ratio: 0.70,
        blocking_threshold_ratio: 0.88,
        ..Default::default()
    });
    let (msgs, ids, seqs) = make_paired_turn_messages(6);
    let snap = capture_prefix_snapshot(PrefixSnapshotRequest {
        session_id: "sess-a",
        branch_id: "main",
        messages: &msgs,
        record_ids: &ids,
        record_seqs: &seqs,
        sys_len: 10,
        system_sections: BTreeMap::new(),
        tool_digests: Vec::new(),
        pre_tokens: 900,
        desired_cut: 4,
        focus: None,
        cfg: &CompactionConfig::default(),
    })
    .unwrap()
    .unwrap();

    assert!(rt.spawn_background_compaction(snap).unwrap());
    let status = rt.await_in_flight_background("sess-a", "main").await.unwrap();
    assert!(matches!(status, BackgroundJobStatus::Committed(_)));

    // Simulate StateMeta-only fast path (empty state.messages + state_meta) for `sess-b`.
    let meta = StateMeta {
        message_count: 4,
        approx_bytes: 120,
        est_tokens: 30,
        turns: 2,
        step: 1,
        model: None,
        shutting_down: false,
    };
    let empty_state = json!({});
    let res_b = rt
        .handle_event_with_meta(
            "step.start",
            json!({ "session_id": "sess-b" }),
            Some(empty_state.clone()),
            Some(&meta),
        )
        .unwrap();
    assert!(res_b.emit.is_empty(), "StateMeta path leaked sess-a emit to sess-b");

    // Now `sess-a` on the StateMeta fast path receives its own `compaction.done` emit.
    let res_a = rt
        .handle_event_with_meta(
            "step.start",
            json!({ "session_id": "sess-a" }),
            Some(empty_state),
            Some(&meta),
        )
        .unwrap();
    assert_eq!(res_a.emit.len(), 1);
    assert_eq!(res_a.emit[0].kind, COMPACTION_DONE_EVENT);

    // Also verify `record_committed_compaction_boundary` does not clobber a switched branch.
    rt.record_branch_progress("sess-a", "branch-2", 10, Some("tip_10"));
    rt.record_committed_compaction_boundary("sess-a", "main", 4, "rec_4");
    assert_eq!(
        rt.branch_progress("sess-a").unwrap().active_branch_id,
        "branch-2"
    );
}
