use impromptu_turn::{
    DoorClass,
    ToolCall,
    TurnState as State,
    ContextToolExt,
    ContextTurnExt,
    FuncToolExt,
};
#[path = "../../../plugins/turn/tests/common/mod.rs"]
pub(crate) mod common;
mod guard_tests;

pub(crate) use common::{reply_calls, reply_text, run_turn, tc, MockModel};
pub(crate) use impromptu_core::*;
pub(crate) use impromptu_shell::*;
pub(crate) use serde_json::{json, Value};
pub(crate) use std::collections::VecDeque;
pub(crate) use std::sync::{Arc, Mutex};
pub(crate) use std::time::{Duration, Instant};

pub(crate) fn temp_tree(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    for (r, b) in files {
        let p = tmp.path().join(r);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b).unwrap();
    }
    tmp
}
pub(crate) async fn ok(t: &Func, a: Value) -> String {
    t.invoke(
        Input::new("", impromptu_core::Event::new("tool", a), 0),
        None,
    )
    .await
    .unwrap()
    .as_text()
    .map(str::to_string)
    .unwrap_or_default()
}
pub(crate) async fn err(t: &Func, a: Value, n: &str) {
    assert!(t
        .invoke(
            Input::new("", impromptu_core::Event::new("tool", a), 0), None)
        .await
        .unwrap_err()
        .contains(n));
}
pub(crate) fn has(s: &str, w: &[&str], av: &[&str]) {
    w.iter()
        .for_each(|x| assert!(s.contains(x), "missing '{x}' in:\n{s}"));
    av.iter()
        .for_each(|x| assert!(!s.contains(x), "unexpected '{x}' in:\n{s}"));
}
pub(crate) fn tb(ts: &[Func], n: &str) -> Func {
    ts.iter().find(|t| t.name == n).unwrap().clone()
}
pub(crate) fn safe_shell_ctx(shell: &Shell) -> Context {
    let mut ctx = Context::new();
    shell.register(&mut ctx);
    impromptu_shell::SafeShell::from_shell(shell)
        .register(&mut ctx)
        .expect("register SafeShell");
    ctx
}
pub(crate) async fn ctx_shell_call(
    ctx: &mut Context,
    name: &str,
    args: Value,
) -> Result<String, String> {
    use impromptu_turn::ContextToolExt;
    let q = impromptu_core::EventQueue::default();
    let stop = impromptu_core::CancellationToken::new();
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
pub(crate) async fn ctx_shell_ok(ctx: &mut Context, name: &str, args: Value) -> String {
    ctx_shell_call(ctx, name, args)
        .await
        .unwrap_or_else(|e| panic!("{name} failed: {e}"))
}
pub(crate) async fn ctx_shell_err(ctx: &mut Context, name: &str, args: Value, needle: &str) {
    let e = match ctx_shell_call(ctx, name, args).await {
        Err(e) => e,
        Ok(o) => panic!("expected {name} err '{needle}', got ok: {o}"),
    };
    assert!(e.contains(needle), "expected '{needle}' in '{e}'");
}

#[tokio::test] // allow_core_test
async fn shell_exec_read_continuation_and_typed_schemas() {
    let core_sh = || {
        Shell::default()
            .tools()
            .into_iter()
            .find(|t| t.name == "run_shell_command")
            .unwrap()
    };
    let sh_out = ok(&core_sh(), json!({"command": "echo bad >&2; exit 7"})).await;
    has(&sh_out, &["exit_code: 7", "bad"], &[]);
    let t0 = Instant::now();
    let to_out = ok(
        &core_sh(),
        json!({"command": "sleep 10", "timeout_seconds": 1}),
    )
    .await;
    assert!(to_out.contains("timed out after 1s") && t0.elapsed() < Duration::from_secs(4));
    let path_out = ok(&core_sh(), json!({"command": "printf '%s' \"$PATH\""})).await;
    if let Some(h) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
        for sub in [".local/bin", ".cargo/bin"] {
            let d = h.join(sub);
            if d.is_dir() {
                assert!(path_out.contains(&d.display().to_string()));
            }
        }
    }

    let tmp_cfg = tempfile::tempdir().unwrap();
    let big_in = "x".repeat(512 * 1024);
    let exec_cfg = tmp_cfg.path().join("exec.toml");
    std::fs::write(
        &exec_cfg,
        concat!(
            "[[tools]]\nname = \"e\"\ndescription = \"echo\"\ncmd = \"cat\"\ntimeout_secs = 5\n",
            "[[tools]]\nname = \"s\"\ndescription = \"stall\"\ncmd = \"sleep 10\"\ntimeout_secs = 1\n",
        ),
    )
    .unwrap();
    let m = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![
            tc("e1", "e", json!({"k": 1})),
            tc("e2", "e", json!({"b": big_in})),
            tc("s1", "s", json!({"b": big_in})),
        ]),
        reply_text("tools-done"),
    ]));
    let mut tctx = Context::with_model(m);
    impromptu_turn::Turn::default().register(&mut tctx);
    let rt_inline = ShellRuntime::from_env_and_config(Some(&exec_cfg), false);
    for t in rt_inline.tools.into_values() {
        tctx.tool(t);
    }
    let t1 = Instant::now();
    let tst = run_turn(tctx, "go").await.unwrap();
    assert!(t1.elapsed() < Duration::from_secs(4));
    let res = &tst
        .messages
        .iter()
        .find(|m| !m.results.is_empty())
        .unwrap()
        .results;
    assert_eq!(res[0].output.as_deref(), Ok("{\"k\":1}"));
    assert!(res[1].output.as_deref().unwrap().contains(&big_in));
    assert!(res[2].output.as_deref().unwrap_err().contains("timed out"));

    let sh = Shell::default()
        .tools()
        .into_iter()
        .find(|t| t.name == "run_shell_command")
        .unwrap();
    err(
        &sh,
        json!({"command":"echo hi","timeout_seconds":"ten"}),
        "run_shell_command",
    )
    .await;
}

