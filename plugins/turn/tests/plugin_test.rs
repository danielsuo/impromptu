use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt};
pub(crate) mod common;
mod plugin_common;
mod plugin_discovery_test;
mod plugin_isolation_test;

pub(crate) use common::{reply_calls, reply_text, s_ctx, tc, with_test_turn_driver};
pub(crate) use impromptu_core::child::{run_command_pgid, ChildProcessGroup, CommandRunOutcome};
pub(crate) use impromptu_core::Event;
pub(crate) use impromptu_turn::plugin::*;
pub(crate) use plugin_common::{write_exec_script, write_fixture_file, write_plugin_cfg};
pub(crate) use serde_json::{json, Value};
pub(crate) use std::{collections::BTreeMap, fs, path::Path, sync::Mutex};
pub(crate) use tempfile::TempDir;

#[tokio::test] // allow_core_test
async fn process_wrap_pgid_lifecycle_cancellation_and_grandchild_reap() {
    let mut c1 = std::process::Command::new("sleep");
    c1.arg("30");
    let mut group = ChildProcessGroup::spawn(c1, true).unwrap();
    assert!(group.id() > 0);
    assert!(group.is_group_alive());
    group.signal_term();
    group.kill_group();
    let st = group.wait().unwrap();
    group.disarm();
    assert!(!st.success());

    // Grandchild spawned inside the PGID is also killed when kill_group() fires.
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("gc.pid");
    let mut c_gc = std::process::Command::new("sh");
    c_gc.args(["-c", &format!("sleep 30 & echo $! > '{}'; wait", pid_file.display())]);
    let mut gc_group = ChildProcessGroup::spawn(c_gc, true).unwrap();
    for _ in 0..40 {
        if pid_file.exists() && !fs::read_to_string(&pid_file).unwrap_or_default().trim().is_empty()
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let gc_pid: i32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    gc_group.kill_group();
    let _ = gc_group.wait();
    gc_group.disarm();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!gc_group.is_group_alive());
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(gc_pid), None).is_err(),
        "detached grandchild {gc_pid} should be reaped by kill_group()"
    );

    let c2 = std::process::Command::new("true");
    let out = run_command_pgid(c2, None, std::time::Duration::from_secs(5), None).await.unwrap();
    assert!(matches!(out, CommandRunOutcome::Exited { code: 0, .. }));

    let tok = tokio_util::sync::CancellationToken::new();
    let tok2 = tok.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        tok2.cancel();
    });
    let mut c3 = std::process::Command::new("sleep");
    c3.arg("30");
    let out3 =
        run_command_pgid(c3, None, std::time::Duration::from_secs(5), Some(&tok)).await.unwrap();
    assert!(matches!(out3, CommandRunOutcome::Cancelled));
}

#[tokio::test] // allow_core_test
async fn serve_plugin_io_lifecycle_emit_state_and_cli_helpers() {
    use impromptu_core::rpc::{RpcErrorCode, RpcPeer, RpcRegistry};
    use impromptu_turn::TurnState as State;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tokio::io::BufReader;

    assert_eq!(
        parse_config_cli_arg(["bin", "--flag", "--config", "/tmp/a.toml"].map(String::from)),
        Some(PathBuf::from("/tmp/a.toml"))
    );
    assert_eq!(
        parse_config_cli_arg(["bin", "--config=/tmp/b.toml"].map(String::from)),
        Some(PathBuf::from("/tmp/b.toml"))
    );
    assert_eq!(parse_config_cli_arg(["bin", "--config="].map(String::from)), None);
    assert_eq!(parse_config_cli_arg(["bin"].map(String::from)), None);

    let miss = parse_agent_state("demo", "turn.start", None).unwrap_err();
    assert_eq!(miss.code, RpcErrorCode::InvalidParams.code());
    assert!(miss.message.contains("missing state"));
    let bad = parse_agent_state("demo", "turn.start", Some(json!({"turns": "bad"}))).unwrap_err();
    assert_eq!(bad.code, RpcErrorCode::InvalidParams.code());
    assert!(bad.message.contains("invalid agent State"));
    let st = parse_agent_state(
        "demo",
        "turn.start",
        Some(serde_json::to_value(State::default()).unwrap()),
    )
    .unwrap();
    assert_eq!(st.turns, 0);

    let msg = EmitMsg::from(Event::new("demo.tick", json!({"n": 1})).with_priority(3));
    assert_eq!(msg.kind, "demo.tick");
    assert_eq!(msg.priority, 3);

    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let (s_r, s_w) = tokio::io::split(server_io);
    let (c_r, c_w) = tokio::io::split(client_io);

    let emitted = Arc::new(Mutex::new(Vec::<EmitMsg>::new()));
    let emitted_c = Arc::clone(&emitted);
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_notify(METHOD_EVENT_EMIT, move |m: EmitMsg| {
            let emitted = Arc::clone(&emitted_c);
            async move {
                emitted.lock().unwrap().push(m);
                Ok(())
            }
        })
        .unwrap();
    let host = RpcPeer::spawn(BufReader::new(c_r), c_w, host_reg);

    let srv = tokio::spawn(serve_plugin_io(
        "demo",
        Some("1.2.3"),
        s_r,
        s_w,
        |_p, reply| {
            reply.tools.push(ToolDecl {
                name: "demo_tool".into(),
                description: "demo".into(),
                parameters: json!({"type": "object"}),
                ..Default::default()
            });
            Ok(())
        },
        |reg, slot| {
            let slot_ev = slot.clone();
            reg.register_rpc(METHOD_EVENT_HANDLE, move |ev: EventParams| {
                let slot = slot_ev.clone();
                async move {
                    slot.emit("demo.ack", json!({"kind": ev.kind})).await;
                    Ok(EventHandleResult::default())
                }
            })
        },
    ));

    let hello_raw = host
        .call(
            METHOD_PLUGIN_HELLO,
            json!(HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "a1".into(),
                ..Default::default()
            }),
            None,
            None,
        )
        .await
        .unwrap();
    let hello: HelloReply = serde_json::from_value(hello_raw).unwrap();
    assert_eq!(hello.name.as_deref(), Some("demo"));
    assert_eq!(hello.version.as_deref(), Some("1.2.3"));
    assert_eq!(hello.tools.len(), 1);
    assert_eq!(hello.tools[0].name, "demo_tool");

    let _res = host
        .call(
            METHOD_EVENT_HANDLE,
            json!(EventParams { kind: "turn.start".into(), ..Default::default() }),
            None,
            None,
        )
        .await
        .unwrap();
    host.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    srv.await.unwrap().unwrap();
    host.close();
    host.wait_closed().await;

    let got = emitted.lock().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].kind, "demo.ack");
    assert_eq!(got[0].payload, json!({"kind": "turn.start"}));
}

#[tokio::test] // allow_core_test
async fn plugin_peer_slot_wait_returns_none_when_cancelled_before_peer_set() {
    let slot = PluginPeerSlot::new();
    let waiter = slot.clone();
    let handle = tokio::spawn(async move { waiter.wait().await.is_some() });
    tokio::task::yield_now().await;
    slot.stop.cancel();
    assert!(!handle.await.unwrap());
}

use impromptu_core::Context;
use impromptu_turn::{Message, TurnState as State};
use std::sync::Arc;

#[tokio::test] // allow_core_test
async fn wildcard_callback_matches_patterns_and_respects_state_view_and_timeout() {
    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/wc");
    // Shell script responds to plugin/hello and records every event/handle request.
    let log_path = dir.path().join("seen_events.jsonl");
    write_fixture_file(
        &pdir.join("wc.sh"),
        &format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"wc"}}}}\n' "$id"
      ;;
    *'"method":"event/handle"'*)
      printf '%s\n' "$line" >> '{}'
      case "$line" in
        *'"kind":"model.slow"'*)
          sleep 1
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
          ;;
        *'"kind":"model.trip"'*)
          printf '{{"jsonrpc":"2.0","id":%s,"error":{{"code":-32602,"message":"run_shell_command failed 3 times: Command timed out after 30s."}}}}\n' "$id"
          ;;
        *)
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
          ;;
      esac
      ;;
    *'"method":"plugin/shutdown"'*)
      break
      ;;
  esac
done
"#,
            log_path.display()
        ),
    );
    write_fixture_file(
        &pdir.join("plugin.toml"),
        r#"
name = "wc"
cmd = ["/bin/sh", "wc.sh"]
handshake = true

[[callbacks]]
pattern = "model.*"
mode = "blocking"
state = "none"
timeout_ms = 120
on_timeout = "fail_open"
"#,
    );
    let cfg = dir.path().join("config.toml");
    write_plugin_cfg(&cfg, &pdir, Some(("wc", r#"allow = ["events.blocking"]"#)));

    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();
    let proxy = oop.plugin_proxy("wc").unwrap();

    let mut st = State::default();
    Arc::make_mut(&mut st.messages).push(Message::user("secret-1mb-history"));

    // Must match `pattern = "model.*"` -> `state = "none"` (no state serialized over pipe!).
    proxy.call_callback("model.chunk", 1, json!({"text": "hi"}), Some(&st), None).await.unwrap();
    // Non-timeout RPC errors (e.g. `-32602` LoopBreaker trip) whose message happens to contain
    // "timed out" must NOT be swallowed by `on_timeout = "fail_open"`.
    let trip_err = proxy
        .call_callback("model.trip", 1, json!({}), Some(&st), None)
        .await
        .expect_err("on_timeout=fail_open must only ignore RpcErrorCode::Timeout (-32003)");
    assert!(trip_err.contains("Command timed out after 30s."), "got: {trip_err}");
    // Must match `pattern = "model.*"` -> `timeout_ms = 120`, `on_timeout = "fail_open"`!
    let t0 = std::time::Instant::now();
    proxy.call_callback("model.slow", 1, json!({}), Some(&st), None).await.unwrap();
    assert!(t0.elapsed() < std::time::Duration::from_millis(800));

    let lines = std::fs::read_to_string(&log_path).unwrap();
    assert!(!lines.contains("secret-1mb-history"), "wildcard match must honor state=none: {lines}");
}

#[tokio::test] // allow_core_test
async fn turn_start_fail_open_timeout_replays_lkg_system_prompt_without_messages() {
    use crate::common::MockModel;
    use impromptu_core::Context;
    use impromptu_turn::Turn;
    use std::sync::Arc;

    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/sysplug");
    write_fixture_file(
        &pdir.join("sysplug.sh"),
        r####"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"sysplug"}}\n' "$id"
      ;;
    *'"method":"event/handle"'*)
      case "$line" in
        *'MODE_SLOW'*)
          # Intentionally drop the reply so the host hits the 150ms callback timeout cleanly
          # without blocking subsequent turns on the single-threaded shell loop.
          :
          ;;
        *'MODE_CLEAR'*)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"patch":{}}}\n' "$id"
          ;;
        *'MODE_V2'*)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"patch":{"append_system":"### Frozen V2"}}}\n' "$id"
          ;;
        *'MODE_BAD'*)
          printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32602,"message":"boom"}}\n' "$id"
          ;;
        *)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"patch":{"prepend_system":"PRE_V1","append_system":"### Frozen V1","append_messages":[{"role":"user","content":"EPHEMERAL_HINT"}]}}}\n' "$id"
          ;;
      esac
      ;;
    *'"method":"plugin/shutdown"'*)
      break
      ;;
  esac
