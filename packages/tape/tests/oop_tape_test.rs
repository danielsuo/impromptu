//! Integration tests for non-native `impromptu-tape` (`packages/tape/plugin.toml`) via `ExecPlugins`.

use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt};
use crate::common::*;
use impromptu_core::plugin::{plugin_spec_from_manifest_toml, Capability};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_tape::trace_db::{traces_db_path_for_store, TraceDb};
use impromptu_tape::{read_tape_log, reconstruct_branch_from_path, replay};
use std::collections::BTreeMap;

#[tokio::test] // allow_core_test
async fn oop_tape_records_jsonl_traces_db_and_restores_branch_on_turn_start() {
    let tmp = td();
    let store_path = tmp.path().join("store.db");
    let tape1 = tmp.path().join("trajectories/2026-12-03/oop-1.jsonl");
    let mut spec = plugin_spec_from_manifest_toml(
        "tape",
        include_str!("../plugin.toml"),
        tmp.path().to_path_buf(),
        &Default::default(),
    )
    .unwrap();
    spec.allow_in_subagent = true;
    spec.allowed.0.extend([
        Capability::EventsBlocking,
        Capability::EventsAsync,
        Capability::EventsObserve,
    ]);

    let mut env = BTreeMap::new();
    env.insert("IMP_STATE_DIR".into(), tmp.path().display().to_string());
    env.insert("IMP_TAPE_PATH".into(), tape1.display().to_string());
    env.insert("IMP_TAPE_MODE".into(), "create".into());
    env.insert("IMP_STORE_PATH".into(), store_path.display().to_string());
    env.insert("IMP_PRINCIPAL".into(), "oop-w1".into());

    let reply = ModelReply {
        thought: "thinking-oop".into(),
        text: "first oop reply".into(),
        ..Default::default()
    };
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![Ok(reply)])));
    impromptu_turn::Turn::default().register(&mut ctx);
    ctx.set_system_prompt("oop sys");
    let mut oop = ExecPlugins::from_specs(vec![spec.clone()]).with_extra_env(env);
    oop.prepare().await.unwrap();
    oop.register(&mut ctx);
    send_exts(ctx, &["hello oop"], false).run().await.unwrap();

    let log1 = read_tape_log(&tape1).unwrap();
    assert!(log1.nodes.iter().any(|n| n.record.kind == "turn.done"));
    let tdb = TraceDb::open(traces_db_path_for_store(&store_path)).unwrap();
    let entries = tdb.since("oop-w1", 0, 50).unwrap();
    assert!(entries.iter().any(|e| e.kind == "turn.done"));

    let mut rctx = Context::default();
    impromptu_turn::Turn::default().register(&mut rctx);
    let rep = replay(&mut rctx, &tape1, None).await.unwrap();
    assert!(rep.mismatches.is_empty(), "mismatches: {:?}", rep.mismatches);

    // Fork a child tape from `tape1` turn-1 and verify `turn.start` emits `StatePatch { replace_messages }`.
    let turn1_id = log1
        .nodes
        .iter()
        .find(|n| n.record.kind == "turn.done")
        .and_then(|n| n.id.clone())
        .expect("turn-1 node id");
    let tape2 = tmp.path().join("trajectories/2026-12-03/oop-2.jsonl");
    let mut env2 = BTreeMap::new();
    env2.insert("IMP_STATE_DIR".into(), tmp.path().display().to_string());
    env2.insert("IMP_TAPE_PATH".into(), tape2.display().to_string());
    env2.insert("IMP_TAPE_MODE".into(), "create".into());
    env2.insert("IMP_TAPE_PARENT_TAPE".into(), tape1.display().to_string());
    env2.insert("IMP_TAPE_PARENT_NODE".into(), turn1_id);
    env2.insert("IMP_TAPE_RESTORE_ON_TURN_START".into(), "1".into());

    let (mut fctx, backend2) = ctx_m(vec![ok_text("forked reply")]);
    fctx.set_system_prompt("oop sys");
    let mut oop2 = ExecPlugins::from_specs(vec![spec]).with_extra_env(env2);
    oop2.prepare().await.unwrap();
    oop2.register(&mut fctx);
    send_exts(fctx, &["follow up"], false).run().await.unwrap();

    let reqs = backend2.reqs();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].iter().any(|m| m.content.contains("hello oop")));
    assert!(reqs[0].iter().any(|m| m.content.contains("first oop reply")));
    assert!(reqs[0].iter().any(|m| m.content.contains("follow up")));

    let br = reconstruct_branch_from_path(&tape2, None).unwrap();
    assert!(br.state.messages.iter().any(|m| m.content.contains("hello oop")));
    assert!(br.state.messages.iter().any(|m| m.content.contains("follow up")));
}