async fn run_lb(
    steps: &[(&str, &'static str)],
    end: &str,
    cfg: LoopBreaker,
) -> (State, Value, Vec<String>, Vec<(String, Event)>) {
    let mut r: Vec<_> = steps
        .iter()
        .enumerate()
        .map(|(i, (c, _))| {
            reply_calls(vec![tc(
                &format!("c{i}"),
                "run_shell_command",
                json!({"command": c}),
            )])
        })
        .collect();
    r.push(reply_text(end));
    let q = Arc::new(Mutex::new(
        steps.iter().map(|(_, o)| *o).collect::<VecDeque<_>>(),
    ));
    let spec = json!({"name":"run_shell_command","description":"s","parameters":{"type":"OBJECT"}});
    let sh = Func::tool(spec, move |_| {
        let q = q.clone();
        async move {
            Ok(Output::text(
                q.lock().unwrap().pop_front().unwrap_or("exit_code: 0"),
            ))
        }
    });
    let (ab, em) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
    let (ab2, em2) = (ab.clone(), em.clone());
    let emit_kind = cfg.emit_kind.clone();
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(r)));
    impromptu_turn::Turn::default().register(&mut ctx);
    cfg.register(&mut ctx);
    ctx.tool(sh);
    ctx.on("lb_spy", [emit_kind.as_str()], move |inp, _| {
        let em2 = em2.clone();
        async move {
            let tgt = inp.event.payload["target"].as_str().unwrap_or("").to_string();
            em2.lock()
                .unwrap()
                .push((tgt, Event::new(inp.event.kind, inp.event.payload)));
            Ok(Output::default())
        }
    });
    ctx.on("lb", ["turn.done"], move |inp, _| {
        let a = ab2.clone();
        async move {
            if let Some(s) = inp.event.payload["error"].as_str() {
                a.lock().unwrap().push(s.into());
            }
            Ok(Output::default())
        }
    });
    ctx.source(|sk, _| async move {
        sk.push(Event::new("external", json!({"source":"user","text":"go"})));
        sk.push(Event::new("shutdown", Value::Null));
    });
    let _ = ctx.run().await;
    let st = ctx.turn_state();
    let lb = st.plugin_state.get("loop_breaker").unwrap().clone();
    let (aborts, evs) = (
        ab.lock().unwrap().clone(),
        std::mem::take(&mut *em.lock().unwrap()),
    );
    (st, lb, aborts, evs)
}