done
"####,
    );
    write_fixture_file(
        &pdir.join("plugin.toml"),
        r#"
name = "sysplug"
cmd = ["/bin/sh", "sysplug.sh"]
handshake = true

[[callbacks]]
pattern = "turn.start"
mode = "blocking"
state = "none"
timeout_ms = 150
on_timeout = "fail_open"
"#,
    );
    let cfg = dir.path().join("config.toml");
    write_plugin_cfg(&cfg, &pdir, Some(("sysplug", r#"allow = ["events.blocking"]"#)));

    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();

    // Non-timeout errors remain fatal even when `on_timeout = "fail_open"`.
    let proxy = oop.plugin_proxy("sysplug").unwrap();
    assert!(proxy
        .call_callback("turn.start", 0, json!({"user_input": "MODE_BAD"}), None, None)
        .await
        .is_err());
    drop(proxy);

    // End-to-end through `Turn` engine: turn 1 populates LKG, turn 2 times out and must keep
    // `messages[0]` byte-identical (without replaying `EPHEMERAL_HINT`), turn 3 succeeds with
    // the same block, turn 4 updates to V2, turn 5 clears via empty Ok patch, turn 6 times out
    // after clear and must stay at base prompt.
    let seen = Arc::new(Mutex::new(Vec::<Vec<impromptu_turn::Message>>::new()));
    let seen_cb = Arc::clone(&seen);
    let mut ctx = Context::with_model(Arc::new(MockModel::dynamic(move |msgs| {
        seen_cb.lock().unwrap().push(msgs.to_vec());
        reply_text("ok")
    })));
    ctx.set_system_prompt("BASE_SYS");
    Turn::default().register(&mut ctx);
    oop.register(&mut ctx);
    ctx.source(|s, _| async move {
        for prompt in
            ["MODE_OK_1", "MODE_SLOW_2", "MODE_OK_3", "MODE_V2_4", "MODE_CLEAR_5", "MODE_SLOW_6"]
        {
            s.push(Event::new("external", json!({"source": "cli", "text": prompt})));
        }
        s.push(Event::new("shutdown", Value::Null));
    });
    ctx.run().await.unwrap();

    let reqs = seen.lock().unwrap();
    assert_eq!(reqs.len(), 6, "expected 6 model calls, got {}", reqs.len());
    let sys1 = &reqs[0][0].content;
    assert!(sys1.contains("PRE_V1") && sys1.contains("BASE_SYS") && sys1.contains("### Frozen V1"));
    assert_eq!(&reqs[1][0].content, sys1, "timeout must keep messages[0] byte-identical");
    assert_eq!(&reqs[2][0].content, sys1, "recovery after timeout must stay byte-identical");
    // Prior messages before the ephemeral trailing `now:` wire stamp stay strictly identical, and
    // timeout replay must not re-inject `EPHEMERAL_HINT`.
    let stable_len = reqs[0].len().saturating_sub(1);
    assert_eq!(&reqs[1][..stable_len], &reqs[0][..stable_len]);
    let hints_t2 = reqs[1].iter().filter(|m| m.content.contains("EPHEMERAL_HINT")).count();
    assert_eq!(hints_t2, 1, "timeout replay must not re-inject append_messages");
    // Turn 4 updates LKG; turn 5 clears it; turn 6 timeout stays cleared.
    assert!(reqs[3][0].content.contains("### Frozen V2") && !reqs[3][0].content.contains("PRE_V1"));
    assert_eq!(reqs[4][0].content, "BASE_SYS");
    assert_eq!(reqs[5][0].content, "BASE_SYS");
}

#[test]
fn state_view_variants_and_delta_cursor_increment_and_reset() {
    use impromptu_core::plugin::StateView;
    use impromptu_turn::plugin::{build_callback_event_params, StateDeltaCursor};

    let mut st = State { turns: 3, system_prompt: "SYS".into(), ..Default::default() };
    st.plugin_state.insert("board_sim.context".into(), json!({"task": "t1"}));
    st.plugin_state.insert("skills".into(), json!({"active": ["s1"]}));
    st.plugin_state.insert("model_hint".into(), json!({"model": "gemini/flash"}));
    Arc::make_mut(&mut st.messages).push(Message::user("m0"));
    Arc::make_mut(&mut st.messages).push(Message::user("m1"));

    let pl = json!({"step": 2});
    let p_none =
        build_callback_event_params("board_sim", StateView::None, "step.start", 3, &pl, &st, None);
    assert!(p_none.state.is_none() && p_none.state_meta.is_none());

    let p_meta =
        build_callback_event_params("compaction", StateView::Meta, "step.start", 3, &pl, &st, None);
    let meta = p_meta.state_meta.as_ref().unwrap();
    assert_eq!(meta.message_count, 2);
    assert_eq!(meta.step, 2);
    assert_eq!(meta.model.as_deref(), Some("gemini/flash"));
    let meta_st = p_meta.state.as_ref().unwrap();
    assert!(meta_st.get("messages").is_none());
    assert!(meta_st["plugin_state"].get("board_sim.context").is_none());

    let p_own =
        build_callback_event_params("board_sim", StateView::Own, "tool.call", 3, &pl, &st, None);
    let own_st = p_own.state.as_ref().unwrap();
    assert_eq!(own_st["plugin_state"]["board_sim.context"]["task"], "t1");
    assert!(own_st["plugin_state"].get("skills").is_none());
    assert!(own_st.get("messages").is_none());

    let cur = StateDeltaCursor::default();
    let d1 = build_callback_event_params(
        "board_sim",
        StateView::Delta,
        "turn.start",
        3,
        &pl,
        &st,
        Some(&cur),
    );
    let d1s = d1.state.unwrap();
    assert_eq!(d1s["__delta"]["reset"], true);
    assert_eq!(d1s["messages"].as_array().unwrap().len(), 2);
    assert_eq!(d1s["system_prompt"], "SYS");

    // Unchanged Arc -> 0 messages and no system_prompt resent.
    let d2 = build_callback_event_params(
        "board_sim",
        StateView::Delta,
        "step.start",
        3,
        &pl,
        &st,
        Some(&cur),
    );
    let d2s = d2.state.unwrap();
    assert_eq!(d2s["__delta"]["reset"], false);
    assert!(d2s["messages"].as_array().unwrap().is_empty());
    assert!(d2s.get("system_prompt").is_none());

    // Append 1 message -> only m2 sent.
    Arc::make_mut(&mut st.messages).push(Message::user("m2"));
    let d3 = build_callback_event_params(
        "board_sim",
        StateView::Delta,
        "step.done",
        3,
        &pl,
        &st,
        Some(&cur),
    );
    let d3s = d3.state.unwrap();
    assert_eq!(d3s["__delta"]["reset"], false);
    assert_eq!(d3s["__delta"]["from_index"], 2);
    assert_eq!(d3s["messages"].as_array().unwrap().len(), 1);
    assert_eq!(d3s["messages"][0]["content"], "m2");

    // In-place Arc::make_mut mutation on msgs[0] (same ptr & len) -> must detect hash change and reset=true!
    Arc::make_mut(&mut st.messages)[0].content = "m0-edited-in-place".into();
    let d3b = build_callback_event_params(
        "board_sim",
        StateView::Delta,
        "step.start",
        3,
        &pl,
        &st,
        Some(&cur),
    );
    let d3bs = d3b.state.unwrap();
    assert_eq!(d3bs["__delta"]["reset"], true);
    assert_eq!(d3bs["__delta"]["from_index"], 0);
    assert_eq!(d3bs["messages"].as_array().unwrap().len(), 3);
    assert_eq!(d3bs["messages"][0]["content"], "m0-edited-in-place");

    // Compaction shrink -> reset=true and new slice sent.
    st.messages = Arc::new(vec![Message::user("compacted")]);
    let d4 = build_callback_event_params(
        "board_sim",
        StateView::Delta,
        "step.start",
        4,
        &pl,
        &st,
        Some(&cur),
    );
    let d4s = d4.state.unwrap();
    assert_eq!(d4s["__delta"]["reset"], true);
    assert_eq!(d4s["messages"].as_array().unwrap().len(), 1);
    assert_eq!(d4s["messages"][0]["content"], "compacted");

    let p_full =
        build_callback_event_params("board_sim", StateView::Full, "step.start", 4, &pl, &st, None);
    assert_eq!(p_full.state.unwrap()["messages"].as_array().unwrap().len(), 1);
}

#[tokio::test] // allow_core_test
async fn oop_stream_observer_coalesces_16ms_newline_and_4kib_while_inproc_stays_unbuffered() {
    use async_trait::async_trait;
    use impromptu_core::{Event, Output};
    use impromptu_turn::{ChunkSink, Model, ModelReply, StreamChunk};

    struct BurstStreamModel;
    #[async_trait]
    impl Model for BurstStreamModel {
        async fn complete(
            &self,
            _msgs: &[Message],
            _tools: &[Value],
            on_chunk: ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            for _ in 0..25 {
                on_chunk(StreamChunk::Text("x".into()));
            }
            on_chunk(StreamChunk::Text("\n".into()));
            for _ in 0..25 {
                on_chunk(StreamChunk::Text("y".into()));
            }
            Ok(ModelReply {
                text: format!("{}\n{}", "x".repeat(25), "y".repeat(25)),
                ..Default::default()
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/obs");
    let oop_log = dir.path().join("oop_chunks.jsonl");
    write_fixture_file(
        &pdir.join("obs.sh"),
        &format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"obs"}}}}\n' "$id"
      ;;
    *'"method":"event/observe"'*)
      printf '%s\n' "$line" >> '{}'
      ;;
    *'"method":"plugin/shutdown"'*)
      break
      ;;
  esac
done
"#,
            oop_log.display()
        ),
    );
    write_fixture_file(
        &pdir.join("plugin.toml"),
        r#"
name = "obs"
cmd = ["/bin/sh", "obs.sh"]
handshake = true

[[callbacks]]
pattern = "model.chunk"
mode = "observe"
delivery = "reliable"
state = "none"
"#,
    );
    let cfg = dir.path().join("config.toml");
    write_plugin_cfg(&cfg, &pdir, Some(("obs", r#"allow = ["events.observe"]"#)));

    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();

    let mut ctx = with_test_turn_driver(Context::with_model(Arc::new(BurstStreamModel)));
    oop.register(&mut ctx);

    let inproc_chunks = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let ic = inproc_chunks.clone();
    ctx.on("inproc-obs", ["model.chunk"], move |inp, _| {
        let ic = ic.clone();
        async move {
            ic.lock().unwrap().push(inp.event.payload["text"].as_str().unwrap_or("").to_string());
            Ok(Output::default())
        }
    });
    ctx.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "go"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    ctx.run().await.unwrap();

    let inproc = inproc_chunks.lock().unwrap().clone();
    assert_eq!(inproc.len(), 51, "in-proc observer must see all 51 chunks unbuffered");

    let oop_lines: Vec<Value> = std::fs::read_to_string(&oop_log)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    assert!(
        oop_lines.len() < 10,
        "OOP stream observer must coalesce 51 small chunks into <= 2 batches, got {}",
        oop_lines.len()
    );
    let combined: String =
        oop_lines.iter().filter_map(|v| v["params"]["payload"]["text"].as_str()).collect();
    assert_eq!(combined, format!("{}\n{}", "x".repeat(25), "y".repeat(25)));
}

#[test]
fn callback_ipc_bytes_benchmark_100_steps_1mb_history() {
    use impromptu_core::plugin::StateView;
    use impromptu_turn::plugin::{build_callback_event_params, StateDeltaCursor};

    // Build ~1 MB conversation history (200 messages * ~5.2 KB each).
    let payload_text = "x".repeat(5120);
    let mut msgs = Vec::with_capacity(200);
    for i in 0..200 {
        msgs.push(Message {
            role: if i % 2 == 0 { "user".into() } else { "model".into() },
            content: format!("msg-{i}:{payload_text}"),
            ..Default::default()
        });
    }
    let mut st = State {
        turns: 1,
        shutting_down: false,
        messages: Arc::new(msgs),
        system_prompt: "system prompt".repeat(80),
        tool_specs: vec![json!({"name": "read_file"}); 10],
        ..Default::default()
    };
    st.plugin_state.insert("compaction".into(), json!({"cooldown": 0}));
    st.plugin_state.insert("board_sim.context".into(), json!({"active_task_id": "task-4349"}));
    st.plugin_state.insert("skills".into(), json!({"active": ["s1"]}));
    st.plugin_state.insert("cron".into(), json!({"jobs": []}));
    st.plugin_state.insert("model_hint".into(), json!({"model": "gemini/flash"}));

    // Exact 26 migrated callbacks across shell(5), cron(2), skills(3), compaction(3), tape(5), board_sim(8).
    let callbacks: &[(&str, &str, StateView)] = &[
        ("shell", "turn.start", StateView::None),
        ("shell", "turn.done", StateView::None),
        ("shell", "step.start", StateView::None),
        ("shell", "tool.call", StateView::None),
        ("shell", "tool.done", StateView::None),
        ("cron", "turn.start", StateView::Own),
        ("cron", "cron._fire", StateView::Own),
        ("skills", "app.start", StateView::Own),
        ("skills", "turn.start", StateView::Own),
        ("skills", "turn.done", StateView::Own),
        ("compaction", "step.start", StateView::Meta),
        ("compaction", "step.done", StateView::Meta),
        ("compaction", "model.error", StateView::Meta),
        ("tape", "app.start", StateView::Own),
        ("tape", "turn.start", StateView::Delta),
        ("tape", "trace.model", StateView::Delta),
        ("tape", "turn.done", StateView::Delta),
        ("tape", "app.shutdown", StateView::None),
        ("board_sim", "app.start", StateView::Own),
        ("board_sim", "turn.start", StateView::Delta),
        ("board_sim", "step.start", StateView::Delta),
        ("board_sim", "tool.call", StateView::Own),
        ("board_sim", "tool.done", StateView::Own),
        ("board_sim", "step.done", StateView::Delta),
        ("board_sim", "turn.done", StateView::Delta),
        ("board_sim", "app.shutdown", StateView::Own),
    ];
    assert_eq!(callbacks.len(), 26);

    let cursors: std::collections::HashMap<&str, StateDeltaCursor> =
        ["tape", "board_sim"].into_iter().map(|n| (n, StateDeltaCursor::default())).collect();

    let mut before_bytes: usize = 0;
    let mut after_bytes: usize = 0;
    let pl = json!({"step": 1});

    for step in 0..100u64 {
        st.turns = step / 4 + 1;
        // Simulate 1 new ~1 KB message appended per step.
        Arc::make_mut(&mut st.messages)
            .push(Message::user(format!("step-{step}:{}", "z".repeat(1024))));
        let full_ep = build_callback_event_params(
            "board_sim",
            StateView::Full,
            "step.start",
            st.turns,
            &pl,
            &st,
            None,
        );
        let full_step_bytes = serde_json::to_vec(&full_ep).unwrap().len();
        for &(plugin, kind, view) in callbacks {
            before_bytes += full_step_bytes;
            let cur = cursors.get(plugin);
            let opt_ep = build_callback_event_params(plugin, view, kind, st.turns, &pl, &st, cur);
            after_bytes += serde_json::to_vec(&opt_ep).unwrap().len();
        }
        // Plus 40 small stream chunks/step -> before: 40 frames * 2 observers, after: ~2 coalesced batches.
        before_bytes += 40
            * 2
            * serde_json::to_vec(&json!({"kind": "model.chunk", "text": "tok"})).unwrap().len();
        after_bytes += 2
            * 2
            * serde_json::to_vec(&json!({"kind": "model.chunk", "text": "tok".repeat(20)}))
                .unwrap()
                .len();
    }

    let reduction_pct = (1.0 - (after_bytes as f64 / before_bytes as f64)) * 100.0;
    eprintln!(
        "100-step / 1MB-history IPC benchmark: before={before_bytes} B, after={after_bytes} B, reduction={reduction_pct:.3}%"
    );
    assert!(
        reduction_pct > 98.0,
        "expected >98% callback IPC-byte reduction, got {reduction_pct:.3}% (before={before_bytes}, after={after_bytes})"
    );
}

#[tokio::test] // allow_core_test
async fn plugin_builder_oop_wire_and_metadata_parity() {
    use impromptu_core::plugin::{
        CallbackDecl, CallbackMode, EventParams, HelloParams, HelloReply, StateView,
        ToolCallParams, ToolsListParams, ToolsListResult, CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_core::Output;
    use impromptu_turn::plugin::{EventHandleResult, PluginBuilder, ToolCallResult};
    use impromptu_turn::{DoorClass, JsonSchema, StatePatch};
    use serde::Deserialize;
    use std::time::Duration;
    use tokio::io::BufReader;

    #[derive(Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct EchoArgs {
        /// Text to echo.
        msg: String,
    }

    let make_builder = || {
        PluginBuilder::new("dual_demo")
            .version("0.1.0")
            .tool_typed(
                "dual_echo",
                "Echo message",
                DoorClass::Read,
                |args: EchoArgs, _inp| async move { Ok(Output::text(format!("echo:{}", args.msg))) },
            )
            .callback(CallbackDecl {
                pattern: "step.start".into(),
                mode: CallbackMode::Blocking,
                state: StateView::Meta,
                ..CallbackDecl::default()
            })
            .on_event_handle(|ev: EventParams| async move {
                let trigger = ev.payload.get("trigger_compact").and_then(Value::as_bool).unwrap_or(false);
                Ok(EventHandleResult {
                    compact: trigger,
                    patch: Some(StatePatch {
                        plugin_state_patch: [("dual_demo".into(), json!({"seen": ev.turn}))]
                            .into_iter()
                            .collect(),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
            })
            .rpc_method("context/compact", |c: Value| async move {
                let msgs = c
                    .get("messages")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().take(1).cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                Ok(json!({ "messages": msgs }))
            })
            .source(|_ctx, emitter, stop| async move {
                let _ = emitter.emit_event("external", json!({"source": "dual", "text": "go"})).await;
                let _ = emitter.emit_event("shutdown", Value::Null).await;
                stop.cancelled().await;
            })
    };

    // 1. Metadata & tool schema parity check.
    let meta = make_builder().metadata();
    assert_eq!(meta.tools.len(), 1);
    assert_eq!(meta.tools[0].name, "dual_echo");
    assert_eq!(meta.tools[0].door.as_deref(), Some(DoorClass::Read.as_str()));
    assert_eq!(meta.tools[0].parameters["additionalProperties"], json!(false));

    // 2. OOP execution via serve_io over in-memory duplex streams.
    let (agent_read, plugin_write) = tokio::io::duplex(16 * 1024);
    let (plugin_read, agent_write) = tokio::io::duplex(16 * 1024);
    let (emit_tx, mut emit_rx) = tokio::sync::mpsc::unbounded_channel();
    let srv = tokio::spawn(async move { make_builder().serve_io(plugin_read, plugin_write).await });
    let mut reg = RpcRegistry::new();
    reg.register_notify("event/emit", move |m: Value| {
        let emit_tx = emit_tx.clone();
        async move {
            let _ = emit_tx.send(m);
            Ok(())
        }
    })
    .unwrap();
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, reg);
    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "dual-test".into(),
                granted: vec!["tools".into(), "events.blocking".into(), "events.emit".into()],
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.tools, meta.tools);
    let listed: ToolsListResult = peer
        .call_typed(
            METHOD_TOOLS_LIST,
            &ToolsListParams::default(),
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(listed.tools, meta.tools);

    let call_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams { name: "dual_echo".into(), args: json!({"msg": "oop"}), turn: 1 },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(call_res.text.as_deref(), Some("echo:oop"));

    let ev_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "step.start".into(),
                turn: 1,
                payload: json!({"trigger_compact": true}),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(ev_res.compact);
    assert_eq!(ev_res.patch.as_ref().unwrap().plugin_state_patch["dual_demo"]["seen"], json!(1));

    let emitted =
        tokio::time::timeout(Duration::from_secs(2), emit_rx.recv()).await.unwrap().unwrap();
    assert_eq!(emitted["kind"], "external");
    assert_eq!(emitted["payload"]["text"], "go");

    let _ = peer.notify(impromptu_core::plugin::METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    drop(peer);
    srv.await.unwrap().unwrap();
}

#[test] // allow_core_test
fn build_info_json_formats_version_rev_and_sha() {
    let v = format_build_info_json(
        "impromptu_core",
        "0.1.0",
        Some("v0.1.0-42"),
        Some("abcdef1"),
        Some("/usr/local/bin/imp"),
    );
    assert_eq!(v["package"], "impromptu_core");
    assert_eq!(v["version"], "0.1.0");
    assert_eq!(v["build_rev"], "v0.1.0-42");
    assert_eq!(v["git_sha"], "abcdef1");
    assert_eq!(v["exe_path"], "/usr/local/bin/imp");

    let empty = format_build_info_json("impromptu_core", "0.1.0", Some("   "), Some("  "), None);
    assert!(empty["build_rev"].is_null(), "blank rev must be ignored");
    assert!(empty["git_sha"].is_null());
}

#[cfg(unix)]
#[tokio::test] // allow_core_test
async fn plugin_host_config_watch_reloads_on_disk_changes() {
    use impromptu_services::plugin_host::{
        DesiredPluginEntry, DesiredPluginSource, EmitSink, PluginHost, PluginHostConfig,
        PluginRuntimeStatus,
    };
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    let dir = tempfile::tempdir().unwrap();

    // Verify PluginHost::spawn_config_watch triggers reconciliation when plugin.toml changes.
    let pdir = dir.path().join("plug");
    std::fs::create_dir_all(&pdir).unwrap();
    let manifest = pdir.join("plugin.toml");
    std::fs::write(
        &manifest,
        "name = \"watchplug\"\nversion = \"1\"\ncmd = [\"sh\", \"-c\", \"exit 0\"]\n",
    )
    .unwrap();

    struct StaticDesired(PathBuf);
    impl DesiredPluginSource for StaticDesired {
        fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
            Ok(vec![DesiredPluginEntry {
                name: "watchplug".into(),
                path: self.0.clone(),
                enabled: true,
                removed: false,
                source: "test".into(),
            }])
        }
        fn ensure_tables(&self, _spec: &PluginSpec) -> Result<(), String> {
            Ok(())
        }
    }
    struct NoopSink(Arc<std::sync::atomic::AtomicUsize>);
    impl EmitSink for NoopSink {
        fn emit_status(&self, _st: &PluginRuntimeStatus) -> Result<(), String> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            Ok(())
        }
        fn emit_plugin_event(&self, _plugin: &str, _ev: Event) -> Result<(), String> {
            Ok(())
        }
    }
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let host = Arc::new(PluginHost::new(
        PluginHostConfig::default(),
        Arc::new(StaticDesired(pdir)),
        Arc::new(NoopSink(Arc::clone(&count))),
        None,
    ));
    let stop = CancellationToken::new();
    let h_loop = Arc::clone(&host).spawn_loop(stop.clone());
    let h_watch = Arc::clone(&host).spawn_config_watch(Duration::from_millis(25), stop.clone());

    tokio::time::sleep(Duration::from_millis(60)).await;
    let before = count.load(std::sync::atomic::Ordering::Acquire);
    std::fs::write(
        &manifest,
        "name = \"watchplug\"\nversion = \"2\"\ncmd = [\"sh\", \"-c\", \"exit 0\"]\n",
    )
    .unwrap();
    let dl = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < dl {
        if count.load(std::sync::atomic::Ordering::Acquire) > before {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        count.load(std::sync::atomic::Ordering::Acquire) > before,
        "PluginHost::spawn_config_watch must trigger reconcile when plugin.toml changes"
    );
    stop.cancel();
    let _ = h_watch.await;
    let _ = h_loop.await;
    host.shutdown().await;
}

#[tokio::test]
async fn plugin_builder_method_specs_parity() {
    use impromptu_core::plugin::{
        METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
        METHOD_TOOLS_LIST,
    };
    use impromptu_core::{Func, Output};
    use impromptu_turn::plugin::{validate_hello_methods, PluginBuilder};

    let builder = PluginBuilder::new("demo_specs")
        .version("0.1.0")
        .tool_func(Func::tool(
            serde_json::json!({"name":"demo_echo","description":"echo","parameters":{"type":"object"}}),
            |_| async { Ok(Output::text("ok")) },
        ))
        .on_event_handle(|_| async { Ok(Default::default()) });
    let specs = builder.method_specs().expect("method_specs");
    validate_hello_methods("demo_specs", &specs).expect("method_specs must pass contract check");
    for req in [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        METHOD_EVENT_HANDLE,
    ] {
        assert!(specs.iter().any(|s| s.method == req), "missing {req} in {specs:?}");
    }
}

#[tokio::test] // allow_core_test
async fn tool_ui_renderer_inheritance_cycle_guard_and_kernel_trace_stamping() {
    use impromptu_core::plugin::resolve_tool_ui_renderer;
    use impromptu_core::{Context, EventQueue, Func, Output};
    use impromptu_turn::ToolCall;
    use std::collections::HashMap;
    use tokio_util::sync::CancellationToken;

    // 1. Pure resolver: aliases, transitive inheritance, cycle fail-closed, depth>8 fail-closed, MCP suffix, custom, unmapped.
    let links: HashMap<&str, &str> = [
        ("prod_bash", "safe_bash"),
        ("safe_bash", "bash"),
        ("cyc_a", "cyc_b"),
        ("cyc_b", "cyc_a"),
        ("self_loop", "self_loop"),
        ("d1", "d2"),
        ("d2", "d3"),
        ("d3", "d4"),
        ("d4", "d5"),
        ("d5", "d6"),
        ("d6", "d7"),
        ("d7", "d8"),
        ("d8", "d9"),
        ("d9", "bash"),
        ("custom_term", "custom_card"),
    ]
    .into_iter()
    .collect();
    assert_eq!(resolve_tool_ui_renderer("shell_dry_run", None, |_| None).as_deref(), Some("bash"));
    assert_eq!(
        resolve_tool_ui_renderer("prod_bash", Some("safe_bash"), |k| links.get(k).copied())
            .as_deref(),
        Some("bash")
    );
    assert_eq!(
        resolve_tool_ui_renderer("cyc_a", Some("cyc_b"), |k| links.get(k).copied()),
        None,
        "2-node cycle must fail closed with None"
    );
    assert_eq!(
        resolve_tool_ui_renderer("self_loop", Some("self_loop"), |k| links.get(k).copied()),
        None,
        "self-cycle must fail closed with None"
    );
    assert_eq!(
        resolve_tool_ui_renderer("d0", Some("d1"), |k| links.get(k).copied()),
        None,
        ">8-hop inheritance chain must fail closed with None"
    );
    assert_eq!(
        resolve_tool_ui_renderer("mcp__github__read_file", None, |_| None).as_deref(),
        Some("read_file")
    );
    assert_eq!(
        resolve_tool_ui_renderer("custom_term", Some("custom_card"), |_| None).as_deref(),
        Some("custom_card")
    );
    assert_eq!(resolve_tool_ui_renderer("unmapped_tool", None, |_| None), None);

    // 2. Tool `ui_renderer` inheritance resolves on registered tools via `resolve_tool_ui_renderer`.
    let mut ctx = Context::with_model(Arc::new(common::EchoModel));
    ctx.tool(
        Func::tool(
            json!({"name": "safe_bash", "description": "Safe bash", "parameters": {"type": "object"}}),
            |_inp| async { Ok(Output::text("safe_ok")) },
        )
        .with_ui_renderer("bash"),
    );
    ctx.tool(
        Func::tool(
            json!({"name": "prod_bash", "description": "Prod bash", "parameters": {"type": "object"}}),
            |_inp| async { Ok(Output::text("prod_ok")) },
        )
        .with_ui_renderer("safe_bash"),
    );

    let safe_fn = ctx.funcs.iter().find(|f| f.name == "safe_bash").unwrap();
    assert_eq!(safe_fn.ui_renderer(), Some("bash"));
    let prod_fn = ctx.funcs.iter().find(|f| f.name == "prod_bash").unwrap();
    assert_eq!(
        resolve_tool_ui_renderer(&prod_fn.name, prod_fn.ui_renderer(), |n| {
            ctx.funcs.iter().find(|f| f.name == n).and_then(FuncToolExt::ui_renderer)
        })
        .as_deref(),
        Some("bash")
    );

    // 3. Kernel `invoke_tools_checked` stamps resolved `ui_renderer` onto `tool.call` & `tool.done`.
    let recorded = Arc::new(std::sync::Mutex::new(Vec::<(String, Value)>::new()));
    let rec_c = recorded.clone();
    ctx.on("hook_tool_call", ["tool.call"], move |inp, _| {
        let rec = rec_c.clone();
        async move {
            rec.lock().unwrap().push(("tool.call".into(), inp.event.payload.clone()));
            Ok(Output::default())
        }
    });
    let rec_d = recorded.clone();
    ctx.on("hook_tool_done", ["tool.done"], move |inp, _| {
        let rec = rec_d.clone();
        async move {
            rec.lock().unwrap().push(("tool.done".into(), inp.event.payload.clone()));
            Ok(Output::default())
        }
    });
    // Also test direct Func::with_ui_renderer.
    ctx.tool(
        Func::tool(
            json!({"name": "custom_read", "description": "r", "parameters": {"type": "object"}}),
            |_inp| async { Ok(Output::text("read-ok")) },
        )
        .with_ui_renderer("read_file"),
    );

    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let _ = ctx
        .invoke_tools_checked(
            vec![
                ToolCall {
                    id: "c1".into(),
                    name: "prod_bash".into(),
                    args: json!({"command": "id"}),
                    signature: None,
                },
                ToolCall {
                    id: "c2".into(),
                    name: "custom_read".into(),
                    args: json!({"file_path": "a.txt"}),
                    signature: None,
                },
            ],
            1,
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();

    let evs = recorded.lock().unwrap().clone();
    assert_eq!(evs.len(), 4, "expected 2 tool.call + 2 tool.done events: {evs:?}");
    for (kind, payload) in &evs {
        let tname = payload
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| payload["call"]["name"].as_str())
            .unwrap();
        let ui = payload.get("ui_renderer").and_then(Value::as_str);
        match tname {
            "prod_bash" => assert_eq!(ui, Some("bash"), "{kind} prod_bash: {payload}"),
            "custom_read" => assert_eq!(ui, Some("read_file"), "{kind} custom_read: {payload}"),
            other => panic!("unexpected tool {other}"),
        }
    }
}

#[test]
fn plugin_name_validation_reserves_local() {
    use impromptu_core::plugin::validate_plugin_name;
    assert_eq!(validate_plugin_name("my_plugin").unwrap(), "my_plugin");
    for bad in ["local", "LOCAL", "Local", "", "../escape", "bad:name"] {
        assert!(validate_plugin_name(bad).is_err(), "expected '{bad}' to be rejected");
    }
}

mod moved_protocol_wire_tests {
    use impromptu_core::plugin::{
        load_plugins_from_config, CallbackDecl, CallbackDelivery, CallbackMode, Capability,
        EmitMsg, HelloReply, ModelDecl, PluginManifest, CORE_PLUGIN_RPC_VERSION,
    };
    use impromptu_core::{Context, Func, Output, Plugin};
    use impromptu_services::plugin_host::{PluginHost, PluginHostConfig};
    use impromptu_turn::plugin::{
        protocol_schema, EventHandleResult, ExecPlugins, ModelCompleteParams, ModelCompleteResult,
    };
    use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt};
    use impromptu_turn::{Message, ModelReply, StatePatch, StreamChunk};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    fn spec_t(name: &str) -> Value {
        json!({"name": name, "description": name, "parameters": {"type": "object"}})
    }

    #[tokio::test]
    async fn host_adapters_install_via_core_plugin_trait() {
        use impromptu_core::plugin::PluginSpec;
        use impromptu_services::plugin_host::{
            DesiredPluginEntry, DesiredPluginSource, EmitSink, PluginRuntimeStatus,
        };
        struct EmptyDesired;
        impl DesiredPluginSource for EmptyDesired {
            fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
                Ok(Vec::new())
            }
            fn ensure_tables(&self, _: &PluginSpec) -> Result<(), String> {
                Ok(())
            }
        }
        struct QuietSink;
        impl EmitSink for QuietSink {
            fn emit_status(&self, _: &PluginRuntimeStatus) -> Result<(), String> {
                Ok(())
            }
            fn emit_plugin_event(&self, _: &str, _: impromptu_core::Event) -> Result<(), String> {
                Ok(())
            }
        }

        let mut ctx = Context::default();
        let exec = ExecPlugins::default();
        assert_eq!(Plugin::name(&exec), "exec_plugins");
        ctx.install(&exec).unwrap();

        let mut ctx2 = Context::default();
        let host = PluginHost::new(
            PluginHostConfig::default(),
            Arc::new(EmptyDesired),
            Arc::new(QuietSink),
            None,
        );
        assert_eq!(Plugin::name(&host), "plugin_host");
        ctx2.install(&host).unwrap();
        assert!(ctx2.extensions.contains::<Arc<dyn impromptu_turn::ToolAuthorizer>>());
        // Duplicate install on the same Context is rejected.
        assert!(ctx2.install(&host).is_err());

        // <ExecPlugins as Plugin>::register fails fast on invalid specs/contracts (including
        // on non-turn Contexts without TurnDriver) and leaves ctx unmutated, whereas inherent
        // ExecPlugins::register keeps its deferred `oop.config_error` turn.start hook.
        let bad_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            bad_dir.path().join("plugin.toml"),
            "name = \"bad_contract\"\nversion = \"1\"\nrpc_version = 1\ncmd = [\"true\"]\n[capabilities]\nallow = [\"tools\"]\n[[tools]]\nname = \"dup_tool\"\ndescription = \"dup\"\n",
        )
        .unwrap();
        let bad_spec = impromptu_core::plugin::load_spec_from_path_with_default_grant(
            bad_dir.path(),
            None,
            true,
        )
        .unwrap();
        let mut non_turn_ctx = Context::default();
        let bad_exec = ExecPlugins::from_specs(vec![bad_spec.clone(), bad_spec.clone()]);
        let err = non_turn_ctx
            .install(&bad_exec)
            .err()
            .expect("invalid spec must fail fast via Plugin::register");
        assert!(err.contains("duplicate tool 'dup_tool'"), "got: {err}");
        assert!(!non_turn_ctx.funcs.iter().any(|f| f.name == "oop.config_error"));
        assert!(!non_turn_ctx.extensions.contains::<Arc<dyn impromptu_turn::ToolAuthorizer>>());

        let mut legacy_ctx = Context::default();
        ExecPlugins::from_specs(vec![bad_spec.clone(), bad_spec]).register(&mut legacy_ctx);
        assert!(legacy_ctx.funcs.iter().any(|f| f.name == "oop.config_error"));
    }

    #[tokio::test]
    async fn plugin_host_install_drains_children_and_releases_lock_on_cancel_and_subagent_safe() {
        use impromptu_core::plugin::PluginSpec;
        use impromptu_services::plugin_host::{
            DesiredPluginEntry, DesiredPluginSource, EmitSink, PluginRunState, PluginRuntimeStatus,
        };
        let dir = tempfile::TempDir::new().unwrap();
        let pdir = dir.path().join("slowstop");
        std::fs::create_dir_all(&pdir).unwrap();
        // Child serves valid JSON-RPC hello + sleeps 350ms on plugin/shutdown (> 250ms source
        // drain) before exiting, recording shutdown completion to a marker file.
        let marker = dir.path().join("shutdown.done");
        let script = dir.path().join("plug.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
marker="$1"
extract_id() { printf '%s\n' "$1" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p'; }
while IFS= read -r line; do
  id="$(extract_id "$line")"
  case "$line" in
    *'"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"name":"slowstop","version":"1","rpc_version":1,"has_background_source":true}}\n' "$id" ;;
    *'"rpc/methods"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"methods":[{"name":"plugin/hello"},{"name":"plugin/shutdown"},{"name":"rpc/methods"},{"name":"rpc/cancel"}]}}\n' "$id" ;;
    *'"plugin/shutdown"'*)
      sleep 0.35
      printf 'clean' > "$marker"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      exit 0 ;;
  esac
done
"#,
        )
        .unwrap();
        std::fs::write(
            pdir.join("plugin.toml"),
            format!(
                "name = \"slowstop\"\nversion = \"1\"\nrpc_version = 1\ncmd = [\"/bin/sh\", \"{}\", \"{}\"]\n",
                script.display(),
                marker.display()
            ),
        )
        .unwrap();

        struct OneDesired(std::path::PathBuf);
        impl DesiredPluginSource for OneDesired {
            fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
                Ok(vec![DesiredPluginEntry {
                    name: "slowstop".into(),
                    path: self.0.clone(),
                    enabled: true,
                    removed: false,
                    source: "test".into(),
                }])
            }
            fn ensure_tables(&self, _: &PluginSpec) -> Result<(), String> {
                Ok(())
            }
        }
        let statuses: Arc<Mutex<Vec<PluginRunState>>> = Arc::new(Mutex::new(Vec::new()));
        struct RecordSink(Arc<Mutex<Vec<PluginRunState>>>);
        impl EmitSink for RecordSink {
            fn emit_status(&self, st: &PluginRuntimeStatus) -> Result<(), String> {
                self.0.lock().unwrap().push(st.state);
                Ok(())
            }
            fn emit_plugin_event(&self, _: &str, _: impromptu_core::Event) -> Result<(), String> {
                Ok(())
            }
        }

        let lock_path = dir.path().join("plugin_host.lock");
        let cfg = PluginHostConfig {
            lock_path: Some(lock_path),
            shutdown_grace: std::time::Duration::from_secs(2),
            ..PluginHostConfig::default()
        };
        let host = PluginHost::new(
            cfg.clone(),
            Arc::new(OneDesired(pdir.clone())),
            Arc::new(RecordSink(Arc::clone(&statuses))),
            None,
        );

        let mut ctx = Context::default();
        ctx.install(&host).unwrap();
        let mut sub_ctx = ctx.clone();
        sub_ctx.set_trusted("spawn_id", json!("sub-1"));

        let cancel = ctx.cancel.clone();
        let host_probe = host.clone();
        let run_task = tokio::spawn(async move { ctx.run().await });

        // Wait until plugin reaches Running and holds lock.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if host_probe.status("slowstop").is_some_and(|s| s.state == PluginRunState::Running) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "slowstop never reached Running");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(host_probe.owns_lock());

        // Subagent exit must leave parent host running and owning lock.
        sub_ctx.cancel.cancel();
        let _ = sub_ctx.run().await;
        assert!(host_probe.owns_lock());
        assert_eq!(host_probe.status("slowstop").map(|s| s.state), Some(PluginRunState::Running));

        // Cancel parent Context (force=true 0ms source drain) — app.shutdown hook must still
        // run full >250ms graceful shutdown, publish Stopped, and release lock_path flock.
        cancel.cancel();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), run_task)
            .await
            .expect("ctx.run exited within timeout")
            .unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "clean");
        assert!(!host_probe.owns_lock());
        assert_eq!(statuses.lock().unwrap().last().copied(), Some(PluginRunState::Stopped));

        // Second PluginHost immediately acquires the released flock.
        let host2 = Arc::new(PluginHost::new(
            cfg,
            Arc::new(OneDesired(pdir)),
            Arc::new(RecordSink(Arc::new(Mutex::new(Vec::new())))),
            None,
        ));
        let stop2 = tokio_util::sync::CancellationToken::new();
        let h2 = host2.spawn_loop(stop2.clone());
        let deadline2 = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !host2.owns_lock() {
            assert!(
                tokio::time::Instant::now() < deadline2,
                "host2 failed to acquire released lock"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        stop2.cancel();
        h2.await.unwrap();
        assert!(!host2.owns_lock());
    }

    #[tokio::test]
    async fn oop_tools_list_honors_custom_tool_authorizer_extension() {
        use impromptu_core::EventQueue;
        use impromptu_turn::{DoorClass, ToolAuthorizer, ToolCall, TurnState as State};
        use std::collections::BTreeMap;
        use std::future::Future;
        use std::pin::Pin;

        struct AlphaAndProbe;
        impl ToolAuthorizer for AlphaAndProbe {
            fn filter_tool_names(
                &self,
                _state: &State,
                _doors: &BTreeMap<String, DoorClass>,
            ) -> Option<Vec<String>> {
                Some(vec!["alpha".into(), "probe_list".into()])
            }
            fn check_call<'a>(
                &'a self,
                _state: &'a State,
                call: &'a ToolCall,
                _door: DoorClass,
            ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
                let ok = matches!(call.name.as_str(), "alpha" | "probe_list");
                Box::pin(async move {
                    if ok {
                        Ok(())
                    } else {
                        Err("denied".into())
                    }
                })
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        let script = dir.path().join("list_caller.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
next_id=100
extract_id() { printf '%s\n' "$1" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p'; }
while IFS= read -r line; do
  id="$(extract_id "$line")"
  case "$line" in
    *'"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"name":"lister","version":"1","rpc_version":1}}\n' "$id" ;;
    *'"rpc/methods"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"methods":[{"name":"plugin/hello"},{"name":"plugin/shutdown"},{"name":"tools/call"},{"name":"rpc/methods"},{"name":"rpc/cancel"}]}}\n' "$id" ;;
    *'"tools/call"'*)
      rid="$next_id"
      next_id=$((next_id + 1))
      printf '{"jsonrpc":"2.0","id":%s,"method":"tools/list","params":{}}\n' "$rid"
      while IFS= read -r rline; do
        if [ "$(extract_id "$rline")" = "$rid" ]; then
          names="$(printf '%s\n' "$rline" | grep -oE '"name":"[^"]+"' | sed 's/"name":"//;s/"$//' | LC_ALL=C sort | paste -sd, -)"
          printf '{"jsonrpc":"2.0","id":%s,"result":{"text":"%s"}}\n' "$id" "$names"
          break
        fi
      done ;;
    *'"plugin/shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      exit 0 ;;
  esac
done
"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("plugin.toml"),
            format!(
                "name = \"lister\"\nversion = \"1\"\nrpc_version = 1\ncmd = [\"/bin/sh\", \"{}\"]\n[capabilities]\nallow = [\"tools\", \"tools.invoke\"]\n[[tools]]\nname = \"probe_list\"\ndescription = \"probe\"\ndoor = \"read\"\n",
                script.display()
            ),
        )
        .unwrap();
        let spec =
            impromptu_core::plugin::load_spec_from_path_with_default_grant(dir.path(), None, true)
                .unwrap();
        let mut exec = ExecPlugins::from_specs(vec![spec]);
        exec.prepare().await.unwrap();
        let mut ctx = Context::default();
        ctx.tool(
            Func::tool(spec_t("alpha"), |_| async { Ok(Output::text("a")) })
                .with_door(DoorClass::Read),
        );
        ctx.tool(
            Func::tool(spec_t("beta"), |_| async { Ok(Output::text("b")) })
                .with_door(DoorClass::Read),
        );
        ctx.tool(
            Func::tool(spec_t("mutator"), |_| async { Ok(Output::text("m")) })
                .with_door(DoorClass::TwoWay),
        );
        ctx.install(&exec).unwrap();

        // Replace default ToolPolicy authorizer with custom AlphaAndProbe without setting ToolPolicy:
        // tools/list must see only `alpha` (not `beta` or `mutator`; `probe_list` is self-blocked).
        let custom: Arc<dyn ToolAuthorizer> = Arc::new(AlphaAndProbe);
        ctx.extensions.insert(custom);
        let q = EventQueue::default();
        let stop = tokio_util::sync::CancellationToken::new();
        let res = ctx
            .invoke_tool_checked(
                ToolCall {
                    id: "c1".into(),
                    name: "probe_list".into(),
                    args: json!({}),
                    signature: None,
                },
                1,
                1,
                &q,
                &stop,
            )
            .await
            .unwrap();
        assert_eq!(res.output.as_deref(), Ok("alpha"));

        // Bare tainted fallback (no ToolAuthorizer extension): tools/list exposes only Read tools.
        ctx.extensions.remove::<Arc<dyn ToolAuthorizer>>();
        ctx.update_turn_state(|s| s.tainted = true);
        let res2 = ctx
            .invoke_tool_checked(
                ToolCall {
                    id: "c2".into(),
                    name: "probe_list".into(),
                    args: json!({}),
                    signature: None,
                },
                1,
                2,
                &q,
                &stop,
            )
            .await
            .unwrap();
        assert_eq!(res2.output.as_deref(), Ok("alpha,beta"));
        let _ = ctx
            .dispatch_turn_event(
                impromptu_core::Event::new("app.shutdown", json!({})),
                0,
                &q,
                &stop,
            )
            .await;
    }

    #[test] // allow_core_test
    fn plugin_protocol_models_wire_and_reliable_callback_manifest_parity() {
        assert_eq!(Capability::parse("models"), Ok(Capability::Models));
        assert_eq!(Capability::Models.as_str(), "models");

        let manifest: PluginManifest = serde_json::from_value(json!({
            "name": "acme-models",
            "callbacks": [
                {
                    "pattern": "turn.done",
                    "mode": "observe",
                    "delivery": "reliable",
                    "priority": -10
                },
                {
                    "pattern": "step.done",
                    "mode": "observe",
                    "non_lossy": true
                },
                {
                    "pattern": "model.chunk",
                    "mode": "observe"
                }
            ],
            "models": [
                {
                    "name": "acme",
                    "schemes": ["acme"],
                    "models": ["acme/gemini-2.5-pro"],
                    "timeout_ms": 60000
                }
            ]
        }))
        .unwrap();

        assert_eq!(manifest.callbacks.len(), 3);
        assert!(manifest.callbacks[0].non_lossy);
        assert!(manifest.callbacks[0].is_non_lossy());
        assert_eq!(manifest.callbacks[0].delivery, CallbackDelivery::Reliable);
        assert_eq!(manifest.callbacks[0].priority, -10);

        assert!(manifest.callbacks[1].non_lossy);
        assert_eq!(manifest.callbacks[1].delivery, CallbackDelivery::Reliable);
        assert_eq!(manifest.callbacks[1].priority, 0);

        assert!(!manifest.callbacks[2].non_lossy);
        assert!(!manifest.callbacks[2].is_non_lossy());
        assert_eq!(manifest.callbacks[2].delivery, CallbackDelivery::Default);

        // Invalid delivery variant must fail loudly.
        assert!(serde_json::from_value::<CallbackDecl>(json!({
            "pattern": "turn.done",
            "delivery": "best_effort"
        }))
        .is_err());

        assert_eq!(manifest.models.len(), 1);
        assert_eq!(manifest.models[0].schemes, vec!["acme"]);
        assert_eq!(manifest.models[0].timeout_ms, Some(60_000));

        // Round-trip core::rpc contract payloads: HelloReply.models, ModelCompleteParams,
        // ModelCompleteResult, StreamChunk, and EventHandleResult.retry.
        let reg = HelloReply {
            rpc_version: CORE_PLUGIN_RPC_VERSION,
            name: Some("acme".into()),
            version: Some("0.1.0".into()),
            events: manifest.callbacks.clone(),
            models: manifest.models.clone(),
            ..Default::default()
        };
        let reg_back: HelloReply =
            serde_json::from_str(&serde_json::to_string(&reg).unwrap()).unwrap();
        assert_eq!(reg_back, reg);

        // Backward-compatible HelloReply & EventHandleResult deserialization when optional fields are omitted.
        let legacy_reg: HelloReply = serde_json::from_value(json!({"name": "legacy"})).unwrap();
        assert!(legacy_reg.models.is_empty());
        assert!(!legacy_reg.has_background_source);
        assert!(legacy_reg.config_schema.is_none());

        // Round-trip H2a HelloParams.{host, config} and HelloReply.{has_background_source, config_schema}.
        use impromptu_core::plugin::{
            plugin_spec_from_manifest_toml, HelloParams, HostContext, PluginPolicyConfig,
        };
        use std::path::PathBuf;
        let hp = HelloParams {
            rpc_version: CORE_PLUGIN_RPC_VERSION,
            agent_id: "lead".into(),
            runtime_id: 7,
            granted: vec!["tools".into()],
            group_configs: Default::default(),
            auth_token: None,
            host: HostContext {
                cwd: Some(PathBuf::from("/tmp/ws")),
                store_target: Some("/tmp/store.db".into()),
                principal: Some("lead".into()),
                role: Some("lead".into()),
                is_subagent: true,
                spawn_depth: 2,
                ..Default::default()
            },
            config: json!({ "timeout_secs": 45 }),
        };
        let hp_back: HelloParams =
            serde_json::from_str(&serde_json::to_string(&hp).unwrap()).unwrap();
        assert_eq!(hp_back, hp);

        let reg_h2a = HelloReply {
            rpc_version: CORE_PLUGIN_RPC_VERSION,
            name: Some("acme".into()),
            has_background_source: true,
            config_schema: Some(json!({ "section": "acme", "fields": [] })),
            ..Default::default()
        };
        let reg_h2a_back: HelloReply =
            serde_json::from_str(&serde_json::to_string(&reg_h2a).unwrap()).unwrap();
        assert_eq!(reg_h2a_back, reg_h2a);

        // Single-source [capabilities] in plugin.toml: default-deny when grant_manifest=false,
        // inherited cleanly when grant_manifest=true, and rejects unknown fields loudly.
        let cap_toml = r#"
name = "cap_demo"
cmd = ["sh", "-c", "true"]
[capabilities]
allow = ["tools", "events.emit"]
emit_allow = ["loop_breaker.escalate"]
allow_in_subagent = true
"#;
        let root = PathBuf::from("/tmp");
        let denied_spec = plugin_spec_from_manifest_toml(
            "cap_demo",
            cap_toml,
            root.clone(),
            &PluginPolicyConfig::default(),
        )
        .unwrap();
        assert!(denied_spec.allowed.as_strings().is_empty());
        assert!(denied_spec.emit_allow.is_empty());
        assert!(!denied_spec.allow_in_subagent);

        let granted_spec = plugin_spec_from_manifest_toml(
            "cap_demo",
            cap_toml,
            root.clone(),
            &PluginPolicyConfig { grant_manifest: true, ..Default::default() },
        )
        .unwrap();
        assert!(granted_spec.allowed.allows(Capability::Tools));
        assert!(granted_spec.allowed.allows(Capability::EventsEmit));
        assert_eq!(granted_spec.emit_allow, vec!["loop_breaker.escalate"]);
        assert!(granted_spec.allow_in_subagent);

        // Explicit narrowing in [plugins.<name>] must revoke allow_in_subagent & empty lists
        // even when grant_manifest = true.
        let narrowed_policy: PluginPolicyConfig = impromptu_core::config::parse_toml_str(
        "grant_manifest = true\nallow_in_subagent = false\nemit_allow = []\nallow = [\"tools\"]\n",
    )
    .unwrap();
        let narrowed_spec =
            plugin_spec_from_manifest_toml("cap_demo", cap_toml, root.clone(), &narrowed_policy)
                .unwrap();
        assert!(narrowed_spec.allowed.allows(Capability::Tools));
        assert!(!narrowed_spec.allowed.allows(Capability::EventsEmit));
        assert!(narrowed_spec.emit_allow.is_empty());
        assert!(!narrowed_spec.allow_in_subagent);

        assert!(plugin_spec_from_manifest_toml(
            "bad",
            "name = \"bad\"\ncmd = [\"true\"]\n[capabilities]\ntypo_key = true\n",
            root,
            &PluginPolicyConfig::default(),
        )
        .is_err());

        // Embedded manifests parsed without an on-disk root directory (`PathBuf::new()`) skip
        // filesystem-relative skill paths (including traversal attempts) and keep inline skills.
        let embedded_skills = plugin_spec_from_manifest_toml(
        "embedded_sk",
        "name = \"embedded_sk\"\ncmd = [\"true\"]\nskills = [\n  \"skills/demo/SKILL.md\",\n  \"../escape/SKILL.md\",\n  { name = \"on_disk\", description = \"d\", path = \"skills/x.md\" },\n  { name = \"inline_ok\", description = \"ok\", body = \"hi\" },\n]\n",
        std::path::PathBuf::new(),
        &PluginPolicyConfig { grant_manifest: true, ..Default::default() },
    )
    .expect("embedded manifest with skills should parse without an on-disk root_dir");
        assert!(embedded_skills.skill_paths.is_empty());
        assert_eq!(embedded_skills.skills.len(), 1);
        assert_eq!(embedded_skills.skills[0].name, "inline_ok");
        let legacy_res: EventHandleResult = serde_json::from_value(json!({})).unwrap();
        assert!(!legacy_res.retry);

        let retry_res = EventHandleResult { retry: true, ..Default::default() };
        assert_eq!(
            serde_json::from_str::<EventHandleResult>(&serde_json::to_string(&retry_res).unwrap())
                .unwrap(),
            retry_res
        );

        let req = ModelCompleteParams {
            model: "acme/gemini-2.5-pro".into(),
            messages: vec![Message::user("hello")],
            tool_specs: vec![spec_t("read_file")],
            stream: true,
            effort: Some(impromptu_turn::ReasoningEffort::Low),
        };
        assert_eq!(
            serde_json::from_str::<ModelCompleteParams>(&serde_json::to_string(&req).unwrap())
                .unwrap(),
            req
        );

        let chunk = StreamChunk::Thought("plan".into());
        assert_eq!(
            serde_json::from_str::<StreamChunk>(&serde_json::to_string(&chunk).unwrap()).unwrap(),
            chunk
        );

        let done = ModelCompleteResult {
            reply: ModelReply { text: "hi".into(), ms: 12, ..Default::default() },
        };
        assert_eq!(
            serde_json::from_str::<ModelCompleteResult>(&serde_json::to_string(&done).unwrap())
                .unwrap(),
            done
        );

        // Verify JSON Schema exports core::rpc contract methods, manifest models, and capabilities.
        let schema = protocol_schema();
        assert_eq!(schema["rpc_version"], CORE_PLUGIN_RPC_VERSION);
        let caps = schema["capability"]["enum"].as_array().unwrap();
        assert!(caps.iter().any(|v| v == "models"));
        let manifest_props = schema["manifest"]["properties"].as_object().unwrap();
        assert!(manifest_props.contains_key("models"));
        let rpc_str = serde_json::to_string(&schema["rpc_methods"]).unwrap();
        for tok in ["model/complete", "event/handle", "tools/call", "plugin_state_patch", "retry"] {
            assert!(rpc_str.contains(tok), "missing schema token '{tok}'");
        }
        let _ = CallbackMode::Observe;
        let _ = ModelDecl::default();
    }

    #[tokio::test] // allow_core_test
    async fn state_patch_wire_and_context_apply_behaviors() {
        // 1. Wire round-trip for EventHandleResult.patch and schema exposure.
        let patch = StatePatch {
            prepend_system: Some("PRE".into()),
            append_system: Some("APP".into()),
            allow_tools: Some(vec!["keep".into()]),
            deny_tools: Some(vec!["drop".into()]),
            replace_messages: Some(vec![Message::user("compacted")]),
            plugin_state_patch: std::collections::BTreeMap::from([("p.k".into(), json!(42))]),
            ..Default::default()
        };
        let wire_res = EventHandleResult { patch: Some(patch.clone()), ..Default::default() };
        let rt: EventHandleResult =
            serde_json::from_str(&serde_json::to_string(&wire_res).unwrap()).unwrap();
        assert_eq!(rt, wire_res);

        // 2. State::apply_patch applies system_prompt, allow/deny_tools, plugin_state_patch, and
        //    replace_messages directly.
        let mut ctx = Context::default();
        ctx.set_system_prompt("BASE");
        ctx.tool(Func::tool(spec_t("keep"), |_| async { Ok(Output::text("ok")) }));
        ctx.tool(Func::tool(spec_t("drop"), |_| async { Ok(Output::text("ok")) }));
        ctx.tool(Func::tool(spec_t("other"), |_| async { Ok(Output::text("ok")) }));
        let __ts: Vec<_> = ctx.funcs.iter().filter_map(|f| f.tool_schema().cloned()).collect();
        let __sp = ctx.system_prompt();
        ctx.update_turn_state(|s| {
            s.tool_specs = __ts;
            s.system_prompt = __sp;
        });
        ctx.update_turn_state(|s| {
            s.apply_patch(StatePatch {
                prepend_system: Some("TOP".into()),
                append_system: Some("BOT".into()),
                allow_tools: Some(vec!["keep".into(), "drop".into()]),
                deny_tools: Some(vec!["drop".into()]),
                plugin_state_patch: std::collections::BTreeMap::from([(
                    "patcher.ready".into(),
                    json!(true),
                )]),
                replace_messages: Some(vec![Message::user("trimmed")]),
                ..Default::default()
            })
        });
        assert_eq!(ctx.turn_state().system_prompt, "TOP\nBASE\nBOT");
        assert_eq!(ctx.plugin_state_get("patcher.ready").as_ref(), Some(&json!(true)));
        let names: Vec<String> = ctx
            .turn_state()
            .tool_specs
            .iter()
            .filter_map(|v| v["name"].as_str().map(str::to_string))
            .collect();
        assert_eq!(names, vec!["keep"]);
        assert_eq!(*ctx.turn_state().messages, vec![Message::user("trimmed")]);
    }

    #[tokio::test]
    async fn emit_msg_targets_wire_and_capability_gating() {
        // 1. Wire compatibility: omitted targets defaults to empty; non-empty round-trips.
        let legacy: EmitMsg = serde_json::from_value(json!({
            "kind": "ping",
            "payload": {"k": 1},
            "priority": 2
        }))
        .unwrap();
        assert!(legacy.targets.is_empty());
        let encoded_legacy = serde_json::to_value(&legacy).unwrap();
        assert!(encoded_legacy.get("targets").is_none());

        let targeted = EmitMsg {
            kind: "ping".into(),
            payload: json!({"k": 2}),
            parts: Vec::new(),
            priority: 0,
            targets: vec!["http://peer/events".into()],
        };
        let round: EmitMsg =
            serde_json::from_value(serde_json::to_value(&targeted).unwrap()).unwrap();
        assert_eq!(round.targets, vec!["http://peer/events".to_string()]);

        // 2. Real OOP child subprocess emitting event/emit with `targets` via ExecPlugins -> EmitRouter.
        let tmp = tempfile::tempdir().unwrap();
        let pdir = tmp.path().join("oop_tgt");
        std::fs::create_dir_all(&pdir).unwrap();
        let script = pdir.join("oop_emit_targets.sh");
        std::fs::write(
        &script,
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"plugin_name":"oop_tgt","has_background_source":true}}\n' "$id"
      ;;
    *'"method":"event/handle"'*)
      printf '{"jsonrpc":"2.0","method":"event/emit","params":{"kind":"forbidden.ev","payload":{},"targets":["http://oop/bad"]}}\n'
      printf '{"jsonrpc":"2.0","method":"event/emit","params":{"kind":"net.out","payload":{"from":"oop"},"targets":["http://oop/good"]}}\n'
      printf '{"jsonrpc":"2.0","method":"event/emit","params":{"kind":"shutdown","payload":null,"targets":["self"]}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      ;;
    *'"method":"plugin/shutdown"'*)
      exit 0
      ;;
  esac
done
"#,
    )
    .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).unwrap();
        }
        let manifest = pdir.join("plugin.toml");
        std::fs::write(
        &manifest,
        format!(
            "name = \"oop_tgt\"\nversion = \"0.1.0\"\nrpc_version = 1\nhandshake = true\nhas_background_source = true\ncmd = [\"{}\"]\n\n[[callbacks]]\npattern = \"app.start\"\nmode = \"blocking\"\nstate = \"none\"\n\n[capabilities]\nallow = [\"events.blocking\", \"events.emit\"]\nemit_allow = [\"net.out\", \"shutdown\"]\n",
            script.display()
        ),
    )
    .unwrap();
        let cfg = tmp.path().join("config.toml");
        std::fs::write(
        &cfg,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.oop_tgt]\nallow = [\"events.blocking\", \"events.emit\"]\nemit_allow = [\"net.out\", \"shutdown\"]\n",
            pdir.display()
        ),
    )
    .unwrap();

        let oop_routed = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let oop_c = oop_routed.clone();
        let specs = load_plugins_from_config(Some(&cfg)).unwrap();
        let mut oop = ExecPlugins::from_specs(specs);
        oop.prepare().await.unwrap();

        let mut oop_ctx = Context::default();
        oop_ctx.on_emit("http", move |inp, _| {
            let oop_c = oop_c.clone();
            async move {
                oop_c.lock().unwrap().push((inp.name, inp.event.payload));
                Ok(Output::default())
            }
        });
        oop.register(&mut oop_ctx);
        oop_ctx.run().await.unwrap();

        assert_eq!(
            *oop_routed.lock().unwrap(),
            vec![("http://oop/good".into(), json!({"from": "oop"}))]
        );
    }
}

