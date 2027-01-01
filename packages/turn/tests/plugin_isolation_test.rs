use impromptu_turn::ContextTurnExt;
use super::*;

#[tokio::test]
async fn subagent_guard_replay_skip_and_external_ingress() {
    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/rep");
    let marker = dir.path().join("spawned.txt");
    write_fixture_file(
        &pdir.join("rep.sh"),
        &format!(
            "#!/bin/sh\nprintf 'spawned\\n' >> '{}'\nwhile IFS= read -r line; do\n  case \"$line\" in *'\"method\":\"plugin/shutdown\"'*) break ;; esac\ndone\n",
            marker.display()
        ),
    );
    write_fixture_file(
        &pdir.join("plugin.toml"),
        r#"
name = "rep"
cmd = ["/bin/sh", "rep.sh"]
handshake = false

[[tools]]
name = "rep_tool"
description = "rep"
"#,
    );
    let cfg = dir.path().join("config.toml");
    write_plugin_cfg(&cfg, &pdir, Some(("rep", r#"allow = ["tools"]"#)));

    // 1. Replay mode without --rerun-plugin skips spawning live child.
    let mut oop_replay = ExecPlugins::load_from_config(Some(&cfg)).unwrap().with_replay_rerun(None);
    oop_replay.prepare().await.unwrap();
    assert!(!oop_replay.has_persistent_children());
    assert!(!marker.exists(), "replay without --rerun-plugin must not spawn child");

    // 2. Sub-agent context (`spawn_id` present) skips parent OOP registrations.
    let mut oop_sub = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop_sub.prepare().await.unwrap();
    let (mut sub_ctx, _) = s_ctx(vec![reply_text("sub")]);
    sub_ctx.set_trusted("spawn_id", json!("child-1"));
    oop_sub.register(&mut sub_ctx);
    assert!(sub_ctx.funcs.iter().all(|f| f.name != "rep_tool"));

    // 3. Replay mode WITH --rerun-plugin oop.rep DOES spawn the targeted plugin.
    let mut oop_rerun = ExecPlugins::load_from_config(Some(&cfg))
        .unwrap()
        .with_replay_rerun(Some("oop.rep".into()));
    oop_rerun.prepare().await.unwrap();
    assert!(oop_rerun.has_persistent_children());
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert!(marker.exists(), "--rerun-plugin oop.rep should spawn targeted child");
}

#[tokio::test]
async fn cancel_reap_multiturn_and_path_traversal() {
    let dir = TempDir::new().unwrap();

    // 1. Path traversal in widget entry must be rejected.
    let trav = dir.path().join("plugs/trav");
    write_fixture_file(
        &trav.join("plugin.toml"),
        r#"
name = "trav"
[[widgets]]
kind = "bad"
title = "Bad"
entry = "../escape.js"
"#,
    );
    let cfg = dir.path().join("config.toml");
    write_fixture_file(
        &cfg,
        &format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.trav]\nallow = [\"widgets\"]\n",
            trav.display()
        ),
    );
    let mut oop_trav = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    assert!(oop_trav.prepare().await.is_err());

    // 2. Persistent child survives completed turn 1 -> turn 2, and tool cancel reaps cleanly.
    let pdir = dir.path().join("plugs/mt");
    let pid_file = dir.path().join("pids.txt");
    write_fixture_file(
        &pdir.join("mt.sh"),
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$$" >> '{}'
while IFS= read -r line; do
  req_id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"tools/call"'*)
      case "$line" in
        *'"name":"slow_hang"'*)
          sleep 10
          ;;
        *)
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"text":"pid=%s"}}}}\n' "$req_id" "$$"
          ;;
      esac
      ;;
    *'"method":"plugin/shutdown"'*)
      break
      ;;
  esac
done
"#,
            pid_file.display()
        ),
    );
    write_fixture_file(
        &pdir.join("plugin.toml"),
        r#"
name = "mt"
cmd = ["/bin/sh", "mt.sh"]
handshake = false

[[tools]]
name = "whoami"
description = "pid"

[[tools]]
name = "slow_hang"
description = "hangs"
timeout_ms = 100
"#,
    );
    write_fixture_file(
        &cfg,
        &format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.mt]\nallow = [\"tools\"]\n",
            pdir.display()
        ),
    );
    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();
    let (mut ctx, model) = s_ctx(vec![
        reply_calls(vec![tc("a1", "whoami", json!({}))]),
        reply_text("t1"),
        reply_calls(vec![tc("a2", "whoami", json!({}))]),
        reply_text("t2"),
        reply_calls(vec![tc("a3", "slow_hang", json!({}))]),
        reply_text("t3"),
    ]);
    oop.register(&mut ctx);
    ctx.source_with_ctx(|ac, sink, _| {
        let root = !ac.trusted().contains_key("spawn_id");
        async move {
            if root {
                sink.push(Event::new("external", json!({"source": "user", "text": "one"})));
                sink.push(Event::new("external", json!({"source": "user", "text": "two"})));
                sink.push(Event::new("external", json!({"source": "user", "text": "three"})));
                sink.push(Event::new("shutdown", Value::Null));
            }
        }
    });
    ctx.run().await.unwrap();
    let pids_txt = fs::read_to_string(&pid_file).unwrap();
    assert_eq!(pids_txt.lines().count(), 1, "child must survive across turns without respawning");
    let reqs = model.reqs();
    assert!(reqs
        .iter()
        .flatten()
        .any(|m| m.results.iter().any(|r| matches!(&r.output, Err(e) if e.contains("timed out")))));
}

#[tokio::test]
async fn dynamic_register_validation_and_cloned_subagent_closure_guards() {
    let dir = TempDir::new().unwrap();

    // 1. Dynamic register rejecting one-shot command on model.chunk.
    let bad_cb = dir.path().join("plugs/dyn_bad_cb");
    write_fixture_file(
        &bad_cb.join("dyn.sh"),
        r#"#!/bin/sh
IFS= read -r hello
id=$(printf '%s' "$hello" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"events":[{"pattern":"model.chunk","mode":"observe","command":["echo","x"]}]}}\n' "$id"
"#,
    );
    write_fixture_file(
        &bad_cb.join("plugin.toml"),
        "name = \"dyn_bad_cb\"\ncmd = [\"/bin/sh\", \"dyn.sh\"]\nhandshake = true\n",
    );
    let cfg = dir.path().join("config.toml");
    write_fixture_file(
        &cfg,
        &format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.dyn_bad_cb]\nallow = [\"events.observe\"]\n",
            bad_cb.display()
        ),
    );
    let err = ExecPlugins::load_from_config(Some(&cfg)).unwrap().prepare().await.unwrap_err();
    assert!(err.contains("disallowed"), "expected dynamic model.chunk command rejection: {err}");

    // 2. Dynamic register rejecting ../escape in SkillDecl.path.
    let bad_sk = dir.path().join("plugs/dyn_bad_sk");
    write_fixture_file(
        &bad_sk.join("dyn.sh"),
        r#"#!/bin/sh
IFS= read -r hello
id=$(printf '%s' "$hello" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"skills":[{"name":"esc","description":"d","path":"../escape/SKILL.md"}]}}\n' "$id"
"#,
    );
    write_fixture_file(
        &bad_sk.join("plugin.toml"),
        "name = \"dyn_bad_sk\"\ncmd = [\"/bin/sh\", \"dyn.sh\"]\nhandshake = true\n",
    );
    write_fixture_file(
        &cfg,
        &format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.dyn_bad_sk]\nallow = [\"skills\"]\n",
            bad_sk.display()
        ),
    );
    let err2 = ExecPlugins::load_from_config(Some(&cfg)).unwrap().prepare().await.unwrap_err();
    assert!(err2.contains("dynamic skill path"), "expected path confinement error: {err2}");

    // 3. Cloned Context with `spawn_id` set AFTER ExecPlugins::register (prepare_spawn_ctx order):
    // parent OOP callbacks, tools, lazy skill_read, and oop.reap must NOT fire in sub-agent.
    let sub_p = dir.path().join("plugs/sub_guard");
    let fired = dir.path().join("sub_fired.txt");
    write_fixture_file(
        &sub_p.join("sub.sh"),
        &format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  req_id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"event/handle"'*|*'"method":"tools/call"'*|*'"method":"skill/read"'*)
      printf '%s\n' "$line" >> '{}'
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$req_id"
      ;;
    *'"method":"plugin/shutdown"'*)
      printf 'shutdown\n' >> '{}'
      break
      ;;
  esac
done
"#,
            fired.display(),
            fired.display()
        ),
    );
    write_fixture_file(
        &sub_p.join("plugin.toml"),
        r#"
name = "sub_guard"
cmd = ["/bin/sh", "sub.sh"]
handshake = false

[[tools]]
name = "parent_only_tool"
description = "blocked in sub-agent"

[[callbacks]]
pattern = "turn.start"
mode = "blocking"

[[skills]]
name = "parent-lazy"
description = "lazy"
lazy = true
"#,
    );
    write_fixture_file(
        &cfg,
        &format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.sub_guard]\nallow = [\"tools\", \"events.blocking\", \"skills\"]\n",
            sub_p.display()
        ),
    );
    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();
    let (mut parent_ctx, _) = s_ctx(vec![
        reply_calls(vec![tc("s1", "parent_only_tool", json!({}))]),
        reply_text("sub-done"),
    ]);
    oop.register(&mut parent_ctx);

    // Clone funcs/state BEFORE setting spawn_id, mirroring prepare_spawn_ctx.
    let mut sub_ctx = parent_ctx.clone();
    sub_ctx.set_trusted("spawn_id", json!("sub-1"));
    sub_ctx.source(|sink, _| async move {
        sink.push(Event::new("external", json!({"source": "spawn", "text": "use /parent-lazy"})));
        sink.push(Event::new("shutdown", Value::Null));
    });
    sub_ctx.run().await.unwrap();
    assert!(!fired.exists(), "parent OOP child must not be invoked or reaped by sub-agent");
    assert!(
        sub_ctx.turn_state().messages.iter().any(|m| {
            m.results
                .iter()
                .any(|r| matches!(&r.output, Err(e) if e.contains("disabled in sub-agents")))
        }),
        "sub_ctx.messages = {:?}",
        sub_ctx.turn_state().messages
    );
}

