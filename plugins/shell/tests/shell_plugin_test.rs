//! Hermetic unit and integration tests for the non-native `shell` plugin (`plugin.toml` +
//! `impromptu-shell` NDJSON binary).

use impromptu_turn::ContextTurnExt;
#[path = "../../../plugins/turn/tests/common/mod.rs"]
mod common;

use common::{reply_calls, reply_text, tc, MockModel};
use impromptu_core::plugin::{
    load_specs_from_paths,
    HelloParams,
    HelloReply,
    ShutdownParams,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::{Context, Event};
use impromptu_services::{ContextPolicyExt, ToolPolicy};
use impromptu_shell::{
    builtin_plugin_spec, find_shell_bin, find_shell_plugin_dir, find_shell_plugin_dir_in,
    run_stdio_plugin_with_io, LoopBreaker, Shell,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::io::BufReader;

#[tokio::test] // allow_core_test
async fn shell_plugin_toml_loads_and_executes_shell_over_ndjson() {
    let dir = find_shell_plugin_dir().expect("plugins/shell/plugin.toml should exist");
    let bin = find_shell_bin().expect("impromptu-shell binary should exist");
    let mut specs = load_specs_from_paths(&[dir], None).unwrap();
    let mut spec = specs.pop().expect("shell plugin.toml spec");
    spec.cmd = vec![bin.display().to_string()];

    let tmp = tempfile::tempdir().unwrap();
    for (k, v) in Shell::in_dir(tmp.path()).to_env() {
        spec.env.insert(k, v);
    }
    spec.allowed = impromptu_core::plugin::CapabilitySet::from_strings([
        "tools",
        "events.blocking",
        "events.emit",
    ])
    .unwrap();

    let mut oop = ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.unwrap();
    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "t1",
            "run_shell_command",
            json!({"command": "printf ok-sh"}),
        )]),
        reply_text("all-done"),
    ]));
    let mut ctx = Context::with_model(model.clone()).with(|c| {
        oop.register(c);
        impromptu_turn::Turn::default().register(c);
    });
    ctx.source(|sink, _| async move {
        sink.push(Event::new(
            "external",
            json!({"source": "test", "text": "go"}),
        ));
        sink.push(Event::new("shutdown", Value::Null));
    });
    let _ = ctx.run().await.unwrap();

    let __msgs = ctx.turn_state().messages;
    let res = &__msgs
        .iter()
        .find(|m| !m.results.is_empty())
        .unwrap()
        .results;
    assert_eq!(res.len(), 1);
    assert!(res[0].output.as_deref().unwrap().contains("ok-sh"));
}