#[tokio::test]
async fn host_adapters_implement_core_plugin_trait() {
    use impromptu_core::plugin::PluginSpec;
    use impromptu_core::{Context, Event, Plugin};
    use impromptu_services::plugin_host::{
        DesiredPluginEntry, DesiredPluginSource, EmitSink, PluginHost, PluginHostConfig,
    };
    use impromptu_turn::plugin::ExecPlugins;
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Duration;

    let oop = ExecPlugins::default();
    assert_eq!(Plugin::name(&oop), "exec_plugins");

    struct EmptyDesired;
    impl DesiredPluginSource for EmptyDesired {
        fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
            Ok(Vec::new())
        }
        fn ensure_tables(&self, _spec: &PluginSpec) -> Result<(), String> {
            Ok(())
        }
    }
    struct NoopEmit;
    impl EmitSink for NoopEmit {
        fn emit_plugin_event(&self, _plugin: &str, _ev: Event) -> Result<(), String> {
            Ok(())
        }
    }
    let host = PluginHost::new(
        PluginHostConfig {
            tick_interval: Duration::from_millis(50),
            ..PluginHostConfig::default()
        },
        Arc::new(EmptyDesired),
        Arc::new(NoopEmit),
        None,
    );
    assert_eq!(Plugin::name(&host), "plugin_host");

    let mut ctx = Context::default();
    ctx.install(&oop).unwrap();
    assert!(ctx.install(&oop).is_err(), "duplicate ExecPlugins::register must fail");
    ctx.install(&host).unwrap();

    assert!(ctx.extensions.get::<PluginHost>().is_some());

    ctx.source(|q, _| async move {
        q.push(Event::new("shutdown", json!({})));
    });
    tokio::time::timeout(Duration::from_secs(3), ctx.run()).await.unwrap().unwrap();
}