#[tokio::test] // allow_core_test
async fn oop_tape_flushes_turn2_chunks_on_250ms_timer_and_skips_restore_when_messages_non_empty() {
    use impromptu_core::plugin::{
        EventParams,
        HelloParams,
        HelloReply,
        ShutdownParams,
        CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE,
        METHOD_EVENT_OBSERVE,
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_turn::plugin::EventHandleResult;
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_turn::{Message, TurnState as State};
    use impromptu_tape::stdio_plugin::{run_plugin_io, TapeEnvConfig};
    use impromptu_tape::Tape;
    use tokio::io::BufReader;

    let tmp = td();
    let store_path = tmp.path().join("store.db");
    let seed_tape = tmp.path().join("seed.jsonl");
    let mut sctx = ctx_m(vec![ok_text("seed reply")]).0;
    Tape::new(&seed_tape).attach(&mut sctx);
    send_exts(sctx, &["seed prompt"], false).run().await.unwrap();

    let live_tape = tmp.path().join("live.jsonl");
    let cfg = TapeEnvConfig {
        tape_path: Some(live_tape.clone()),
        append: false,
        parent_tape: Some(seed_tape),
        parent_node_id: None,
        restore_on_turn_start: true,
        store_path: Some(store_path.clone()),
        principal: Some("w-multi".into()),
        state_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };

    let (client_in, plugin_in) = tokio::io::duplex(64 * 1024);
    let (plugin_out, client_out) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(async move { run_plugin_io(plugin_in, plugin_out, cfg).await });
    let peer = RpcPeer::spawn(BufReader::new(client_out), client_in, RpcRegistry::new());

    // Handshake: plugin/hello -> HelloReply
    let reg: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "w-multi".into(),
                runtime_id: 1,
                granted: Vec::new(),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(reg.name.as_deref(), Some("tape"));

    // Turn 1: non-empty `state.messages` -> `turn.start` must NOT overwrite with `StatePatch`.
    let mut non_empty_state = State::default();
    std::sync::Arc::make_mut(&mut non_empty_state.messages).push(Message::user("already-populated"));
    let r1: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({}),
                state: Some(serde_json::to_value(&non_empty_state).unwrap()),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(r1.patch.is_none(), "must not overwrite non-empty state.messages");

    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.done".into(),
                turn: 1,
                payload: json!({"turn": 1, "steps": 1, "status": "completed"}),
                state: Some(serde_json::to_value(&non_empty_state).unwrap()),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    // Turn 2: empty `state.messages` -> `pending_restore_messages` was consumed on Turn 1 (`patch` is None),
    // and short `< 512`-byte `model.chunk` MUST still flush within `> 250ms` BEFORE Turn 2 `turn.done`.
    let r2: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 2,
                payload: json!({}),
                state: Some(serde_json::to_value(State::default()).unwrap()),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(r2.patch.is_none(), "pending_restore_messages must only apply on first turn");

    peer.notify(
        METHOD_EVENT_OBSERVE,
        serde_json::to_value(EventParams {
            kind: "step.start".into(),
            turn: 2,
            payload: json!({"step": 1}),
            state: None,
            ..Default::default()
        })
        .unwrap(),
    )
    .await
    .unwrap();
    peer.notify(
        METHOD_EVENT_OBSERVE,
        serde_json::to_value(EventParams {
            kind: "model.chunk".into(),
            turn: 2,
            payload: json!({"text": "turn2-live-chunk"}),
            state: None,
            ..Default::default()
        })
        .unwrap(),
    )
    .await
    .unwrap();

    let tdb = TraceDb::open(traces_db_path_for_store(&store_path)).unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut flushed = false;
    while tokio::time::Instant::now() < deadline {
        let entries = tdb.since("w-multi", 0, 50).unwrap();
        if entries
            .iter()
            .any(|e| e.turn == 2 && e.kind == "model.chunk" && e.payload["text"] == "turn2-live-chunk")
        {
            flushed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }
    assert!(flushed, "Turn 2 short model.chunk failed to flush via 250ms timer after Turn 1 turn.done");

    // Verify `tape/latest_seq`, `tape/since_seq`, and `tape/skill_usage` RPC queries over the live peer.
    let latest: impromptu_tape::rpc::TapeLatestSeqResult = peer
        .call_typed(
            impromptu_tape::rpc::METHOD_TAPE_LATEST_SEQ,
            &impromptu_tape::rpc::TapeLatestSeqParams::default(),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(latest.seq > 0);
    let since: impromptu_tape::TapeSinceSeqResult = peer
        .call_typed(
            impromptu_tape::rpc::METHOD_TAPE_SINCE_SEQ,
            &impromptu_tape::rpc::TapeSinceSeqParams {
                agent_id: Some("w-multi".into()),
                limit: 50,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(since.entries.iter().any(|e| e.kind == "model.chunk"));
    let usage: impromptu_tape::TapeSkillUsageResult = peer
        .call_typed(
            impromptu_tape::rpc::METHOD_TAPE_SKILL_USAGE,
            &impromptu_tape::rpc::TapeSkillUsageParams::default(),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(usage.usage.is_empty());

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test_done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)] // allow_core_test
async fn oop_tape_rewind_rpc_branches_next_turn_without_truncation() {
    use impromptu_core::plugin::{
        EventParams,
        HelloParams,
        HelloReply,
        ShutdownParams,
        CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE,
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_turn::plugin::EventHandleResult;
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_turn::TurnState as State;
    use impromptu_tape::stdio_plugin::{run_plugin_io, TapeEnvConfig};
    use tokio::io::BufReader;

    let tmp = td();
    let tape = tmp.path().join("undo-rpc.jsonl");
    let cfg = TapeEnvConfig {
        state_dir: Some(tmp.path().to_path_buf()),
        tape_path: Some(tape.clone()),
        append: false,
        ..Default::default()
    };
    let (client_in, plugin_in) = tokio::io::duplex(64 * 1024);
    let (plugin_out, client_out) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(async move { run_plugin_io(plugin_in, plugin_out, cfg).await });
    let peer = RpcPeer::spawn(BufReader::new(client_out), client_in, RpcRegistry::new());

    let _reg: HelloReply = tokio::time::timeout(
        Duration::from_secs(2),
        peer.call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "w-undo".into(),
                runtime_id: 1,
                granted: Vec::new(),
                ..Default::default()
            },
            None,
            None,
        ),
    )
    .await
    .expect("hello timeout")
    .unwrap();

    let mut st1 = State::default();
    let _: EventHandleResult = tokio::time::timeout(
        Duration::from_secs(2),
        peer.call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({"runtime_id": 1}),
                state: Some(serde_json::to_value(&st1).unwrap()),
                ..Default::default()
            },
            None,
            None,
        ),
    )
    .await
    .expect("app.start timeout")
    .unwrap();

    // Turn 1 & Turn 2 (mirroring exact trace.event -> trace.model -> turn.done emitted by Context::run)
    for (t, prompt, reply) in [(1u64, "prompt-1", "reply-1"), (2u64, "prompt-2", "reply-2")] {
        let msgs = std::sync::Arc::make_mut(&mut st1.messages);
        msgs.push(Message::user(prompt));
        st1.turns = t - 1;
        let _: EventHandleResult = tokio::time::timeout(
            Duration::from_secs(2),
            peer.call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "turn.start".into(),
                    turn: t,
                    payload: json!({}),
                    state: Some(serde_json::to_value(&st1).unwrap()),
                    ..Default::default()
                },
                None,
                None,
            ),
        )
        .await
        .expect("turn.start timeout")
        .unwrap();
        let ev_out = Event::new("external", json!({"source": "cli", "text": prompt}));
        for (tk, ti, to) in [
            ("trace.event", Value::Null, serde_json::to_value(&ev_out).unwrap()),
            ("trace.config", json!({"turn": t}), json!({"prompt": "", "tools": []})),
            (
                "trace.model",
                json!({"step": 1, "turn": t}),
                serde_json::to_value(Ok::<ModelReply, String>(ModelReply {
                    text: reply.into(),
                    ..Default::default()
                }))
                .unwrap(),
            ),
        ] {
            let _: EventHandleResult = peer
                .call_typed(
                    METHOD_EVENT_HANDLE,
                    &EventParams {
                        kind: tk.into(),
                        turn: t,
                        payload: json!({ "input": ti, "output": to, "ms": 0 }),
                        state: None,
                        ..Default::default()
                    },
                    None,
                    None,
                )
                .await
                .unwrap();
        }
        std::sync::Arc::make_mut(&mut st1.messages).push(Message {
            role: "model".into(),
            content: reply.into(),
            ..Default::default()
        });
        st1.turns = t;
        let _: EventHandleResult = tokio::time::timeout(
            Duration::from_secs(2),
            peer.call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "turn.done".into(),
                    turn: t,
                    payload: json!({"turn": t, "steps": 1, "status": "completed"}),
                    state: Some(serde_json::to_value(&st1).unwrap()),
                    ..Default::default()
                },
                None,
                None,
            ),
        )
        .await
        .expect("turn.done timeout")
        .unwrap();
    }

    let bytes_before = std::fs::read_to_string(&tape).unwrap().len();
    let rew: impromptu_tape::TapeRewindResult = tokio::time::timeout(
        Duration::from_secs(2),
        peer.call_typed(
            "tape/rewind",
            &impromptu_tape::TapeRewindParams { steps: Some(1), ..Default::default() },
            None,
            None,
        ),
    )
    .await
    .expect("tape/rewind timeout")
    .unwrap();
    assert_eq!(rew.rewound_turns, 1);
    assert_eq!(rew.turns, 1);
    assert_eq!(rew.messages.len(), 2);
    assert_eq!(rew.messages[1].content, "reply-1");
    let rew_target = rew.target_node_id.clone().expect("turn-1 node id");

    // Verify file remained strictly append-only (not truncated) and next turn branches from rew_target.
    assert_eq!(std::fs::read_to_string(&tape).unwrap().len(), bytes_before);
    let mut st_branch = rew.state;
    std::sync::Arc::make_mut(&mut st_branch.messages).push(Message::user("prompt-branch"));
    let _: EventHandleResult = tokio::time::timeout(
        Duration::from_secs(2),
        peer.call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 3,
                payload: json!({}),
                state: Some(serde_json::to_value(&st_branch).unwrap()),
                ..Default::default()
            },
            None,
            None,
        ),
    )
    .await
    .expect("branch turn.start timeout")
    .unwrap();
    let ev_b = Event::new("external", json!({"source": "cli", "text": "prompt-branch"}));
    for (tk, ti, to) in [
        ("trace.event", Value::Null, serde_json::to_value(&ev_b).unwrap()),
        ("trace.config", json!({"turn": 2}), json!({"prompt": "", "tools": []})),
        (
            "trace.model",
            json!({"step": 1, "turn": 2}),
            serde_json::to_value(Ok::<ModelReply, String>(ModelReply {
                text: "reply-branch".into(),
                ..Default::default()
            }))
            .unwrap(),
        ),
    ] {
        let _: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: tk.into(),
                    turn: 2,
                    payload: json!({ "input": ti, "output": to, "ms": 0 }),
                    state: None,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
    }
    std::sync::Arc::make_mut(&mut st_branch.messages).push(Message {
        role: "model".into(),
        content: "reply-branch".into(),
        ..Default::default()
    });
    st_branch.turns = 2;
    let _: EventHandleResult = tokio::time::timeout(
        Duration::from_secs(2),
        peer.call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.done".into(),
                turn: 3,
                payload: json!({"turn": 3, "steps": 1, "status": "completed"}),
                state: Some(serde_json::to_value(&st_branch).unwrap()),
                ..Default::default()
            },
            None,
            None,
        ),
    )
    .await
    .expect("branch turn.done timeout")
    .unwrap();

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test_done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("task shutdown timeout")
        .unwrap()
        .unwrap();

    let resumed = reconstruct_branch_from_path(&tape, None).unwrap();
    assert_eq!(resumed.state.turns, 2);
    let contents: Vec<&str> = resumed.state.messages.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(contents, vec!["prompt-1", "reply-1", "prompt-branch", "reply-branch"]);
    let log = read_tape_log(&tape).unwrap();
    let branch_start = log
        .nodes
        .iter()
        .find(|n| n.record.kind == "event" && n.parent_id.as_deref() == Some(&rew_target));
    assert!(branch_start.is_some(), "expected new branch event rooted at {rew_target}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)] // allow_core_test
async fn oop_tape_rewind_twice_past_root_rejects_forward_jump() {
    use impromptu_core::plugin::{
        EventParams,
        HelloParams,
        HelloReply,
        ShutdownParams,
        CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE,
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_turn::plugin::EventHandleResult;
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_turn::TurnState as State;
    use impromptu_tape::stdio_plugin::{run_plugin_io, TapeEnvConfig};
    use tokio::io::BufReader;

    let tmp = td();
    let tape = tmp.path().join("undo-root.jsonl");
    let cfg = TapeEnvConfig {
        state_dir: Some(tmp.path().to_path_buf()),
        tape_path: Some(tape.clone()),
        append: false,
        ..Default::default()
    };
    let (client_in, plugin_in) = tokio::io::duplex(64 * 1024);
    let (plugin_out, client_out) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(async move { run_plugin_io(plugin_in, plugin_out, cfg).await });
    let peer = RpcPeer::spawn(BufReader::new(client_out), client_in, RpcRegistry::new());

    let _reg: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "w-undo-root".into(),
                runtime_id: 1,
                granted: Vec::new(),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let mut st = State::default();
    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({"runtime_id": 1}),
                state: Some(serde_json::to_value(&st).unwrap()),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    std::sync::Arc::make_mut(&mut st.messages).push(Message::user("only-prompt"));
    let ev_out = Event::new("external", json!({"source": "cli", "text": "only-prompt"}));
    for (tk, ti, to) in [
        ("trace.event", Value::Null, serde_json::to_value(&ev_out).unwrap()),
        ("trace.config", json!({"turn": 1}), json!({"prompt": "", "tools": []})),
        (
            "trace.model",
            json!({"step": 1, "turn": 1}),
            serde_json::to_value(Ok::<ModelReply, String>(ModelReply {
                text: "only-reply".into(),
                ..Default::default()
            }))
            .unwrap(),
        ),
    ] {
        let _: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: tk.into(),
                    turn: 1,
                    payload: json!({ "input": ti, "output": to, "ms": 0 }),
                    state: None,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
    }
    st.turns = 1;
    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.done".into(),
                turn: 1,
                payload: json!({"turn": 1, "steps": 1, "status": "completed"}),
                state: Some(serde_json::to_value(&st).unwrap()),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    // First rewind: turn 1 -> turn 0 (target_node_id = None, active recorder head = None).
    let rew1: impromptu_tape::TapeRewindResult = peer
        .call_typed(
            "tape/rewind",
            &impromptu_tape::TapeRewindParams { steps: Some(1), ..Default::default() },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(rew1.turns, 0);
    assert_eq!(rew1.target_node_id, None);
    assert!(rew1.messages.is_empty());

    // Second rewind must reject with "nothing to undo" instead of jumping forward to turn 1!
    let err = peer
        .call_typed::<_, impromptu_tape::TapeRewindResult>(
            "tape/rewind",
            &impromptu_tape::TapeRewindParams { steps: Some(1), ..Default::default() },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("nothing to undo"), "unexpected error: {err:?}");

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test_done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn oop_tape_fork_branch_summary_injection_and_rpc_over_serve_io() {
    use impromptu_core::plugin::{
        EventParams,
        HelloParams,
        HelloReply,
        ShutdownParams,
        CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE,
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_turn::plugin::EventHandleResult;
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_core::{Event, Func};
    use impromptu_turn::{ModelReply, TurnState as State};
    use impromptu_tape::stdio_plugin::{
        run_plugin_io, TapeBranchSummaryParams, TapeBranchSummaryResult, TapeEnvConfig,
        METHOD_TAPE_BRANCH_SUMMARY,
    };
    use impromptu_tape::{read_tape_log, TapeRun, FORK_SUMMARY_PREFIX};
    use serde_json::{json, Value};
    use tokio::io::BufReader;

    // 1. Create parent tape with turn 1 ok + turn 2 failed tool.
    let tmp = td();
    let parent_tape = TapeRun::session(tmp.path(), "parent-oop").into_tape().unwrap().0;
    let mut c = ctx_m(vec![
        Ok(ModelReply { text: "p1-ok".into(), ..Default::default() }),
        Ok(ModelReply { calls: vec![tc("t1", "bad_tool", json!({}))], ..Default::default() }),
        Ok(ModelReply { text: "p2-gave-up".into(), ..Default::default() }),
    ])
    .0;
    c.tool(Func::tool_typed::<Value, _, _>("bad_tool", "fails", |_, _| async {
        Err("bad_tool crashed".into())
    }));
    c.source(|s, _| async move {
        s.push(Event::new("external", json!({"text": "try 1"})));
        s.push(Event::new("external", json!({"text": "try 2 fail"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    TapeRun::new(&parent_tape).run(&mut c).await.unwrap();
    let parent_log = read_tape_log(&parent_tape).unwrap();
    let turns: Vec<String> = parent_log
        .nodes
        .iter()
        .filter(|n| n.record.kind == "turn.done")
        .filter_map(|n| n.id.clone())
        .collect();
    assert_eq!(turns.len(), 2);

    // 2. Boot OOP tape plugin with branch_summary=true forking from turn 1.
    let cfg = TapeEnvConfig {
        state_dir: Some(tmp.path().to_path_buf()),
        fork: Some(turns[0].clone()),
        session: Some("child-oop".into()),
        branch_summary: true,
        ..Default::default()
    };
    let (client_in, plugin_in) = tokio::io::duplex(64 * 1024);
    let (plugin_out, client_out) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(async move { run_plugin_io(plugin_in, plugin_out, cfg).await });
    let peer = RpcPeer::spawn(BufReader::new(client_out), client_in, RpcRegistry::new());

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "w-fork".into(),
                runtime_id: 1,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.name.as_deref(), Some("tape"));

    let app_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({"runtime_id": 1}),
                state: Some(serde_json::to_value(State::default()).unwrap()),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let child_path = app_res.patch.as_ref().unwrap().plugin_state_patch["tape"]["path"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        app_res.patch.as_ref().unwrap().plugin_state_patch["tape"]["branch_summary"]["outcome"],
        json!("failed")
    );

    let turn_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({}),
                state: Some(serde_json::to_value(State::default()).unwrap()),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let restored = turn_res.patch.unwrap().replace_messages.unwrap();
    assert!(restored.iter().any(|m| m.content == "try 1"));
    assert!(restored
        .iter()
        .any(|m| m.content.starts_with(FORK_SUMMARY_PREFIX) && m.content.contains("bad_tool")));

    // 3. Query tape/branch_summary RPC directly for parent tape & clean tip.
    let rpc_abandoned: TapeBranchSummaryResult = peer
        .call_typed(
            METHOD_TAPE_BRANCH_SUMMARY,
            &TapeBranchSummaryParams {
                tape_path: Some(parent_tape.display().to_string()),
                fork_node_id: Some(turns[0].clone()),
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(rpc_abandoned.has_abandoned_branch);
    assert_eq!(rpc_abandoned.branch_summary.outcome, "failed");

    let rpc_clean: TapeBranchSummaryResult = peer
        .call_typed(
            METHOD_TAPE_BRANCH_SUMMARY,
            &TapeBranchSummaryParams {
                tape_path: Some(parent_tape.display().to_string()),
                fork_node_id: Some(turns[1].clone()),
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(!rpc_clean.has_abandoned_branch);
    assert_eq!(rpc_clean.branch_summary.outcome, "clean_fork");

    // 3b. Query tape/branch_summary with session-stem `#<node_id>` spec under state_dir=Some(...).
    let rpc_stem_hash: TapeBranchSummaryResult = peer
        .call_typed(
            METHOD_TAPE_BRANCH_SUMMARY,
            &TapeBranchSummaryParams {
                tape_path: Some(format!("parent-oop#{}", turns[0])),
                fork_node_id: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(rpc_stem_hash.has_abandoned_branch);
    assert_eq!(rpc_stem_hash.branch_summary.fork_node_id.as_deref(), Some(turns[0].as_str()));
    assert_eq!(rpc_stem_hash.branch_summary.outcome, "failed");

    // 3c. Query `latest#<node_id>` against a state_dir whose newest tape contains `turns[1]`.
    let latest_dir = td();
    let latest_tape = TapeRun::session(latest_dir.path(), "latest-sess").into_tape().unwrap().0;
    std::fs::copy(&parent_tape, &latest_tape).unwrap();
    let cfg_latest = TapeEnvConfig {
        state_dir: Some(latest_dir.path().to_path_buf()),
        disabled: true,
        ..Default::default()
    };
    let (ci3, pi3) = tokio::io::duplex(64 * 1024);
    let (po3, co3) = tokio::io::duplex(64 * 1024);
    let t3 = tokio::spawn(async move { run_plugin_io(pi3, po3, cfg_latest).await });
    let p3 = RpcPeer::spawn(BufReader::new(co3), ci3, RpcRegistry::new());
    let _: HelloReply = p3
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "w-latest".into(),
                runtime_id: 1,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let rpc_latest_hash: TapeBranchSummaryResult = p3
        .call_typed(
            METHOD_TAPE_BRANCH_SUMMARY,
            &TapeBranchSummaryParams {
                tape_path: Some(format!("latest#{}", turns[1])),
                fork_node_id: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(!rpc_latest_hash.has_abandoned_branch);
    assert_eq!(rpc_latest_hash.branch_summary.outcome, "clean_fork");
    p3.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test_done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(p3);
    t3.await.unwrap().unwrap();

    // 4. Query tape/branch_summary with `<abs_path>#<node_id>` when state_dir is None.
    let cfg_no_dir = TapeEnvConfig {
        tape_path: Some(tmp.path().join("no-dir-child.jsonl")),
        ..Default::default()
    };
    let (ci2, pi2) = tokio::io::duplex(64 * 1024);
    let (po2, co2) = tokio::io::duplex(64 * 1024);
    let t2 = tokio::spawn(async move { run_plugin_io(pi2, po2, cfg_no_dir).await });
    let p2 = RpcPeer::spawn(BufReader::new(co2), ci2, RpcRegistry::new());
    let _: HelloReply = p2
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "w-nodir".into(),
                runtime_id: 1,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let hash_ref: TapeBranchSummaryResult = p2
        .call_typed(
            METHOD_TAPE_BRANCH_SUMMARY,
            &TapeBranchSummaryParams {
                tape_path: Some(format!("{}#{}", parent_tape.display(), turns[0])),
                fork_node_id: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(hash_ref.has_abandoned_branch);
    assert_eq!(hash_ref.branch_summary.fork_node_id.as_deref(), Some(turns[0].as_str()));
    assert_eq!(hash_ref.branch_summary.outcome, "failed");
    p2.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test_done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(p2);
    t2.await.unwrap().unwrap();

    // 5. Child tape header persisted branch_summary on disk.
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test_done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    task.await.unwrap().unwrap();

    let child_log = read_tape_log(std::path::Path::new(&child_path)).unwrap();
    assert_eq!(child_log.header.branch_summary.as_ref().unwrap().outcome, "failed");
}

#[tokio::test] // allow_core_test
async fn oop_tape_fork_hello_skips_superseded_blobs_and_contended_traces_db() {
    use impromptu_core::plugin::{
        EventParams, HelloParams, HelloReply, ShutdownParams, CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_tape::stdio_plugin::{run_plugin_io, TapeEnvConfig};
    use impromptu_turn::plugin::EventHandleResult;
    use serde_json::{json, Map, Value};
    use std::io::Write as _;
    use std::time::{Duration, Instant};
    use tokio::io::BufReader;

    let tmp = td();
    let traj_dir = tmp.path().join("trajectories/2026-12-20");
    let blobs_dir = tmp.path().join("blobs");
    std::fs::create_dir_all(&traj_dir).unwrap();
    std::fs::create_dir_all(&blobs_dir).unwrap();

    // Realistic structured ~500 KB `skills.role_bindings` blob referenced by the winning delta;
    // node 1 references a superseded missing blob so eager per-node blob loading fails immediately.
    let mut bindings = Map::new();
    for i in 0..2_500 {
        bindings.insert(
            format!("skill_{i:04}"),
            json!({"roles": ["lead", "worker"], "path": format!("/skills/s_{i:04}/SKILL.md"), "desc": "x".repeat(120)}),
        );
    }
    let live_sha = "live_role_bindings_v2";
    std::fs::write(
        blobs_dir.join(format!("{live_sha}.json")),
        serde_json::to_vec(&Value::Object(bindings)).unwrap(),
    )
    .unwrap();

    let parent_tape = traj_dir.join("lead-trunk.jsonl");
    let mut f = std::io::BufWriter::new(std::fs::File::create(&parent_tape).unwrap());
    writeln!(f, "{}", json!({"header": {"session_id": "lead-trunk", "branch_id": "main"}})).unwrap();
    writeln!(
        f,
        "{}",
        json!({
            "id": "lead:r1",
            "seq": 1,
            "ts_ms": 1,
            "kind": "event",
            "input": {"mid_turn": false},
            "output": {"kind": "external", "payload": {"source": "cli", "text": "hello trunk"}},
            "duration_ms": 0,
            "plugin_state": {
                "skills.role_bindings": {"$blob": "superseded_missing_blob"},
                "stale_key": "drop_me",
                "tape": {"branch_id": "main"}
            }
        })
    )
    .unwrap();
    writeln!(
        f,
        "{}",
        json!({
            "id": "lead:r2",
            "parent_id": "lead:r1",
            "seq": 2,
            "ts_ms": 2,
            "kind": "config",
            "input": null,
            "output": {"prompt": "sys-prompt"},
            "duration_ms": 0,
            "plugin_state_delta": {
                "set": {"skills.role_bindings": {"$blob": live_sha}},
                "removed": ["stale_key"]
            }
        })
    )
    .unwrap();
    let mut prev = "lead:r2".to_string();
    let mut seq = 2u64;
    for _ in 0..800 {
        seq += 1;
        let id = format!("lead:r{seq}");
        writeln!(
            f,
            "{}",
            json!({
                "id": id,
                "parent_id": prev,
                "seq": seq,
                "ts_ms": seq,
                "kind": "callback",
                "input": {"kind": "step.start", "name": "noop"},
                "output": {"Ok": {}},
                "duration_ms": 0,
                "plugin_state_delta": {}
            })
        )
        .unwrap();
        prev = id;
    }
    seq += 1;
    let model_id = format!("lead:r{seq}");
    writeln!(
        f,
        "{}",
        json!({
            "id": model_id,
            "parent_id": prev,
            "seq": seq,
            "ts_ms": seq,
            "kind": "model",
            "input": {"messages": [{"$blob": "unused_model_input_blob"}], "tools": {"$blob": "unused_tools_blob"}},
            "output": {"Ok": {"text": "trunk reply"}},
            "duration_ms": 1,
            "plugin_state_delta": {}
        })
    )
    .unwrap();
    seq += 1;
    let tip_id = format!("lead:r{seq}");
    writeln!(
        f,
        "{}",
        json!({
            "id": tip_id,
            "parent_id": model_id,
            "seq": seq,
            "ts_ms": seq,
            "kind": "turn.done",
            "input": {"turn": 1, "steps": 1, "status": "completed"},
            "output": {"reply": "trunk reply"},
            "duration_ms": 0,
            "plugin_state_delta": {}
        })
    )
    .unwrap();
    f.flush().unwrap();
    drop(f);

    // 1. Direct reconstruction preserves final plugin_state (including blob + removed key) and
    //    messages without loading superseded plugin_state blobs or unused model input blobs.
    let br = reconstruct_branch_from_path(&parent_tape, Some(&tip_id)).unwrap();
    assert_eq!(br.state.turns, 1);
    assert_eq!(br.state.messages.len(), 3);
    assert_eq!(br.state.messages[0].role, "system");
    assert_eq!(br.state.messages[0].content, "sys-prompt");
    assert_eq!(br.state.messages[1].content, "hello trunk");
    assert_eq!(br.state.messages[2].content, "trunk reply");
    assert!(!br.state.plugin_state.contains_key("stale_key"));
    assert_eq!(
        br.state.plugin_state["skills.role_bindings"].as_object().map(Map::len),
        Some(2_500)
    );

    // 2. Hold an EXCLUSIVE write lock on traces.db during `plugin/hello` to confirm handshake
    //    neither blocks on SQLite `busy_timeout=5000` nor times out on `--fork`.
    let store_path = tmp.path().join("store.db");
    let traces_path = traces_db_path_for_store(&store_path);
    drop(TraceDb::open(&traces_path).unwrap());
    let lock_conn = rusqlite::Connection::open(&traces_path).unwrap();
    lock_conn.execute_batch("BEGIN EXCLUSIVE;").unwrap();

    let cfg = TapeEnvConfig {
        state_dir: Some(tmp.path().to_path_buf()),
        store_path: Some(store_path.clone()),
        fork: Some(format!("{}#{tip_id}", parent_tape.display())),
        session: Some("lead-f-test".into()),
        ..Default::default()
    };
    let (ci, pi) = tokio::io::duplex(64 * 1024);
    let (po, co) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(async move { run_plugin_io(pi, po, cfg).await });
    let peer = RpcPeer::spawn(BufReader::new(co), ci, RpcRegistry::new());

    let t0 = Instant::now();
    let _: HelloReply = tokio::time::timeout(
        Duration::from_secs(2),
        peer.call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "lead-f-test".into(),
                runtime_id: 1,
                ..Default::default()
            },
            None,
            None,
        ),
    )
    .await
    .expect("plugin/hello must not block on contended traces.db or quadratic fork load")
    .unwrap();
    assert!(t0.elapsed() < Duration::from_secs(2));

    // Release the lock; app.start + turn.start succeed and restore the forked messages.
    lock_conn.execute_batch("COMMIT;").unwrap();
    drop(lock_conn);

    let start_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({"runtime_id": 1}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(start_res.patch.is_some());

    let turn_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let restored = turn_res.patch.and_then(|p| p.replace_messages).expect("restored fork msgs");
    assert_eq!(restored.len(), 3);
    assert_eq!(restored[0].role, "system");
    assert_eq!(restored[1].content, "hello trunk");
    assert_eq!(restored[2].content, "trunk reply");

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test_done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    task.await.unwrap().unwrap();

    // Deferred TraceDb opened after the lock was released and recorded the fork's events.
    let entries = TraceDb::open(&traces_path).unwrap().tail("lead-f-test", 20).unwrap();
    assert!(!entries.is_empty(), "expected deferred TraceDb to record lead-f-test events");
}

#[tokio::test] // allow_core_test
async fn oop_tape_app_start_does_not_block_on_locked_traces_db_and_preserves_order() {
    use impromptu_core::plugin::{
        EventParams, HelloParams, HelloReply, ShutdownParams, CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_tape::stdio_plugin::run_plugin_io;
    use impromptu_tape::{TapeEnvConfig, TapeSinceSeqResult};
    use impromptu_turn::plugin::EventHandleResult;
    use std::time::{Duration, Instant};
    use tokio::io::BufReader;

    let tmp = td();
    let store_path = tmp.path().join("store.db");
    let traces_path = traces_db_path_for_store(&store_path);
    drop(TraceDb::open(&traces_path).unwrap());

    // Hold an EXCLUSIVE SQLite write lock across both `plugin/hello` and `app.start`
    // (TraceDb uses `busy_timeout=5000` under `retry_sqlite_busy`).
    let lock_conn = rusqlite::Connection::open(&traces_path).unwrap();
    lock_conn.execute_batch("BEGIN EXCLUSIVE;").unwrap();

    let cfg = TapeEnvConfig {
        state_dir: Some(tmp.path().to_path_buf()),
        store_path: Some(store_path.clone()),
        session: Some("lead-nonblock".into()),
        prune: true,
        ..Default::default()
    };
    let (ci, pi) = tokio::io::duplex(64 * 1024);
    let (po, co) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(async move { run_plugin_io(pi, po, cfg).await });
    let peer = RpcPeer::spawn(BufReader::new(co), ci, RpcRegistry::new());

    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "lead-nonblock".into(),
                runtime_id: 1,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let t0 = Instant::now();
    let start_res: EventHandleResult = tokio::time::timeout(
        Duration::from_secs(1),
        peer.call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({
                    "runtime_id": 1,
                    "base_tools": [{"name": "emit_event", "description": "x".repeat(4096)}],
                }),
                ..Default::default()
            },
            None,
            None,
        ),
    )
    .await
    .expect("app.start must not block on contended traces.db")
    .unwrap();
    assert!(start_res.patch.is_some());
    assert!(t0.elapsed() < Duration::from_secs(1), "app.start took {:?}", t0.elapsed());

    // Release the lock; `turn.start` and `tape/since_seq` wait on background init and observe
    // `app.start` strictly before `turn.start`.
    lock_conn.execute_batch("COMMIT;").unwrap();
    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({"user_input": "hi"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let since: TapeSinceSeqResult = peer
        .call_typed(
            impromptu_tape::rpc::METHOD_TAPE_SINCE_SEQ,
            &impromptu_tape::rpc::TapeSinceSeqParams {
                agent_id: Some("lead-nonblock".into()),
                limit: 20,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let kinds: Vec<&str> = since.entries.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, vec!["app.start", "turn.start"]);

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test_done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    task.await.unwrap().unwrap();

    // Also verify `plugin/shutdown` exits promptly if `traces.db` stays locked after `app.start`.
    lock_conn.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    let cfg2 = TapeEnvConfig {
        state_dir: Some(tmp.path().to_path_buf()),
        store_path: Some(store_path),
        session: Some("lead-shutdown-locked".into()),
        prune: true,
        ..Default::default()
    };
    let (ci2, pi2) = tokio::io::duplex(64 * 1024);
    let (po2, co2) = tokio::io::duplex(64 * 1024);
    let task2 = tokio::spawn(async move { run_plugin_io(pi2, po2, cfg2).await });
    let peer2 = RpcPeer::spawn(BufReader::new(co2), ci2, RpcRegistry::new());
    let _: HelloReply = peer2
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "lead-shutdown-locked".into(),
                runtime_id: 2,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let _: EventHandleResult = tokio::time::timeout(
        Duration::from_secs(1),
        peer2.call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({"runtime_id": 2}),
                ..Default::default()
            },
            None,
            None,
        ),
    )
    .await
    .expect("second app.start must not block on locked traces.db")
    .unwrap();
    peer2
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "abort_locked".into() }).unwrap(),
        )
        .await
        .unwrap();
    drop(peer2);
    tokio::time::timeout(Duration::from_secs(2), task2)
        .await
        .expect("shutdown must not hang on in-flight locked traces.db init")
        .unwrap()
        .unwrap();
    // Release lock so any detached `spawn_blocking` SQLite open finishes immediately.
    lock_conn.execute_batch("COMMIT;").unwrap();
    drop(lock_conn);
}

#[tokio::test] // allow_core_test
async fn oop_tape_fork_resolves_at_sign_node_ids_and_both_layouts_while_rejecting_trace_id() {
    use impromptu_core::plugin::{
        EventParams, HelloParams, HelloReply, ShutdownParams, CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_tape::stdio_plugin::run_plugin_io;
    use impromptu_tape::{TapeEnvConfig, TapeRun};
    use impromptu_turn::plugin::EventHandleResult;
    use impromptu_turn::TurnState as State;
    use tokio::io::BufReader;

    let tmp = td();
    let state_root = tmp.path().join("impromptu");
    let trace_id = "imp-2231157-1798009343965-1";
    let cases = [
        ("tapes", state_root.join("tapes/lead@s1.jsonl"), "lead@s1:turn-1"),
        (
            "trajectories",
            state_root.join("trajectories/2026-12-23/lead@s2.jsonl"),
            "lead@s2:turn-1",
        ),
    ];

    for (label, parent_tape, expected_turn1) in cases {
        let mut c = ctx_m(vec![ok_text("r1"), ok_text("r2")]).0;
        c.set_trusted(impromptu_core::pkg::runtime::TRUSTED_TRACE_ID, trace_id);
        let seen_on_disk = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_c = Arc::clone(&seen_on_disk);
        let pt_c = parent_tape.clone();
        c.func(
            Func::on("post_tape_observer", ["turn.done"], move |inp, _| {
                let (seen_c, pt_c) = (Arc::clone(&seen_c), pt_c.clone());
                async move {
                    let log = read_tape_log(&pt_c).expect("tape must be readable at i32::MAX");
                    let turn = inp.event.payload["turn"].as_u64().unwrap();
                    let id = log
                        .nodes
                        .iter()
                        .rev()
                        .find(|n| {
                            n.record.kind == "turn.done"
                                && n.record.input["turn"].as_u64() == Some(turn)
                        })
                        .and_then(|n| n.id.clone())
                        .expect("completed turn.done node must already be flushed");
                    seen_c.lock().unwrap().push(id);
                    Ok(Output::default())
                }
            })
            .with_priority(i32::MAX),
        );
        c.source(|s, _| async move {
            s.push(Event::new("external", json!({"text": "q1"})));
            s.push(Event::new("external", json!({"text": "q2"})));
            s.push(Event::new("shutdown", Value::Null));
        });
        TapeRun::new(&parent_tape).run(&mut c).await.unwrap();
        let observed = seen_on_disk.lock().unwrap().clone();
        assert_eq!(observed.len(), 2, "{label}: {observed:?}");
        assert_eq!(observed[0], expected_turn1, "{label}");

        let run_app_start = |fork_spec: String, child_sess: String| {
            let state_root = state_root.clone();
            async move {
                let cfg = TapeEnvConfig {
                    state_dir: Some(state_root),
                    fork: Some(fork_spec),
                    session: Some(child_sess),
                    ..Default::default()
                };
                let (ci, pi) = tokio::io::duplex(64 * 1024);
                let (po, co) = tokio::io::duplex(64 * 1024);
                let task = tokio::spawn(run_plugin_io(pi, po, cfg));
                let peer = RpcPeer::spawn(BufReader::new(co), ci, RpcRegistry::new());
                let _: HelloReply = peer
                    .call_typed(
                        METHOD_PLUGIN_HELLO,
                        &HelloParams {
                            rpc_version: CORE_PLUGIN_RPC_VERSION,
                            agent_id: "lead-f-1".into(),
                            runtime_id: 1,
                            ..Default::default()
                        },
                        None,
                        None,
                    )
                    .await
                    .unwrap();
                let res: Result<EventHandleResult, _> = peer
                    .call_typed(
                        METHOD_EVENT_HANDLE,
                        &EventParams {
                            kind: "app.start".into(),
                            turn: 0,
                            payload: json!({"runtime_id": 1}),
                            state: Some(serde_json::to_value(State::default()).unwrap()),
                            ..Default::default()
                        },
                        None,
                        None,
                    )
                    .await;
                let restored = if res.is_ok() {
                    let ts: EventHandleResult = peer
                        .call_typed(
                            METHOD_EVENT_HANDLE,
                            &EventParams {
                                kind: "turn.start".into(),
                                turn: 1,
                                payload: json!({}),
                                state: Some(serde_json::to_value(State::default()).unwrap()),
                                ..Default::default()
                            },
                            None,
                            None,
                        )
                        .await
                        .unwrap();
                    ts.patch.and_then(|p| p.replace_messages).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let _ = peer
                    .notify(
                        METHOD_PLUGIN_SHUTDOWN,
                        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
                    )
                    .await;
                drop(peer);
                task.await.unwrap().unwrap();
                (res, restored)
            }
        };

        // Valid `<tape_path>@<node_id>` (including `@` inside both path and node ID) succeeds.
        let (ok_res, restored) = run_app_start(
            format!("{}@{expected_turn1}", parent_tape.display()),
            format!("child-ok-{label}"),
        )
        .await;
        assert!(ok_res.is_ok(), "{label}: expected fork app.start ok, got {ok_res:?}");
        assert!(restored.iter().any(|m| m.content.contains("q1")), "{label}: {restored:?}");
        assert!(restored.iter().any(|m| m.content.contains("r1")), "{label}: {restored:?}");
        assert!(!restored.iter().any(|m| m.content.contains("q2")), "{label}: {restored:?}");

        // Passing a `trace_id` instead of a `TapeNode.id` remains strictly fail-closed.
        let (bad_res, _) = run_app_start(
            format!("{}@{trace_id}", parent_tape.display()),
            format!("child-bad-{label}"),
        )
        .await;
        let err = bad_res.expect_err("trace_id must not resolve as a TapeNode.id").to_string();
        assert!(
            err.contains(&format!("tape node id '{trace_id}' not found")),
            "{label}: unexpected error: {err}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)] // allow_core_test
async fn oop_tape_large_16mb_resume_hello_is_fast_and_preserves_continuity() {
    use impromptu_core::plugin::{
        EventParams, HelloParams, HelloReply, HostContext, ShutdownParams, CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_tape::stdio_plugin::{run_plugin_io, TapeEnvConfig};
    use impromptu_tape::TAPE_STATE_KEY;
    use impromptu_turn::plugin::EventHandleResult;
    use serde_json::{json, Map, Value};
    use std::io::Write as _;
    use std::time::{Duration, Instant};
    use tokio::io::BufReader;

    let tmp = td();
    let traj_dir = tmp.path().join("trajectories/2026-12-26");
    let blobs_dir = tmp.path().join("blobs");
    std::fs::create_dir_all(&traj_dir).unwrap();
    std::fs::create_dir_all(&blobs_dir).unwrap();

    // Heavy ~500 KB spilled callback output blob mirroring real `skills` plugin_state patches that
    // are overwritten by the terminal `plugin_state`, while preserving `model_hint` and messages.
    let mut heavy_ps = Map::new();
    for i in 0..1_000 {
        heavy_ps.insert(
            format!("entry_{i:04}"),
            json!({"roles": ["worker"], "desc": "p".repeat(180)}),
        );
    }
    let heavy_val = Value::Object(heavy_ps);
    let cb_heavy_hint_sha = "cb_heavy_hint";
    std::fs::write(
        blobs_dir.join(format!("{cb_heavy_hint_sha}.json")),
        serde_json::to_vec(&json!({
            "Ok": {
                "patch": {
                    "append_system": "extra-sys",
                    "append_messages": [{"role": "user", "content": "injected-note"}],
                    "plugin_state_patch": {
                        "skills.role_bindings": heavy_val,
                        "model_hint": {"model": "hinted-model-v1"}
                    }
                },
                "state_patch": {
                    "skills.role_bindings": heavy_val,
                    "model_hint": {"model": "hinted-model-v1"}
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let cb_heavy_noop_sha = "cb_heavy_noop";
    std::fs::write(
        blobs_dir.join(format!("{cb_heavy_noop_sha}.json")),
        serde_json::to_vec(&json!({
            "Ok": {
                "patch": {"plugin_state_patch": {"skills.role_bindings": heavy_val}},
                "state_patch": {"skills.role_bindings": heavy_val}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let cb_clear_hint_sha = "cb_clear_hint";
    std::fs::write(
        blobs_dir.join(format!("{cb_clear_hint_sha}.json")),
        serde_json::to_vec(&json!({
            "Ok": {"state_patch": {"model_hint": null, "skills.role_bindings": {"stale": true}}}
        }))
        .unwrap(),
    )
    .unwrap();
    let cb_model_done_in_sha = "cb_model_done_in";
    std::fs::write(
        blobs_dir.join(format!("{cb_model_done_in_sha}.json")),
        serde_json::to_vec(&json!({
            "name": "observer",
            "kind": "model.done",
            "payload": {"model": "stamped-from-blob", "padding": "z".repeat(4096)}
        }))
        .unwrap(),
    )
    .unwrap();
    let tool_out_text = format!("spilled-tool-result:{}", "t".repeat(3_000));
    let tool_out_sha = "tool_out_v1";
    std::fs::write(
        blobs_dir.join(format!("{tool_out_sha}.json")),
        serde_json::to_vec(&json!({
            "id": "call-1",
            "name": "read_file",
            "output": {"Ok": tool_out_text},
            "parts": []
        }))
        .unwrap(),
    )
    .unwrap();
    let final_ps_sha = "final_ps_blob";
    std::fs::write(
        blobs_dir.join(format!("{final_ps_sha}.json")),
        serde_json::to_vec(&json!({"winner": "terminal"})).unwrap(),
    )
    .unwrap();

    let tape_path = traj_dir.join("large-resume.jsonl");
    let mut f = std::io::BufWriter::with_capacity(
        256 * 1024,
        std::fs::File::create(&tape_path).unwrap(),
    );
    writeln!(f, "{}", json!({"header": {"session_id": "large-resume", "branch_id": "main"}}))
        .unwrap();

    let mut seq = 0u64;
    let mut prev: Option<String> = None;
    let mut push = |kind: &str, input: Value, output: Value, ps_key: &str, ps_val: Value| {
        seq += 1;
        let id = format!("large-resume:r{seq}");
        let mut obj = json!({
            "id": id,
            "seq": seq,
            "ts_ms": seq,
            "kind": kind,
            "input": input,
            "output": output,
            "duration_ms": 0,
        });
        if let Some(ref p) = prev {
            obj["parent_id"] = json!(p);
        }
        obj[ps_key] = ps_val;
        writeln!(f, "{obj}").unwrap();
        prev = Some(id.clone());
        id
    };

    // Turn 1: event, config, heavy callback setting model_hint + append_system + append_messages,
    // model call, spilled tool output (with missing unused tool input blob), second model, done.
    push(
        "event",
        json!({"mid_turn": false}),
        json!({"kind": "external", "payload": {"source": "cli", "text": "turn 1 prompt"}}),
        "plugin_state",
        json!({"tape": {"branch_id": "main"}, "skills.role_bindings": {"$blob": "superseded_missing"}}),
    );
    push("config", Value::Null, json!({"prompt": "base-sys"}), "plugin_state_delta", json!({}));
    push(
        "callback",
        json!({"kind": "turn.start", "name": "skills"}),
        json!({"$blob": cb_heavy_hint_sha}),
        "plugin_state_delta",
        json!({}),
    );
    // Multi-key object containing `$blob` must NOT be treated as a blob reference.
    push(
        "callback",
        json!({"$blob": "not_a_blob", "kind": "step.start"}),
        json!({"Ok": {}}),
        "plugin_state_delta",
        json!({}),
    );
    push(
        "model",
        json!({"messages": [{"role": "user", "content": "turn 1 prompt"}], "tools": []}),
        json!({"Ok": {"text": "calling tool", "calls": [{"id": "call-1", "name": "read_file", "args": {}}]}}),
        "plugin_state_delta",
        json!({}),
    );
    push(
        "tool",
        json!({"$blob": "unused_tool_input_missing"}),
        json!({"$blob": tool_out_sha}),
        "plugin_state_delta",
        json!({}),
    );
    push(
        "model",
        json!({"messages": []}),
        json!({"Ok": {"text": "turn 1 reply"}}),
        "plugin_state_delta",
        json!({}),
    );
    let t1_id = push(
        "turn.done",
        json!({"turn": 1, "steps": 2, "status": "completed"}),
        json!({"reply": "turn 1 reply"}),
        "plugin_state_delta",
        json!({}),
    );

    // Off-branch sibling node with a missing output blob must never be read when resuming at tip.
    seq += 1;
    writeln!(
        f,
        "{}",
        json!({
            "id": format!("large-resume:r{seq}"),
            "parent_id": t1_id,
            "seq": seq,
            "ts_ms": seq,
            "kind": "tool",
            "input": null,
            "output": {"$blob": "off_branch_missing_blob"},
            "duration_ms": 0,
            "plugin_state_delta": {}
        })
    )
    .unwrap();

    // Pad past 16 MiB with ~16 KiB unused callback input payloads (plus 20 repeated heavy callback
    // output blobs and 20 noop callbacks referencing missing input blobs).
    let pad = "a".repeat(16 * 1024);
    for i in 0..1_050 {
        seq += 1;
        let id = format!("large-resume:r{seq}");
        let parent = prev.as_deref().unwrap();
        if i % 50 == 0 {
            writeln!(
                f,
                "{{\"id\":\"{id}\",\"parent_id\":\"{parent}\",\"seq\":{seq},\"ts_ms\":{seq},\"kind\":\"callback\",\"input\":{{\"$blob\":\"unused_noop_cb_input_missing\"}},\"output\":{{\"$blob\":\"{cb_heavy_noop_sha}\"}},\"duration_ms\":0,\"plugin_state_delta\":{{}}}}"
            )
            .unwrap();
        } else {
            writeln!(
                f,
                "{{\"id\":\"{id}\",\"parent_id\":\"{parent}\",\"seq\":{seq},\"ts_ms\":{seq},\"kind\":\"callback\",\"input\":{{\"kind\":\"tool.done\",\"name\":\"noop\",\"payload\":{{\"result\":\"{pad}\"}}}},\"output\":{{\"Ok\":{{}}}},\"duration_ms\":0,\"plugin_state_delta\":{{}}}}"
            )
            .unwrap();
        }
        prev = Some(id);
    }

    // Turn 2: clears `model_hint`, emits unstamped model reply, then stamps it via a spilled
    // `model.done` callback input blob with noop `{"Ok": {}}` output.
    let mut push2 = |kind: &str, input: Value, output: Value, delta: Value| {
        seq += 1;
        let id = format!("large-resume:r{seq}");
        writeln!(
            f,
            "{}",
            json!({
                "id": id,
                "parent_id": prev,
                "seq": seq,
                "ts_ms": seq,
                "kind": kind,
                "input": input,
                "output": output,
                "duration_ms": 0,
                "plugin_state_delta": delta,
            })
        )
        .unwrap();
        prev = Some(id.clone());
        id
    };
    push2(
        "event",
        json!({"mid_turn": false}),
        json!({"kind": "external", "payload": {"source": "cli", "text": "turn 2 prompt"}}),
        json!({}),
    );
    push2("config", Value::Null, json!({"prompt": "base-sys"}), json!({}));
    push2(
        "callback",
        json!({"kind": "turn.start", "name": "skills"}),
        json!({"$blob": cb_clear_hint_sha}),
        json!({}),
    );
    push2(
        "model",
        json!({"messages": []}),
        json!({"Ok": {"text": "turn 2 reply"}}),
        json!({}),
    );
    push2(
        "callback",
        json!({"$blob": cb_model_done_in_sha}),
        json!({"Ok": {}}),
        json!({}),
    );
    let tip_id = push2(
        "turn.done",
        json!({"turn": 2, "steps": 1, "status": "completed"}),
        json!({"reply": "turn 2 reply"}),
        json!({"set": {"skills.role_bindings": {"$blob": final_ps_sha}}}),
    );
    let max_seq = seq;
    f.flush().unwrap();
    drop(f);

    let file_len = std::fs::metadata(&tape_path).unwrap().len();
    assert!(file_len >= 16 * 1024 * 1024, "expected >= 16 MiB tape, got {file_len} bytes");

    let cfg = TapeEnvConfig {
        state_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };
    const INPROC_DUPLEX_BUFFER_BYTES: usize = 256 * 1024;
    let (host_io, plugin_io) = tokio::io::duplex(INPROC_DUPLEX_BUFFER_BYTES);
    let (hr, hw) = tokio::io::split(host_io);
    let (pr, pw) = tokio::io::split(plugin_io);
    let task = tokio::spawn(run_plugin_io(pr, pw, cfg));
    let peer = RpcPeer::spawn(BufReader::new(hr), hw, RpcRegistry::new());
    let rpc_timeout = Some(Duration::from_millis(5_000));

    let t_hello = Instant::now();
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "worker-resume".into(),
                runtime_id: 1,
                host: HostContext {
                    state_dir: Some(tmp.path().to_path_buf()),
                    ..Default::default()
                },
                config: json!({
                    "resume": tape_path.display().to_string(),
                    "session": "worker-resume",
                    "prune": false,
                }),
                ..Default::default()
            },
            rpc_timeout,
            None,
        )
        .await
        .expect("plugin/hello must succeed without -32003 timeout");
    let hello_elapsed = t_hello.elapsed();

    let t_start = Instant::now();
    let start_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({"runtime_id": 1}),
                ..Default::default()
            },
            rpc_timeout,
            None,
        )
        .await
        .expect("app.start must succeed without -32003 timeout");
    let start_elapsed = t_start.elapsed();

    let t_turn = Instant::now();
    let turn_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 3,
                payload: json!({}),
                ..Default::default()
            },
            rpc_timeout,
            None,
        )
        .await
        .expect("turn.start must succeed without -32003 timeout");
    let turn_elapsed = t_turn.elapsed();

    eprintln!(
        "[large-resume] bytes={file_len} hello={hello_elapsed:?} app.start={start_elapsed:?} turn.start={turn_elapsed:?}"
    );
    assert!(
        hello_elapsed < Duration::from_millis(100),
        "plugin/hello must stay O(1) (<100ms) on {file_len}-byte tape, took {hello_elapsed:?}"
    );

    let meta = &start_res.patch.unwrap().plugin_state_patch[TAPE_STATE_KEY];
    assert_eq!(meta["path"], tape_path.display().to_string());
    assert_eq!(meta["session_id"], "large-resume");
    assert_eq!(meta["branch_id"], "main");
    assert_eq!(meta["parent_node_id"], tip_id);

    let restored = turn_res.patch.and_then(|p| p.replace_messages).expect("restored messages");
    assert!(restored.iter().any(|m| m.content == "injected-note"));
    assert!(restored.iter().any(|m| m.content == "turn 1 prompt"));
    assert!(restored.iter().any(|m| m.content == "turn 2 prompt"));
    assert!(restored.iter().any(|m| {
        m.results
            .iter()
            .any(|r| r.id == "call-1" && r.output.as_deref() == Ok(tool_out_text.as_str()))
    }));
    let t1_model = restored.iter().find(|m| m.content == "turn 1 reply").unwrap();
    assert_eq!(t1_model.model.as_deref(), Some("hinted-model-v1"));
    let t2_model = restored.iter().find(|m| m.content == "turn 2 reply").unwrap();
    assert_eq!(t2_model.model.as_deref(), Some("stamped-from-blob"));

    // Append a new event (large enough to spill to a blob) and turn.done; verify seq & lineage.
    let big_prompt = format!("turn 3 prompt:{}", "q".repeat(3_000));
    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "trace.event".into(),
                turn: 3,
                payload: json!({
                    "input": {"mid_turn": false},
                    "output": {"kind": "external", "payload": {"text": big_prompt}},
                }),
                ..Default::default()
            },
            rpc_timeout,
            None,
        )
        .await
        .unwrap();
    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.done".into(),
                turn: 3,
                payload: json!({"turn": 3, "steps": 1, "status": "completed", "reply": "done 3"}),
                ..Default::default()
            },
            rpc_timeout,
            None,
        )
        .await
        .unwrap();

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    task.await.unwrap().unwrap();

    // Read only the newly appended bytes past `file_len` to verify exact seq/parent_id/blob spill.
    let raw = std::fs::read(&tape_path).unwrap();
    let tail = std::str::from_utf8(&raw[file_len as usize..]).unwrap();
    let appended: Vec<Value> =
        tail.lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(appended.len(), 2);
    assert_eq!(appended[0]["seq"], 1);
    assert_eq!(appended[0]["id"], format!("large-resume:r{}", max_seq + 1));
    assert_eq!(appended[0]["parent_id"], tip_id);
    let spilled_sha = appended[0]["output"]["$blob"].as_str().expect("event output should spill");
    assert!(blobs_dir.join(format!("{spilled_sha}.json")).is_file());
    let ev_id = appended[0]["id"].as_str().unwrap();
    assert_eq!(appended[1]["seq"], 2);
    assert_eq!(appended[1]["id"], "large-resume:turn-3");
    assert_eq!(appended[1]["parent_id"], ev_id);

    let resumed = reconstruct_branch_from_path(&tape_path, None).unwrap();
    assert_eq!(resumed.node_id.as_deref(), appended[1]["id"].as_str());
    assert_eq!(resumed.state.turns, 3);
    assert_eq!(resumed.state.plugin_state["skills.role_bindings"], json!({"winner": "terminal"}));
}

#[tokio::test] // allow_core_test
async fn oop_tape_deferred_resume_corrupt_and_missing_fail_closed_without_mutation() {
    use impromptu_core::plugin::{
        EventParams, HelloParams, HelloReply, ShutdownParams, CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcErrorCode, RpcPeer, RpcRegistry};
    use impromptu_tape::stdio_plugin::{
        run_plugin_io, TapeBranchSummaryParams, TapeBranchSummaryResult, TapeEnvConfig,
        TapeRewindParams, METHOD_TAPE_BRANCH_SUMMARY, METHOD_TAPE_REWIND,
    };
    use impromptu_tape::{TapeRewindResult, TAPE_STATE_KEY};
    use impromptu_turn::plugin::EventHandleResult;
    use tokio::io::BufReader;

    let spawn_resume = |state_dir: std::path::PathBuf, resume: String| async move {
        let cfg = TapeEnvConfig {
            state_dir: Some(state_dir),
            resume: Some(resume),
            session: Some("res".into()),
            ..Default::default()
        };
        let (ci, pi) = tokio::io::duplex(64 * 1024);
        let (po, co) = tokio::io::duplex(64 * 1024);
        let task = tokio::spawn(run_plugin_io(pi, po, cfg));
        let peer = RpcPeer::spawn(BufReader::new(co), ci, RpcRegistry::new());
        let _: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    agent_id: "res".into(),
                    runtime_id: 1,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .expect("plugin/hello must stay non-blocking and succeed on valid config");
        (peer, task)
    };
    let close = |peer: RpcPeer, task: tokio::task::JoinHandle<Result<(), String>>| async move {
        let _ = peer
            .notify(
                METHOD_PLUGIN_SHUTDOWN,
                serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
            )
            .await;
        drop(peer);
        task.await.unwrap().unwrap();
    };

    let tmp = td();
    let traj_dir = tmp.path().join("trajectories/2026-12-26");
    std::fs::create_dir_all(&traj_dir).unwrap();

    // 1. Torn trailing JSONL line: fails closed on app.start, turn.start, branch_summary, rewind
    //    without truncating or overwriting a single byte; recovers once repaired on disk.
    let valid_prefix = format!(
        "{}\n{}\n{}\n{}\n",
        json!({"header": {"session_id": "torn", "branch_id": "main"}}),
        json!({"id": "torn:r1", "seq": 1, "ts_ms": 1, "kind": "event", "input": {"mid_turn": false}, "output": {"kind": "external", "payload": {"text": "kept"}}, "duration_ms": 0}),
        json!({"id": "torn:r2", "parent_id": "torn:r1", "seq": 2, "ts_ms": 2, "kind": "config", "input": null, "output": {"prompt": "sys"}, "duration_ms": 0}),
        json!({"id": "torn:r3", "parent_id": "torn:r2", "seq": 3, "ts_ms": 3, "kind": "turn.done", "input": {"turn": 1, "steps": 1, "status": "completed"}, "output": {"reply": "ok"}, "duration_ms": 0}),
    );
    let corrupt_bytes = format!("{valid_prefix}{{\"id\":\"torn:r4\",\"seq\":4,\"kind\":").into_bytes();
    let torn_path = traj_dir.join("torn.jsonl");
    std::fs::write(&torn_path, &corrupt_bytes).unwrap();

    let (peer, task) =
        spawn_resume(tmp.path().to_path_buf(), torn_path.display().to_string()).await;
    let sum_err = peer
        .call_typed::<_, TapeBranchSummaryResult>(
            METHOD_TAPE_BRANCH_SUMMARY,
            &TapeBranchSummaryParams::default(),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(sum_err.code, RpcErrorCode::InternalError.code());
    let rew_err = peer
        .call_typed::<_, TapeRewindResult>(
            METHOD_TAPE_REWIND,
            &TapeRewindParams::default(),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(rew_err.code, RpcErrorCode::InternalError.code());
    let start_err = peer
        .call_typed::<_, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({"runtime_id": 5}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(start_err.code, RpcErrorCode::InternalError.code());
    let turn_err = peer
        .call_typed::<_, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(turn_err.code, RpcErrorCode::InternalError.code());
    assert_eq!(std::fs::read(&torn_path).unwrap(), corrupt_bytes);

    // Repair the tape; next `turn.start` retries init, replays saved `app.start`, and restores.
    std::fs::write(&torn_path, valid_prefix.as_bytes()).unwrap();
    let recovered: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 2,
                payload: json!({}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect("turn.start must recover after corrupt tape is repaired");
    let patch = recovered.patch.expect("recovery patch");
    assert!(patch.plugin_state_patch.contains_key(TAPE_STATE_KEY));
    assert!(patch.replace_messages.unwrap().iter().any(|m| m.content == "kept"));
    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "trace.event".into(),
                turn: 2,
                payload: json!({"output": {"ok": true}}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    close(peer, task).await;
    let log = read_tape_log(&torn_path).unwrap();
    assert_eq!(log.nodes.last().unwrap().record.seq, 1);
    assert_eq!(log.nodes.last().unwrap().id.as_deref(), Some("torn:r4"));
    assert_eq!(log.nodes.last().unwrap().parent_id.as_deref(), Some("torn:r3"));

    // 2. Corrupt `{"header": null}` and missing required active-branch tool output blob.
    for (name, body) in [
        ("null-hdr.jsonl", "{\"header\": null}\n".to_string()),
        (
            "missing-blob.jsonl",
            format!(
                "{}\n{}\n",
                json!({"header": {"session_id": "mb"}}),
                json!({"id": "mb:r1", "seq": 1, "ts_ms": 1, "kind": "tool", "input": null, "output": {"$blob": "does_not_exist"}, "duration_ms": 0}),
            ),
        ),
    ] {
        let p = traj_dir.join(name);
        std::fs::write(&p, body.as_bytes()).unwrap();
        let (peer, task) = spawn_resume(tmp.path().to_path_buf(), p.display().to_string()).await;
        let err = peer
            .call_typed::<_, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "app.start".into(),
                    turn: 0,
                    payload: json!({"runtime_id": 1}),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::InternalError.code(), "{name}: {err}");
        close(peer, task).await;
        assert_eq!(std::fs::read(&p).unwrap(), body.as_bytes(), "{name} must not be mutated");
    }

    // 3. Missing tape path fails closed and is never created.
    let missing = traj_dir.join("no-such-tape.jsonl");
    let (peer, task) =
        spawn_resume(tmp.path().to_path_buf(), missing.display().to_string()).await;
    let err = peer
        .call_typed::<_, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({"runtime_id": 1}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::InternalError.code());
    assert!(err.message.contains("not found"), "{}", err.message);
    close(peer, task).await;
    assert!(!missing.exists());
}

#[tokio::test] // allow_core_test
async fn oop_tape_compact_blob_edge_cases_and_pre_app_start_rewind() {
    use impromptu_core::plugin::{
        EventParams, HelloParams, HelloReply, ShutdownParams, CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_tape::stdio_plugin::{
        run_plugin_io, TapeBranchSummaryParams, TapeBranchSummaryResult, TapeEnvConfig,
        TapeRewindParams, METHOD_TAPE_BRANCH_SUMMARY, METHOD_TAPE_REWIND,
    };
    use impromptu_tape::{TapeRewindResult, TAPE_STATE_KEY};
    use impromptu_turn::plugin::EventHandleResult;
    use tokio::io::BufReader;

    let tmp = td();
    let traj_dir = tmp.path().join("trajectories/2026-12-26");
    let blobs_dir = tmp.path().join("blobs");
    std::fs::create_dir_all(&traj_dir).unwrap();
    std::fs::create_dir_all(&blobs_dir).unwrap();

    // 1. When no node records `plugin_state` (`last_ps` empty), spilled callback plugin_state
    //    patches are kept in full.
    std::fs::write(
        blobs_dir.join("cb_full_ps.json"),
        serde_json::to_vec(&json!({
            "Ok": {
                "patch": {"plugin_state_patch": {"custom_a": 42}},
                "state_patch": {"custom_b": "kept"}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let no_ps_tape = traj_dir.join("no-ps.jsonl");
    std::fs::write(
        &no_ps_tape,
        format!(
            "{}\n{}\n",
            json!({"header": {"session_id": "no-ps"}}),
            json!({"id": "no-ps:r1", "seq": 1, "ts_ms": 1, "kind": "callback", "input": {"kind": "step.start"}, "output": {"$blob": "cb_full_ps"}, "duration_ms": 0}),
        ),
    )
    .unwrap();
    let br = reconstruct_branch_from_path(&no_ps_tape, None).unwrap();
    assert_eq!(br.state.plugin_state.get("custom_a"), Some(&json!(42)));
    assert_eq!(br.state.plugin_state.get("custom_b"), Some(&json!("kept")));

    // 2. Trailing garbage in a slim-decoded callback output blob fails closed.
    std::fs::write(blobs_dir.join("cb_trailing.json"), b"{\"Ok\":{}} trailing").unwrap();
    let bad_blob_tape = traj_dir.join("bad-blob.jsonl");
    std::fs::write(
        &bad_blob_tape,
        format!(
            "{}\n{}\n",
            json!({"header": {"session_id": "bad-blob"}}),
            json!({"id": "bb:r1", "seq": 1, "ts_ms": 1, "kind": "callback", "input": {"kind": "step.start"}, "output": {"$blob": "cb_trailing"}, "duration_ms": 0, "plugin_state": {"k": 1}}),
        ),
    )
    .unwrap();
    assert!(reconstruct_branch_from_path(&bad_blob_tape, None).is_err());

    // 3. `tape/branch_summary` (with spilled callback tool.call input + Err output blobs) and
    //    `tape/rewind` invoked immediately after `plugin/hello` (before `app.start`) join deferred
    //    init and invalidate preloaded branch metadata for `app.start`.
    std::fs::write(
        blobs_dir.join("blocked_in.json"),
        serde_json::to_vec(&json!({"kind": "tool.call", "payload": {"id": "c1", "name": "rm_rf"}}))
            .unwrap(),
    )
    .unwrap();
    std::fs::write(
        blobs_dir.join("blocked_err.json"),
        serde_json::to_vec(&json!({"Err": "policy denied"})).unwrap(),
    )
    .unwrap();
    let two_turn = traj_dir.join("two-turn.jsonl");
    let lines = [
        json!({"header": {"session_id": "two-turn", "branch_id": "main"}}),
        json!({"id": "tt:t1", "seq": 1, "ts_ms": 1, "kind": "turn.done", "input": {"turn": 1, "steps": 1, "status": "completed"}, "output": {"reply": "r1"}, "duration_ms": 0, "plugin_state": {"tape": {"branch_id": "main"}}}),
        json!({"id": "tt:cb", "parent_id": "tt:t1", "seq": 2, "ts_ms": 2, "kind": "callback", "input": {"$blob": "blocked_in"}, "output": {"$blob": "blocked_err"}, "duration_ms": 0, "plugin_state_delta": {}}),
        json!({"id": "tt:t2", "parent_id": "tt:cb", "seq": 3, "ts_ms": 3, "kind": "turn.done", "input": {"turn": 2, "steps": 1, "status": "error"}, "output": {"reply": "boom"}, "duration_ms": 0, "plugin_state_delta": {}}),
    ];
    std::fs::write(
        &two_turn,
        lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n",
    )
    .unwrap();

    let cfg = TapeEnvConfig {
        state_dir: Some(tmp.path().to_path_buf()),
        resume: Some(two_turn.display().to_string()),
        session: Some("two-turn".into()),
        ..Default::default()
    };
    let (ci, pi) = tokio::io::duplex(64 * 1024);
    let (po, co) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(run_plugin_io(pi, po, cfg));
    let peer = RpcPeer::spawn(BufReader::new(co), ci, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "two-turn".into(),
                runtime_id: 1,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let summary: TapeBranchSummaryResult = peer
        .call_typed(
            METHOD_TAPE_BRANCH_SUMMARY,
            &TapeBranchSummaryParams { tape_path: None, fork_node_id: Some("tt:t1".into()) },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(summary.has_abandoned_branch);
    assert_eq!(summary.branch_summary.outcome, "failed");
    assert!(summary
        .branch_summary
        .failed_tools
        .iter()
        .any(|t| t.contains("rm_rf") && t.contains("policy denied")));

    let rew: TapeRewindResult = peer
        .call_typed(
            METHOD_TAPE_REWIND,
            &TapeRewindParams { tape_path: None, steps: Some(1), node_id: None },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(rew.target_node_id.as_deref(), Some("tt:t1"));

    let start: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({"runtime_id": 1}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let meta = &start.patch.unwrap().plugin_state_patch[TAPE_STATE_KEY];
    assert_eq!(meta["parent_node_id"], "tt:t1");
    assert_eq!(meta["branch_id"], "branch@tt:t1");

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
        )
        .await;
    drop(peer);
    task.await.unwrap().unwrap();
}

#[tokio::test] // allow_core_test
async fn m1_3b_oop_tape_partitions_async_events_idle_turn_collision_and_lightbulb() {
    use impromptu_core::plugin::lifecycle::EventEnvelope;
    use impromptu_core::plugin::{
        EventParams, HelloParams, HelloReply, ShutdownParams, CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_tape::stdio_plugin::{run_plugin_io, TapeEnvConfig};
    use impromptu_turn::plugin::EventHandleResult;
    use tokio::io::BufReader;

    // 1. Direct RPC: blocking turn.start binds turn -> partition for bare (untrusted) async
    //    EventParams (incl. late async after turn.done), turn=0 idle trace.callback stays on
    //    primary, and traversal acl_hash fails closed without touching personal or escaping
    //    state_dir/partitions/.
    let tmp = td();
    let personal_db = tmp.path().join("personal.db");
    let team_a_db = tmp.path().join("team_a.db");
    let team_b_db = tmp.path().join("team_b.db");
    for db in [&personal_db, &team_a_db, &team_b_db] {
        drop(rusqlite::Connection::open(db).unwrap());
    }
    let primary_tape = tmp.path().join("tape.jsonl");
    let cfg = TapeEnvConfig {
        tape_path: Some(primary_tape.clone()),
        state_dir: Some(tmp.path().to_path_buf()),
        store_path: Some(personal_db.clone()),
        principal: Some("agent:lead".into()),
        ..Default::default()
    };
    let (c_in, p_in) = tokio::io::duplex(64 * 1024);
    let (p_out, c_out) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(async move { run_plugin_io(p_in, p_out, cfg).await });
    let peer = RpcPeer::spawn(BufReader::new(c_out), c_in, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "agent:lead".into(),
                runtime_id: 1,
                granted: vec![
                    "events.blocking".into(),
                    "events.async".into(),
                    "events.observe".into(),
                    "events.emit".into(),
                ],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({"runtime_id": 1}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let stores_json = json!({
        "personal": { "path": personal_db.to_string_lossy(), "primary": true, "mode": "rw", "profile": "personal" },
        "team-a": { "path": team_a_db.to_string_lossy(), "primary": false, "mode": "rw", "profile": "shared", "principal": "agent:alice--lead" },
        "team-b": { "path": team_b_db.to_string_lossy(), "primary": false, "mode": "ro", "profile": "shared", "principal": "agent:alice--lead" }
    });
    let mk_trusted = |alias: &str, acl: &str, writable: bool| {
        BTreeMap::from([
            ("stores".into(), stores_json.clone()),
            (
                "turn_store".into(),
                json!({
                    "origin_alias": alias,
                    "origin_profile": "shared",
                    "origin_remote": true,
                    "acl_hash": acl,
                    "allowed_read": [alias],
                    "allowed_write": if writable { json!([alias]) } else { json!([]) },
                }),
            ),
        ])
    };
    let send_env = |kind: &str, turn: u64, payload: Value, trusted: BTreeMap<String, Value>| {
        let env = EventEnvelope::from_parts(
            &EventParams { kind: kind.into(), turn, payload, ..Default::default() },
            trusted,
        );
        let peer_ref = &peer;
        async move {
            peer_ref
                .call_typed::<EventEnvelope, EventHandleResult>(METHOD_EVENT_HANDLE, &env, None, None)
                .await
        }
    };
    // Turn 1: team-a #sec via blocking turn.start + bare async tool.done/trace.event (no trusted).
    send_env(
        "turn.start",
        1,
        json!({"turn": 1, "user_input": "OOP_SEC_CANARY"}),
        mk_trusted("team-a", "sec", true),
    )
    .await
    .unwrap();
    for _ in 0..2 {
        let _: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "tool.done".into(),
                    turn: 1,
                    payload: json!({"name": "node_get", "ok": false, "error": "OOP_SEC_ERR_CANARY"}),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
    }
    peer.notify(
        METHOD_EVENT_OBSERVE,
        serde_json::to_value(EventParams {
            kind: "trace.event".into(),
            turn: 1,
            payload: json!({"input": {"mid_turn": true}, "output": {"kind": "obs", "text": "OOP_SEC_OBS_CANARY"}}),
            ..Default::default()
        })
        .unwrap(),
    )
    .await
    .unwrap();
    let _t1_done = send_env(
        "turn.done",
        1,
        json!({"turn": 1, "steps": 1, "status": "completed", "reply": "OOP_SEC_DONE"}),
        mk_trusted("team-a", "sec", true),
    )
    .await
    .unwrap();
    // Late bare async trace for completed turn 1 still routes to team-a #sec.
    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "trace.event".into(),
                turn: 1,
                payload: json!({"input": {"mid_turn": true}, "output": {"kind": "late", "text": "OOP_SEC_LATE_CANARY"}}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    // Idle primary trace.callback at seq=0 routes to primary, never team-a.
    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "trace.callback".into(),
                turn: 0,
                payload: json!({"input": {"name": "pri", "kind": "store.event", "payload": "OOP_PRI_IDLE_CANARY"}, "output": {"Ok": {}}}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    // Turn 2: team-b mode=ro must not write lightbulb ideas to personal or team-b.
    send_env(
        "turn.start",
        2,
        json!({"turn": 2, "user_input": "OOP_RO_CANARY"}),
        mk_trusted("team-b", "", false),
    )
    .await
    .unwrap();
    for _ in 0..2 {
        let _: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "tool.done".into(),
                    turn: 2,
                    payload: json!({"name": "node_get", "ok": false, "error": "OOP_RO_ERR_CANARY"}),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
    }
    let _t2_done = send_env(
        "turn.done",
        2,
        json!({"turn": 2, "steps": 1, "status": "completed", "reply": "ok"}),
        mk_trusted("team-b", "", false),
    )
    .await
    .unwrap();
    // Traversal acl_hash fails closed on turn.start.
    assert!(
        send_env("turn.start", 3, json!({"turn": 3}), mk_trusted("team-a", "../pwn", true))
            .await
            .is_err()
    );
    // Turn 4: primary personal turn.done remains isolated from shared partitions.
    let p_done: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.done".into(),
                turn: 4,
                payload: json!({"turn": 4, "steps": 1, "status": "completed", "reply": "OOP_PRI_DONE"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(p_done.emit.is_empty(), "primary emitted unexpected event: {:?}", p_done.emit);

    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.shutdown".into(),
                turn: 2,
                payload: json!({"runtime_id": 1}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
        )
        .await;
    drop(peer);
    task.await.unwrap().unwrap();

    let sec_tape = tmp.path().join("partitions/team-a/shared/sec/tape.jsonl");
    assert!(sec_tape.is_file(), "missing OOP partition tape {sec_tape:?}");
    let p_raw = std::fs::read_to_string(&primary_tape).unwrap();
    let s_raw = std::fs::read_to_string(&sec_tape).unwrap();
    assert!(p_raw.contains("OOP_PRI_IDLE_CANARY"));
    assert!(!p_raw.contains("OOP_SEC_") && !p_raw.contains("OOP_RO_"), "primary leaked: {p_raw}");
    assert!(s_raw.contains("OOP_SEC_DONE") && s_raw.contains("OOP_SEC_LATE_CANARY"));
    assert!(s_raw.contains("OOP_SEC_OBS_CANARY"), "observe event missing from team-a: {s_raw}");
    assert!(!s_raw.contains("OOP_PRI_IDLE_CANARY") && !s_raw.contains("OOP_PRI_DONE"), "team-a leaked primary: {s_raw}");
    let p_tdb = TraceDb::open(traces_db_path_for_store(&personal_db)).unwrap();
    let p_entries = json!(p_tdb.since_seq(0, None, 100).unwrap()).to_string();
    assert!(!p_entries.contains("OOP_SEC_") && !p_entries.contains("OOP_RO_"), "primary TraceDb leaked");
    let sec_tdb =
        TraceDb::open(tmp.path().join("partitions/team-a/shared/sec/traces.db")).unwrap();
    let sec_entries = json!(sec_tdb.since_seq(0, None, 100).unwrap()).to_string();
    assert!(sec_entries.contains("OOP_SEC_DONE") && !sec_entries.contains("OOP_PRI_"));

    // 2. Full ExecPlugins + Turn E2E: turn 1 team-a -> turn 2 team-a with primary turn:false
    //    callback (must NOT collide with turn 1 team-a) + primary shutdown actor redaction +
    //    pre-turn.start trace.event/trace.config routing.
    let tmp2 = td();
    let p_tape2 = tmp2.path().join("tape.jsonl");
    let mut spec = plugin_spec_from_manifest_toml(
        "tape",
        include_str!("../plugin.toml"),
        tmp2.path().to_path_buf(),
        &Default::default(),
    )
    .unwrap();
    spec.allowed.0.extend([
        Capability::EventsBlocking,
        Capability::EventsAsync,
        Capability::EventsObserve,
    ]);
    let env = BTreeMap::from([
        ("IMP_STATE_DIR".into(), tmp2.path().display().to_string()),
        ("IMP_TAPE_PATH".into(), p_tape2.display().to_string()),
        ("IMP_TAPE_MODE".into(), "create".into()),
        ("IMP_PRINCIPAL".into(), "oop-e2e".into()),
    ]);
    let in_tool = Arc::new(tokio::sync::Notify::new());
    let rel_tool = Arc::new(tokio::sync::Notify::new());
    let (it, rt) = (Arc::clone(&in_tool), Arc::clone(&rel_tool));
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        ok_text("E2E_A1_REPLY"),
        tok_r("", vec![tc("p1", "pause", json!({}))], 0, 0),
        ok_text("never"),
    ])));
    impromptu_turn::Turn::default().register(&mut ctx);
    ctx.set_trusted(
        "stores",
        json!({
            "personal": { "primary": true, "mode": "rw", "profile": "personal" },
            "team-a": { "primary": false, "mode": "rw", "remote": true, "profile": "shared", "shared_execution": true }
        }),
    );
    ctx.tool(Func::tool(
        json!({"name": "pause", "description": "pause", "parameters": {"type": "object"}}),
        move |_| {
            let (it, rt) = (Arc::clone(&it), Arc::clone(&rt));
            async move {
                it.notify_one();
                rt.notified().await;
                Ok(Output::text("ok"))
            }
        },
    ));
    ctx.on("pri-cb", ["store.event"], |inp, _| async move {
        if inp.event.payload["kind"] == "pri_ping" {
            return Ok(Output {
                emit: vec![Event::new(
                    "shutdown",
                    json!({"force": false, "reason": "store shutdown by human:e2e_secret_actor", "store": "personal"}),
                )
                .with_priority(1)],
                ..Default::default()
            });
        }
        Ok(Output::default())
    });
    let mut oop = ExecPlugins::from_specs(vec![spec]).with_extra_env(env);
    oop.prepare().await.unwrap();
    oop.register(&mut ctx);
    ctx.source(move |sink, _| {
        let (in_tool, rel_tool) = (Arc::clone(&in_tool), Arc::clone(&rel_tool));
        async move {
            for txt in ["E2E_A1_CANARY", "E2E_A2_CANARY"] {
                sink.push(
                    Event::new("store.event", json!({"source": "store", "text": txt, "turn": true}))
                        .with_meta(json!({"wake_origin": {"store_alias": "team-a", "acl_hash": "room1"}})),
                );
            }
            in_tool.notified().await;
            sink.push(
                Event::new(
                    "store.event",
                    json!({"turn": false, "kind": "pri_ping", "text": "E2E_PRI_CB_CANARY"}),
                )
                .with_priority(1)
                .with_meta(json!({"wake_origin": {"store_alias": "personal", "primary": true}})),
            );
            rel_tool.notify_one();
        }
    });
    tokio::time::timeout(Duration::from_secs(15), ctx.run()).await.unwrap().unwrap();
    let a_tape2 = tmp2.path().join("partitions/team-a/shared/room1/tape.jsonl");
    assert!(a_tape2.is_file(), "missing E2E partition tape {a_tape2:?}");
    let p2 = std::fs::read_to_string(&p_tape2).unwrap();
    let a2 = std::fs::read_to_string(&a_tape2).unwrap();
    assert!(p2.contains("E2E_PRI_CB_CANARY"), "primary idle callback missing from primary tape");
    assert!(!p2.contains("E2E_A1_") && !p2.contains("E2E_A2_"), "primary tape leaked team-a: {p2}");
    assert!(!p2.contains("\"kind\":\"config\""), "team-a trace.config leaked into primary: {p2}");
    assert!(a2.contains("E2E_A1_CANARY") && a2.contains("E2E_A2_CANARY"));
    assert!(a2.contains("\"kind\":\"config\""), "team-a trace.config missing: {a2}");
    assert!(
        !a2.contains("E2E_PRI_CB_CANARY") && !a2.contains("e2e_secret_actor"),
        "team-a leaked primary: {a2}"
    );
}