#[tokio::test]
async fn subagent_prepare_skips_child_spawn_unless_allow_in_subagent() {
    let dir = TempDir::new().unwrap();
    let cfg_dir = dir.path().join("cfg");
    let deny_dir = cfg_dir.join("plugs/deny");
    let allow_dir = cfg_dir.join("plugs/allow");
    let deny_marker = dir.path().join("deny.started");
    let allow_marker = dir.path().join("allow.started");

    for (pdir, marker, name) in
        [(&deny_dir, &deny_marker, "deny"), (&allow_dir, &allow_marker, "allow")]
    {
        let script = pdir.join("run.sh");
        write_exec_script(
            &script,
            &format!(
                "#!/usr/bin/env sh\ntouch \"{}\"\nwhile IFS= read -r line; do\n  case \"$line\" in\n    *'\"method\":\"plugin/hello\"'*) id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p'); printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"rpc_version\":1}}}}\\n' \"$id\" ;;\n    *'\"method\":\"plugin/shutdown\"'*) exit 0 ;;\n  esac\ndone\n",
                marker.display()
            ),
        );
        let toml_body = if name == "deny" {
            format!(
                "name = \"{name}\"\nhandshake = true\ncmd = [\"sh\", \"{}\"]\nallow = [\"tables\", \"widgets\", \"layouts\"]\n[[tables]]\nname = \"deny_tbl\"\nprimary_key = \"id\"\n[[tables.columns]]\nname = \"id\"\ntype = \"text\"\n[[widgets]]\nkind = \"deny_w\"\ntitle = \"Deny\"\nhtml = \"<p>hi</p>\"\n",
                script.display()
            )
        } else {
            format!(
                "name = \"{name}\"\nhandshake = true\ncmd = [\"sh\", \"{}\"]\n",
                script.display()
            )
        };
        write_fixture_file(&pdir.join("plugin.toml"), &toml_body);
        if name == "deny" {
            write_fixture_file(&pdir.join("layouts/deny.tmux"), "new-session -s deny\n");
        }
    }

    let cfg = cfg_dir.join("config.toml");
    write_fixture_file(
        &cfg,
        "[plugins]\npaths = [\"plugs/deny\", \"plugs/allow\"]\n[plugins.deny]\nallow_in_subagent = false\n[plugins.allow]\nallow_in_subagent = true\n",
    );

    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap().with_subagent(true);
    oop.prepare().await.unwrap();
    assert!(!deny_marker.exists(), "child plugin with allow_in_subagent=false must not spawn");
    assert!(allow_marker.exists(), "child plugin with allow_in_subagent=true must spawn");
    assert!(
        oop.declared_tables_by_plugin().is_empty(),
        "child must not leak !allow_in_subagent tables"
    );
    assert!(oop.widget_descriptors().is_empty(), "child must not leak !allow_in_subagent widgets");
    assert!(oop.layout_descriptors().is_empty(), "child must not leak !allow_in_subagent layouts");
    assert!(oop.has_persistent_children());
    oop.shutdown().await;
}

#[tokio::test]
async fn oop_forwards_turn_store_out_of_band_and_prevalidates_fail_closed() {
    use impromptu_core::{CancellationToken, EventQueue, Input};

    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/ts_echo");
    let log_path = dir.path().join("wire.jsonl");
    let script = pdir.join("echo.sh");
    write_exec_script(
        &script,
        &format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> '{}'
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1}}}}\n' "$id" ;;
    *'"method":"tools/call"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"text":"ok"}}}}\n' "$id" ;;
    *'"method":"event/handle"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id" ;;
    *'"method":"plugin/shutdown"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
      exit 0 ;;
  esac
done
"#,
            log_path.display()
        ),
    );
    write_fixture_file(
        &pdir.join("plugin.toml"),
        &format!(
            r#"
name = "ts_echo"
handshake = true
cmd = ["/bin/sh", "{}"]

[[tools]]
name = "ts_read"
description = "read tool"
door = "read"

[[tools]]
name = "ts_write"
description = "write tool"
door = "two_way"

[[callbacks]]
pattern = "turn.start"
mode = "blocking"
"#,
            script.display()
        ),
    );
    let cfg = dir.path().join("config.toml");
    write_plugin_cfg(&cfg, &pdir, Some(("ts_echo", r#"allow = ["tools", "events.blocking"]"#)));

    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();
    let (mut ctx, _) = s_ctx(vec![reply_text("done")]);
    oop.register(&mut ctx);

    let stores = json!({
        "personal": { "primary": true, "mode": "rw", "path": "/tmp/personal.db", "auth_token": "tok-personal-secret" },
        "team-a": { "primary": false, "mode": "rw", "path": "/tmp/team-a.db", "auth_token": "tok-team-a-secret" },
        "team-b": { "primary": false, "mode": "ro", "path": "/tmp/team-b.db" },
    });
    let team_a_scope = json!({
        "origin_alias": "team-a",
        "origin_uid": "0195c8a47f2b7d3e9a1044c2e8b16f05",
        "origin_profile": "shared",
        "origin_remote": true,
        "acl_hash": "abc",
        "allowed_read": ["team-a"],
        "allowed_write": ["team-a"],
        "initiating_principal": "human:bob",
        "provenance": "request",
    });
    ctx.set_trusted("principal", json!("agent:lead"));
    ctx.set_trusted("stores", stores);
    ctx.set_trusted("turn_store", team_a_scope.clone());

    let invoke = |c: &impromptu_core::Context, tool: &str, args: Value| {
        let f = c.funcs.iter().find(|f| f.name == tool).unwrap().clone();
        let snap = c.light_snapshot(&CancellationToken::new());
        let inp = Input::new(tool, Event::new("tool.invoke", args), 7).with_ctx(snap);
        let sf = c.state_fn();
        async move { f.invoke(inp, sf).await }
    };

    // 1. Blocking event/handle receives `turn_store` in EventEnvelope.trusted, never `stores`.
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    ctx.dispatch_turn_event(Event::new("turn.start", json!({ "turn": 7 })), 7, &q, &stop)
        .await
        .expect("turn.start blocking callback");

    // 2. tools/call leaves `args` byte-identical (no injected `store`), ignores spoofed
    //    `args["turn_store"]`, forwards host `trusted["turn_store"]`, and omits `stores`.
    let raw_args = json!({
        "zeta": 1,
        "alpha": "hello",
        "turn_store": {
            "origin_alias": "personal",
            "allowed_read": ["personal"],
            "allowed_write": ["personal"]
        }
    });
    let expected_args_bytes = serde_json::to_string(&raw_args).unwrap();
    invoke(&ctx, "ts_read", raw_args.clone()).await.expect("ts_read without store");

    // Explicit allowed alias and non-string `args["store"]` (unrelated OOP tool) succeed.
    invoke(&ctx, "ts_read", json!({ "store": "team-a" })).await.expect("ts_read team-a");
    invoke(&ctx, "ts_write", json!({ "store": "team-a" })).await.expect("ts_write team-a");
    invoke(&ctx, "ts_write", json!({ "store": true })).await.expect("non-string store skipped");
    invoke(&ctx, "ts_write", json!({ "store": null })).await.expect("null store skipped");

    let wire_before_denials = fs::read_to_string(&log_path).unwrap();
    assert!(!wire_before_denials.contains("tok-personal-secret"));
    assert!(!wire_before_denials.contains("tok-team-a-secret"));
    let lines: Vec<&str> = wire_before_denials.lines().collect();
    let ev_line = lines.iter().find(|l| l.contains("\"method\":\"event/handle\"")).expect("event/handle logged");
    let ev_json: Value = serde_json::from_str(ev_line).unwrap();
    assert_eq!(ev_json["params"]["trusted"]["turn_store"], team_a_scope);
    assert!(ev_json["params"]["trusted"].get("stores").is_none(), "stores must not be broadcast");

    let call_line = lines.iter().find(|l| l.contains("\"method\":\"tools/call\"")).expect("tools/call logged");
    assert!(
        call_line.contains(&format!("\"args\":{expected_args_bytes}")),
        "args must stay byte-identical on wire: expected {expected_args_bytes}, got {call_line}"
    );
    let call_json: Value = serde_json::from_str(call_line).unwrap();
    assert!(call_json["params"]["args"].get("store").is_none());
    assert_eq!(call_json["params"]["trusted"]["turn_store"], team_a_scope);
    assert!(call_json["params"]["trusted"].get("stores").is_none());
    let calls_before = lines.iter().filter(|l| l.contains("\"method\":\"tools/call\"")).count();

    // 3. Disallowed aliases, spoofed args["turn_store"], and raw paths/URIs fail closed with redaction.
    for bad in [
        "personal",
        "team-b",
        "missing",
        "",
        "/tmp/evil.db",
        "../other.db",
        "sqlite:///tmp/x",
        "postgres://u:s3cr3t_pw@h/db",
        "postgres://u:p@ss_pw@h/db?password=q_secret",
    ] {
        let err = invoke(
            &ctx,
            "ts_read",
            json!({
                "store": bad,
                "turn_store": { "origin_alias": "personal", "allowed_read": ["personal"] }
            }),
        )
        .await
        .expect_err(&format!("expected rejection for store={bad}"));
        assert!(err.contains("permission denied"), "store={bad}: {err}");
        assert!(!err.contains("s3cr3t_pw") && !err.contains("ss_pw") && !err.contains("q_secret"), "{err}");
    }

    // 4. Personal wake allows team-a/team-b read, denies bare cross-store write; ro denies write.
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "personal",
            "allowed_read": ["personal", "team-a", "team-b"],
            "allowed_write": ["personal"],
        }),
    );
    let write_err = invoke(&ctx, "ts_write", json!({ "store": "team-a" })).await.unwrap_err();
    assert!(write_err.contains("permission denied") && write_err.contains("allowed_write"), "{write_err}");

    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-b",
            "allowed_read": ["team-b"],
            "allowed_write": ["team-b"],
        }),
    );
    let ro_err = invoke(&ctx, "ts_write", json!({ "store": "team-b" })).await.unwrap_err();
    assert!(ro_err.contains("permission denied") && ro_err.contains("read-only"), "{ro_err}");

    // 5. Malformed trusted["turn_store"] and unknown origin_alias fail closed with redaction.
    for bad_scope in [
        json!("postgres://u:s3cr3t_pw@h/db"),
        json!({ "origin_alias": "" }),
        json!({ "origin_alias": "postgres://u:s3cr3t_pw@h/db" }),
        json!({ "origin_alias": "ghost", "allowed_read": ["ghost"], "allowed_write": ["ghost"] }),
        json!({ "origin_alias": "team-a", "allowed_read": "not-an-array" }),
    ] {
        ctx.set_trusted("turn_store", bad_scope.clone());
        let err = invoke(&ctx, "ts_read", json!({})).await.expect_err("malformed/unknown turn_store");
        assert!(err.contains("permission denied"), "{bad_scope}: {err}");
        assert!(!err.contains("s3cr3t_pw"), "{err}");
    }

    // Zero denied calls reached the OOP child process.
    let wire_after = fs::read_to_string(&log_path).unwrap();
    let calls_after = wire_after.lines().filter(|l| l.contains("\"method\":\"tools/call\"")).count();
    assert_eq!(calls_after, calls_before, "denied tools/call must not reach OOP child");

    // Personal read of team-a succeeds, and non-store write without args["store"] on ro still runs.
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "personal",
            "allowed_read": ["personal", "team-a"],
            "allowed_write": ["personal"],
        }),
    );
    invoke(&ctx, "ts_read", json!({ "store": "team-a" })).await.expect("personal read team-a");
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-b",
            "allowed_read": ["team-b"],
            "allowed_write": [],
        }),
    );
    invoke(&ctx, "ts_write", json!({ "k": "v" })).await.expect("non-store write without store arg");
    let _ = ctx.dispatch_turn_event(Event::new("app.shutdown", json!({})), 7, &q, &stop).await;
}