#[tokio::test]
async fn oop_v1_state_get_and_state_patch_upsert_delete_namespace_and_c0_parity() {
    // Real OOP child subprocess over stdio JSON-RPC: bidirectional `state/get` (own ok, foreign
    // Forbidden under `state = "own"`) + `state_patch` upsert (`Some`) and delete (`null`), plus
    // foreign `state_patch` key rejection.
    let tmp = tempfile::tempdir().unwrap();
    let pdir = tmp.path().join("oop_kv");
    std::fs::create_dir_all(&pdir).unwrap();
    let script = pdir.join("oop_kv.sh");
    std::fs::write(
        &script,
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"plugin_name":"oop_kv"}}\n' "$id"
      ;;
    *'"method":"event/handle"'*)
      printf '{"jsonrpc":"2.0","id":"sg1","method":"state/get","params":{"key":"oop_kv.seed"}}\n'
      IFS= read -r r1 || exit 1
      case "$r1" in *'"value":41'*) ;; *) exit 2 ;; esac
      printf '{"jsonrpc":"2.0","id":"sg2","method":"state/get","params":{"key":"foreign.secret"}}\n'
      IFS= read -r r2 || exit 1
      case "$r2" in *'"error":'*) ;; *) exit 3 ;; esac
      case "$line" in
        *'"mode":"bad_patch"'*)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"state_patch":{"foreign.secret":"pwned"}}}\n' "$id"
          ;;
        *)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"state_patch":{"oop_kv.seed":42,"oop_kv.obsolete":null,"oop_kv.checked_forbidden":true}}}\n' "$id"
          ;;
      esac
      ;;
    *'"method":"plugin/shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      exit 0
      ;;
  esac