#[tokio::test] // allow_core_test
async fn shell_plugin_loop_breaker_escalation_and_core_policy_over_ndjson() {
    let tmp = tempfile::tempdir().unwrap();
    let policy = ToolPolicy::default().allow(["get_*"]);
    let lb = LoopBreaker::default()
        .max_streak(2)
        .emit_target("test://alerts")
        .agent_id("worker-ndjson");
    let spec = builtin_plugin_spec(&Shell::in_dir(tmp.path()), &lb, None, None)
        .expect("impromptu-shell binary should exist");
    let mut oop = ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.unwrap();

    let m1 = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "c1",
            "run_shell_command",
            json!({"command": "echo hi"}),
        )]),
        reply_text("policy-checked"),
    ]));
    let mut ctx1 = Context::with_model(m1)
        .with_tool_policy(policy)
        .with(|c| {
            oop.register(c);
            impromptu_turn::Turn::default().register(c);
        });
    ctx1.source(|sink, _| async move {
        sink.push(Event::new(
            "external",
            json!({"source": "test", "text": "go"}),
        ));
        sink.push(Event::new("shutdown", Value::Null));
    });
    let _ = ctx1.run().await.unwrap();
    let __msgs = ctx1.turn_state().messages;
    let denied = &__msgs
        .iter()
        .find(|m| !m.results.is_empty())
        .unwrap()
        .results[0];
    assert!(denied.output.as_ref().unwrap_err().contains("blocked by"));

    let spec2 = builtin_plugin_spec(&Shell::default(), &lb, None, None).unwrap();
    let mut oop2 = ExecPlugins::from_specs(vec![spec2]);
    oop2.prepare().await.unwrap();
    let fail = || {
        reply_calls(vec![tc(
            "f",
            "run_shell_command",
            json!({"command": "exit 7"}),
        )])
    };
    let m2 = Arc::new(MockModel::scripted(vec![
        fail(),
        fail(),
        reply_text("unreachable"),
    ]));
    let seen_ev = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen_cb = seen_ev.clone();
    let aborts = Arc::new(Mutex::new(Vec::<String>::new()));
    let aborts_cb = aborts.clone();
    let mut ctx2 = Context::with_model(m2).with(|c| {
        oop2.register(c);
        impromptu_turn::Turn::default().register(c);
    });
    ctx2.on("esc", ["loop_breaker.escalate"], move |inp, _| {
        let s = seen_cb.clone();
        async move {
            s.lock().unwrap().push(inp.event.payload);
            Ok(impromptu_core::Output::default())
        }
    });
    ctx2.on("td", ["turn.done"], move |inp, _| {
        let a = aborts_cb.clone();
        async move {
            if let Some(err) = inp.event.payload["error"].as_str() {
                a.lock().unwrap().push(err.to_string());
            }
            Ok(impromptu_core::Output::default())
        }
    });
    ctx2.source(|sink, _| async move {
        sink.push(Event::new(
            "external",
            json!({"source": "test", "text": "go"}),
        ));
        sink.push(Event::new("shutdown", Value::Null));
    });
    let spawn_err = ctx2.run().await.unwrap_err();
    assert!(
        spawn_err.contains("failed 2 consecutive times"),
        "{spawn_err}"
    );
    let ab = aborts.lock().unwrap();
    assert_eq!(ab.len(), 1);
    assert!(ab[0].contains("failed 2 consecutive times"), "{ab:?}");
    let evs = seen_ev.lock().unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0]["target"], "test://alerts");
    assert_eq!(evs[0]["agent"], "worker-ndjson");
}

#[tokio::test] // allow_core_test
async fn shell_ndjson_hello_register_and_shutdown_in_memory() {
    let (in_tx, in_rx) = tokio::io::duplex(4096);
    let (out_tx, out_rx) = tokio::io::duplex(4096);
    let server = tokio::spawn(async move { run_stdio_plugin_with_io(None, in_rx, out_tx).await });

    let peer = RpcPeer::spawn(BufReader::new(out_rx), in_tx, RpcRegistry::new());
    let reg: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test-agent".into(),
                runtime_id: 1,
                granted: Vec::new(),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(reg.name.as_deref(), Some("shell"));

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "test".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    server.await.unwrap().unwrap();
}

#[tokio::test] // allow_core_test
async fn shell_plugin_honors_imp_shell_timeout_secs() {
    let mut spec = builtin_plugin_spec(&Shell::default(), &LoopBreaker::default(), None, None)
        .expect("impromptu-shell binary should exist");
    spec.env.insert("IMP_SHELL_TIMEOUT_SECS".into(), "1".into());
    let mut oop = ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.unwrap();

    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "t1",
            "run_shell_command",
            json!({"command": "sleep 3"}),
        )]),
        reply_text("after-timeout"),
    ]));
    let mut ctx = Context::with_model(model).with(|c| {
        oop.register(c);
        impromptu_turn::Turn::default().register(c);
    });
    ctx.source(|sink, _| async move {
        sink.push(Event::new(
            "external",
            json!({"source": "test", "text": "go"}),
        ));
        sink.push(Event::new("shutdown", Value::Null));
    });
    let _ = ctx.run().await.unwrap();
    let __msgs = ctx.turn_state().messages;
    let msg = __msgs
        .iter()
        .find(|m| !m.results.is_empty())
        .unwrap();
    let out = msg.results[0].output.as_deref().unwrap();
    assert!(
        out.contains("timed out after 1s"),
        "expected 1s timeout, got: {out}"
    );
}