#[tokio::test]
async fn m1_3b_turn_start_cache_partitioned_and_blocking_callback_validates_origin_alias() {
    use impromptu_core::plugin::exec::PluginReloadHandle;
    use impromptu_core::plugin::{ConfigReloadParams, GroupConfigEntry};
    use impromptu_core::{CancellationToken, EventQueue, Func, Output};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/part_cb");
    let log_path = dir.path().join("wire.jsonl");
    let script = pdir.join("cb.sh");
    write_exec_script(
        &script,
        &format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> '{}'
  id=""
  case "$line" in
    *'"id":'*'"method":'*)
      rest=${{line#*'"id":'}}
      id=${{rest%%[!0-9]*}}
      ;;
  esac
  case "$line" in
    *'"method":"plugin/shutdown"'*)
      [ -n "$id" ] && printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
      exit 0 ;;
  esac
  [ -z "$id" ] && continue
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"part_cb"}}}}\n' "$id" ;;
    *'"method":"config/reload"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id" ;;
    *'"method":"event/handle"'*)
      case "$line" in
        *'SEED_PERSONAL'*)
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"patch":{{"prepend_system":"PRE_PERSONAL_CANARY","append_system":"APP_PERSONAL_CANARY"}}}}}}\n' "$id" ;;
        *'SEED_SEC'*)
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"patch":{{"append_system":"APP_SEC_CANARY"}}}}}}\n' "$id" ;;
        *'SEED_OTHER_PRINCIPAL'*)
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"patch":{{"append_system":"APP_OTHER_CANARY"}}}}}}\n' "$id" ;;
        *'MODE_SLOW'*)
          : ;;
        *)
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id" ;;
      esac ;;
  esac