#[tokio::test] // allow_core_test
async fn loop_breaker_trips_aborts_resets_and_ignores_predicate_probes() {
    let cfg = LoopBreaker::default()
        .max_streak(2)
        .emit_target("test://alerts");
    let cfg = cfg.emit_kind("loop.tripped").agent_id("worker3");
    let s1 = [
        ("cargo test", "exit_code: 1\nerr"),
        ("cargo test", "exit_code: 1\nerr"),
    ];
    let (st, lb, ab, evs) = run_lb(&s1, "unreachable", cfg).await;
    assert!(!st.messages.iter().any(|m| m.content == "unreachable"));
    assert_eq!((&lb["tripped"], &lb["streak"]), (&json!(false), &json!(0)));
    assert!(ab.len() == 1 && ab[0].contains("failed 2 consecutive times"));
    let p = &evs[0].1.payload;
    assert_eq!(
        (evs.len(), &*evs[0].0, &*evs[0].1.kind),
        (1, "test://alerts", "loop.tripped")
    );
    assert!(p["agent"] == "worker3" && p["text"].as_str().unwrap().contains("worker3"));
    let s2 = [
        ("echo t", "exit_code: 1\nf1"),
        ("echo t", "exit_code: 0\nok"),
        ("echo t", "exit_code: 1\nf2"),
        ("echo o", "exit_code: 1\nf2"),
    ];
    let (rec, lb_r, _, _) = run_lb(&s2, "recovered", LoopBreaker::default().max_streak(2)).await;
    assert!(rec.turns == 1 && rec.messages.iter().any(|m| m.content == "recovered"));
    assert_eq!(
        (&lb_r["tripped"], &lb_r["streak"]),
        (&json!(false), &json!(1))
    );
    let s3 = [
        ("grep x f", "exit_code: 1\n"),
        ("grep x f", "exit_code: 1\n"),
    ];
    let (prb, lb_p, _, _) = run_lb(&s3, "done", LoopBreaker::default().max_streak(2)).await;
    assert!(prb.messages.iter().any(|m| m.content == "done") && lb_p["streak"] == 0);
}

#[tokio::test] // allow_core_test
async fn dropin_config_tools_and_sources_run_over_ndjson() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_p = tmp.path().join("tools.toml");
    std::fs::write(
        &cfg_p,
        "[[tools]]\nname = \"ping_tool\"\ndescription = \"ping\"\ncmd = \"echo pong\"\n[[sources]]\nname = \"src0\"\nkind = \"external\"\nstream = \"echo hi\"\n",
    )
    .unwrap();
    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("c1", "ping_tool", json!({}))]),
        reply_text("done"),
        reply_text("after-source"),
    ]));
    let spec = builtin_plugin_spec(
        &Shell::default(),
        &LoopBreaker::default(),
        Some(&cfg_p),
        None,
    )
    .unwrap();
    let mut oop = impromptu_turn::plugin::ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.unwrap();
    let cctx = Context::with_model(model.clone()).with(|c| oop.register(c));
    let st = common::run_turn(cctx, "go").await.unwrap();
    assert!(
        model.tool_schemas.lock().unwrap()[0]
            .iter()
            .any(|t| t["name"] == "ping_tool"),
        "schemas: {:?}",
        model.tool_schemas.lock().unwrap()
    );
    assert!(
        st.messages.iter().any(|m| m
            .results
            .iter()
            .any(|r| matches!(&r.output, Ok(s) if s.contains("pong")))),
        "messages: {:?}",
        st.messages
    );
}

#[tokio::test] // allow_core_test
async fn shell_tools_reap_background_grandchild_and_continues_next_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("bg.pid");
    let ok_file = tmp.path().join("turn2.ok");

    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "c1",
            "run_shell_command",
            json!({"command": format!("sleep 30 >/dev/null 2>&1 & echo $! > '{}'", pid_file.display())}),
        )]),
        reply_text("turn1-done"),
        reply_calls(vec![tc(
            "c2",
            "run_shell_command",
            json!({"command": format!("echo ok > '{}'", ok_file.display())}),
        )]),
        reply_text("turn2-done"),
    ]));

    let mut ctx = Context::with_model(model);
    impromptu_turn::Turn::default().register(&mut ctx);
    Shell::default().register(&mut ctx);
    ctx.source(|sink, _| async move {
        sink.push(Event::new("external", json!({"source": "u", "text": "t1"})));
        sink.push(Event::new("external", json!({"source": "u", "text": "t2"})));
        sink.push(Event::new("shutdown", Value::Null));
    });

    ctx.run().await.unwrap();
    let st = &ctx.turn_state();
    assert_eq!(st.turns, 2);
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    let pid = pid.trim();
    assert!(!pid.is_empty());
    let mut dead = false;
    for _ in 0..50 {
        let alive = std::process::Command::new("kill")
            .args(["-0", pid])
            .status()
            .is_ok_and(|s| s.success());
        if !alive {
            dead = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        dead,
        "backgrounded grandchild pid {pid} survived Shell turn.done reap"
    );
    assert_eq!(std::fs::read_to_string(&ok_file).unwrap().trim(), "ok");
}

fn extract_spill_path(text: &str) -> std::path::PathBuf {
    let marker = "full output saved to: ";
    let rest = text
        .split_once(marker)
        .expect("missing spill path marker")
        .1;
    let raw = rest.split(" — ").next().unwrap().trim();
    std::path::PathBuf::from(raw)
}