done
"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
    }
    std::fs::write(
        pdir.join("plugin.toml"),
        format!(
            "name = \"oop_kv\"\nversion = \"0.1.0\"\nrpc_version = 1\nhandshake = true\ncmd = [\"{}\"]\n\n[[callbacks]]\npattern = \"kv.step\"\nmode = \"blocking\"\nstate = \"own\"\n\n[capabilities]\nallow = [\"events.blocking\"]\n",
            script.display()
        ),
    )
    .unwrap();
    let cfg = tmp.path().join("cfg.toml");
    std::fs::write(
        &cfg,
        format!(
            "[plugins]\npaths = [\"{}\"]\n[plugins.oop_kv]\nallow = [\"events.blocking\"]\n",
            pdir.display()
        ),
    )
    .unwrap();
    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();
    let mut octx = Context::new();
    octx.plugin_state_insert("oop_kv.seed", json!(41));
    octx.plugin_state_insert("oop_kv.obsolete", json!("old"));
    octx.plugin_state_insert("foreign.secret", json!("keep"));
    octx.install(&oop).unwrap();

    let (q, stop) =
        (impromptu_core::EventQueue::default(), impromptu_core::CancellationToken::new());
    // Foreign state_patch write is rejected and leaves state untouched (C0).
    let err = octx
        .dispatch_turn_event(Event::new("kv.step", json!({"mode": "bad_patch"})), 1, &q, &stop)
        .await;
    assert!(err.is_err(), "foreign state_patch must fail: {err:?}");
    assert_eq!(octx.plugin_state_get("oop_kv.seed"), Some(json!(41)));
    assert_eq!(octx.plugin_state_get("foreign.secret"), Some(json!("keep")));

    // Valid own-namespace state_patch commits upsert + None deletion atomically.
    octx.dispatch_turn_event(Event::new("kv.step", json!({"mode": "ok"})), 2, &q, &stop)
        .await
        .unwrap();
    assert_eq!(octx.plugin_state_get("oop_kv.seed"), Some(json!(42)));
    assert_eq!(octx.plugin_state_get("oop_kv.obsolete"), None);
    assert_eq!(octx.plugin_state_get("oop_kv.checked_forbidden"), Some(json!(true)));
    assert_eq!(octx.plugin_state_get("foreign.secret"), Some(json!("keep")));
}

