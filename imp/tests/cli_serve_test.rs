//! Integration tests for `agent serve` headlessness and `keep_alive` tape resume/fork.

use super::common::{
    agent_cmd, find_tapes, has_all_msgs, oss_plugins_toml, parse_jsonl, parse_run_outcome,
    read_tape_summary, run_cfg_ok, write_exec_model_config, write_file, MockModel,
};
use impromptu::{execute_engine_command, EngineCommand, EngineRunOpts, OutputFormat};
use impromptu_core::Context;
use impromptu_turn::ContextTurnExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use tokio::time::{sleep, Duration, Instant};

const WAIT_FOR_FILE_TIMEOUT: Duration = Duration::from_secs(30);
const WAIT_FOR_FILE_POLL: Duration = Duration::from_millis(20);

async fn wait_for_file_within(
    p: &Path,
    mut child: Option<&mut super::common::ChildProcessGroup>,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if p.exists() {
            return true;
        }
        if child.as_deref_mut().is_some_and(|c| c.try_wait().unwrap().is_some()) {
            return p.exists();
        }
        let now = Instant::now();
        if now >= deadline {
            return p.exists();
        }
        sleep((deadline - now).min(WAIT_FOR_FILE_POLL)).await;
    }
}

async fn wait_for_file(p: &Path, child: Option<&mut super::common::ChildProcessGroup>) -> bool {
    wait_for_file_within(p, child, WAIT_FOR_FILE_TIMEOUT).await
}

#[tokio::test] // allow_core_test
async fn wait_for_file_honors_deadline_and_early_child_exit() {
    let tmp = tempfile::tempdir().unwrap();

    // Immediate true when the file already exists (even with a zero timeout).
    let existing = tmp.path().join("existing.sock");
    std::fs::write(&existing, b"").unwrap();
    assert!(wait_for_file_within(&existing, None, Duration::ZERO).await);

    // Returns false once the monotonic deadline elapses without the file appearing.
    let missing = tmp.path().join("missing.sock");
    let timeout = Duration::from_millis(50);
    let started = Instant::now();
    assert!(!wait_for_file_within(&missing, None, timeout).await);
    assert!(started.elapsed() >= timeout);

    // Returns true when the file appears asynchronously before the deadline.
    let delayed = tmp.path().join("delayed.sock");
    let delayed_writer = delayed.clone();
    tokio::spawn(async move {
        sleep(Duration::from_millis(30)).await;
        std::fs::write(&delayed_writer, b"").unwrap();
    });
    assert!(wait_for_file_within(&delayed, None, Duration::from_secs(5)).await);

    // Returns false promptly when the child exits before creating the file (never waits 30s).
    let mut exit_cmd = std::process::Command::new("sh");
    exit_cmd.args(["-c", "exit 0"]);
    let mut exited = super::common::ChildProcessGroup::spawn(exit_cmd, true).unwrap();
    let early_started = Instant::now();
    assert!(!wait_for_file(&missing, Some(&mut exited)).await);
    assert!(
        early_started.elapsed() < WAIT_FOR_FILE_TIMEOUT / 2,
        "early child exit should return promptly, took {:?}",
        early_started.elapsed()
    );

    // Returns true when the child creates the file and exits cleanly.
    let created = tmp.path().join("created_by_child.sock");
    let mut touch_cmd = std::process::Command::new("sh");
    touch_cmd.args(["-c", ": > \"$1\"", "sh", &created.display().to_string()]);
    let mut creator = super::common::ChildProcessGroup::spawn(touch_cmd, true).unwrap();
    assert!(wait_for_file(&created, Some(&mut creator)).await);
}

fn opts<'a>(d: &'a Path, s: &'a str, bg: bool) -> EngineRunOpts<'a> {
    EngineRunOpts {
        bin_name: "imp",
        dir: d,
        cfg_path: None,
        session: s,
        resume: None,
        fork: None,
        output_format: OutputFormat::Json,
        output_schema: None,
        verbose: false,
        has_bg: bg,
        print_banner: !bg,
    }
}

fn assert_tape(tape: &Path, turns: usize, has: &[&str], lacks: &[&str]) {
    let summary = read_tape_summary(tape);
    assert!(
        summary.own_turn_done_count == turns
            && has_all_msgs(&summary.messages, has)
            && lacks.iter().all(|s| !has_all_msgs(&summary.messages, &[s])),
        "turns={} (want {turns}) msgs={:?}",
        summary.own_turn_done_count,
        summary.messages.iter().map(|m| (&m.role, &m.content)).collect::<Vec<_>>()
    );
}