#[tokio::test] // allow_core_test
async fn shell_output_truncation_head_tail_utf8_and_spill_integrity() {
    let spill_root = tempfile::tempdir().unwrap();
    let spill_dir = spill_root.path().join("spills");

    let many_lines = (1..=2_500)
        .map(|i| format!("line-{i:04}"))
        .collect::<Vec<_>>()
        .join("\n");
    let head = truncate_tool_output(&many_lines, TruncateMode::Head, Some(&spill_dir));
    has(
        &head,
        &[
            "line-0001",
            "line-2000",
            "head truncated:",
            "showing lines 1..=2000 of 2500",
            "full output saved to:",
            "read_file(file_path=",
            "offset=2001",
        ],
        &["line-2001", "line-2500"],
    );
    let head_spill = extract_spill_path(&head);
    assert!(head_spill.starts_with(&spill_dir));
    assert_eq!(std::fs::read_to_string(&head_spill).unwrap(), many_lines);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&spill_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&head_spill).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let tail = truncate_tool_output(&many_lines, TruncateMode::Tail, Some(&spill_dir));
    has(
        &tail,
        &[
            "tail truncated:",
            "showing lines 501..=2500 of 2500",
            "line-0501",
            "line-2500",
            "full output saved to:",
            "read_file(file_path=",
            "offset=1",
        ],
        &["line-0001", "line-0500"],
    );
    let tail_spill = extract_spill_path(&tail);
    assert_eq!(std::fs::read_to_string(&tail_spill).unwrap(), many_lines);

    let utf8_line = "🦀".repeat(20_000);
    let head_u = truncate_tool_output(&utf8_line, TruncateMode::Head, Some(&spill_dir));
    assert!(head_u.len() <= MAX_TOOL_OUTPUT_BYTES);
    has(
        &head_u,
        &["head truncated:", "partial", "full output saved to:"],
        &[],
    );
    let head_u_spill = extract_spill_path(&head_u);
    assert_eq!(std::fs::read_to_string(&head_u_spill).unwrap(), utf8_line);

    let tail_u = truncate_tool_output(&utf8_line, TruncateMode::Tail, Some(&spill_dir));
    assert!(tail_u.len() <= MAX_TOOL_OUTPUT_BYTES);
    has(
        &tail_u,
        &["tail truncated:", "partial", "full output saved to:"],
        &[],
    );
    let tail_u_spill = extract_spill_path(&tail_u);
    assert_eq!(std::fs::read_to_string(&tail_u_spill).unwrap(), utf8_line);

    let small = "alpha\nbeta\ngamma";
    assert_eq!(
        truncate_tool_output(small, TruncateMode::Head, Some(&spill_dir)),
        small
    );
    assert_eq!(
        truncate_tool_output(small, TruncateMode::Tail, Some(&spill_dir)),
        small
    );
    assert_eq!(
        truncate_tool_output(small, TruncateMode::HeadTail, Some(&spill_dir)),
        small
    );

    let ht_lines = truncate_tool_output(&many_lines, TruncateMode::HeadTail, Some(&spill_dir));
    assert!(ht_lines.len() <= MAX_TOOL_OUTPUT_BYTES);
    has(
        &ht_lines,
        &[
            "line-0001\n",
            "line-2500",
            "head+tail truncated:",
            "full output saved to:",
        ],
        &["line-1250\n"],
    );
    let ht_utf8 = truncate_tool_output(&utf8_line, TruncateMode::HeadTail, Some(&spill_dir));
    assert!(ht_utf8.len() <= MAX_TOOL_OUTPUT_BYTES);
    has(
        &ht_utf8,
        &["head+tail truncated:", "partial head", "full output saved to:"],
        &[],
    );
    assert_eq!(std::fs::read_to_string(extract_spill_path(&ht_utf8)).unwrap(), utf8_line);

    let tmp = temp_tree(&[("jail/ok.txt", b"ok\n"), ("outside.txt", b"secret\n")]);
    let jail = tmp.path().join("jail");
    let ts = Shell::in_dir(&jail).with_spill_dir(&spill_dir).tools();
    let sh = tb(&ts, "run_shell_command");
    let cmd = "awk 'BEGIN{print \"EARLY_HEADER\"; for(i=0;i<2400;i++) printf \"mid-%04d\\n\",i; print \"FINAL_TAIL_ERROR\"}'; exit 2";
    let sh_out = ok(&sh, json!({"command": cmd})).await;
    assert!(sh_out.starts_with("exit_code: 2\n"));
    assert!(sh_out.len() <= MAX_TOOL_OUTPUT_BYTES);
    has(
        &sh_out,
        &[
            "EARLY_HEADER",
            "FINAL_TAIL_ERROR",
            "head+tail truncated:",
            "full output saved to:",
            "read_file(",
        ],
        &["mid-1200"],
    );
    let sh_spill = extract_spill_path(&sh_out);
    let spill_body = std::fs::read_to_string(&sh_spill).unwrap();
    has(
        &spill_body,
        &["exit_code: 2", "EARLY_HEADER", "FINAL_TAIL_ERROR"],
        &[],
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let unsafe_dir = spill_root.path().join("unsafe-755");
        std::fs::create_dir(&unsafe_dir).unwrap();
        std::fs::set_permissions(&unsafe_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let unsafe_out = truncate_tool_output(&many_lines, TruncateMode::Head, Some(&unsafe_dir));
        has(
            &unsafe_out,
            &["spill failed:", "group/other permissions"],
            &[],
        );

        let link_dir = spill_root.path().join("link-dir");
        std::os::unix::fs::symlink(&spill_dir, &link_dir).unwrap();
        let link_out = truncate_tool_output(&many_lines, TruncateMode::Head, Some(&link_dir));
        has(
            &link_out,
            &["spill failed:", "not a regular directory"],
            &[],
        );
    }

    let stale_file = spill_dir.join("output-old-1.txt");
    let stale_handle = std::fs::File::create(&stale_file).unwrap();
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(25 * 3600);
    stale_handle.set_modified(old_time).unwrap();
    drop(stale_handle);

    let fresh_keep = spill_dir.join("output-fresh-keep.txt");
    std::fs::write(&fresh_keep, "keep\n").unwrap();
    let _ = truncate_tool_output(&many_lines, TruncateMode::Head, Some(&spill_dir));
    assert!(!stale_file.exists(), "expired spill file should be pruned");
    assert!(fresh_keep.exists(), "fresh spill file should remain");

    let cap_dir = spill_root.path().join("cap-prune");
    std::fs::create_dir(&cap_dir).unwrap();
    let oldest = cap_dir.join("output-oldest.txt");
    let f_old = std::fs::File::create(&oldest).unwrap();
    f_old
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(600))
        .unwrap();
    std::fs::write(cap_dir.join("output-new-1.txt"), "1").unwrap();
    std::fs::write(cap_dir.join("output-new-2.txt"), "2").unwrap();
    prune_spill_dir(&cap_dir, std::time::Duration::from_secs(24 * 3600), 2);
    assert!(
        !oldest.exists(),
        "oldest overflow spill file should be pruned"
    );
    assert!(cap_dir.join("output-new-1.txt").exists());
    assert!(cap_dir.join("output-new-2.txt").exists());

    let def_dir = tool_output_spill_dir();
    assert!(def_dir.ends_with("tool-outputs"));
    if std::env::var_os("SWARM_TMP_ROOT").is_none_or(|v| v.is_empty()) {
        let parent_name = def_dir
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy();
        assert!(parent_name.starts_with("impromptu-"), "got {def_dir:?}");
    }
}

