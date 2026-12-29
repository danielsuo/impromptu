use async_trait::async_trait;
use impromptu_core::{Context, Func, Input, Output};
use impromptu_turn::{
    canonical_json_sha256, reconstruct_and_resume, run_single_turn_prompt, sha256_hex,
    AcquireTurnOutcome, ActiveToolIntent, ChunkSink, ContextToolExt, ContextTurnExt, DoorClass,
    DurableTurnSession, DurableTurnSlot, FuncToolExt, InMemoryTurnJournal, Message, Model,
    ModelReply, OpDedupeProbe, ParkReleaseOutcome, RecoveryDecision, RecoveryPollConfig, ToolCall,
    ToolReplaySafety, Turn, TurnCheckpointState, TurnJournal, TurnLeaseError, TurnPhase,
    TurnSignalKind, E_EXECUTION_UNKNOWN, MaintenanceDrainOutcome, PARK_REASON_SELF_UPDATE_DRAIN,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct ScriptedModel {
    replies: Arc<Mutex<Vec<ModelReply>>>,
}

impl ScriptedModel {
    fn new(replies: Vec<ModelReply>) -> Self {
        Self { replies: Arc::new(Mutex::new(replies)) }
    }
}

#[async_trait]
impl Model for ScriptedModel {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[Value],
        _on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        let mut g = self.replies.lock().unwrap();
        if g.is_empty() {
            Ok(ModelReply { text: "done".into(), ..Default::default() })
        } else {
            Ok(g.remove(0))
        }
    }
}

#[test]
fn tool_replay_safety_defaults_and_one_way_fail_closed() {
    let read_tool = Func::tool(json!({"name": "r", "parameters": {}}), |_| async {
        Ok(Output::text("ok"))
    })
    .with_door(DoorClass::Read);
    assert_eq!(read_tool.replay_safety(), ToolReplaySafety::Safe);

    let two_way_default = Func::tool(json!({"name": "w2", "parameters": {}}), |_| async {
        Ok(Output::text("ok"))
    })
    .with_door(DoorClass::TwoWay);
    assert_eq!(two_way_default.replay_safety(), ToolReplaySafety::Unsafe);

    let two_way_safe = Func::tool(json!({"name": "w2_idemp", "parameters": {}}), |_| async {
        Ok(Output::text("ok"))
    })
    .with_door(DoorClass::TwoWay)
    .with_replay_safety(ToolReplaySafety::Safe);
    assert_eq!(two_way_safe.replay_safety(), ToolReplaySafety::Safe);

    // INV-MP-07: OneWay MUST ALWAYS resolve to Unsafe regardless of builder call order!
    let one_way_after = Func::tool(json!({"name": "w1a", "parameters": {}}), |_| async {
        Ok(Output::text("ok"))
    })
    .with_door(DoorClass::OneWay)
    .with_replay_safety(ToolReplaySafety::Safe);
    assert_eq!(one_way_after.replay_safety(), ToolReplaySafety::Unsafe);

    let one_way_before = Func::tool(json!({"name": "w1b", "parameters": {}}), |_| async {
        Ok(Output::text("ok"))
    })
    .with_replay_safety(ToolReplaySafety::Safe)
    .with_door(DoorClass::OneWay);
    assert_eq!(one_way_before.replay_safety(), ToolReplaySafety::Unsafe);
    assert!(ToolReplaySafety::Safe.validate_for_door(DoorClass::OneWay).is_err());

    // Verify FIPS 180-4 SHA-256 test vectors + canonical JSON key-order invariance.
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        canonical_json_sha256(&json!({"b": 2, "a": 1})),
        canonical_json_sha256(&json!({"a": 1, "b": 2}))
    );
}