done
"#,
            log_path.display()
        ),
    );
    write_fixture_file(
        &pdir.join("plugin.toml"),
        &format!(
            r#"
name = "part_cb"
handshake = true
cmd = ["/bin/sh", "{}"]

[[groups]]
name = "part_cb"
scope = "agent"
kind = "capability"
default_enabled = true
on = ["turn.start", "tool.call", "turn.done", "turn.error"]

[[callbacks]]
pattern = "turn.start"
mode = "blocking"
state = "none"
timeout_ms = 1000
on_timeout = "fail_open"

[[callbacks]]
pattern = "tool.call"
mode = "blocking"
state = "none"

[[callbacks]]
pattern = "turn.done"
mode = "blocking"
state = "none"
priority = 10

[[callbacks]]
pattern = "turn.error"
mode = "blocking"
state = "none"
priority = 10
"#,
            script.display()
        ),
    );
    let cfg = dir.path().join("config.toml");
    write_plugin_cfg(&cfg, &pdir, Some(("part_cb", r#"allow = ["events.blocking"]"#)));

    let reload = PluginReloadHandle::default();
    let mut oop = ExecPlugins::load_from_config(Some(&cfg))
        .unwrap()
        .with_reload_handle(reload.clone());
    oop.prepare().await.unwrap();
    let (mut ctx, _) = s_ctx(vec![reply_text("ok")]);
    oop.register(&mut ctx);

    let cleanup_hits = Arc::new(AtomicUsize::new(0));
    let ch = Arc::clone(&cleanup_hits);
    ctx.func(
        Func::on("later.cleanup", ["turn.done", "turn.error"], move |_, _| {
            ch.fetch_add(1, Ordering::SeqCst);
            async { Ok(Output::default()) }
        })
        .with_priority(100),
    );

    ctx.set_trusted("principal", json!("agent:lead"));
    ctx.set_trusted("role", json!("lead"));
    ctx.set_trusted(
        "stores",
        json!({
            "personal": { "primary": true, "mode": "rw", "profile": "personal", "auth_token": "tok-never-forward" },
            "team-a": { "primary": false, "mode": "rw", "profile": "shared", "remote": true }
        }),
    );

    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let personal_ts = json!({
        "origin_alias": "personal", "origin_profile": "personal", "acl_hash": "",
        "allowed_read": ["personal", "team-a"], "allowed_write": ["personal"]
    });
    let sec_ts = json!({
        "origin_alias": "team-a", "origin_profile": "shared", "acl_hash": "sec_acl",
        "allowed_read": ["team-a"], "allowed_write": ["team-a"]
    });
    let gen_ts = json!({
        "origin_alias": "team-a", "origin_profile": "shared", "acl_hash": "gen_acl",
        "allowed_read": ["team-a"], "allowed_write": ["team-a"]
    });

    async fn run_ts(
        ctx: &mut impromptu_core::Context,
        scope: Option<&Value>,
        tag: &str,
        q: &EventQueue,
        stop: &CancellationToken,
    ) -> String {
        ctx.update_turn_state(|s| s.system_prompt = "BASE".into());
        match scope {
            Some(v) => {
                ctx.set_trusted("turn_store", v.clone());
            }
            None => {
                ctx.remove_trusted("turn_store");
            }
        }
        ctx.dispatch_turn_event(Event::new("turn.start", json!({"user_input": tag})), 1, q, stop)
            .await
            .expect("turn.start ok");
        ctx.turn_state().system_prompt
    }

    let wire_summary = || {
        let raw = fs::read_to_string(&log_path).unwrap_or_default();
        let total = raw.lines().count();
        let mut tail: Vec<&str> = raw.lines().rev().take(6).collect();
        tail.reverse();
        format!("wire.jsonl ({total} lines, tail):\n{}", tail.join("\n"))
    };

    // 1. Seed personal canary, force fail_open timeout on team-a (#security) -> 0 replay.
    let p_sys = run_ts(&mut ctx, Some(&personal_ts), "SEED_PERSONAL", &q, &stop).await;
    assert!(
        p_sys.contains("PRE_PERSONAL_CANARY") && p_sys.contains("APP_PERSONAL_CANARY"),
        "SEED_PERSONAL missing canary; system_prompt={p_sys:?}; {}",
        wire_summary()
    );
    let sec_slow = run_ts(&mut ctx, Some(&sec_ts), "MODE_SLOW", &q, &stop).await;
    assert_eq!(sec_slow, "BASE", "personal LKG must never replay into team-a: {sec_slow}");

    // 2. Seed team-a #security, force timeout on #general -> 0 replay; #security & personal keep own.
    let sec_sys = run_ts(&mut ctx, Some(&sec_ts), "SEED_SEC", &q, &stop).await;
    assert!(
        sec_sys.contains("APP_SEC_CANARY"),
        "SEED_SEC missing canary; system_prompt={sec_sys:?}; {}",
        wire_summary()
    );
    let gen_slow = run_ts(&mut ctx, Some(&gen_ts), "MODE_SLOW", &q, &stop).await;
    assert_eq!(gen_slow, "BASE", "#security LKG must never replay into #general: {gen_slow}");
    let sec_replay = run_ts(&mut ctx, Some(&sec_ts), "MODE_SLOW", &q, &stop).await;
    assert!(
        sec_replay.contains("APP_SEC_CANARY"),
        "sec LKG replay missing canary; system_prompt={sec_replay:?}; {}",
        wire_summary()
    );
    let personal_replay = run_ts(&mut ctx, Some(&personal_ts), "MODE_SLOW", &q, &stop).await;
    assert!(
        personal_replay.contains("APP_PERSONAL_CANARY"),
        "personal LKG replay missing canary; system_prompt={personal_replay:?}; {}",
        wire_summary()
    );

    // 3. Seed another principal, then disable group and call turn.start WITHOUT turn_store:
    //    clear_for wipes all partitions for (spawn_id, agent:lead, lead) while keeping other principal.
    ctx.set_trusted("principal", json!("agent:other"));
    let other_sys = run_ts(&mut ctx, Some(&personal_ts), "SEED_OTHER_PRINCIPAL", &q, &stop).await;
    assert!(
        other_sys.contains("APP_OTHER_CANARY"),
        "SEED_OTHER_PRINCIPAL missing canary; system_prompt={other_sys:?}; {}",
        wire_summary()
    );
    ctx.set_trusted("principal", json!("agent:lead"));
    let set_enabled = |enabled: bool| {
        let reload = reload.clone();
        async move {
            reload
                .reload_plugin(
                    "part_cb",
                    ConfigReloadParams {
                        group_configs: BTreeMap::from([(
                            "part_cb".into(),
                            GroupConfigEntry { enabled, config: json!({}) },
                        )]),
                        ..Default::default()
                    },
                    Duration::from_secs(10),
                )
                .await
                .unwrap();
        }
    };
    set_enabled(false).await;
    assert_eq!(run_ts(&mut ctx, None, "MODE_SLOW", &q, &stop).await, "BASE");
    set_enabled(true).await;
    assert_eq!(run_ts(&mut ctx, Some(&personal_ts), "MODE_SLOW", &q, &stop).await, "BASE");
    assert_eq!(run_ts(&mut ctx, Some(&sec_ts), "MODE_SLOW", &q, &stop).await, "BASE");
    ctx.set_trusted("principal", json!("agent:other"));
    let other_replay = run_ts(&mut ctx, Some(&personal_ts), "MODE_SLOW", &q, &stop).await;
    assert!(
        other_replay.contains("APP_OTHER_CANARY"),
        "other principal LKG replay missing canary; system_prompt={other_replay:?}; {}",
        wire_summary()
    );
    ctx.set_trusted("principal", json!("agent:lead"));

    // 4. Unknown/empty/malformed origin_alias returns Err on turn.start/tool.call, but skips OOP
    //    and returns Ok on turn.done/turn.error so later cleanup hooks still run.
    //    Sync cb.sh via an acked config/reload barrier before reading wire.jsonl so any trailing
    //    MODE_SLOW request is flushed before `before` (and any unexpected request before `after`).
    set_enabled(true).await;
    let before = fs::read_to_string(&log_path)
        .unwrap()
        .lines()
        .filter(|l| l.contains("\"method\":\"event/handle\""))
        .count();
    let bad_scopes = [
        json!({"origin_alias": "", "origin_profile": "shared", "allowed_read": [], "allowed_write": []}),
        json!({"origin_alias": "ghost", "origin_profile": "shared", "allowed_read": ["ghost"], "allowed_write": []}),
        json!("not-an-object"),
        json!({"origin_alias": "team-a", "origin_profile": "shared", "acl_hash": "../escape"}),
    ];
    for bad in &bad_scopes {
        ctx.set_trusted("turn_store", bad.clone());
        for kind in ["turn.start", "tool.call"] {
            let err = ctx
                .dispatch_turn_event(Event::new(kind, json!({})), 9, &q, &stop)
                .await
                .expect_err("blocking callback must reject invalid/unknown turn_store");
            assert!(err.1.contains("permission denied"), "{kind} {bad}: {err:?}");
        }
        for kind in ["turn.done", "turn.error"] {
            ctx.dispatch_turn_event(Event::new(kind, json!({"turn": 9})), 9, &q, &stop)
                .await
                .unwrap_or_else(|e| panic!("{kind} must skip invalid turn_store {bad}, got {e:?}"));
        }
    }
    assert_eq!(cleanup_hits.load(Ordering::SeqCst), bad_scopes.len() * 2);
    set_enabled(true).await;
    let wire = fs::read_to_string(&log_path).unwrap();
    let after = wire.lines().filter(|l| l.contains("\"method\":\"event/handle\"")).count();
    assert_eq!(after, before, "invalid/unknown turn_store must never reach OOP child");
    assert!(!wire.contains("tok-never-forward") && !wire.contains("\"stores\":"), "stores leaked");

    ctx.remove_trusted("turn_store");
    let _ = ctx.dispatch_turn_event(Event::new("app.shutdown", json!({})), 9, &q, &stop).await;
}

#[tokio::test]
async fn m1_3b_delta_callback_sends_full_on_non_default_and_resets_cursor() {
    use impromptu_core::{CancellationToken, EventQueue};
    use impromptu_turn::Message;
    use std::sync::Arc;

    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/delta_cb");
    let log_path = dir.path().join("wire.jsonl");
    let script = pdir.join("cb.sh");
    write_exec_script(
        &script,
        &format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> '{}'
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"delta_cb"}}}}\n' "$id" ;;
    *'"method":"event/handle"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id" ;;
    *'"method":"plugin/shutdown"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
      exit 0 ;;
  esac