#[tokio::test] // allow_core_test
async fn shell_plugin_subagent_skips_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("source_ran");
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[[sources]]\nkind = \"sub_src\"\ncmd = \"touch {}\"\n",
            marker.display()
        ),
    )
    .unwrap();
    let mut spec = builtin_plugin_spec(
        &Shell::default(),
        &LoopBreaker::default(),
        Some(&cfg),
        None,
    )
    .expect("impromptu-shell binary should exist");
    spec.env.insert("IMP_SHELL_SUBAGENT".into(), "1".into());
    let mut oop = ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.unwrap();

    let model = Arc::new(MockModel::scripted(vec![reply_text("done")]));
    let mut ctx = Context::with_model(model).with(|c| {
        oop.register(c);
        impromptu_turn::Turn::default().register(c);
    });
    ctx.source(|sink, _| async move {
        sink.push(Event::new(
            "external",
            json!({"source": "test", "text": "go"}),
        ));
        sink.push(Event::new("shutdown", Value::Null));
    });
    let _ = ctx.run().await.unwrap();
    assert!(!marker.exists(), "subagent must not spawn [[sources]]");
}

#[test]
fn shell_builtin_plugin_spec_ignores_unrelated_cwd_plugin_toml_and_sets_emit_allow() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("plugin.toml"),
        "name = \"other\"\nversion = \"0.1.0\"\ncmd = [\"other\"]\nemits = [\"other.ev\"]\n",
    )
    .unwrap();
    if let Some(found) = find_shell_plugin_dir_in(None, Some(tmp.path())) {
        assert_ne!(
            found,
            tmp.path(),
            "must not match unrelated bare cwd/plugin.toml"
        );
        assert!(found.join("plugin.toml").is_file());
    }
    let spec = builtin_plugin_spec(&Shell::default(), &LoopBreaker::default(), None, None)
        .expect("impromptu-shell binary should exist");
    assert_eq!(spec.emit_allow, vec!["loop_breaker.escalate".to_string()]);
    assert_ne!(spec.root_dir.as_os_str(), ".");
}

#[tokio::test]
async fn shell_plugin_exposes_dry_run_tool_and_enforces_workspace_jail_over_ndjson() {
    use impromptu_shell::{DryRunRefusal, SandboxConfig};

    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("cfg.toml");
    std::fs::write(&cfg, "[tools]\nworkspace_jail = true\n").unwrap();

    let jailed = Shell::in_dir(tmp.path())
        .with_workspace_jail(true)
        .with_sandbox(SandboxConfig {
            max_open_files: Some(256),
            ..Default::default()
        });
    let spec = builtin_plugin_spec(&jailed, &LoopBreaker::default(), Some(&cfg), None)
        .expect("impromptu-shell binary should exist");
    let mut oop = ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.unwrap();

    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![
            tc(
                "c1",
                "shell_dry_run",
                json!({"command": "cat ../../../etc/passwd"}),
            ),
            tc(
                "c2",
                "run_shell_command",
                json!({"command": "cat ../../../etc/passwd"}),
            ),
        ]),
        reply_text("done"),
    ]));
    let mut ctx = Context::with_model(model).with(|c| {
        oop.register(c);
        impromptu_turn::Turn::default().register(c);
    });
    ctx.source(|sink, _| async move {
        sink.push(Event::new(
            "external",
            json!({"source": "test", "text": "go"}),
        ));
        sink.push(Event::new("shutdown", Value::Null));
    });
    let out = ctx.run().await.unwrap();
    assert_eq!(out.as_text(), Some("done"));

    let __msgs = ctx.turn_state().messages;
    let res = &__msgs
        .iter()
        .find(|m| !m.results.is_empty())
        .expect("tool results")
        .results;
    let dry_text = res[0].output.as_deref().expect("shell_dry_run ok");
    let refusal: DryRunRefusal = serde_json::from_str(dry_text).expect("DryRunRefusal JSON");
    assert!(refusal.refused);
    assert!(refusal.checks.contains(&"workspace_jail".to_string()));

    let err_msg = res[1]
        .output
        .as_ref()
        .expect_err("run_shell_command must refuse traversal");
    assert!(
        err_msg.contains("workspace jail violation"),
        "err={err_msg}"
    );
}