#[tokio::test] // allow_core_test
async fn shell_paths_load_declarative_tool_configs_with_env_scrubbing_and_confinement() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let tools_dir = cfg_dir.join("tools");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&tools_dir).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    std::fs::write(
        tools_dir.join("ping.json"),
        r#"{"name":"drop_ping","description":"ping","cmd":"printf '%s|%s' \"$SHELL_DROP_SECRET\" \"$SHELL_DROP_PASS\""}"#,
    )
    .unwrap();
    std::fs::write(
        tools_dir.join("skip.json"),
        r#"{"name":"drop_skip","description":"skip","cmd":"echo skip"}"#,
    )
    .unwrap();
    std::fs::write(
        cfg_dir.join("tools.json"),
        r#"{"tools":[{"path":"tools","exclude":["drop_skip"]}]}"#,
    )
    .unwrap();
    let cfg_path = cfg_dir.join("config.toml");
    std::fs::write(
        &cfg_path,
        "[tools]\npaths = [\"tools.json\"]\nenv_passthrough = [\"SHELL_DROP_PASS\"]\n[[tools.tools]]\nname = \"inline_env\"\ndescription = \"inline\"\ncmd = \"printf '%s' \\\"$SHELL_DROP_SECRET\\\"\"\n",
    )
    .unwrap();

    std::env::set_var("SHELL_DROP_SECRET", "s3cr3t");
    std::env::set_var("SHELL_DROP_PASS", "okpass");

    let mm = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![
            tc("c1", "drop_ping", json!({})),
            tc("c2", "inline_env", json!({})),
        ]),
        reply_text("done"),
    ]));
    let rt = ShellRuntime::from_env_and_config(Some(&cfg_path), false);
    assert!(rt.config_error.is_none(), "{:?}", rt.config_error);
    assert!(!rt.tools.contains_key("drop_skip"));
    let mut ctx = Context::with_model(mm);
    impromptu_turn::Turn::default().register(&mut ctx);
    for t in rt.tools.into_values() {
        ctx.tool(t);
    }
    ctx.source(|s, _| async move {
        s.push(Event::new("external", json!({"source":"cli","text":"run"})));
    });
    let out = ctx.run().await.unwrap();
    assert_eq!(out.as_text(), Some("done"));
    let __msgs = ctx.turn_state().messages;
    let res = &__msgs
        .iter()
        .find(|m| !m.results.is_empty())
        .unwrap()
        .results;
    assert_eq!(res[0].output.as_deref(), Ok("|okpass"));
    assert_eq!(res[1].output.as_deref(), Ok("s3cr3t"));

    std::fs::write(
        tools_dir.join("bad_src.json"),
        r#"{"name":"x","cmd":"echo hi","sources":[{"stream":"echo x"}]}"#,
    )
    .unwrap();
    let mut bad_rt = ShellRuntime::from_env_and_config(Some(&cfg_path), false);
    let msg = bad_rt
        .handle_callback("turn.start", &json!({}), None)
        .unwrap_err()
        .message;
    assert!(msg.contains("background sources"), "err={msg}");

    std::fs::remove_file(tools_dir.join("bad_src.json")).unwrap();
    std::fs::write(
        outside.join("leak.json"),
        r#"{"name":"leak","description":"leak","cmd":"echo leak"}"#,
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.join("leak.json"), tools_dir.join("leak.json")).unwrap();
    let mut sym_rt = ShellRuntime::from_env_and_config(Some(&cfg_path), false);
    let msg2 = sym_rt
        .handle_callback("turn.start", &json!({}), None)
        .unwrap_err()
        .message;
    assert!(msg2.contains("escapes configured root"), "err={msg2}");

    std::env::remove_var("SHELL_DROP_SECRET");
    std::env::remove_var("SHELL_DROP_PASS");
}