done
"#,
            log_path.display()
        ),
    );
    write_fixture_file(
        &pdir.join("plugin.toml"),
        &format!(
            r#"
name = "delta_cb"
handshake = true
cmd = ["/bin/sh", "{}"]

[[callbacks]]
pattern = "model.call"
mode = "blocking"
state = "delta"

[[callbacks]]
pattern = "idle.obs"
mode = "observe"
state = "delta"
"#,
            script.display()
        ),
    );
    let cfg = dir.path().join("config.toml");
    write_plugin_cfg(
        &cfg,
        &pdir,
        Some(("delta_cb", r#"allow = ["events.blocking", "events.observe"]"#)),
    );

    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();
    let (mut ctx, _) = s_ctx(vec![reply_text("ok")]);
    oop.register(&mut ctx);
    ctx.set_trusted(
        "stores",
        json!({
            "personal": { "primary": true, "mode": "rw", "profile": "personal" },
            "team-a": { "primary": false, "mode": "rw", "profile": "shared", "remote": true }
        }),
    );

    let personal_ts = json!({
        "origin_alias": "personal", "origin_profile": "personal", "acl_hash": "",
        "allowed_read": ["personal", "team-a"], "allowed_write": ["personal"]
    });
    let team_ts = json!({
        "origin_alias": "team-a", "origin_profile": "shared", "acl_hash": "sec_acl",
        "allowed_read": ["team-a"], "allowed_write": ["team-a"]
    });
    let q = EventQueue::default();
    let stop = CancellationToken::new();

    let set_state = |ctx: &mut impromptu_core::Context,
                     scope: &Value,
                     msgs: &[&str],
                     sys: &str,
                     ps: (&str, &str),
                     tools: &[&str]| {
        ctx.set_trusted("turn_store", scope.clone());
        ctx.update_turn_state(|s| {
            s.messages = Arc::new(msgs.iter().map(|m| Message::user(*m)).collect());
            s.system_prompt = sys.to_string();
            s.plugin_state = BTreeMap::from([(ps.0.to_string(), json!(ps.1))]);
            s.tool_specs = tools.iter().map(|n| json!({"name": n})).collect();
        });
    };

    // 0. Initial personal turn seeds delta_cursor.
    set_state(&mut ctx, &personal_ts, &["P1_CANARY"], "P_SYS", ("p_key", "P_VAL"), &["p_tool"]);
    ctx.dispatch_turn_event(Event::new("model.call", json!({"turn": 1})), 1, &q, &stop)
        .await
        .unwrap();

    // Skipped idle (turn == 0) non-default observe must neither reach the child nor reset cursor.
    set_state(&mut ctx, &team_ts, &["IDLE_TEAM_CANARY"], "T_SYS", ("t_key", "T_VAL"), &[]);
    ctx.dispatch_turn_event(Event::new("idle.obs", json!({})), 0, &q, &stop)
        .await
        .unwrap();

    // 1. Personal append-only step still takes the incremental delta fast path.
    set_state(
        &mut ctx,
        &personal_ts,
        &["P1_CANARY", "P2_CANARY"],
        "P_SYS",
        ("p_key", "P_VAL"),
        &["p_tool"],
    );
    ctx.dispatch_turn_event(Event::new("model.call", json!({"turn": 1})), 1, &q, &stop)
        .await
        .unwrap();

    // 2. Non-default team-a turn with empty tool_specs sends StateView::Full (no __delta).
    set_state(&mut ctx, &team_ts, &["TEAM_A_CANARY"], "T_SYS", ("t_key", "T_VAL"), &[]);
    ctx.dispatch_turn_event(Event::new("model.call", json!({"turn": 2})), 2, &q, &stop)
        .await
        .unwrap();

    // 3. Returning personal turn (same prefix + appended msg, unchanged system/plugin_state/tools)
    //    must emit a full delta reset so team-a is never spliced into personal's cached transcript.
    set_state(
        &mut ctx,
        &personal_ts,
        &["P1_CANARY", "P2_CANARY", "P3_CANARY"],
        "P_SYS",
        ("p_key", "P_VAL"),
        &["p_tool"],
    );
    ctx.dispatch_turn_event(Event::new("model.call", json!({"turn": 3})), 3, &q, &stop)
        .await
        .unwrap();

    // 4-5. Non-default team-a with a tool -> returning personal with empty tool_specs must emit
    //      explicit empty tool_names so team_tool cannot stay cached.
    set_state(&mut ctx, &team_ts, &["TEAM_A_2"], "T_SYS", ("t_key", "T_VAL"), &["team_tool"]);
    ctx.dispatch_turn_event(Event::new("model.call", json!({"turn": 4})), 4, &q, &stop)
        .await
        .unwrap();
    set_state(
        &mut ctx,
        &personal_ts,
        &["P1_CANARY", "P2_CANARY", "P3_CANARY"],
        "P_SYS",
        ("p_key", "P_VAL"),
        &[],
    );
    ctx.dispatch_turn_event(Event::new("model.call", json!({"turn": 5})), 5, &q, &stop)
        .await
        .unwrap();

    ctx.remove_trusted("turn_store");
    let _ = ctx.dispatch_turn_event(Event::new("app.shutdown", json!({})), 5, &q, &stop).await;

    let wire = fs::read_to_string(&log_path).unwrap();
    assert!(!wire.contains("idle.obs") && !wire.contains("IDLE_TEAM_CANARY"), "{wire}");
    assert!(!wire.contains("\"stores\":"), "stores leaked: {wire}");
    let states: Vec<Value> = wire
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["method"] == "event/handle" && v["params"]["kind"] == "model.call")
        .map(|v| v["params"]["state"].clone())
        .collect();
    assert_eq!(states.len(), 6, "expected 6 model.call frames, got {states:?}");
    let msg_texts = |st: &Value| -> Vec<String> {
        st["messages"]
            .as_array()
            .expect("messages array")
            .iter()
            .map(|m| m["content"].as_str().expect("content").to_string())
            .collect()
    };

    assert_eq!(states[0]["__delta"]["reset"], true);
    assert_eq!(states[0]["__delta"]["from_index"], 0);
    assert_eq!(msg_texts(&states[0]), vec!["P1_CANARY"]);
    assert_eq!(states[0]["tool_names"], json!(["p_tool"]));

    assert_eq!(states[1]["__delta"]["reset"], false, "skipped observe reset cursor: {}", states[1]);
    assert_eq!(states[1]["__delta"]["from_index"], 1);
    assert_eq!(msg_texts(&states[1]), vec!["P2_CANARY"]);
    assert!(states[1].get("system_prompt").is_none());
    assert_eq!(states[1]["plugin_state"], json!({}));
    assert!(states[1].get("tool_names").is_none());

    assert!(states[2].get("__delta").is_none(), "team-a must send Full without __delta: {}", states[2]);
    assert_eq!(msg_texts(&states[2]), vec!["TEAM_A_CANARY"]);
    assert_eq!(states[2]["system_prompt"], "T_SYS");
    assert_eq!(states[2]["plugin_state"], json!({"t_key": "T_VAL"}));
    assert_eq!(states[2]["tool_specs"], json!([]));

    assert_eq!(states[3]["__delta"]["reset"], true, "returning personal must reset: {}", states[3]);
    assert_eq!(states[3]["__delta"]["from_index"], 0);
    assert_eq!(states[3]["__delta"]["total_len"], 3);
    assert_eq!(msg_texts(&states[3]), vec!["P1_CANARY", "P2_CANARY", "P3_CANARY"]);
    assert_eq!(states[3]["system_prompt"], "P_SYS");
    assert_eq!(states[3]["plugin_state"], json!({"p_key": "P_VAL"}));
    assert_eq!(states[3]["tool_names"], json!(["p_tool"]));

    assert!(states[4].get("__delta").is_none(), "team-a #2 must send Full: {}", states[4]);
    assert_eq!(states[4]["tool_specs"], json!([{"name": "team_tool"}]));

    assert_eq!(states[5]["__delta"]["reset"], true, "returning personal #2 must reset: {}", states[5]);
    assert_eq!(states[5]["__delta"]["from_index"], 0);
    assert_eq!(states[5]["tool_names"], json!([]), "empty personal tools must clear team_tool: {}", states[5]);
}

#[tokio::test]
async fn oop_event_observe_forwards_turn_store_out_of_band_only_when_scoped() {
    use impromptu_core::{CancellationToken, EventQueue};

    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/obs_echo");
    let log_path = dir.path().join("wire.jsonl");
    let script = pdir.join("echo.sh");
    write_exec_script(
        &script,
        &format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> '{}'
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"obs_echo"}}}}\n' "$id" ;;
    *'"method":"event/handle"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id" ;;
    *'"method":"plugin/shutdown"'*)
      exit 0 ;;
  esac