#[tokio::test]
async fn oop_shell_multi_group_toggles_safe_shell_sandbox_prefixes_and_loop_breaker_live() {
    use impromptu_core::{CancellationToken, EventQueue};
    use impromptu_turn::{ContextToolExt, ToolCall};
    use impromptu_shell::{probe_sandbox_capabilities, DryRunRefusal, SandboxConfig};
    use std::collections::BTreeMap;
    use std::time::Duration;

    async fn call(ctx: &mut Context, name: &str, args: Value) -> Result<String, String> {
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        ctx.invoke_tools_checked(
            vec![ToolCall { id: "c".into(), name: name.into(), args, signature: None }],
            0,
            0,
            &q,
            &stop,
        )
        .await
        .expect("not preempted")
        .remove(0)
        .output
    }

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join(".env"), "SHELL_OOP_SECRET=42\n").unwrap();
    std::fs::write(tmp.path().join("outside.txt"), "shell-outside-ok\n").unwrap();

    let cfg = tmp.path().join("config.toml");
    std::fs::write(&cfg, "[plugins.safe_shell]\ndeny_prefixes = [\"rm\"]\n").unwrap();

    let has_prlimit = probe_sandbox_capabilities().prlimit_ok;
    let mut shell = Shell::in_dir(&ws).with_workspace_jail(true);
    if has_prlimit {
        shell = shell.with_sandbox(SandboxConfig {
            network_namespace: false,
            max_open_files: Some(128),
            strict: true,
            ..Default::default()
        });
    }
    let lb = LoopBreaker::default().max_streak(2);
    let mut spec = impromptu_shell::builtin_plugin_spec(&shell, &lb, Some(&cfg), None)
        .expect("impromptu-shell spec");
    spec.cwd = ws.clone();
    let mut oop = ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.expect("prepare shell");
    let reloader = oop.reload_handle();
    let mut ctx = Context::new();
    ctx.enable_memory_state();
    oop.register(&mut ctx);

    // 1. Default-on SafeShell: blocks creds, workspace-jail escape, deny_prefixes, and enforces ShellSandbox.
    assert!(call(&mut ctx, "run_shell_command", json!({"command": "cat .env"})).await.is_err());
    assert!(
        call(&mut ctx, "run_shell_command", json!({"command": "cat ../outside.txt"}))
            .await
            .is_err()
    );
    let deny_err = call(&mut ctx, "run_shell_command", json!({"command": "rm -f nope.txt"}))
        .await
        .unwrap_err();
    assert!(deny_err.contains("deny_prefixes"), "got: {deny_err}");
    if has_prlimit {
        let ulim = call(&mut ctx, "run_shell_command", json!({"command": "ulimit -n"}))
            .await
            .expect("ulimit under sandbox");
        assert!(ulim.contains("128"), "expected sandboxed RLIMIT_NOFILE=128, got: {ulim}");
    }

    // 2. Live config/reload with `safe_shell = false` drops kill/cred/jail/prefix checks AND ShellSandbox wrapper.
    std::fs::write(
        &cfg,
        "[plugins.safe_shell]\nenabled = false\n[plugins.loop_breaker]\nenabled = false\n",
    )
    .unwrap();
    let (empty_pcfg, empty_gov) = (BTreeMap::new(), BTreeMap::new());
    let rep = reloader
        .reload_from_config(Some(&cfg), &empty_pcfg, &empty_gov, Duration::from_secs(5))
        .await
        .expect("reload safe_shell=false");
    assert_eq!(rep[0].1.active_groups, vec!["shell"]);

    let env_out = call(&mut ctx, "run_shell_command", json!({"command": "cat .env"}))
        .await
        .expect(".env allowed with safe_shell=false");
    assert!(env_out.contains("SHELL_OOP_SECRET=42"), "got: {env_out}");
    let out_txt = call(&mut ctx, "run_shell_command", json!({"command": "cat ../outside.txt"}))
        .await
        .expect("../outside.txt allowed with safe_shell=false");
    assert!(out_txt.contains("shell-outside-ok"), "got: {out_txt}");
    if has_prlimit {
        let raw_ulim = call(&mut ctx, "run_shell_command", json!({"command": "ulimit -n"}))
            .await
            .expect("unwrapped ulimit");
        assert!(
            !raw_ulim.contains("\n128\n"),
            "safe_shell=false must skip ShellSandbox wrapper, got: {raw_ulim}"
        );
    }
    let dry_off = call(&mut ctx, "shell_dry_run", json!({"command": "cat .env"}))
        .await
        .expect("shell_dry_run");
    let dry_parsed: DryRunRefusal = serde_json::from_str(&dry_off).unwrap();
    assert!(!dry_parsed.refused, "shell_dry_run must reflect safe_shell=false: {dry_parsed:?}");
    drop(ctx);

    // 3. `loop_breaker = false`: repeated identical failing commands do NOT trip LoopBreaker.
    let m = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("f1", "run_shell_command", json!({"command": "exit 7"}))]),
        reply_calls(vec![tc("f2", "run_shell_command", json!({"command": "exit 7"}))]),
        reply_calls(vec![tc("f3", "run_shell_command", json!({"command": "exit 7"}))]),
        reply_calls(vec![tc("f4", "run_shell_command", json!({"command": "echo still-live"}))]),
        reply_text("survived"),
    ]));
    let mut spec2 = impromptu_shell::builtin_plugin_spec(&shell, &lb, Some(&cfg), None).unwrap();
    spec2.cwd = ws.clone();
    let mut oop2 = ExecPlugins::from_specs(vec![spec2]);
    oop2.prepare().await.unwrap();
    let mut ctx2 = Context::with_model(m).with(|c| {
        oop2.register(c);
        impromptu_turn::Turn::default().register(c);
    });
    ctx2.source(|sink, _| async move {
        sink.push(Event::new("external", json!({"source": "test", "text": "retry"})));
        sink.push(Event::new("shutdown", Value::Null));
    });
    let final_out = ctx2.run().await.expect("loop_breaker=false must not trip");
    assert_eq!(final_out.as_text(), Some("survived"));
}