#[tokio::test]
async fn plugin_builder_stateful_tools_and_ownership_oop() {
    use impromptu_core::plugin::{CallbackDecl, CallbackMode, EventParams};
    use impromptu_core::rpc::{RpcError, RpcPeer, RpcRegistry};
    use impromptu_core::{Func, Output};
    use impromptu_turn::plugin::rpc::{StateGetParams, StateGetResult};
    use impromptu_turn::plugin::{EventHandleResult, PluginBuilder, ToolCallResult};
    use impromptu_turn::{StatePatch, TurnState};
    use std::time::Duration;

    let build_plugin = || {
        let b = PluginBuilder::new("kv_plug").version("0.1.0");
        let slot = b.slot().clone();
        let tool_fn = Func::tool_with_state(
            json!({
                "name": "kv_bump",
                "description": "reads own state, verifies foreign hidden, patches own state",
                "parameters": { "type": "object" },
            }),
            |inp, st| async move {
                assert!(inp.ctx().is_none(), "PluginBuilder must not expose unfiltered ctx");
                let st = st.expect("StateFn must be provided in OOP");
                assert!(
                    st("foreign.secret".into()).await.is_err(),
                    "foreign key read must error in OOP"
                );
                if inp.payload()["bad_write"].as_bool() == Some(true) {
                    return Ok(Output::text("bad").with_state_put("foreign.secret", json!("pwned")));
                }
                let n =
                    st("kv_plug.count".into()).await.unwrap().and_then(|v| v.as_i64()).unwrap_or(0)
                        + 1;
                Ok(Output::text(format!("count={n}"))
                    .with_state_put("kv_plug.count", json!(n))
                    .with_state_delete("kv_plug.drop"))
            },
        );
        b.tool_func(tool_fn)
            .callback(CallbackDecl {
                pattern: "kv.evt".into(),
                mode: CallbackMode::Blocking,
                ..Default::default()
            })
            .on_event_handle(move |params: EventParams| {
                let slot = slot.clone();
                async move {
                    assert!(slot.state_get("foreign.secret").await.is_err());
                    let mut res = EventHandleResult::default();
                    match params.payload["mode"].as_str().unwrap_or("ok") {
                        "bad_state_patch" => {
                            res.state_patch.insert("foreign.secret".into(), Some(json!("no")));
                        }
                        "bad_directive_patch" => {
                            res.patch = Some(StatePatch {
                                plugin_state_patch: std::collections::BTreeMap::from([(
                                    "foreign.secret".into(),
                                    json!("no"),
                                )]),
                                ..Default::default()
                            });
                        }
                        "bad_next" => {
                            let mut next = TurnState::default();
                            next.plugin_state.insert("foreign.secret".into(), json!("no"));
                            res.next = Some(next);
                        }
                        _ => {
                            let cur: Option<serde_json::Value> =
                                slot.state_get("kv_plug.count").await?;
                            let n = cur.and_then(|v| v.as_i64()).unwrap_or(0);
                            res.state_patch.insert("kv_plug.count".into(), Some(json!(n + 10)));
                        }
                    }
                    Ok(res)
                }
            })
    };

    // OOP mode: run `PluginBuilder` over duplex NDJSON RPC, servicing `state/get` with host
    // ownership filtering, and verify `tools/call` + state_patch.
    let (host_side, plugin_side) = tokio::io::duplex(64 * 1024);
    let (pr, pw) = tokio::io::split(plugin_side);
    let (hr, hw) = tokio::io::split(host_side);
    let oop_state = std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::from([
        ("kv_plug.count".to_string(), json!(4)),
        ("kv_plug.drop".to_string(), json!("bye")),
        ("foreign.secret".to_string(), json!("safe")),
    ])));
    let oop_state_srv = std::sync::Arc::clone(&oop_state);
    let plugin_task =
        tokio::spawn(
            async move { build_plugin().serve_io(tokio::io::BufReader::new(pr), pw).await },
        );
    let mut reg = RpcRegistry::new();
    reg.register_rpc(
        impromptu_turn::plugin::rpc::METHOD_STATE_GET,
        move |params: StateGetParams| {
            let st = std::sync::Arc::clone(&oop_state_srv);
            async move {
                let key = params.key.as_str();
                if key != "kv_plug" && !key.starts_with("kv_plug.") {
                    return Err(RpcError::new(-32602, "unowned key"));
                }
                let value = st.lock().unwrap().get(key).cloned();
                Ok(StateGetResult { value })
            }
        },
    )
    .unwrap();
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, reg);
    peer.call(
        impromptu_turn::plugin::rpc::METHOD_PLUGIN_HELLO,
        json!({ "rpc_version": 1, "host_version": "0.4.0", "config": {} }),
        Some(Duration::from_secs(2)),
        None,
    )
    .await
    .unwrap();
    let res: ToolCallResult = serde_json::from_value(
        peer.call(
            impromptu_turn::plugin::rpc::METHOD_TOOLS_CALL,
            json!({ "name": "kv_bump", "args": {}, "turn": 1 }),
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(res.text.as_deref(), Some("count=5"));
    assert_eq!(res.state_patch.get("kv_plug.count"), Some(&Some(json!(5))));
    assert_eq!(res.state_patch.get("kv_plug.drop"), Some(&None));
    assert!(!res.state_patch.contains_key("foreign.secret"));

    let _ = peer
        .notify(impromptu_turn::plugin::rpc::METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" }))
        .await;
    peer.close();
    drop(peer);
    plugin_task.await.unwrap().unwrap();
}

#[test] // allow_core_test
fn validate_manifest_tables_validates_sibling_file_names() {
    use impromptu_core::plugin::{
        validate_manifest_tables, TableAccess, TableAccessDecl, TableColDecl, TableDecl, TableItem,
    };

    let valid = validate_manifest_tables(
        "demo",
        vec![
            TableItem::Access(TableAccessDecl {
                name: "quota_profiles".into(),
                access: TableAccess::Read,
                file: Some("telemetry.db".into()),
            }),
            TableItem::Decl(TableDecl {
                name: "demo_items".into(),
                primary_key: "id".into(),
                columns: vec![TableColDecl {
                    name: "id".into(),
                    ty: "text".into(),
                    nullable: false,
                }],
                file: Some("demo.db".into()),
                ..Default::default()
            }),
        ],
    )
    .unwrap();
    assert_eq!(valid.0.len(), 1);
    assert_eq!(valid.1[0].file.as_deref(), Some("telemetry.db"));

    for bad in ["", "  ", "../evil.db", "sub/evil.db", "telemetry.db-wal", ".hidden.db"] {
        assert!(
            validate_manifest_tables(
                "demo",
                vec![TableItem::Access(TableAccessDecl {
                    name: "quota_profiles".into(),
                    access: TableAccess::Read,
                    file: Some(bad.into()),
                })],
            )
            .is_err(),
            "expected invalid file '{bad}' to be rejected on TableAccessDecl"
        );
        assert!(
            validate_manifest_tables(
                "demo",
                vec![TableItem::Decl(TableDecl {
                    name: "demo_items".into(),
                    primary_key: "id".into(),
                    columns: vec![TableColDecl {
                        name: "id".into(),
                        ty: "text".into(),
                        nullable: false,
                    }],
                    file: Some(bad.into()),
                    ..Default::default()
                })],
            )
            .is_err(),
            "expected invalid file '{bad}' to be rejected on TableDecl"
        );
    }
}

#[test]
fn omnibox_sources_manifest_validation_and_builtin_manifests() {
    use impromptu_core::plugin::load_spec_from_path_with_default_grant;

    let dir = TempDir::new().unwrap();

    // Valid manifest with [[commands]] and [[objects]]
    let ok_toml = r#"
name = "acme_notes"
version = "0.1.0"
rpc_version = 1
cmd = ["sh", "-c", "true"]

[[commands]]
id = "acme.new"
title = "New Acme Note"
kind = "widget_action"
target = "acme-panel"
category = "commands"
aliases = ["note", "/note"]
default_enabled = true

[[objects]]
id = "notes"
title = "Acme Notes"
category = "objects"
prefix = "@"
default_enabled = true
tags = ["acme-note"]
action_kind = "insert_mention"
mention = "@note:{id}"
"#;
    let ok_dir = dir.path().join("ok_plug");
    write_fixture_file(&ok_dir.join("plugin.toml"), ok_toml);
    let spec = load_spec_from_path_with_default_grant(&ok_dir, None, true)
        .expect("valid omnibox manifest");
    assert_eq!(spec.commands.len(), 1);
    assert_eq!(spec.commands[0].category.as_deref(), Some("commands"));
    assert_eq!(spec.objects.len(), 1);
    assert_eq!(spec.objects[0].id, "notes");
    assert_eq!(spec.objects[0].prefix.as_deref(), Some("@"));

    // Invalid duplicate [[objects]] id & bad command prefix
    for (idx, bad_toml) in [
        r#"
name = "bad_dup"
cmd = ["sh", "-c", "true"]
[[objects]]
id = "s1"
title = "One"
[[objects]]
id = "s1"
title = "Dup"
"#,
        r#"
name = "bad_prefix"
cmd = ["sh", "-c", "true"]
[[objects]]
id = "s1"
title = "One"
prefix = "??"
"#,
    ]
    .iter()
    .enumerate()
    {
        let bdir = dir.path().join(format!("bad_{idx}"));
        write_fixture_file(&bdir.join("plugin.toml"), bad_toml);
        assert!(
            load_spec_from_path_with_default_grant(&bdir, None, true).is_err(),
            "expected validation failure for:\n{bad_toml}"
        );
    }

    // When running under Cargo (full workspace tree present), also validate built-in manifests.
    if let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") {
        let root = std::path::Path::new(&manifest_dir).parent().unwrap();
        for (plug, min_cmds, min_objs) in [("skills", 1, 1), ("models", 1, 1), ("feedback", 2, 1)] {
            let pdir = root.join("plugins").join(plug);
            if pdir.join("plugin.toml").is_file() {
                let s = load_spec_from_path_with_default_grant(&pdir, None, true)
                    .unwrap_or_else(|e| panic!("{plug} manifest validate: {e}"));
                assert!(
                    s.commands.len() >= min_cmds,
                    "{plug} expected >= {min_cmds} commands, got {}",
                    s.commands.len()
                );
                assert!(
                    s.objects.len() >= min_objs,
                    "{plug} expected >= {min_objs} objects, got {}",
                    s.objects.len()
                );
            }
        }
    }
}

#[tokio::test] // allow_core_test
async fn oop_plugin_hello_projects_commands_and_objects() {
    use impromptu_core::plugin::PluginSpec;
    use impromptu_services::plugin_host::{
        DesiredPluginEntry, DesiredPluginSource, EmitSink, PluginHost, PluginHostConfig,
        PluginRuntimeStatus,
    };
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("acme_notes");
    let script = pdir.join("acme.sh");
    write_fixture_file(
        &script,
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"acme_notes","commands":[{"id":"acme.open","title":"Open Acme Notes","kind":"focus_pane","target":"notes","aliases":["/acme"]}],"objects":[{"id":"note-1","title":"Alpha Note","subtitle":"Note #1","mention":"@note:alpha","action_kind":"insert_mention","keywords":["alpha"]}]}}\n' "$id"
      ;;
    *'"method":"plugin/shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      exit 0
      ;;
  esac
done
"#,
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    write_fixture_file(
        &pdir.join("plugin.toml"),
        "name = \"acme_notes\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"./acme.sh\"]\nhandshake = true\n[capabilities]\nallow = [\"widgets\"]\n",
    );
    let cfg_path = dir.path().join("config.toml");
    write_fixture_file(&cfg_path, "[plugins.acme_notes]\nallow = [\"widgets\"]\n");

    struct OneDesired(PathBuf);
    impl DesiredPluginSource for OneDesired {
        fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
            Ok(vec![DesiredPluginEntry {
                name: "acme_notes".into(),
                path: self.0.clone(),
                enabled: true,
                removed: false,
                source: "test".into(),
            }])
        }
        fn ensure_tables(&self, _spec: &PluginSpec) -> Result<(), String> {
            Ok(())
        }
    }
    struct QuietHostSink;
    impl EmitSink for QuietHostSink {
        fn emit_status(&self, _st: &PluginRuntimeStatus) -> Result<(), String> {
            Ok(())
        }
        fn emit_plugin_event(&self, _plugin: &str, _ev: Event) -> Result<(), String> {
            Ok(())
        }
    }

    let host = Arc::new(PluginHost::new(
        PluginHostConfig { cfg_path: Some(cfg_path), ..PluginHostConfig::default() },
        Arc::new(OneDesired(pdir)),
        Arc::new(QuietHostSink),
        None,
    ));
    let stop = CancellationToken::new();
    let h_loop = Arc::clone(&host).spawn_loop(stop.clone());

    let dl = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if host.command_descriptors().iter().any(|c| c.id == "acme.open") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < dl,
            "timed out waiting for acme_notes hello; statuses={:?}",
            host.statuses()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let cmds = host.command_descriptors();
    let cmd = cmds.iter().find(|c| c.id == "acme.open").expect("acme.open");
    assert_eq!(cmd.plugin, "acme_notes");

    let objs = host.object_descriptors();
    let obj = objs.iter().find(|o| o.id == "note-1").expect("note-1");
    assert_eq!(obj.plugin, "acme_notes");
    assert_eq!(obj.title, "Alpha Note");
    assert_eq!(obj.mention.as_deref(), Some("@note:alpha"));

    stop.cancel();
    let _ = h_loop.await;
}