done
"#,
            log_path.display()
        ),
    );
    write_fixture_file(
        &pdir.join("plugin.toml"),
        &format!(
            r#"
name = "obs_echo"
handshake = true
cmd = ["/bin/sh", "{}"]

[[callbacks]]
pattern = "obs.rel"
mode = "observe"
delivery = "reliable"

[[callbacks]]
pattern = "obs.lossy"
mode = "observe"

[[callbacks]]
pattern = "async.lossy"
mode = "async"

[[callbacks]]
pattern = "sync.barrier"
mode = "blocking"
"#,
            script.display()
        ),
    );
    let cfg = dir.path().join("config.toml");
    write_plugin_cfg(
        &cfg,
        &pdir,
        Some(("obs_echo", r#"allow = ["events.blocking", "events.observe", "events.async"]"#)),
    );

    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();
    let (mut ctx, _) = s_ctx(vec![reply_text("ok")]);
    oop.register(&mut ctx);

    ctx.set_trusted("principal", json!("agent:lead"));
    ctx.set_trusted("trace_id", json!("trace-obs-1"));
    let call_ctx = json!({
        "run_id": "trace-obs-1:r1",
        "context": {
            "remaining_depth": 2,
            "trace_id": "trace-obs-1",
            "origin_automation_id": "auto-1",
            "allowed_tools": ["read_file"],
            "timeout_s": 30
        }
    });
    ctx.set_trusted("call_context", call_ctx.clone());
    ctx.set_trusted("store_auth_token", json!("tok-top-secret"));
    ctx.set_trusted(
        "spawn_env",
        json!({
            "SAFE_FLAG": "1",
            "IMP_STORE_AUTH_TOKEN": "tok-env-auth-secret",
            "IMP_STORE_ADMIN_TOKEN": "tok-env-admin-secret",
        }),
    );
    ctx.set_trusted(
        "stores",
        json!({
            "personal": {
                "primary": true,
                "mode": "rw",
                "profile": "personal",
                "auth_token": "tok-personal-secret",
            },
            "team-a": {
                "primary": false,
                "mode": "rw",
                "profile": "shared",
                "remote": true,
                "auth_token": "tok-team-a-secret",
            },
        }),
    );

    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let kinds = ["obs.rel", "obs.lossy", "async.lossy"];

    // 1. Scoped non-default turn claiming `origin_profile: "personal"` must clamp to `"shared"`.
    //    Idle (`turn == 0`) notifications remain dropped for all three observe-wire modes.
    let unclamped_team_scope = json!({
        "origin_alias": "team-a",
        "origin_uid": "uid-team-a",
        "origin_profile": "personal",
        "origin_remote": true,
        "acl_hash": "abc",
        "allowed_read": ["team-a"],
        "allowed_write": ["team-a"],
        "initiating_principal": "human:bob",
        "provenance": "request",
    });
    let mut expected_team_scope = unclamped_team_scope.clone();
    expected_team_scope["origin_profile"] = json!("shared");
    ctx.set_trusted("turn_store", unclamped_team_scope);

    for kind in kinds {
        ctx.dispatch_turn_event(Event::new(kind, json!({"tag": "drop-turn-0"})), 0, &q, &stop)
            .await
            .unwrap();
    }
    for kind in kinds {
        ctx.dispatch_turn_event(Event::new(kind, json!({"tag": "scoped-team"})), 3, &q, &stop)
            .await
            .unwrap();
    }
    ctx.dispatch_turn_event(Event::new("sync.barrier", json!({"n": 1})), 3, &q, &stop)
        .await
        .unwrap();

    // 2. Scoped primary personal turn keeps `origin_profile: "personal"` and forwards `trusted`.
    let personal_scope = json!({
        "origin_alias": "personal",
        "origin_uid": "uid-personal",
        "origin_profile": "personal",
        "acl_hash": "",
        "allowed_read": ["personal"],
        "allowed_write": ["personal"],
        "initiating_principal": "human:alice",
        "provenance": "directive",
    });
    ctx.set_trusted("turn_store", personal_scope.clone());
    for kind in kinds {
        ctx.dispatch_turn_event(Event::new(kind, json!({"tag": "scoped-personal"})), 4, &q, &stop)
            .await
            .unwrap();
    }
    ctx.dispatch_turn_event(Event::new("sync.barrier", json!({"n": 2})), 4, &q, &stop)
        .await
        .unwrap();

    // 3. Unscoped turns (absent or explicit null `turn_store`) omit `"trusted"` even when other
    //    allowlisted keys (`principal`, `trace_id`) remain set.
    ctx.remove_trusted("turn_store");
    for kind in kinds {
        ctx.dispatch_turn_event(Event::new(kind, json!({"tag": "unscoped-absent"})), 5, &q, &stop)
            .await
            .unwrap();
    }
    ctx.set_trusted("turn_store", Value::Null);
    for kind in kinds {
        ctx.dispatch_turn_event(Event::new(kind, json!({"tag": "unscoped-null"})), 6, &q, &stop)
            .await
            .unwrap();
    }
    ctx.dispatch_turn_event(Event::new("sync.barrier", json!({"n": 3})), 6, &q, &stop)
        .await
        .unwrap();

    ctx.remove_trusted("turn_store");
    let _ = ctx.dispatch_turn_event(Event::new("app.shutdown", json!({})), 6, &q, &stop).await;

    let wire = fs::read_to_string(&log_path).unwrap();
    for secret in [
        "tok-personal-secret",
        "tok-team-a-secret",
        "tok-top-secret",
        "tok-env-auth-secret",
        "tok-env-admin-secret",
        "IMP_STORE_AUTH_TOKEN",
        "IMP_STORE_ADMIN_TOKEN",
    ] {
        assert!(!wire.contains(secret), "secret {secret} leaked on wire: {wire}");
    }
    assert!(!wire.contains("drop-turn-0"), "turn 0 non-default observe was not dropped: {wire}");

    let frames: Vec<Value> =
        wire.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect();
    let observe_frames: Vec<&Value> =
        frames.iter().filter(|v| v["method"] == METHOD_EVENT_OBSERVE).collect();
    assert_eq!(observe_frames.len(), 12, "expected 12 event/observe frames: {observe_frames:?}");
    assert!(
        !frames.iter().any(|v| {
            v["method"] == METHOD_EVENT_HANDLE
                && kinds.contains(&v["params"]["kind"].as_str().unwrap_or(""))
        }),
        "lossy async and observe must use event/observe, not event/handle: {frames:?}"
    );

    let find_frame = |tag: &str, kind: &str| -> &Value {
        observe_frames
            .iter()
            .copied()
            .find(|v| v["params"]["payload"]["tag"] == tag && v["params"]["kind"] == kind)
            .unwrap_or_else(|| panic!("missing event/observe frame for ({tag}, {kind})"))
    };

    for (tag, expected_scope) in [
        ("scoped-team", &expected_team_scope),
        ("scoped-personal", &personal_scope),
    ] {
        for kind in kinds {
            let frame = find_frame(tag, kind);
            let trusted = frame["params"]
                .get("trusted")
                .unwrap_or_else(|| panic!("missing trusted on ({tag}, {kind}): {frame}"));
            assert_eq!(&trusted["turn_store"], expected_scope, "({tag}, {kind})");
            assert_eq!(trusted["principal"], json!("agent:lead"), "({tag}, {kind})");
            assert_eq!(trusted["trace_id"], json!("trace-obs-1"), "({tag}, {kind})");
            assert_eq!(&trusted["call_context"], &call_ctx, "({tag}, {kind})");
            assert_eq!(trusted["spawn_env"], json!({"SAFE_FLAG": "1"}), "({tag}, {kind})");
            assert!(trusted.get("stores").is_none(), "stores leaked on ({tag}, {kind})");
            assert!(
                trusted.get("store_auth_token").is_none(),
                "store_auth_token leaked on ({tag}, {kind})"
            );
        }
    }

    for tag in ["unscoped-absent", "unscoped-null"] {
        for kind in kinds {
            let frame = find_frame(tag, kind);
            assert!(
                frame["params"].get("trusted").is_none(),
                "unscoped ({tag}, {kind}) must omit trusted: {frame}"
            );
        }
    }
}

#[tokio::test]
async fn plugin_builder_event_observe_trusted_schema_and_malformed_envelope() {
    use impromptu_core::plugin::lifecycle::EventEnvelope;
    use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::BufReader;

    let legacy_seen: Arc<Mutex<Vec<EventParams>>> = Arc::default();
    let legacy_notify = Arc::new(tokio::sync::Notify::new());
    let handle_calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let (ls, ln, hc) = (Arc::clone(&legacy_seen), Arc::clone(&legacy_notify), Arc::clone(&handle_calls));

    let legacy_builder = PluginBuilder::new("legacy_obs")
        .version("0.1.0")
        .on_event_observe(move |ev| {
            let (ls, ln) = (Arc::clone(&ls), Arc::clone(&ln));
            async move {
                ls.lock().unwrap().push(ev);
                ln.notify_waiters();
                Ok(())
            }
        })
        .on_event_handle(move |ev| {
            let hc = Arc::clone(&hc);
            async move {
                hc.lock().unwrap().push(ev.kind);
                Ok(EventHandleResult::default())
            }
        });

    let specs = legacy_builder.method_specs().expect("method_specs");
    validate_hello_methods("legacy_obs", &specs).expect("validate_hello_methods");
    let obs_spec = specs
        .iter()
        .find(|s| s.method == METHOD_EVENT_OBSERVE)
        .expect("event/observe spec");
    assert_eq!(obs_spec, &MethodSpec::notify::<EventParams>(METHOD_EVENT_OBSERVE));

    let (ar, pw) = tokio::io::duplex(16 * 1024);
    let (pr, aw) = tokio::io::duplex(16 * 1024);
    let srv = tokio::spawn(async move { legacy_builder.serve_io(pr, pw).await });
    let peer = RpcPeer::spawn(BufReader::new(ar), aw, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "obs-test".into(),
                granted: vec!["events.observe".into(), "events.blocking".into()],
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();

    // Shared envelope decoder rejects malformed `trusted` with `InvalidParams` on `event/handle`.
    let bad_handle = peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({"kind": "bad.handle", "turn": 1, "payload": {}, "trusted": "bad"}),
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .expect_err("malformed event/handle envelope must fail");
    assert_eq!(bad_handle.error_code(), Some(RpcErrorCode::InvalidParams));
    assert!(handle_calls.lock().unwrap().is_empty());

    // `event/observe` remains notify-only (rejects requests carrying an `id`).
    let obs_with_id = peer
        .call(
            METHOD_EVENT_OBSERVE,
            json!({"kind": "with.id", "turn": 1, "payload": {}}),
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .expect_err("notify-only event/observe must reject id");
    assert_eq!(obs_with_id.error_code(), Some(RpcErrorCode::InvalidRequest));

    // Legacy `on_event_observe` accepts `EventEnvelope` cleanly and ignores malformed `trusted`.
    let env = EventEnvelope::from_parts(
        &EventParams { kind: "ok.env".into(), turn: 2, payload: json!({"x": 1}), ..Default::default() },
        BTreeMap::from([("turn_store".into(), json!({"origin_alias": "team-a"}))]),
    );
    peer.notify(METHOD_EVENT_OBSERVE, serde_json::to_value(env).unwrap()).await.unwrap();
    peer.notify(
        METHOD_EVENT_OBSERVE,
        json!({"kind": "bad.obs", "turn": 2, "payload": {}, "trusted": "bad"}),
    )
    .await
    .unwrap();
    peer.notify(
        METHOD_EVENT_OBSERVE,
        serde_json::to_value(EventParams {
            kind: "ok.sentinel".into(),
            turn: 2,
            payload: json!({}),
            ..Default::default()
        })
        .unwrap(),
    )
    .await
    .unwrap();

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let notified = legacy_notify.notified();
            if legacy_seen.lock().unwrap().iter().any(|e| e.kind == "ok.sentinel") {
                break;
            }
            notified.await;
        }
    })
    .await
    .expect("sentinel delivered");

    let seen_kinds: Vec<String> =
        legacy_seen.lock().unwrap().iter().map(|e| e.kind.clone()).collect();
    assert_eq!(seen_kinds, vec!["ok.env", "ok.sentinel"]);
    assert_eq!(legacy_seen.lock().unwrap()[0].payload, json!({"x": 1}));

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    peer.close();
    let _ = tokio::time::timeout(Duration::from_secs(5), srv).await;

    // `on_event_observe_with_trusted` keeps the exact same `MethodSpec`, delivers out-of-band
    // `trusted` separately from `payload`, yields an empty map for bare/empty envelopes, and
    // never invokes the hook on malformed `trusted`.
    type Observed = (EventParams, BTreeMap<String, Value>);
    let trusted_seen: Arc<Mutex<Vec<Observed>>> = Arc::default();
    let trusted_notify = Arc::new(tokio::sync::Notify::new());
    let (ts, tn) = (Arc::clone(&trusted_seen), Arc::clone(&trusted_notify));
    let trusted_builder = PluginBuilder::new("trusted_obs")
        .version("0.1.0")
        .on_event_observe_with_trusted(move |ev, trusted| {
            let (ts, tn) = (Arc::clone(&ts), Arc::clone(&tn));
            async move {
                ts.lock().unwrap().push((ev, trusted));
                tn.notify_waiters();
                Ok(())
            }
        });

    let t_specs = trusted_builder.method_specs().expect("method_specs");
    validate_hello_methods("trusted_obs", &t_specs).expect("validate_hello_methods");
    assert_eq!(
        t_specs.iter().find(|s| s.method == METHOD_EVENT_OBSERVE),
        Some(&MethodSpec::notify::<EventParams>(METHOD_EVENT_OBSERVE))
    );

    let (ar2, pw2) = tokio::io::duplex(16 * 1024);
    let (pr2, aw2) = tokio::io::duplex(16 * 1024);
    let srv2 = tokio::spawn(async move { trusted_builder.serve_io(pr2, pw2).await });
    let peer2 = RpcPeer::spawn(BufReader::new(ar2), aw2, RpcRegistry::new());
    let _: HelloReply = peer2
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "obs-trusted-test".into(),
                granted: vec!["events.observe".into()],
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();

    let expected_trusted = BTreeMap::from([
        ("principal".into(), json!("agent:lead")),
        ("turn_store".into(), json!({"origin_alias": "team-a", "origin_uid": "uid-1"})),
    ]);
    let scoped_env = EventEnvelope::from_parts(
        &EventParams {
            kind: "ok.scoped".into(),
            turn: 3,
            payload: json!({"trusted": {"billing_scope": "team"}}),
            ..Default::default()
        },
        expected_trusted.clone(),
    );
    peer2.notify(METHOD_EVENT_OBSERVE, serde_json::to_value(scoped_env).unwrap()).await.unwrap();
    peer2
        .notify(
            METHOD_EVENT_OBSERVE,
            json!({"kind": "ok.empty", "turn": 3, "payload": {}, "trusted": {}}),
        )
        .await
        .unwrap();
    for bad_trusted in [json!("bad"), json!([]), json!(123), json!(null)] {
        peer2
            .notify(
                METHOD_EVENT_OBSERVE,
                json!({"kind": "bad.trusted", "turn": 3, "payload": {}, "trusted": bad_trusted}),
            )
            .await
            .unwrap();
    }
    peer2
        .notify(
            METHOD_EVENT_OBSERVE,
            serde_json::to_value(EventParams {
                kind: "ok.bare".into(),
                turn: 4,
                payload: json!({"trusted": {"store_uid": "spoof"}}),
                ..Default::default()
            })
            .unwrap(),
        )
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let notified = trusted_notify.notified();
            if trusted_seen.lock().unwrap().iter().any(|(e, _)| e.kind == "ok.bare") {
                break;
            }
            notified.await;
        }
    })
    .await
    .expect("bare sentinel delivered");

    let recorded = trusted_seen.lock().unwrap().clone();
    let recorded_kinds: Vec<&str> = recorded.iter().map(|(e, _)| e.kind.as_str()).collect();
    assert_eq!(recorded_kinds, vec!["ok.scoped", "ok.empty", "ok.bare"]);
    assert_eq!(recorded[0].1, expected_trusted);
    assert!(recorded[1].1.is_empty());
    assert!(recorded[2].1.is_empty());

    peer2
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
        )
        .await
        .unwrap();
    peer2.close();
    let _ = tokio::time::timeout(Duration::from_secs(5), srv2).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_multi_plugin_tools_invoke_allows_siblings_and_blocks_self_and_ancestor_cycles() {
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_core::{Context, EventQueue, Func, Output};
    use impromptu_services::{ContextPolicyExt, ToolPolicy};
    use impromptu_turn::{DoorClass, ToolCall};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::{Barrier, Notify};
    use tokio_util::sync::CancellationToken;

    let dir = TempDir::new().unwrap();
    let script = dir.path().join("relay.sh");
    // Minimal POSIX NDJSON relay supporting:
    //   ok | fail | list | call:<target>:<rest> | seq:<step1>;<step2>[;...]
    // Buffers any inbound request arriving while awaiting a reverse-RPC reply so
    // post-cancellation follow-up calls are never dropped.
    write_exec_script(
        &script,
        r#"#!/bin/sh
pname="$1"
extra_tools="$2"
qfile="$3"
: > "$qfile"
next_id=1000

extract_id() {
  printf '%s\n' "$1" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p'
}
extract_str() {
  printf '%s\n' "$1" | sed -n "s/.*\"$2\":\"\([^\"]*\)\".*/\1/p"
}
extract_code() {
  printf '%s\n' "$1" | sed -n 's/.*"code"[[:space:]]*:[[:space:]]*\(-*[0-9][0-9]*\).*/\1/p'
}
json_esc() {
  printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}

await_reply() {
  want="$1"
  REPLY_LINE=""
  while IFS= read -r rline; do
    case "$rline" in
      *'"method":'*)
        printf '%s\n' "$rline" >> "$qfile"
        continue
        ;;
    esac
    if [ "$(extract_id "$rline")" = "$want" ]; then
      REPLY_LINE="$rline"
      return 0
    fi
  done
  return 1
}

run_step() {
  step="$1"
  tname="$2"
  STEP_OUT=""
  case "$step" in
    ""|ok)
      STEP_OUT="ok:${pname}:${tname}"
      ;;
    list)
      rid="$next_id"
      next_id=$((next_id + 1))
      printf '{"jsonrpc":"2.0","id":%s,"method":"tools/list","params":{}}\n' "$rid"
      await_reply "$rid" || { STEP_OUT="ERR:eof"; return 0; }
      case "$REPLY_LINE" in
        *'"error":'*)
          STEP_OUT="ERR:$(extract_code "$REPLY_LINE"):$(extract_str "$REPLY_LINE" message)"
          ;;
        *)
          STEP_OUT="$(printf '%s\n' "$REPLY_LINE" | grep -oE '"name":"[^"]+"' | sed 's/"name":"//;s/"$//' | LC_ALL=C sort | paste -sd, -)"
          ;;
      esac
      ;;
    call:*)
      after="${step#call:}"
      target="${after%%:*}"
      rest="${after#*:}"
      rid="$next_id"
      next_id=$((next_id + 1))
      printf '{"jsonrpc":"2.0","id":%s,"method":"tools/call","params":{"name":"%s","args":{"plan":"%s"},"turn":1}}\n' "$rid" "$target" "$rest"
      await_reply "$rid" || { STEP_OUT="ERR:eof"; return 0; }
      case "$REPLY_LINE" in
        *'"error":'*)
          STEP_OUT="ERR:$(extract_code "$REPLY_LINE"):$(extract_str "$REPLY_LINE" message)"
          ;;
        *)
          STEP_OUT="OK:$(extract_str "$REPLY_LINE" text)"
          ;;
      esac
      ;;
    *)
      STEP_OUT="ERR:bad_step:${step}"
      ;;
  esac
}