#[tokio::test] // allow_core_test
async fn serve_is_headless_omits_banner_and_console_observer() {
    let tmp = tempfile::tempdir().unwrap();
    let (sock, sock2) = (tmp.path().join("serve.sock"), tmp.path().join("serve2.sock"));
    let mut c = agent_cmd(tmp.path(), &tmp.path().join("state"));
    c.args(["serve", "--unix", &sock.display().to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = super::common::ChildProcessGroup::spawn(c, true).unwrap();
    let (_, stdout_pipe, stderr_pipe) = child.take_std_pipes();
    let bind_started = Instant::now();
    let bound = wait_for_file(&sock, Some(&mut child)).await;
    let bind_elapsed = bind_started.elapsed();
    child.kill_group();
    let status = child.wait().unwrap();
    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    if let Some(mut s) = stdout_pipe {
        let _ = std::io::Read::read_to_end(&mut s, &mut stdout_buf);
    }
    if let Some(mut s) = stderr_pipe {
        let _ = std::io::Read::read_to_end(&mut s, &mut stderr_buf);
    }
    let stdout = String::from_utf8_lossy(&stdout_buf);
    let stderr = String::from_utf8_lossy(&stderr_buf);
    assert!(
        bound,
        "serve.sock did not bind: elapsed={bind_elapsed:?} status={status:?} stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(!stdout.contains("Harness v"), "serve emitted banner: {stdout:?}");

    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![])));
    let (cancel, sw) = (ctx.cancel.clone(), sock2.clone());
    tokio::spawn(async move {
        let _ = (wait_for_file(&sw, None).await, cancel.cancel());
    });
    let cmd = EngineCommand::Serve { command: None, http: None, unix: Some(sock2), bearer_token_env: None };
    let o = opts(tmp.path(), "serve-headless-test", false);
    execute_engine_command(cmd, &mut ctx, o).await.unwrap();
    assert!(!ctx.funcs.iter().any(|f| !f.on.is_empty() && f.name == "console"));
}