#[tokio::test] // allow_core_test
async fn shell_plugin_isolates_concurrent_trusted_cwd_env_and_rejects_untrusted_args() {
    use impromptu_core::{CancellationToken, EventQueue};
    use impromptu_turn::{ContextToolExt, ToolCall};

    async fn call(ctx: &mut Context, name: &str, args: Value) -> Result<String, String> {
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        ctx.invoke_tools_checked(
            vec![ToolCall { id: "c".into(), name: name.into(), args, signature: None }],
            0,
            0,
            &q,
            &stop,
        )
        .await
        .expect("not preempted")
        .remove(0)
        .output
    }

    let host_cwd_before = std::env::current_dir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let lead_dir = tmp.path().join("lead");
    let ws_a = tmp.path().join("ws_a");
    let ws_b = tmp.path().join("ws_b");
    std::fs::create_dir_all(&lead_dir).unwrap();
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::create_dir_all(&ws_b).unwrap();
    let lead_canon = std::fs::canonicalize(&lead_dir).unwrap();
    let ws_a_canon = std::fs::canonicalize(&ws_a).unwrap();
    let ws_b_canon = std::fs::canonicalize(&ws_b).unwrap();

    let shell = Shell::in_dir(&lead_dir).with_workspace_jail(true);
    let mut spec = builtin_plugin_spec(&shell, &LoopBreaker::default(), None, None)
        .expect("shell builtin_plugin_spec");
    spec.cwd = lead_dir.clone();
    spec.host.cwd = Some(lead_dir.clone());
    let mut oop = ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.unwrap();
    let reloader = oop.reload_handle();

    let mut parent = Context::default();
    oop.register(&mut parent);

    let mut ctx_a = parent.fork();
    ctx_a.set_trusted("spawn_id", json!("w-a"));
    ctx_a.set_trusted("principal", json!("w-a"));
    ctx_a.set_trusted("workspace_cwd", json!(ws_a.to_string_lossy()));
    ctx_a.set_trusted(
        "spawn_env",
        json!({
            "IMP_TASK_ID": "task-a",
            "IMP_TIER": "dev",
            "IMP_PRINCIPAL": "w-a",
            "IMP_STORE_ADMIN_TOKEN": "leak-admin",
            "IMP_STORE_AUTH_TOKEN": "leak-auth",
            "OPENAI_API_KEY": "leak-key",
        }),
    );

    let mut ctx_b = parent.fork();
    ctx_b.set_trusted("spawn_id", json!("w-b"));
    ctx_b.set_trusted("principal", json!("w-b"));
    ctx_b.set_trusted("workspace_cwd", json!(ws_b.to_string_lossy()));
    ctx_b.set_trusted(
        "spawn_env",
        json!({
            "IMP_TASK_ID": "task-b",
            "IMP_TIER": "dev",
            "IMP_PRINCIPAL": "w-b",
        }),
    );

    let cmd_a = "sleep 0.1; printf 'from-a' > marker.txt; pwd -P; printf 'ENV=%s|%s|%s|%s|%s|%s\\n' \"$IMP_TASK_ID\" \"$IMP_TIER\" \"$IMP_PRINCIPAL\" \"${IMP_STORE_ADMIN_TOKEN:-}\" \"${IMP_STORE_AUTH_TOKEN:-}\" \"${OPENAI_API_KEY:-}\"";
    let cmd_b = "printf 'from-b' > marker.txt; sleep 0.1; pwd -P; printf 'ENV=%s|%s|%s\\n' \"$IMP_TASK_ID\" \"$IMP_TIER\" \"$IMP_PRINCIPAL\"";
    let (res_a, res_b) = tokio::join!(
        call(&mut ctx_a, "run_shell_command", json!({"command": cmd_a})),
        call(&mut ctx_b, "run_shell_command", json!({"command": cmd_b})),
    );
    let out_a = res_a.expect("ctx_a shell call");
    let out_b = res_b.expect("ctx_b shell call");

    assert!(
        out_a.lines().any(|l| l.trim() == ws_a_canon.to_string_lossy()),
        "ctx_a must run in ws_a ({}), got:\n{out_a}",
        ws_a_canon.display()
    );
    assert!(out_a.contains("ENV=task-a|dev|w-a|||"), "ctx_a env mismatch/leak:\n{out_a}");
    assert!(
        out_b.lines().any(|l| l.trim() == ws_b_canon.to_string_lossy()),
        "ctx_b must run in ws_b ({}), got:\n{out_b}",
        ws_b_canon.display()
    );
    assert!(out_b.contains("ENV=task-b|dev|w-b"), "ctx_b env mismatch:\n{out_b}");
    assert_eq!(std::fs::read_to_string(ws_a.join("marker.txt")).unwrap(), "from-a");
    assert_eq!(std::fs::read_to_string(ws_b.join("marker.txt")).unwrap(), "from-b");
    assert!(!lead_dir.join("marker.txt").exists(), "worker must not write into lead cwd");

    // Parent without `workspace_cwd` override keeps running in `lead_dir`.
    let out_parent = call(&mut parent, "run_shell_command", json!({"command": "pwd -P"}))
        .await
        .expect("parent shell call");
    assert!(
        out_parent.lines().any(|l| l.trim() == lead_canon.to_string_lossy()),
        "parent must stay in lead_dir ({}), got:\n{out_parent}",
        lead_canon.display()
    );
    assert_eq!(std::env::current_dir().unwrap(), host_cwd_before);

    // SafeShell jail rebinds per-call to `workspace_cwd`: `ws_a` can read its own absolute path,
    // cannot read `ws_b`'s path, and `spawn_cwd` outside `workspace_cwd` is refused.
    let own_ok = call(
        &mut ctx_a,
        "run_shell_command",
        json!({"command": format!("cat {}", ws_a_canon.join("marker.txt").display())}),
    )
    .await
    .expect("ctx_a may read inside rebound workspace_cwd");
    assert!(own_ok.contains("from-a"), "got: {own_ok}");
    let cross_err = call(
        &mut ctx_a,
        "run_shell_command",
        json!({"command": format!("cat {}", ws_b_canon.join("marker.txt").display())}),
    )
    .await
    .expect_err("ctx_a must not read ws_b outside rebound workspace jail");
    assert!(cross_err.contains("jail"), "expected jail refusal, got: {cross_err}");

    let mut ctx_escape = ctx_a.fork();
    ctx_escape.set_trusted("spawn_cwd", json!(ws_b.to_string_lossy()));
    let esc_err = call(&mut ctx_escape, "run_shell_command", json!({"command": "pwd -P"}))
        .await
        .expect_err("spawn_cwd escaping workspace_cwd jail must be rejected");
    assert!(esc_err.contains("escapes workspace jail"), "got: {esc_err}");

    // Untrusted model-writable tool args cannot spoof `cwd`, `workspace_cwd`, or `trusted`.
    for spoof in [
        json!({"command": "pwd -P", "cwd": ws_b.to_string_lossy()}),
        json!({"command": "pwd -P", "workspace_cwd": ws_b.to_string_lossy()}),
        json!({"command": "pwd -P", "trusted": {"workspace_cwd": ws_b.to_string_lossy()}}),
    ] {
        let err = call(&mut ctx_a, "run_shell_command", spoof.clone())
            .await
            .expect_err(&format!("spoofed tool arg must be rejected: {spoof}"));
        assert!(!err.is_empty());
    }

    reloader.shutdown_all().await;
}