#[tokio::test]
async fn step_tools_commits_intent_and_outcome_end_to_end() {
    let journal = Arc::new(InMemoryTurnJournal::new("boot-1"));
    let session = Arc::new(DurableTurnSession::start(journal.clone(), "turn-e2e-1").await.unwrap());

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);

    let mut ctx = Context::new();
    Turn::default().register(&mut ctx);
    ctx.set_model(Arc::new(ScriptedModel::new(vec![
        ModelReply {
            calls: vec![ToolCall {
                id: "tc-1".into(),
                name: "mutate_item".into(),
                args: json!({"id": 7}),
                signature: None,
            }],
            ..Default::default()
        },
        ModelReply { text: "finished".into(), ..Default::default() },
    ])));
    ctx.tool(
        Func::tool(
            json!({"name": "mutate_item", "parameters": {"type": "object"}}),
            move |_i: Input| {
                let c = Arc::clone(&calls_ref);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(Output::text("mutated"))
                }
            },
        )
        .with_door(DoorClass::TwoWay),
    );
    ctx.extensions.insert(DurableTurnSlot(Arc::clone(&session)));

    let out = run_single_turn_prompt(&mut ctx, "run it").await.unwrap();
    assert_eq!(out, "finished");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let cp = journal.load_checkpoint("turn-e2e-1").await.unwrap().expect("checkpoint saved");
    assert_eq!(cp.phase, TurnPhase::Done);
    assert!(cp.clean_shutdown);
    assert_eq!(cp.completed_tools.len(), 1);
    assert_eq!(cp.completed_tools[0].tool_call_id, "tc-1");
    assert_eq!(cp.completed_tools[0].output, Ok("mutated".to_string()));
}