#[tokio::test]
async fn would_refuse_checks_workspace_jail_credentials_and_policies_without_side_effects() {
    use impromptu_services::{ResourceScopeRule, ToolPolicy};
    use impromptu_turn::{DoorClass, TurnState as State, ToolCall};
    use impromptu_shell::{would_refuse_tool_call, SandboxConfig, Shell};

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "topsecret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, ws.join("escape_link")).unwrap();

    let tools = Shell::in_dir(&ws).with_workspace_jail(true);

    // Allowed inside workspace — must not create any file!
    let marker = ws.join("dry_marker.txt");
    let ok_res = tools.would_refuse(&format!("touch {}", marker.display()));
    assert!(!ok_res.refused, "unexpected refusal: {:?}", ok_res);
    assert!(!marker.exists(), "dry-run must never mutate the filesystem");

    // Traversal, external absolute paths, credential paths, $HOME/${HOME}/~user, and symlink escapes are refused.
    for bad in [
        "cat ../../../etc/passwd",
        "cd /etc",
        "cat ~/.ssh/id_rsa",
        "cat $HOME/secret.txt",
        "cat ${HOME}/secret.txt",
        "cat ~root/.bashrc",
        "cat escape_link/secret.txt",
        "echo pwn > escape_link/new_file.txt",
    ] {
        let r = tools.would_refuse(bad);
        assert!(r.refused, "expected refusal for `{bad}`, got {r:?}");
        assert!(!r.reasons.is_empty());
    }

    // Live execution with `SafeShell` (`workspace_jail=true`) chdirs child bash into `ws` even when parent CWD != ws.
    std::fs::write(ws.join("inside_secret.txt"), "jail-local-ok").unwrap();
    let mut ctx_jail = safe_shell_ctx(&tools);
    let out_jail = ctx_shell_ok(
        &mut ctx_jail,
        "run_shell_command",
        json!({"command": "pwd && cat ./inside_secret.txt"}),
    )
    .await;
    assert!(
        out_jail.contains(&ws.display().to_string()),
        "expected cwd={} in `{out_jail}`",
        ws.display()
    );
    assert!(
        out_jail.contains("jail-local-ok"),
        "expected local file output in `{out_jail}`"
    );

    // Also test ToolPolicy dry-run checks (tainted, max_door, deny_resources, confirm_one_way).
    let tc = ToolCall {
        id: "1".into(),
        name: "run_shell_command".into(),
        args: json!({"command": "echo hi"}),
        signature: None,
    };
    let tainted = State {
        tainted: true,
        ..Default::default()
    };
    let r_taint = would_refuse_tool_call(
        &tc,
        DoorClass::OneWay,
        Some(&ToolPolicy::default()),
        Some(&tainted),
        Some(&tools),
    )
    .await;
    assert!(r_taint.refused);

    let pol_read = ToolPolicy {
        max_door: Some(DoorClass::Read),
        ..Default::default()
    };
    assert!(
        would_refuse_tool_call(&tc, DoorClass::OneWay, Some(&pol_read), None, Some(&tools))
            .await
            .refused
    );

    let pol_confirm = ToolPolicy {
        require_one_way_confirmation: true,
        ..Default::default()
    };
    assert!(
        would_refuse_tool_call(
            &tc,
            DoorClass::OneWay,
            Some(&pol_confirm),
            None,
            Some(&tools)
        )
        .await
        .refused
    );

    let pol_deny_res = ToolPolicy {
        deny_resources: vec![ResourceScopeRule::parse("command:rm").unwrap()],
        ..Default::default()
    };
    let rm_tc = ToolCall {
        id: "2".into(),
        name: "run_shell_command".into(),
        args: json!({"command": "rm -f inside.txt"}),
        signature: None,
    };
    assert!(
        would_refuse_tool_call(
            &rm_tc,
            DoorClass::OneWay,
            Some(&pol_deny_res),
            None,
            Some(&tools)
        )
        .await
        .refused
    );

    // Non-strict sandbox config keeps empty refusal when only dry-running normal command.
    let sb = SandboxConfig {
        max_open_files: Some(128),
        strict: false,
        ..Default::default()
    };
    let tools_sb = tools.clone().with_sandbox(sb);
    assert!(!tools_sb.would_refuse("echo ok").refused);
}

