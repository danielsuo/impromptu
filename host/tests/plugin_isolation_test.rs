use impromptu_host::ContextTurnExt;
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