#[tokio::test]
async fn crash_during_unsafe_tool_never_doubles_and_dual_check_blocks_downgrade() {
    let journal = InMemoryTurnJournal::new("boot-crash-1");
    let turn_id = "turn-crash-1";

    // Simulate boot-crash-1 acquiring lease, committing tool_intent (unsafe TwoWay), then crashing.
    let session = Arc::new(DurableTurnSession::start(Arc::new(journal.clone()), turn_id).await.unwrap());
    let side_effects = Arc::new(AtomicUsize::new(0));
    side_effects.fetch_add(1, Ordering::SeqCst); // tool started externally before SIGKILL

    let intent = ActiveToolIntent {
        tool_call_id: "tc-unsafe-1".into(),
        tool_name: "send_webhook".into(),
        args: json!({"target": "prod"}),
        args_sha256: canonical_json_sha256(&json!({"target": "prod"})),
        recorded_door: DoorClass::TwoWay,
        recorded_replay: ToolReplaySafety::Unsafe,
        client_op_id: None,
        fencing_token: 1,
    };
    let _guard = session
        .begin_tool_intents(1, vec![intent], CancellationToken::new())
        .await
        .unwrap();
    drop(_guard);
    drop(session); // SIGKILL: no clean_park, lease left to expire

    // Advance past lease TTL so boot-crash-2 steals the expired lease.
    journal.advance_clock_ms(60_000);
    let journal_2 = journal.with_boot_id("boot-crash-2");
    let mut registry = BTreeMap::new();
    registry.insert("send_webhook".to_string(), (DoorClass::TwoWay, ToolReplaySafety::Unsafe));
    registry.insert("read_note".to_string(), (DoorClass::Read, ToolReplaySafety::Safe));

    let dec = reconstruct_and_resume(&journal_2, turn_id, &registry, RecoveryPollConfig::default())
        .await
        .unwrap();
    match dec {
        RecoveryDecision::Resume { lease, checkpoint, replay_tools, synthesized_results } => {
            assert_eq!(lease.fencing_token, 2);
            assert_eq!(checkpoint.crash_restarts, 1);
            assert!(replay_tools.is_empty(), "unsafe tool must NOT replay");
            assert_eq!(synthesized_results.len(), 1);
            let err = synthesized_results[0].output.as_ref().unwrap_err();
            assert!(err.contains(E_EXECUTION_UNKNOWN), "got: {err}");
        }
        other => panic!("unexpected recovery decision: {other:?}"),
    }
    assert_eq!(side_effects.load(Ordering::SeqCst), 1);

    // Dual check: recorded_replay=Safe, current_replay=Unsafe (downgraded) -> blocks replay!
    let turn_down = "turn-downgrade-1";
    let s2 = Arc::new(DurableTurnSession::start(Arc::new(journal.clone()), turn_down).await.unwrap());
    let safe_intent = ActiveToolIntent {
        tool_call_id: "tc-down-1".into(),
        tool_name: "read_note".into(),
        args: json!({"id": "n1"}),
        args_sha256: canonical_json_sha256(&json!({"id": "n1"})),
        recorded_door: DoorClass::TwoWay,
        recorded_replay: ToolReplaySafety::Safe,
        client_op_id: None,
        fencing_token: 1,
    };
    let g2 = s2.begin_tool_intents(1, vec![safe_intent], CancellationToken::new()).await.unwrap();
    g2.stop();
    drop(s2);

    journal.advance_clock_ms(60_000);
    let mut downgraded_reg = BTreeMap::new();
    downgraded_reg.insert("read_note".to_string(), (DoorClass::TwoWay, ToolReplaySafety::Unsafe));
    let dec2 =
        reconstruct_and_resume(&journal.with_boot_id("boot-3"), turn_down, &downgraded_reg, RecoveryPollConfig::default())
            .await
            .unwrap();
    match dec2 {
        RecoveryDecision::Resume { replay_tools, synthesized_results, .. } => {
            assert!(replay_tools.is_empty());
            assert!(synthesized_results[0]
                .output
                .as_ref()
                .unwrap_err()
                .contains(E_EXECUTION_UNKNOWN));
        }
        other => panic!("expected Resume with E_EXECUTION_UNKNOWN, got {other:?}"),
    }

    // Safe tool (recorded=Safe && current=Safe) DOES replay cleanly!
    let turn_safe = "turn-safe-replay-1";
    let s3 = Arc::new(DurableTurnSession::start(Arc::new(journal.clone()), turn_safe).await.unwrap());
    let safe_read = ActiveToolIntent {
        tool_call_id: "tc-read-1".into(),
        tool_name: "read_note".into(),
        args: json!({"id": "n2"}),
        args_sha256: canonical_json_sha256(&json!({"id": "n2"})),
        recorded_door: DoorClass::Read,
        recorded_replay: ToolReplaySafety::Safe,
        client_op_id: None,
        fencing_token: 1,
    };
    let g3 = s3.begin_tool_intents(1, vec![safe_read], CancellationToken::new()).await.unwrap();
    g3.stop();
    drop(s3);

    journal.advance_clock_ms(60_000);
    let dec3 = reconstruct_and_resume(&journal.with_boot_id("boot-4"), turn_safe, &registry, RecoveryPollConfig::default())
        .await
        .unwrap();
    match dec3 {
        RecoveryDecision::Resume { replay_tools, synthesized_results, .. } => {
            assert_eq!(replay_tools.len(), 1);
            assert_eq!(replay_tools[0].id, "tc-read-1");
            assert!(synthesized_results.is_empty());
        }
        other => panic!("expected replay_tools=[tc-read-1], got {other:?}"),
    }
}