handle_line() {
  line="$1"
  id="$(extract_id "$line")"
  case "$line" in
    *'"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"name":"%s","version":"1","rpc_version":1,"tools":%s}}\n' "$id" "$pname" "$extra_tools"
      ;;
    *'"rpc/methods"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"methods":[{"name":"plugin/hello"},{"name":"plugin/shutdown"},{"name":"tools/call"},{"name":"rpc/methods"},{"name":"rpc/cancel"}]}}\n' "$id"
      ;;
    *'"tools/call"'*)
      tname="$(extract_str "$line" name)"
      plan="$(extract_str "$line" plan)"
      case "$plan" in
        fail)
          printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"boom:%s:%s"}}\n' "$id" "$pname" "$tname"
          ;;
        seq:*)
          rem="${plan#seq:}"
          acc=""
          while [ -n "$rem" ]; do
            case "$rem" in
              *';'*)
                cur="${rem%%;*}"
                rem="${rem#*;}"
                ;;
              *)
                cur="$rem"
                rem=""
                ;;
            esac
            run_step "$cur" "$tname"
            if [ -z "$acc" ]; then
              acc="$STEP_OUT"
            else
              acc="${acc}|${STEP_OUT}"
            fi
          done
          printf '{"jsonrpc":"2.0","id":%s,"result":{"text":"%s"}}\n' "$id" "$(json_esc "$acc")"
          ;;
        *)
          run_step "$plan" "$tname"
          printf '{"jsonrpc":"2.0","id":%s,"result":{"text":"%s"}}\n' "$id" "$(json_esc "$STEP_OUT")"
          ;;
      esac
      ;;
    *'"plugin/shutdown"'*)
      exit 0
      ;;
  esac
}

while :; do
  if [ -s "$qfile" ]; then
    line="$(sed -n '1p' "$qfile")"
    sed '1d' "$qfile" > "${qfile}.tmp" && mv "${qfile}.tmp" "$qfile"
  else
    IFS= read -r line || break
  fi
  handle_line "$line"