#[tokio::test]
async fn sandbox_wrap_builds_direct_argv_enforces_rlimits_and_handles_capabilities() {
    use impromptu_shell::{
        probe_sandbox_capabilities, wrap_command_in_sandbox, SandboxCapabilities, SandboxConfig,
        Shell,
    };

    // Direct argv composition: never interpolates `<cmd>` into a shell string.
    let caps_all = SandboxCapabilities {
        unshare_bin: Some("/usr/bin/unshare".into()),
        unshare_map_current_user: true,
        pid_namespace_ok: true,
        network_namespace_ok: false,
        mount_namespace_ok: false,
        unshare_detail: Some("net blocked".into()),
        prlimit_bin: Some("/usr/bin/prlimit".into()),
        prlimit_ok: true,
        prlimit_detail: None,
    };
    let sb = SandboxConfig {
        pid_namespace: true,
        max_open_files: Some(256),
        max_processes: Some(64),
        strict: true,
        ..Default::default()
    };
    let (prog, argv, diags) =
        wrap_command_in_sandbox("bash", &["-c", "echo '$(whoami)'"], &sb, &caps_all).unwrap();
    assert_eq!(prog, "/usr/bin/unshare");
    assert_eq!(
        argv,
        vec![
            "--user",
            "--map-current-user",
            "--pid",
            "--fork",
            "--",
            "/usr/bin/prlimit",
            "--nofile=256:256",
            "--nproc=64:64",
            "--",
            "bash",
            "-c",
            "echo '$(whoami)'",
        ]
    );
    assert!(diags.is_empty());

    // Strict fails closed with actionable capability diagnostic when namespace unsupported.
    let caps_no_ns = SandboxCapabilities {
        pid_namespace_ok: false,
        ..caps_all.clone()
    };
    let err = wrap_command_in_sandbox("bash", &["-c", "true"], &sb, &caps_no_ns).unwrap_err();
    assert!(err.contains("pid_namespace"), "err={err}");

    // Non-strict degrades gracefully with diagnostic while keeping supported prlimit layer.
    let sb_relaxed = SandboxConfig {
        strict: false,
        ..sb.clone()
    };
    let (prog2, argv2, diags2) =
        wrap_command_in_sandbox("bash", &["-c", "true"], &sb_relaxed, &caps_no_ns).unwrap();
    assert_eq!(prog2, "/usr/bin/prlimit");
    assert!(argv2.contains(&"--nofile=256:256".to_string()));
    assert!(!diags2.is_empty());

    // Live execution check against actual host capabilities (portable across local workstations & sandboxed CI):
    // bare `Shell` executes unwrapped; pairing `SafeShell` installs `ShellSandbox`.
    let live_caps = probe_sandbox_capabilities();
    if live_caps.prlimit_ok {
        let sh_cfg = Shell::default().with_sandbox(SandboxConfig {
            max_open_files: Some(128),
            strict: true,
            ..Default::default()
        });
        let mut ctx_sb = safe_shell_ctx(&sh_cfg);
        let out = ctx_shell_ok(&mut ctx_sb, "run_shell_command", json!({"command": "ulimit -n"})).await;
        assert!(out.contains("128"), "expected RLIMIT_NOFILE=128 in `{out}`");

        // Without `SafeShell`, the same `Shell` runs unwrapped (no RLIMIT_NOFILE=128 clamp).
        let mut raw_ctx = Context::new();
        sh_cfg.register(&mut raw_ctx);
        let raw_out = ctx_shell_ok(&mut raw_ctx, "run_shell_command", json!({"command": "ulimit -n"})).await;
        assert!(!raw_out.contains("\n128\n"), "bare Shell must run unwrapped, got `{raw_out}`");
    }
    if live_caps.pid_namespace_ok {
        let sh_cfg = Shell::default().with_sandbox(SandboxConfig {
            pid_namespace: true,
            strict: true,
            ..Default::default()
        });
        let mut ctx_sb = safe_shell_ctx(&sh_cfg);
        let out = ctx_shell_ok(&mut ctx_sb, "run_shell_command", json!({"command": "echo pid=$$"})).await;
        assert!(
            out.contains("pid=1\n") || out.contains("pid=1"),
            "expected PID 1 in `{out}`"
        );
    }
}