#[tokio::test]
async fn op_dedupe_committed_pending_rejected_and_unknown_recovery() {
    let journal = InMemoryTurnJournal::new("boot-op-1");
    let mut reg = BTreeMap::new();
    reg.insert("safe_two_way".into(), (DoorClass::TwoWay, ToolReplaySafety::Safe));

    for (suffix, probe, expect_ok, expect_substr) in [
        ("committed", OpDedupeProbe::Committed { outcome: json!("cached-ok") }, true, "cached-ok"),
        (
            "rejected",
            OpDedupeProbe::Rejected { error: "bad-input".into(), outcome: None },
            false,
            "bad-input",
        ),
        ("pending", OpDedupeProbe::Pending, false, E_EXECUTION_UNKNOWN),
        ("unknown", OpDedupeProbe::Unknown, false, E_EXECUTION_UNKNOWN),
    ] {
        let turn_id = format!("turn-op-{suffix}");
        let op_id = format!("op-{suffix}");
        journal.set_op_probe(&op_id, probe);

        let s = Arc::new(DurableTurnSession::start(Arc::new(journal.clone()), &turn_id).await.unwrap());
        let intent = ActiveToolIntent {
            tool_call_id: format!("tc-{suffix}"),
            tool_name: "safe_two_way".into(),
            args: json!({"client_op_id": op_id}),
            args_sha256: "abc".into(),
            recorded_door: DoorClass::TwoWay,
            recorded_replay: ToolReplaySafety::Safe,
            client_op_id: Some(op_id),
            fencing_token: 1,
        };
        let g = s.begin_tool_intents(1, vec![intent], CancellationToken::new()).await.unwrap();
        g.stop();
        drop(s);

        journal.advance_clock_ms(60_000);
        let poll = RecoveryPollConfig { pending_attempts: 1, pending_interval: Duration::from_millis(1) };
        let dec = reconstruct_and_resume(&journal.with_boot_id("boot-op-2"), &turn_id, &reg, poll)
            .await
            .unwrap();
        match dec {
            RecoveryDecision::Resume { replay_tools, synthesized_results, .. } => {
                assert!(replay_tools.is_empty(), "op_dedupe {suffix} must not re-run");
                assert_eq!(synthesized_results.len(), 1);
                if expect_ok {
                    assert_eq!(synthesized_results[0].output.as_deref(), Ok(expect_substr));
                } else {
                    let err = synthesized_results[0].output.as_ref().unwrap_err();
                    assert!(err.contains(expect_substr), "{suffix}: {err}");
                }
            }
            other => panic!("unexpected {suffix}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn clean_hibernate_does_not_trip_crash_limit_and_4_crashes_stall() {
    let journal = InMemoryTurnJournal::new("boot-hib-0");
    let reg = BTreeMap::new();

    // 10 clean park/resume cycles -> crash_restarts remains 0 and turn completes cleanly.
    let clean_turn = "turn-clean-hib-10";
    let session = DurableTurnSession::start(Arc::new(journal.clone()), clean_turn).await.unwrap();
    for cycle in 1..=10u64 {
        let sig_key = format!("sig-cycle-{cycle}");
        let res = session
            .park_turn(cycle, "waiting", std::slice::from_ref(&sig_key), None)
            .await
            .unwrap();
        assert!(matches!(res, ParkReleaseOutcome::ParkedReleased));
        journal
            .emit_signal(
                clean_turn,
                &sig_key,
                TurnSignalKind::ToolAccessResolved,
                json!({"cycle": cycle}),
                Some(cycle),
                None,
            )
            .await
            .unwrap();
        let next_boot = journal.with_boot_id(format!("boot-hib-{cycle}"));
        let dec = reconstruct_and_resume(&next_boot, clean_turn, &reg, RecoveryPollConfig::default())
            .await
            .unwrap();
        match dec {
            RecoveryDecision::ResumedFromPark { lease, checkpoint, .. } => {
                assert_eq!(checkpoint.crash_restarts, 0);
                // Re-bind session to the newly acquired lease for next park cycle.
                let s_next = DurableTurnSession::from_acquired(
                    Arc::new(next_boot),
                    lease,
                    checkpoint,
                );
                if cycle == 10 {
                    s_next.finish_terminal(cycle, TurnPhase::Done, None).await.unwrap();
                } else {
                    let next_key = format!("sig-cycle-{}", cycle + 1);
                    // Verify next cycle works with updated session below by overwriting:
                    let _ = s_next
                        .park_turn(cycle, "next", &[next_key], None)
                        .await
                        .unwrap();
                    break;
                }
            }
            other => panic!("expected ResumedFromPark at cycle {cycle}, got {other:?}"),
        }
    }

    // Separate full 10-cycle loop driving session rebinding cleanly to completion:
    let clean_turn_2 = "turn-clean-hib-full-10";
    let mut cur_boot = journal.with_boot_id("boot-full-0");
    let mut s = DurableTurnSession::start(Arc::new(cur_boot.clone()), clean_turn_2).await.unwrap();
    for cycle in 1..=10u64 {
        let key = format!("k-{cycle}");
        assert!(matches!(
            s.park_turn(cycle, "wait", std::slice::from_ref(&key), None).await.unwrap(),
            ParkReleaseOutcome::ParkedReleased
        ));
        cur_boot
            .emit_signal(clean_turn_2, &key, TurnSignalKind::ApprovalResolved, json!({"ok": true}), None, None)
            .await
            .unwrap();
        cur_boot = journal.with_boot_id(format!("boot-full-{cycle}"));
        match reconstruct_and_resume(&cur_boot, clean_turn_2, &reg, RecoveryPollConfig::default())
            .await
            .unwrap()
        {
            RecoveryDecision::ResumedFromPark { lease, checkpoint, .. } => {
                assert_eq!(checkpoint.crash_restarts, 0);
                s = DurableTurnSession::from_acquired(Arc::new(cur_boot.clone()), lease, checkpoint);
            }
            other => panic!("expected ResumedFromPark, got {other:?}"),
        }
    }
    s.finish_terminal(10, TurnPhase::Done, None).await.unwrap();
    let final_cp = cur_boot.load_checkpoint(clean_turn_2).await.unwrap().unwrap();
    assert_eq!(final_cp.phase, TurnPhase::Done);
    assert_eq!(final_cp.crash_restarts, 0);

    // 4 consecutive SIGKILL crashes trip MAX_TURN_CRASH_RESTARTS=3 and emit attention:stalled.
    let crash_turn = "turn-4-crashes";
    let s_crash = DurableTurnSession::start(Arc::new(journal.with_boot_id("c0")), crash_turn).await.unwrap();
    s_crash.commit_model_calling(1, None).await.unwrap();
    drop(s_crash);

    for crash_num in 1..=4u32 {
        journal.advance_clock_ms(60_000);
        let dec = reconstruct_and_resume(
            &journal.with_boot_id(format!("c{crash_num}")),
            crash_turn,
            &reg,
            RecoveryPollConfig::default(),
        )
        .await
        .unwrap();
        if crash_num <= 3 {
            match dec {
                RecoveryDecision::Resume { checkpoint, .. } => {
                    assert_eq!(checkpoint.crash_restarts, crash_num);
                }
                other => panic!("expected Resume on crash {crash_num}, got {other:?}"),
            }
        } else {
            match dec {
                RecoveryDecision::Stalled { checkpoint, inbox_node_id } => {
                    assert_eq!(checkpoint.phase, TurnPhase::Failed);
                    assert_eq!(checkpoint.crash_restarts, 4);
                    assert!(inbox_node_id.is_some());
                    assert_eq!(journal.stalled_inboxes().len(), 1);
                }
                other => panic!("expected Stalled on crash 4, got {other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn stale_fencing_token_cannot_commit_phase_after_lease_steal() {
    let journal = InMemoryTurnJournal::new("boot-a");
    let s_a = DurableTurnSession::start(Arc::new(journal.clone()), "turn-fence-1").await.unwrap();
    journal.advance_clock_ms(60_000);
    let _s_b = DurableTurnSession::start(Arc::new(journal.with_boot_id("boot-b")), "turn-fence-1")
        .await
        .unwrap();
    let err = s_a.commit_model_calling(2, None).await.unwrap_err();
    assert!(matches!(err, TurnLeaseError::LeaseLost(_)), "got {err:?}");
}

#[tokio::test]
async fn lease_loss_mid_tool_cancels_tool_cancellation_token_promptly() {
    let journal = InMemoryTurnJournal::new("boot-live");
    let lease = match journal.acquire_or_steal_lease("turn-mid-loss", Some(5_000)).await.unwrap() {
        AcquireTurnOutcome::Fresh { lease } => lease,
        other => panic!("expected Fresh lease, got {other:?}"),
    };
    let s = Arc::new(DurableTurnSession::from_acquired(
        Arc::new(journal.clone()),
        lease.clone(),
        TurnCheckpointState::started("turn-mid-loss", lease.fencing_token),
    ));
    let stop = CancellationToken::new();
    let intent = ActiveToolIntent {
        tool_call_id: "tc-slow".into(),
        tool_name: "slow_tool".into(),
        args: json!({}),
        args_sha256: canonical_json_sha256(&json!({})),
        recorded_door: DoorClass::Read,
        recorded_replay: ToolReplaySafety::Safe,
        client_op_id: None,
        fencing_token: 1,
    };
    let guard = s.begin_tool_intents(1, vec![intent], stop.clone()).await.unwrap();

    // Advance clock past TTL (5s) and let boot-thief steal the lease while tool is running!
    journal.advance_clock_ms(10_000);
    let _thief = DurableTurnSession::start(Arc::new(journal.with_boot_id("boot-thief")), "turn-mid-loss")
        .await
        .unwrap();

    let started = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(3), stop.cancelled())
        .await
        .expect("lease renewal guard must cancel tool execution token promptly on lease loss");
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(guard.was_lease_lost());
    guard.stop();
}

#[tokio::test]
async fn in_memory_maintenance_drain_parks_and_rehydrates_cleanly() {
    let journal = InMemoryTurnJournal::new("boot-u4-1");
    let turn_id = "turn-inmem-u4";
    let session = DurableTurnSession::start(Arc::new(journal.clone()), turn_id).await.unwrap();
    session.commit_model_calling(2, Some("req-2".into())).await.unwrap();

    // Emit a pending turn_signal before drain: maintenance park must still park cleanly and leave
    // the signal unconsumed until startup rehydration.
    let sig = journal
        .emit_signal(
            turn_id,
            "sig-u4",
            TurnSignalKind::InputResponded,
            json!({"ok": true}),
            Some(10),
            None,
        )
        .await
        .unwrap();

    let cancel = CancellationToken::new();
    let outcome = session
        .drain_for_maintenance(Some(2), &cancel, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(cancel.is_cancelled());
    match outcome {
        MaintenanceDrainOutcome::Parked { checkpoint, .. } => {
            assert_eq!(checkpoint.phase, TurnPhase::Parked);
            assert_eq!(checkpoint.park_reason.as_deref(), Some(PARK_REASON_SELF_UPDATE_DRAIN));
            assert!(checkpoint.clean_shutdown);
            assert_eq!(checkpoint.crash_restarts, 0);
        }
        other => panic!("expected Parked, got {other:?}"),
    }
    assert_eq!(journal.list_maintenance_parked_turn_ids(), vec![turn_id.to_string()]);

    let reg = BTreeMap::new();
    match reconstruct_and_resume(
        &journal.with_boot_id("boot-u4-2"),
        turn_id,
        &reg,
        RecoveryPollConfig::default(),
    )
    .await
    .unwrap()
    {
        RecoveryDecision::Resume { checkpoint, replay_tools, synthesized_results, .. } => {
            assert_eq!(checkpoint.phase, TurnPhase::Resuming);
            assert_eq!(checkpoint.step, 2);
            assert_eq!(checkpoint.crash_restarts, 0);
            assert_eq!(checkpoint.park_reason, None);
            assert_eq!(checkpoint.wake_signal_id.as_deref(), Some(sig.id.as_str()));
            assert!(replay_tools.is_empty());
            assert!(synthesized_results.is_empty());
        }
        other => panic!("expected Resume, got {other:?}"),
    }
}