done
"#,
    );

    let make_plugin = |name: &str, extra_tools: &str, tools: &[(&str, &str)]| -> PluginSpec {
        let pdir = dir.path().join(name);
        let qfile = dir.path().join(format!("{name}.queue"));
        let mut toml = format!(
            "name = \"{name}\"\nversion = \"1\"\nrpc_version = 1\nhandshake = true\ncmd = [\"/bin/sh\", \"{}\", \"{name}\", '{extra_tools}', \"{}\"]\n[capabilities]\nallow = [\"tools\", \"tools.invoke\"]\n",
            script.display(),
            qfile.display(),
        );
        for (tname, door) in tools {
            toml.push_str(&format!(
                "\n[[tools]]\nname = \"{tname}\"\ndescription = \"{tname}\"\ndoor = \"{door}\"\n"
            ));
        }
        write_fixture_file(&pdir.join("plugin.toml"), &toml);
        load_manifest_spec_granted(&pdir).unwrap()
    };

    let codemode = make_plugin(
        "codemode",
        "[]",
        &[("tool_search", "read"), ("tool_execute", "two_way")],
    );
    let automations = make_plugin(
        "automations",
        r#"[{"name":"automation.dynamic","description":"dyn","door":"read"}]"#,
        &[
            ("automation.create", "two_way"),
            ("automation.list", "read"),
            ("cron_trigger_list", "read"),
            ("cron_trigger_upsert", "two_way"),
        ],
    );
    let flywheel = make_plugin(
        "flywheel",
        "[]",
        &[("flywheel_status", "read"), ("flywheel_pause", "two_way")],
    );

    let mut exec = ExecPlugins::from_specs(vec![codemode, automations, flywheel]);
    exec.prepare().await.unwrap();

    let barrier_1 = Arc::new(Barrier::new(2));
    let barrier_2 = Arc::new(Barrier::new(2));
    let hang_entered = Arc::new(Notify::new());
    let host_spec = |name: &str| {
        json!({"name": name, "description": name, "parameters": {"type": "object", "properties": {}}})
    };

    let mut ctx = Context::default();
    ctx.tool(
        Func::tool(host_spec("host_echo"), |_| async { Ok(Output::text("ok:host:host_echo")) })
            .with_door(DoorClass::Read),
    );
    {
        let b = barrier_1.clone();
        ctx.tool(
            Func::tool(host_spec("host_barrier_1"), move |_| {
                let b = b.clone();
                async move {
                    b.wait().await;
                    Ok(Output::text("b1"))
                }
            })
            .with_door(DoorClass::Read),
        );
    }
    {
        let b = barrier_2.clone();
        ctx.tool(
            Func::tool(host_spec("host_barrier_2"), move |_| {
                let b = b.clone();
                async move {
                    b.wait().await;
                    Ok(Output::text("b2"))
                }
            })
            .with_door(DoorClass::Read),
        );
    }
    {
        let entered = hang_entered.clone();
        ctx.tool(
            Func::tool(host_spec("host_hang"), move |_| {
                let entered = entered.clone();
                async move {
                    entered.notify_one();
                    std::future::pending::<Result<Output, String>>().await
                }
            })
            .with_door(DoorClass::Read),
        );
    }
    ctx.install(&exec).unwrap();
    ctx.set_tool_policy(ToolPolicy::default());

    // 0. Default ToolPolicy defers automation.*, cron_trigger_*, and flywheel_* out of
    //    top-level visible_tool_names while keeping codemode and host tools visible.
    let visible = ctx.visible_tool_names().expect("default ToolPolicy defers when codemode active");
    assert_eq!(
        visible,
        vec![
            "host_barrier_1",
            "host_barrier_2",
            "host_echo",
            "host_hang",
            "tool_execute",
            "tool_search",
        ]
    );

    async fn invoke(ctx: &mut Context, step: u64, name: &str, plan: &str) -> String {
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        let res = tokio::time::timeout(
            Duration::from_secs(10),
            ctx.invoke_tool_checked(
                ToolCall {
                    id: format!("c-{step}"),
                    name: name.into(),
                    args: json!({ "plan": plan }),
                    signature: None,
                },
                1,
                step,
                &q,
                &stop,
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("timed out calling {name} ({plan})"))
        .unwrap_or_else(|_| panic!("preempted calling {name} ({plan})"));
        res.output.unwrap_or_else(|e| panic!("unexpected error calling {name} ({plan}): {e}"))
    }

    let forbidden = format!("ERR:{}:", RpcErrorCode::Forbidden.code());
    let expected_codemode_list = "automation.create,automation.dynamic,automation.list,cron_trigger_list,cron_trigger_upsert,flywheel_pause,flywheel_status,host_barrier_1,host_barrier_2,host_echo,host_hang";

    // 1. Cross-plugin discovery and invocation from codemode (including dynamic handshake tool).
    assert_eq!(invoke(&mut ctx, 1, "tool_search", "list").await, expected_codemode_list);
    for (step, tool, owner) in [
        (2, "automation.create", "automations"),
        (3, "automation.list", "automations"),
        (4, "automation.dynamic", "automations"),
        (5, "cron_trigger_list", "automations"),
        (6, "flywheel_status", "flywheel"),
    ] {
        assert_eq!(
            invoke(&mut ctx, step, "tool_execute", &format!("call:{tool}:ok")).await,
            format!("OK:ok:{owner}:{tool}")
        );
    }

    // 2. Direct self-calls fail closed (both manifest-declared and dynamic handshake tools).
    for (step, caller, target) in [
        (10, "tool_execute", "tool_execute"),
        (11, "tool_execute", "tool_search"),
        (12, "automation.list", "automation.create"),
        (13, "automation.list", "automation.dynamic"),
        (14, "flywheel_status", "flywheel_pause"),
    ] {
        let out = invoke(&mut ctx, step, caller, &format!("call:{target}:ok")).await;
        assert!(
            out.starts_with(&forbidden),
            "expected Forbidden self-call for {caller} -> {target}, got {out}"
        );
    }
    let dyn_self = invoke(&mut ctx, 15, "automation.list", "call:automation.dynamic:ok").await;
    assert!(
        dyn_self.contains("forbidden") && dyn_self.contains("automations -> automations"),
        "expected cycle message for dynamic self-call, got {dyn_self}"
    );

    // 3. Active ancestors are hidden from nested tools/list and indirect cycles fail closed.
    assert_eq!(
        invoke(&mut ctx, 20, "tool_execute", "call:automation.list:list").await,
        "OK:flywheel_pause,flywheel_status,host_barrier_1,host_barrier_2,host_echo,host_hang"
    );
    assert_eq!(
        invoke(
            &mut ctx,
            21,
            "tool_execute",
            "call:automation.create:call:flywheel_status:list"
        )
        .await,
        "OK:OK:host_barrier_1,host_barrier_2,host_echo,host_hang"
    );
    for (step, plan, expected_prefix, expected_cycle) in [
        (
            22,
            "call:automation.create:call:tool_execute:ok",
            format!("OK:{forbidden}"),
            "codemode -> automations -> codemode",
        ),
        (
            23,
            "call:automation.create:call:tool_search:ok",
            format!("OK:{forbidden}"),
            "codemode -> automations -> codemode",
        ),
        (
            24,
            "call:automation.create:call:flywheel_status:call:tool_execute:ok",
            format!("OK:OK:{forbidden}"),
            "codemode -> automations -> flywheel -> codemode",
        ),
        (
            25,
            "call:automation.create:call:flywheel_status:call:automation.dynamic:ok",
            format!("OK:OK:{forbidden}"),
            "codemode -> automations -> flywheel -> automations",
        ),
    ] {
        let out = invoke(&mut ctx, step, "tool_execute", plan).await;
        assert!(
            out.starts_with(&expected_prefix)
                && out.contains("forbidden")
                && out.contains(expected_cycle),
            "expected Forbidden ancestor cycle ({expected_cycle}) for {plan}, got {out}"
        );
    }

    // 4. Sibling non-cycle calls (A -> B, then A -> C -> B) after B succeeds or errors,
    //    plus automations calling non-ancestor tools (host + codemode) once codemode returns.
    assert_eq!(
        invoke(
            &mut ctx,
            30,
            "tool_execute",
            "seq:call:automation.create:ok;call:flywheel_status:call:automation.list:ok"
        )
        .await,
        "OK:ok:automations:automation.create|OK:OK:ok:automations:automation.list"
    );
    let after_err = invoke(
        &mut ctx,
        31,
        "tool_execute",
        "seq:call:automation.create:fail;call:flywheel_status:call:automation.list:ok",
    )
    .await;
    let (first, second) = after_err.split_once('|').expect("two seq outputs");
    assert!(first.starts_with("ERR:") && first.contains("boom:automations:automation.create"), "{first}");
    assert_eq!(second, "OK:OK:ok:automations:automation.list");
    assert_eq!(
        invoke(&mut ctx, 32, "automation.list", "seq:call:host_echo:ok;call:tool_search:ok").await,
        "OK:ok:host:host_echo|OK:ok:codemode:tool_search"
    );

    // 5. Cancellation unwinds active sessions and ancestor state cleanly.
    {
        let mut cancel_ctx = ctx.clone();
        let cancel_q = EventQueue::default();
        let cancel_stop = CancellationToken::new();
        let stop_trigger = cancel_stop.clone();
        let entered_fut = hang_entered.notified();
        let handle = tokio::spawn(async move {
            cancel_ctx
                .invoke_tool_checked(
                    ToolCall {
                        id: "c-cancel".into(),
                        name: "tool_execute".into(),
                        args: json!({ "plan": "call:automation.create:call:host_hang:ok" }),
                        signature: None,
                    },
                    1,
                    40,
                    &cancel_q,
                    &cancel_stop,
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(10), entered_fut)
            .await
            .expect("nested host_hang entered");
        stop_trigger.cancel();
        let cancelled = tokio::time::timeout(Duration::from_secs(10), handle)
            .await
            .expect("cancelled call returned")
            .expect("task did not panic");
        assert!(cancelled.is_err(), "expected preemption on cancel");
    }
    assert_eq!(
        invoke(&mut ctx, 41, "tool_execute", "call:flywheel_status:call:automation.list:ok").await,
        "OK:OK:ok:automations:automation.list"
    );
    assert_eq!(
        invoke(&mut ctx, 42, "automation.list", "call:tool_search:ok").await,
        "OK:ok:codemode:tool_search"
    );

    // 6. Concurrent non-cyclic sessions do not cross-contaminate ancestor stacks.
    let mut ctx_a = ctx.clone();
    let mut ctx_b = ctx.clone();
    let plan = "seq:call:host_barrier_1:ok;list;call:host_barrier_2:ok";
    let (out_a, out_b) = tokio::join!(
        invoke(&mut ctx_a, 50, "tool_search", plan),
        invoke(&mut ctx_b, 51, "flywheel_status", plan),
    );
    assert_eq!(out_a, format!("OK:b1|{expected_codemode_list}|OK:b2"));
    assert_eq!(
        out_b,
        "OK:b1|automation.create,automation.dynamic,automation.list,cron_trigger_list,cron_trigger_upsert,host_barrier_1,host_barrier_2,host_echo,host_hang,tool_execute,tool_search|OK:b2"
    );

    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let _ = ctx
        .dispatch_turn_event(Event::new("app.shutdown", json!({})), 0, &q, &stop)
        .await;
}