#[tokio::test] // allow_core_test
async fn shell_tools_supports_pluggable_bash_operations_backend_with_guards_and_dry_run() {
    struct MockRemoteShell {
        calls: std::sync::Arc<std::sync::Mutex<Vec<BashExecRequest>>>,
    }

    #[async_trait::async_trait]
    impl BashOperations for MockRemoteShell {
        async fn exec(&self, req: BashExecRequest) -> Result<BashExecOutput, String> {
            self.calls.lock().unwrap().push(req);
            let mut stdout = String::from("REMOTE_HEAD\n");
            for i in 0..2400 {
                stdout.push_str(&format!("remote-mid-{i:04}\n"));
            }
            stdout.push_str("REMOTE_TAIL\n");
            Ok(BashExecOutput {
                exit_code: 0,
                stdout,
                stderr: String::new(),
            })
        }

        async fn would_refuse(&self, command: &str) -> DryRunRefusal {
            if command.contains("forbidden_remote") {
                DryRunRefusal {
                    refused: true,
                    checks: vec!["remote_backend".into()],
                    reasons: vec!["remote backend policy blocked command".into()],
                    door: Some(DoorClass::OneWay),
                }
            } else {
                DryRunRefusal::default()
            }
        }
    }

    let spill_root = tempfile::tempdir().unwrap();
    let spill_dir = spill_root.path().join("spills");
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let backend = std::sync::Arc::new(MockRemoteShell {
        calls: calls.clone(),
    });
    let st = Shell::in_dir(spill_root.path())
        .with_spill_dir(&spill_dir)
        .with_workspace_jail(true)
        .with_backend(backend);
    let ts = st.tools();
    assert_eq!(
        ts.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["run_shell_command", "shell_dry_run"]
    );
    let sh = tb(&ts, "run_shell_command");
    let dry = tb(&ts, "shell_dry_run");

    // `SafeShell` boundary guards refuse before touching the pluggable backend.
    let mut ctx_st = safe_shell_ctx(&st);
    ctx_shell_err(&mut ctx_st, "run_shell_command", json!({"command": "cat ../.env"}), "Security policy").await;
    assert!(calls.lock().unwrap().is_empty());

    // Custom backend `would_refuse` blocks in dry-run, `would_refuse_tool_call`, and `run_shell_command`.
    let dry_json = ok(&dry, json!({"command": "echo forbidden_remote"})).await;
    let parsed: DryRunRefusal = serde_json::from_str(&dry_json).unwrap();
    assert!(parsed.refused);
    assert!(parsed.reasons.iter().any(|r| r.contains("remote backend policy")));
    let policy_dry = would_refuse_tool_call(
        &ToolCall {
            id: "1".into(),
            name: "run_shell_command".into(),
            args: json!({"command": "echo forbidden_remote"}),
            signature: None,
        },
        DoorClass::OneWay,
        None,
        None,
        Some(&st),
    )
    .await;
    assert!(policy_dry.refused);
    err(&sh, json!({"command": "echo forbidden_remote"}), "remote backend policy").await;
    assert!(calls.lock().unwrap().is_empty());

    // Normal execution delegates to `BashOperations` and gets HeadTail + 0o600 spillover formatting.
    let out = ok(&sh, json!({"command": "echo hello"})).await;
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(out.len() <= MAX_TOOL_OUTPUT_BYTES);
    has(
        &out,
        &[
            "REMOTE_HEAD",
            "REMOTE_TAIL",
            "head+tail truncated:",
            "full output saved to:",
        ],
        &["remote-mid-1200"],
    );
    let spill = extract_spill_path(&out);
    let full = std::fs::read_to_string(spill).unwrap();
    has(&full, &["REMOTE_HEAD", "remote-mid-1200", "REMOTE_TAIL"], &[]);
}