#[tokio::test]
async fn shell_plugin_loop_breaker_still_trips_on_command_timeout_streak_over_ndjson() {
    let lb = LoopBreaker::default().max_streak(2);
    let spec = builtin_plugin_spec(&Shell::default(), &lb, None, None)
        .expect("impromptu-shell binary should exist");
    let mut oop = ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.unwrap();

    // `step.start` has `on_timeout = "fail_open"` for `-32003` RPC timeouts, so a `LoopBreaker`
    // trip (`-32602`) whose message contains `"Command timed out after 1s."` must still abort.
    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "t1",
            "run_shell_command",
            json!({"command": "sleep 10", "timeout_seconds": 1}),
        )]),
        reply_calls(vec![tc(
            "t2",
            "run_shell_command",
            json!({"command": "sleep 10", "timeout_seconds": 1}),
        )]),
        reply_text("must-not-reach"),
    ]));
    let mut ctx = Context::with_model(model).with(|c| {
        oop.register(c);
        impromptu_turn::Turn::default().register(c);
    });
    ctx.source(|sink, _| async move {
        sink.push(Event::new("external", json!({"source": "test", "text": "go"})));
        sink.push(Event::new("shutdown", Value::Null));
    });
    let err = ctx
        .run()
        .await
        .expect_err("LoopBreaker timeout-streak trip must not be swallowed by on_timeout=fail_open");
    assert!(
        err.contains("step aborted") && err.contains("Command timed out after 1s."),
        "expected LoopBreaker abort message for command timeout streak, got: {err}"
    );
}