#[tokio::test] // allow_core_test
async fn plugin_host_broadcast_event_validates_emits_preserves_inbox_and_passes_store_target() {
    use impromptu_core::plugin::PluginSpec;
    use impromptu_services::plugin_host::{
        DesiredPluginEntry, DesiredPluginSource, EmitSink, PluginHost, PluginHostConfig,
        PluginRuntimeStatus,
    };
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    let dir = TempDir::new().unwrap();
    let emitter_dir = dir.path().join("emitter");
    let sink_dir = dir.path().join("relay_sink");
    let unpriv_dir = dir.path().join("unpriv");
    std::fs::create_dir_all(&emitter_dir).unwrap();
    std::fs::create_dir_all(&sink_dir).unwrap();
    std::fs::create_dir_all(&unpriv_dir).unwrap();

    let host_log = dir.path().join("emitter_host.log");
    let relay_log = dir.path().join("relay_received.log");
    let emitter_calls = dir.path().join("emitter_calls.log");

    // 1. `emitter`: allowed `events.emit` with `emit_allow = ["relay.*", "models.refresh",
    //    "store.commit.apply", "inbox.ping"]`. On `models.refresh`:
    //    - sends an out-of-band `host/emit` (`inbox.ping`) which MUST reach `EmitSink` (never
    //      stolen/dropped by `broadcast_event`),
    //    - returns direct `res.emit` entries covering: valid untrimmed `" relay.ok "`, valid
    //      `targets: ["self"]` (`relay.self_ok`), self-kind with whitespace `" models.refresh "`
    //      (must NOT self-loop), forbidden `store.commit.apply`, disallowed `blocked.kind`, and
    //      non-self `targets: ["other_agent"]` (`relay.targeted`, must NOT broadcast locally).
    let emitter_sh = emitter_dir.join("emitter.sh");
    write_fixture_file(
        &emitter_sh,
        &format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"plugin/hello"'*)
      printf '%s\n' "$line" > '{host_log}'
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"emitter","version":"0.1.0","events":[{{"pattern":"models.refresh","mode":"blocking"}}]}}}}\n' "$id"
      ;;
    *'"event/handle"'*)
      printf 'hit\n' >> '{emitter_calls}'
      printf '{{"jsonrpc":"2.0","method":"event/emit","params":{{"kind":"inbox.ping","payload":{{"n":7}}}}}}\n'
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"emit":[{{"kind":" relay.ok ","payload":{{"step":1}}}},{{"kind":"relay.self_ok","payload":{{"step":2}},"targets":["self"]}},{{"kind":" models.refresh ","payload":{{}}}},{{"kind":"store.commit.apply","payload":{{}}}},{{"kind":"blocked.kind","payload":{{}}}},{{"kind":"relay.targeted","payload":{{}},"targets":["other_agent"]}}]}}}}\n' "$id"
      ;;
    *'"plugin/shutdown"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
      exit 0
      ;;
  esac