#[tokio::test] // allow_core_test
async fn keep_alive_spawn_records_tape_and_honors_resume_and_fork_across_turns() {
    let tmp = tempfile::tempdir().unwrap();
    let (h, sh, si) = (tmp.path(), tmp.path().join("state"), tmp.path().join("state/impromptu"));
    let base_cfg = write_exec_model_config(h, r#"printf '{"text":"keep-1-reply"}\n'"#);
    let cfg = write_file(
        &base_cfg,
        &format!(
            "{}\n{}\n",
            std::fs::read_to_string(&base_cfg).unwrap(),
            oss_plugins_toml(&["tape"])
        ),
    );

    let k_args = ["run", "--keep-alive", "--idle-timeout-ms=200", "-p", "keep-one"];
    let done = parse_jsonl(&run_cfg_ok(h, &sh, &cfg, "jsonl", &k_args).stdout);
    let tape1 = find_tapes(&si).into_iter().next().unwrap();
    let tp = done.iter().find(|e| e["event"] == "run.done").unwrap()["tape_path"].as_str();
    assert_eq!(tp, Some(tape1.to_str().unwrap()));
    let sess1 = read_tape_summary(&tape1).header.session_id.unwrap();
    let turn1 = format!("{sess1}:turn-1");
    assert_tape(&tape1, 1, &["keep-one"], &[]);

    let log_file = tmp.path().join("model_calls.log");
    let res_dir = tmp.path().join("res_model");
    let res_cfg_base = write_exec_model_config(
        &res_dir,
        &format!("cat >> \"{}\"\nprintf '{{\"text\":\"res-reply\"}}\\n'\n", log_file.display()),
    );
    let res_cfg = write_file(
        &tmp.path().join("res_cfg.toml"),
        &format!(
            "{}\n{}\n",
            std::fs::read_to_string(&res_cfg_base).unwrap(),
            oss_plugins_toml(&["tape"])
        ),
    );
    let rs = format!("--resume={sess1}");
    run_cfg_ok(
        h,
        &sh,
        &res_cfg,
        "json",
        &["run", &rs, "--keep-alive", "--idle-timeout-ms=200", "-p", "res-a"],
    );
    run_cfg_ok(
        h,
        &sh,
        &res_cfg,
        "json",
        &["run", &rs, "--keep-alive", "--idle-timeout-ms=200", "-p", "res-b"],
    );

    let logged = std::fs::read_to_string(&log_file).unwrap();
    assert!(logged.contains("keep-one") && logged.contains("res-a") && logged.contains("res-b"));
    assert_tape(&tape1, 3, &["keep-one", "keep-1-reply", "res-a", "res-reply", "res-b"], &[]);

    let fk = format!("--fork={turn1}");
    let f_args = ["run", &fk, "--keep-alive", "--idle-timeout-ms=200", "-p", "keep-forked"];
    let fresp = parse_run_outcome(&run_cfg_ok(h, &sh, &cfg, "json", &f_args).stdout);
    assert!(fresp.ok && fresp.tape_path.is_some());
    let child = find_tapes(&si).into_iter().find(|p| p != &tape1).unwrap();
    let clog = read_tape_summary(&child);
    let hdr = (clog.header.parent_tape.as_deref(), clog.header.parent_node_id.as_deref());
    assert_eq!(hdr, (Some(tape1.as_path()), Some(turn1.as_str())));
    assert_tape(&child, 1, &["keep-one", "keep-forked"], &["res-a"]);
}

#[tokio::test] // allow_core_test
async fn serve_with_net_events_http_listen_in_config_does_not_double_bind() {
    let tmp = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let cfg = write_file(
        &tmp.path().join("serve.toml"),
        &format!(
            "[net-events]\nhttp_listen = \"127.0.0.1:{port}\"\nbearer_token = \"tok-cfg\"\n\n{}\n",
            oss_plugins_toml(&["net"])
        ),
    );
    let saw_ping = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sp2 = saw_ping.clone();
    let mut ctx =
        Context::with_model(Arc::new(MockModel::scripted(vec![Ok(impromptu_turn::ModelReply {
            text: "pong".into(),
            ..Default::default()
        })])));
    impromptu::Turn::default().register(&mut ctx);
    ctx.on("test.done", ["turn.done"], move |_, _| {
        sp2.store(true, std::sync::atomic::Ordering::Release);
        async { Ok(impromptu_core::Output::default()) }
    });
    ctx.set_trusted("config_path", serde_json::json!(cfg.display().to_string()));
    let cancel = ctx.cancel.clone();
    let cfg_srv = cfg.clone();
    let dir_srv = tmp.path().to_path_buf();

    let srv_task = tokio::spawn(async move {
        let mut o = opts(&dir_srv, "serve-cfg-http", true);
        o.cfg_path = Some(&cfg_srv);
        execute_engine_command(
            EngineCommand::Serve { command: None, http: None, unix: None, bearer_token_env: None },
            &mut ctx,
            o,
        )
        .await
    });

    let addr = format!("127.0.0.1:{port}");
    let mut connected = false;
    for _ in 0..80 {
        if tokio::net::TcpStream::connect(&addr).await.is_ok() {
            connected = true;
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    let out = if connected {
        let (h, st, target) =
            (tmp.path().to_path_buf(), tmp.path().join("state"), format!("http://{addr}/events"));
        Some(
            tokio::task::spawn_blocking(move || {
                let out = agent_cmd(&h, &st)
                    .env("IMP_TEST_EMIT_BEARER", "tok-cfg")
                    .args([
                        "--config",
                        &cfg.display().to_string(),
                        "--output-format",
                        "json",
                        "emit",
                        "--kind",
                        "external",
                        "--payload",
                        r#"{"source":"cli","text":"ping"}"#,
                        "--target",
                        &target,
                        "--bearer-token-env",
                        "IMP_TEST_EMIT_BEARER",
                    ])
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "emit failed: stdout={} stderr={}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                out
            })
            .await
            .unwrap(),
        )
    } else {
        None
    };
    if connected {
        for _ in 0..80 {
            if saw_ping.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    }
    cancel.cancel();
    let res = srv_task.await.unwrap();
    assert!(
        connected,
        "expected /events server on {addr} without EADDRINUSE; serve result={res:?}"
    );
    let emitted: serde_json::Value = serde_json::from_slice(&out.unwrap().stdout).unwrap();
    assert_eq!(emitted["ok"], serde_json::json!(true), "unexpected emit resp: {emitted:?}");
    assert!(
        saw_ping.load(std::sync::atomic::Ordering::Acquire),
        "server did not process emitted ping event"
    );
    res.unwrap();
}
