//! Deterministic profiling tests for `impromptu_tape` in-process JSON-RPC / duplex hot paths.

use crate::common::*;
use impromptu_core::plugin::{
    CORE_PLUGIN_RPC_VERSION, EventParams, HelloParams, HelloReply, HostContext,
    METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    ShutdownParams,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_tape::read_tape_log;
use impromptu_tape::stdio_plugin::{TapeEnvConfig, run_plugin_io};
use impromptu_tape::trace_db::{TraceDb, traces_db_path_for_store};
use impromptu_turn::{Message, TurnState as State};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;
use tokio::io::BufReader;

const INPROC_DUPLEX_BUFFER_BYTES: usize = 256 * 1024;

fn sample_large_state(msg_count: usize, plugin_payload_bytes: usize) -> Value {
    let msgs: Vec<Message> = (0..msg_count)
        .map(|i| {
            if i % 2 == 0 {
                Message::user(format!(
                    "turn message {i}: inspect module state and report findings"
                ))
            } else {
                Message::assistant(format!(
                    "assistant step {i}: checked config, read 3 files, verified invariants"
                ))
            }
        })
        .collect();
    let pad = "x".repeat(plugin_payload_bytes / 2);
    let mut ps = BTreeMap::new();
    ps.insert(
        "notes".to_string(),
        json!({"items": [pad, "entry-2"], "count": 2}),
    );
    ps.insert(
        "skills".to_string(),
        json!({
            "active": [{"name": "verify", "origin": "builtin", "mode": "injected", "trigger": "manual"}],
            "available": ["explain", "review", "verify"]
        }),
    );
    let st = State {
        messages: Arc::new(msgs),
        system_prompt: "You are an autonomous software engineering assistant.".into(),
        turns: 10,
        shutting_down: false,
        plugin_state: ps,
        ..State::default()
    };
    let mut v = serde_json::to_value(&st).unwrap();
    v["__delta"] = json!({"reset": false});
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)] // allow_core_test
async fn profile_tape_inproc_duplex_hot_paths() {
    let tmp = td();
    let store_path = tmp.path().join("store.db");
    let tape_duplex = tmp.path().join("trajectories/duplex.jsonl");
    let big_output = "line-out-0123456789abcdef\n".repeat(320); // ~8 KiB
    let big_delta = sample_large_state(60, 12 * 1024);

    let (host_io, plugin_io) =
        tokio::io::duplex(INPROC_DUPLEX_BUFFER_BYTES);
    let (hr, hw) = tokio::io::split(host_io);
    let (pr, pw) = tokio::io::split(plugin_io);
    let duplex_cfg = TapeEnvConfig {
        tape_path: Some(tape_duplex.clone()),
        store_path: Some(store_path.clone()),
        principal: Some("bench-duplex".into()),
        state_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };
    let plugin_task = tokio::spawn(run_plugin_io(pr, pw, duplex_cfg));
    let peer = RpcPeer::spawn(BufReader::new(hr), hw, RpcRegistry::new());
    let _hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "bench-duplex".into(),
                host: HostContext {
                    state_dir: Some(tmp.path().to_path_buf()),
                    store_target: Some(store_path.display().to_string()),
                    principal: Some("bench-duplex".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let t1 = Instant::now();
    let _: serde_json::Value = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({"runtime_id": 1, "base_tools": []}),
                state: None,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    for step_idx in 0u64..50 {
        let turn = step_idx + 1;
        let _: serde_json::Value = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "turn.start".into(),
                    turn,
                    payload: json!({}),
                    state: Some(big_delta.clone()),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        for _ in 0..20 {
            peer.notify(
                METHOD_EVENT_OBSERVE,
                serde_json::to_value(EventParams {
                    kind: "model.chunk".into(),
                    turn,
                    payload: json!({"text": "streaming token chunk "}),
                    state: None,
                    ..Default::default()
                })
                .unwrap(),
            )
            .await
            .unwrap();
        }
        peer.notify(
            METHOD_EVENT_OBSERVE,
            serde_json::to_value(EventParams {
                kind: "trace.model".into(),
                turn,
                payload: json!({
                    "input": {
                        "messages": [
                            {"role": "user", "content": "check file"},
                            {"role": "assistant", "content": "ok"}
                        ],
                        "tools": [{"name": "read_file", "description": "Read a file from disk"}]
                    },
                    "output": {"text": "done", "tokens_in": 1200, "tokens_out": 40},
                    "ms": 12
                }),
                state: Some(big_delta.clone()),
                ..Default::default()
            })
            .unwrap(),
        )
        .await
        .unwrap();
        peer.notify(
            METHOD_EVENT_OBSERVE,
            serde_json::to_value(EventParams {
                kind: "tool.done".into(),
                turn,
                payload: json!({
                    "ok": true,
                    "ms": 5,
                    "result": {"id": format!("tc-{step_idx}"), "name": "read_file", "output": big_output}
                }),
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
                kind: "step.done".into(),
                turn,
                payload: json!({
                    "tokens_in": 1200,
                    "tokens_out": 40,
                    "ms": 18,
                    "reply": {"text": big_output, "tokens_in": 1200, "tokens_out": 40, "ms": 18}
                }),
                state: None,
                ..Default::default()
            })
            .unwrap(),
        )
        .await
        .unwrap();
        let _: serde_json::Value = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "turn.done".into(),
                    turn,
                    payload: json!({"turn": turn, "steps": 1, "status": "completed", "reply": {"final_text": "ok"}}),
                    state: Some(big_delta.clone()),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
    }

    let _: serde_json::Value = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.shutdown".into(),
                turn: 50,
                payload: json!({"runtime_id": 1}),
                state: None,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "bench_done".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    plugin_task.await.unwrap().unwrap();
    let duplex_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let duplex_log = read_tape_log(&tape_duplex).unwrap();
    assert_eq!(
        duplex_log
            .nodes
            .iter()
            .filter(|n| n.record.kind == "turn.done")
            .count(),
        50
    );
    let tdb = TraceDb::open(traces_db_path_for_store(&store_path)).unwrap();
    let entries = tdb.since("bench-duplex", 0, 500).unwrap();
    assert!(entries.iter().any(|e| e.kind == "turn.done"));

    let total_events = 50 * (1 + 20 + 4) + 2; // 1252 events
    println!(
        "[perf:tape] duplex_full (tape+traces.db+fsync) events={total_events} total_ms={duplex_ms:.2} ({:.1} us/ev)",
        (duplex_ms * 1000.0) / total_events as f64,
    );

    // 2. Pure in-memory JSON-RPC duplex streaming (`model.chunk` x 500 + `trace.model` x 50 with
    //    disabled tape disk writes) across 3 runs to isolate RPC/state-parse CPU from SQLite/fsync.
    let mut cpu_ms = Vec::new();
    for _ in 0..3 {
        let (h_io, p_io) = tokio::io::duplex(INPROC_DUPLEX_BUFFER_BYTES);
        let (hr, hw) = tokio::io::split(h_io);
        let (pr, pw) = tokio::io::split(p_io);
        let cfg = TapeEnvConfig {
            disabled: true,
            ..Default::default()
        };
        let ptask = tokio::spawn(run_plugin_io(pr, pw, cfg));
        let p = RpcPeer::spawn(BufReader::new(hr), hw, RpcRegistry::new());
        let _: HelloReply = p
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    agent_id: "bench-cpu".into(),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        let t0 = Instant::now();
        for turn in 1u64..=50 {
            for _ in 0..10 {
                p.notify(
                    METHOD_EVENT_OBSERVE,
                    serde_json::to_value(EventParams {
                        kind: "model.chunk".into(),
                        turn,
                        payload: json!({"text": "chunk "}),
                        state: None,
                        ..Default::default()
                    })
                    .unwrap(),
                )
                .await
                .unwrap();
            }
            let _: serde_json::Value = p
                .call_typed(
                    METHOD_EVENT_HANDLE,
                    &EventParams {
                        kind: "turn.done".into(),
                        turn,
                        payload: json!({"turn": turn, "steps": 1, "status": "completed", "reply": {"final_text": "ok"}}),
                        state: Some(big_delta.clone()),
                        ..Default::default()
                    },
                    None,
                    None,
                )
                .await
                .unwrap();
        }
        cpu_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        p.notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams {
                reason: "done".into(),
            })
            .unwrap(),
        )
        .await
        .unwrap();
        drop(p);
        ptask.await.unwrap().unwrap();
    }
    cpu_ms.sort_by(f64::total_cmp);
    println!(
        "[perf:tape] duplex_cpu_only (550 events: 500 model.chunk + 50 turn.done w/ 60-msg+12KiB delta) median_ms={:.2} ({:.1} us/ev)",
        cpu_ms[1],
        (cpu_ms[1] * 1000.0) / 550.0,
    );
}