done
"#,
            host_log = host_log.display(),
            emitter_calls = emitter_calls.display(),
        ),
    );

    // 2. `relay_sink`: subscribes to `*` (except `models.refresh` by filtering in script) so any
    //    leaked `store.commit.apply`, `blocked.kind`, `relay.targeted`, or `unpriv.leaked` fails.
    let sink_sh = sink_dir.join("sink.sh");
    write_fixture_file(
        &sink_sh,
        &format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"plugin/hello"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"relay_sink","version":"0.1.0","events":[{{"pattern":"relay.*","mode":"blocking"}},{{"pattern":"store.commit.apply","mode":"blocking"}},{{"pattern":"blocked.kind","mode":"blocking"}},{{"pattern":"unpriv.leaked","mode":"blocking"}},{{"pattern":"inbox.ping","mode":"blocking"}}]}}}}\n' "$id"
      ;;
    *'"event/handle"'*)
      kind=$(printf '%s' "$line" | sed -n 's/.*"kind":"\([^"]*\)".*/\1/p')
      printf '%s\n' "$kind" >> '{relay_log}'
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"emit":[{{"kind":"relay.second_hop","payload":{{}}}}]}}}}\n' "$id"
      ;;
    *'"plugin/shutdown"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
      exit 0
      ;;
  esac
done
"#,
            relay_log = relay_log.display(),
        ),
    );

    // 3. `unpriv`: no `events.emit` capability; direct `res.emit` must be rejected.
    let unpriv_sh = unpriv_dir.join("unpriv.sh");
    write_fixture_file(
        &unpriv_sh,
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"unpriv","version":"0.1.0","events":[{"pattern":"models.refresh","mode":"blocking"}]}}\n' "$id"
      ;;
    *'"event/handle"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"emit":[{"kind":"unpriv.leaked","payload":{}}]}}\n' "$id"
      ;;
    *'"plugin/shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      exit 0
      ;;
  esac
done
"#,
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for sh in [&emitter_sh, &sink_sh, &unpriv_sh] {
            std::fs::set_permissions(sh, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    write_fixture_file(
        &emitter_dir.join("plugin.toml"),
        "name = \"emitter\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"./emitter.sh\"]\nhandshake = true\nemits = [\"relay.*\", \"models.refresh\", \"store.commit.apply\", \"inbox.ping\"]\n[capabilities]\nallow = [\"events.blocking\", \"events.emit\"]\n",
    );
    write_fixture_file(
        &sink_dir.join("plugin.toml"),
        "name = \"relay_sink\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"./sink.sh\"]\nhandshake = true\nemits = [\"relay.*\"]\n[capabilities]\nallow = [\"events.blocking\", \"events.emit\"]\n",
    );
    write_fixture_file(
        &unpriv_dir.join("plugin.toml"),
        "name = \"unpriv\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"./unpriv.sh\"]\nhandshake = true\n[capabilities]\nallow = [\"events.blocking\"]\n",
    );
    let cfg_path = dir.path().join("config.toml");
    write_fixture_file(
        &cfg_path,
        "[plugins.emitter]\nallow = [\"events.blocking\", \"events.emit\"]\nemit_allow = [\"relay.*\", \"models.refresh\", \"store.commit.apply\", \"inbox.ping\"]\n[plugins.relay_sink]\nallow = [\"events.blocking\", \"events.emit\"]\n[plugins.unpriv]\nallow = [\"events.blocking\"]\n",
    );

    struct ThreeDesired(Vec<(String, PathBuf)>);
    impl DesiredPluginSource for ThreeDesired {
        fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
            Ok(self
                .0
                .iter()
                .map(|(name, path)| DesiredPluginEntry {
                    name: name.clone(),
                    path: path.clone(),
                    enabled: true,
                    removed: false,
                    source: "test".into(),
                })
                .collect())
        }
        fn ensure_tables(&self, _spec: &PluginSpec) -> Result<(), String> {
            Ok(())
        }
    }
    struct RecordingSink(std::sync::Mutex<Vec<(String, String, serde_json::Value)>>);
    impl EmitSink for RecordingSink {
        fn emit_status(&self, _st: &PluginRuntimeStatus) -> Result<(), String> {
            Ok(())
        }
        fn emit_plugin_event(&self, plugin: &str, ev: Event) -> Result<(), String> {
            self.0.lock().unwrap().push((plugin.to_string(), ev.kind, ev.payload));
            Ok(())
        }
    }

    let expected_store = dir.path().join("primary_store.db").to_string_lossy().into_owned();
    let mut extra_env = std::collections::BTreeMap::new();
    extra_env.insert("IMP_STORE_PATH".into(), expected_store.clone());
    let sink = Arc::new(RecordingSink(std::sync::Mutex::new(Vec::new())));
    let host = Arc::new(PluginHost::new(
        PluginHostConfig {
            cfg_path: Some(cfg_path),
            lock_path: Some(dir.path().join("host.lock")),
            extra_env,
            ..PluginHostConfig::default()
        },
        Arc::new(ThreeDesired(vec![
            ("emitter".into(), emitter_dir),
            ("relay_sink".into(), sink_dir),
            ("unpriv".into(), unpriv_dir),
        ])),
        sink.clone(),
        None,
    ));
    let stop = CancellationToken::new();
    let h_loop = Arc::clone(&host).spawn_loop(stop.clone());

    // Cold-start `broadcast_event` reconciles once and delivers to `emitter` + `unpriv`.
    let delivered = host
        .broadcast_event("models.refresh", serde_json::json!({ "request_seq": 42 }), Some(&stop))
        .await;
    assert_eq!(delivered, 2, "expected emitter + unpriv delivery");

    // Verify OOP `plugin/register` received `host.store_target` populated from `IMP_STORE_PATH`.
    let reg_line = std::fs::read_to_string(&host_log).unwrap();
    let reg_json: serde_json::Value = serde_json::from_str(reg_line.trim()).unwrap();
    assert_eq!(
        reg_json["params"]["host"]["store_target"].as_str(),
        Some(expected_store.as_str()),
        "HostContext.store_target must be forwarded to OOP plugins: {reg_json}"
    );

    // Trimmed `" models.refresh "` must NOT self-loop onto `emitter`.
    let hits: Vec<String> =
        std::fs::read_to_string(&emitter_calls).unwrap().lines().map(str::to_string).collect();
    assert_eq!(hits, vec!["hit"]);

    // Only validated untargeted (`relay.ok`, trimmed) and local-`self` (`relay.self_ok`) first-hop
    // direct emits reach `relay_sink`; `store.commit.apply`, `blocked.kind`, `relay.targeted`,
    // `unpriv.leaked`, `inbox.ping`, and 2nd-hop `relay.second_hop` must NOT be relayed.
    let relayed: Vec<String> =
        std::fs::read_to_string(&relay_log).unwrap().lines().map(str::to_string).collect();
    assert_eq!(relayed, vec!["relay.ok", "relay.self_ok"]);

    // Out-of-band `host/emit` (`inbox.ping`) MUST reach `EmitSink` via `spawn_emit_drain_task`.
    let dl = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let got = sink.0.lock().unwrap().clone();
        if got.iter().any(|(p, k, v)| p == "emitter" && k == "inbox.ping" && v["n"] == 7) {
            break;
        }
        assert!(tokio::time::Instant::now() < dl, "inbox.ping dropped before EmitSink: {got:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    stop.cancel();
    let _ = h_loop.await;
}

#[test]
fn core_and_host_share_builtin_registry_and_validate_hello_methods() {
    use impromptu_core::plugin::builder::PluginBuilder as CorePluginBuilder;
    use impromptu_core::plugin::inproc::{
        lookup_builtin_plugin as core_lookup, register_builtin_plugin as core_register,
        BuiltinEntry as CoreBuiltinEntry,
    };
    use impromptu_core::plugin::{
        lookup_builtin_plugin as host_lookup, register_builtin_plugin as host_register,
        BuiltinEntry as HostBuiltinEntry,
    };
    use impromptu_turn::plugin::validate_hello_methods;
    use std::sync::Arc;

    // Cross-crate validate_hello_methods passes on core PluginBuilder::method_specs().
    let core_specs = CorePluginBuilder::new("turn")
        .version("0.1.0")
        .on_tool_call(|_, _| async { Ok(Default::default()) })
        .on_config_reload(|_| async { Ok(Default::default()) })
        .on_event_handle(|_| async { Ok(Default::default()) })
        .on_event_observe(|_| async { Ok(()) })
        .method_specs()
        .unwrap();
    for required in [
        "plugin/hello",
        "tools/list",
        "tools/call",
        "config/reload",
        "event/handle",
        "event/observe",
    ] {
        assert!(
            core_specs.iter().any(|m| m.method == required),
            "missing required method '{required}' in core PluginBuilder specs"
        );
    }
    validate_hello_methods("turn", &core_specs).unwrap();

    // Core and host share one BuiltinRegistry singleton bidirectionally.
    core_register(CoreBuiltinEntry {
        name: "shared_core_to_host".into(),
        default_bins: vec!["shared-c2h".into()],
        manifest_toml: None,
        factory: Arc::new(|_launch, _reader, _writer| Box::pin(async { Ok(()) })),
    });
    assert!(host_lookup("shared_core_to_host").is_some());

    host_register(HostBuiltinEntry {
        name: "shared_host_to_core".into(),
        default_bins: vec!["shared-h2c".into()],
        manifest_toml: None,
        factory: Arc::new(|_launch, _reader, _writer| Box::pin(async { Ok(()) })),
    });
    assert!(core_lookup("shared_host_to_core").is_some());
}

#[tokio::test]
async fn turn_config_effort_and_trusted_ceiling_clamping() {
    use impromptu_core::{CancellationToken, Context, Event, Output};
    use impromptu_turn::{
        ChunkSink, Message, Model, ModelReply, ReasoningEffort, TokenJob, Turn, TurnConfig,
    };
    use std::sync::{Arc, Mutex};

    struct CaptureEffortModel(Mutex<Vec<Option<ReasoningEffort>>>);
    #[async_trait::async_trait]
    impl Model for CaptureEffortModel {
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[Value],
            _on_chunk: ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            unreachable!("complete_with_effort should be called")
        }
        async fn complete_with_effort(
            &self,
            _messages: &[Message],
            _tools: &[Value],
            effort: Option<ReasoningEffort>,
            _cancel: CancellationToken,
            _on_chunk: ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            self.0.lock().unwrap().push(effort);
            common::reply_text("ok")
        }
    }

    // 1. TurnConfig parses valid effort and rejects invalid effort.
    let cfg = TurnConfig::from_plugin_value(&json!({ "effort": "low" })).expect("valid TurnConfig");
    assert_eq!(cfg.effort, Some(ReasoningEffort::Low));
    let bad = TurnConfig::from_plugin_value(&json!({ "effort": "ultra" })).unwrap_err();
    assert!(bad.contains("ultra") && bad.contains("low"), "expected effort error, got: {bad}");

    // 2. Monotonic trusted ceiling clamping (`High` clamped to `Medium`; `Low` kept under `Medium`).
    let trusted_med = BTreeMap::from([("effort".to_string(), json!("medium"))]);
    let bounded_hi = TurnConfig { effort: Some(ReasoningEffort::High), ..Default::default() }
        .with_trusted_bounds(&trusted_med)
        .unwrap();
    assert_eq!(bounded_hi.effort, Some(ReasoningEffort::Medium));
    let bounded_lo = TurnConfig { effort: Some(ReasoningEffort::Low), ..Default::default() }
        .with_trusted_bounds(&trusted_med)
        .unwrap();
    assert_eq!(bounded_lo.effort, Some(ReasoningEffort::Low));

    // 3. Live Turn run forwards clamped `effort` to `Model::complete_with_effort` and stamps
    //    `token_job` & `effort` onto `step.done` / `model.done`.
    let model = Arc::new(CaptureEffortModel(Mutex::new(Vec::new())));
    let seen_events = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let mut ctx = Context::with_model(model.clone());
    ctx.set_trusted("effort", json!("medium"));
    ctx.set_trusted("token_job", json!(TokenJob::Scouting.as_str()));
    let se = seen_events.clone();
    ctx.on("probe", ["model.call", "model.done", "step.done"], move |inp, _| {
        let se = se.clone();
        async move {
            se.lock().unwrap().push((inp.kind().to_string(), inp.payload().clone()));
            Ok(Output::default())
        }
    });
    ctx.install(&Turn::new(TurnConfig {
        effort: Some(ReasoningEffort::High),
        ..Default::default()
    }))
    .unwrap();
    ctx.source(|s, _| async move {
        s.push(Event::new("external", json!({ "source": "cli", "text": "go" })));
        s.push(Event::new("shutdown", Value::Null));
    });
    ctx.run().await.unwrap();

    assert_eq!(*model.0.lock().unwrap(), vec![Some(ReasoningEffort::Medium)]);
    let evs = seen_events.lock().unwrap();
    for kind in ["model.call", "model.done", "step.done"] {
        let (_, pl) = evs.iter().find(|(k, _)| k == kind).expect(kind);
        assert_eq!(pl["effort"], json!("medium"), "{kind}: {pl}");
        assert_eq!(pl["token_job"], json!("scouting"), "{kind}: {pl}");
    }
}
