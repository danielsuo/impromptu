use agent_test_common as common;
use impromptu_turn::{ContextTurnExt, FuncToolExt};
mod cli_serve_test;
mod cli_verbs_test;

use clap::{CommandFactory, Parser};
use common::{hook_model, write_file};
use impromptu::{
    parse_output_schema, Agent, AgentCli, EngineCommand, OutputFormat, StoreWiringOpts,
    DEFAULT_AGENT_SYSTEM_PROMPT,
};
use impromptu_core::{Context, Event};
use impromptu_swarm::actor_get;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

fn parse_cli(cmd: &str) -> AgentCli {
    AgentCli::try_parse_from(cmd.split_whitespace()).unwrap()
}

#[derive(Clone)]
struct TestUi(impromptu_ui::Ui);

struct TestUiHandle {
    tx: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

#[async_trait::async_trait]
impl impromptu::UiHandle for TestUiHandle {
    async fn shutdown(self: Box<Self>) {
        let _ = self.tx.send(());
        let _ = self.task.await;
    }
}

#[async_trait::async_trait]
impl impromptu::UiBackend for TestUi {
    fn as_any(&self) -> &dyn std::any::Any {
        &self.0
    }
    async fn run_subcommand(
        &self,
        _store: Option<&Path>,
        _cfg: Option<&Path>,
        _has_br: bool,
        _args: impromptu::UiCliArgs,
    ) -> Result<(), String> {
        Err("TestUi::run_subcommand unused in cli_test".into())
    }
    async fn wire(
        &self,
        opts: impromptu::UiWireOpts<'_>,
        resolved_store: Option<&Path>,
        idle: bool,
        ctx: &mut Context,
    ) -> Result<(bool, Option<Box<dyn impromptu::UiHandle>>), String> {
        impromptu_ui::register_ui_assets!(impromptu_ui_assets);
        impromptu_ui::register_attached_backend_resolver(impromptu::ctx_attached_backend);
        let trusted = ctx.trusted();
        let cfg_p = impromptu_core::pkg::runtime::config_path(&trusted);
        if let Some(sp) = resolved_store.or(opts.store) {
            let ui = impromptu_ui::Ui::new(self.0.config.clone())
                .with_store_host(Arc::new(impromptu_store::tools::DefaultPluginStoreHost));
            ui.register_agent_ui_context(sp, cfg_p.as_deref(), opts.store_socket, ctx);
        }
        let cfg_enabled = impromptu_ui::settings::is_ui_enabled(cfg_p.as_deref()).unwrap_or(false);
        if !opts.ui && !self.0.is_auto_start() && !cfg_enabled {
            return Ok((false, None));
        }
        let host = impromptu_ui::static_host::StaticUiHost::builder(
            impromptu_ui::static_host::StaticUiConfig::default(),
        )
        .embedded_asset("index.html", "<!doctype html><title>Impromptu</title>")
        .build()
        .map_err(|e| e.to_string())?;
        let port = opts.ui_port.unwrap_or(self.0.config.port);
        let bind_port = if cfg_enabled && !self.0.is_auto_start() && opts.ui_port.is_none() {
            impromptu_ui::settings::load_ui_config(cfg_p.as_deref())
                .ok()
                .and_then(|c| c.port)
                .unwrap_or(0)
        } else {
            port
        };
        let listener = tokio::net::TcpListener::bind(format!("127.0.0.1:{bind_port}"))
            .await
            .map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        *impromptu_core::lock_or_recover(&self.0.addr) = Some(addr);
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                host.router().into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
        });
        Ok((idle, Some(Box::new(TestUiHandle { tx, task }))))
    }
}

fn agent_for_cfg(cfg: &Path, extra: &str) -> Agent {
    Agent::new()
        .with_ui(TestUi(impromptu_ui::Ui::auto_disabled()))
        .with_cli(parse_cli(&format!("agent --config {} {extra}", cfg.display())))
}
async fn run_hook(body: &str, f: impl FnOnce(&mut Context) + Send + 'static) {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = write_file(&tmp.path().join("c.toml"), body);
    agent_for_cfg(&cfg, "--output-format json run --model bad -p hi")
        .hook(hook_model("ok", f))
        .run()
        .await
        .unwrap();
}

#[test] // allow_core_test
fn cli_parses_flags_subcommands_schema_and_rejects_legacy() {
    let raw = r#"{"type":"OBJECT","properties":{"ok":{"type":"BOOLEAN"}}}"#;
    let cli = parse_cli(&format!("agent --output-format jsonl run --output-schema {raw} -p hi"));
    assert!(cli.opts.output_format == OutputFormat::Jsonl && cli.opts.output_schema.is_some());
    let tmp = tempfile::tempdir().unwrap();
    let sp = write_file(
        &tmp.path().join("s.json"),
        r#"{"type":"OBJECT","required":["name"],"properties":{"name":{"type":"STRING"}}}"#,
    );
    let ap = write_file(&tmp.path().join("a.json"), "[1, 2, 3]");
    assert_eq!(parse_output_schema(raw).unwrap()["type"], "OBJECT");
    assert_eq!(parse_output_schema(sp.to_str().unwrap()).unwrap()["required"][0], "name");
    for bad in ["", "{bad", tmp.path().join("miss.json").to_str().unwrap(), ap.to_str().unwrap()] {
        assert!(parse_output_schema(bad).is_err(), "{bad:?}");
    }
    let r = parse_cli("agent run -p hi --timeout 15 --skills /t/s --bashrc /t/b -v");
    assert_eq!(
        (r.opts.timeout, r.opts.skills.as_deref(), r.opts.bashrc.as_deref()),
        (Some(15), Some(Path::new("/t/s")), Some(Path::new("/t/b")))
    );
    assert!(r.opts.verbose && !parse_cli("agent run -p hi").opts.verbose);
    assert!(parse_cli("agent --json status").opts.output_format == OutputFormat::Json);
    assert!(parse_cli("agent status --json").opts.output_format == OutputFormat::Json);
    let p = parse_cli("agent run --model m/1 --role worker --resume s1 -p hi");
    assert_eq!(
        (p.model.as_deref(), p.role.as_deref(), p.resume.as_deref()),
        (Some("m/1"), Some("worker"), Some("s1"))
    );
    use EngineCommand::*;
    let ok = |s: &str, f: fn(EngineCommand) -> bool| assert!(f(parse_cli(s).command.unwrap()));
    assert!(
        matches!(p.command, Some(Run { prompt: Some(ref s), keep_alive: false, .. }) if s == "hi")
    );
    ok("agent spawn -p hi", |c| matches!(c, Run { prompt: Some(ref s), .. } if s == "hi"));
    ok("agent serve --http 127.0.0.1:8 --unix /i.s --bearer-token-env IMP_TOK", |c| {
        matches!(c, Serve { command: None, http: Some(_), unix: Some(_), bearer_token_env: Some(_) })
    });
    ok("agent state --listen /s.sock", |c| {
        matches!(
            c,
            EngineCommand::State(ref s)
                if s.state.listen.as_deref().and_then(|p| p.to_str()) == Some("/s.sock")
                    && s.state.http.is_none()
                    && s.state.backend.is_none()
                    && s.state.database_url.is_none()
                    && s.state.scope.is_none()
        )
    });
    ok(
        "agent state --backend postgres --database-url postgres://u@localhost/db --scope acme --listen /pg.sock",
        |c| {
            matches!(
                c,
                EngineCommand::State(ref s)
                    if s.state.listen.as_deref().and_then(|p| p.to_str()) == Some("/pg.sock")
                        && s.state.http.is_none()
                        && s.state.backend.as_deref() == Some("postgres")
                        && s.state.database_url.as_deref() == Some("postgres://u@localhost/db")
                        && s.state.scope.as_deref() == Some("acme")
            )
        },
    );
    let root = AgentCli::command();
    assert!(root.find_subcommand("swarm").is_none() && root.find_subcommand("store").is_none());
    for b in [
        "--output-format xml spawn -p hi",
        "--replay /a.jsonl",
        "replay /t",
        "stats --prune",
        "skill-usage",
        "repl",
        "flywheel oss",
        "install ./demo.tar.gz",
        "uninstall demo",
        "init demo",
        "pkg registry list",
        "pkg validate ./demo",
        "pkg verify demo",
        "pkg status",
        "pkg compat --registry /tmp/r.toml",
        "pkg compat --fetch",
        "emit --kind external --bearer-token raw",
        "serve --http 127.0.0.1:8 --bearer-token raw",
        "ui --auth-token raw",
        "serve ui --auth-token raw",
        "store --listen /s.sock",
        "setup",
        "scope list",
        "emit --stdio",
        "internal",
        "--model m/1 run -p hi",
        "--principal lead run -p hi",
        "--verbose=false run -p hi",
        "run --resume s1 --fork s1:t1 -p hi",
        "swarm --state /s.db",
        "store --state /s.db status",
    ] {
        assert!(AgentCli::try_parse_from(format!("agent {b}").split_whitespace()).is_err());
    }
}

#[tokio::test] // allow_core_test
async fn agent_builder_plugins_tools_prompt_and_config_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let bad = "[skills]\npaths = []\n\n[models]\nretry = \"invalid\"\n";
    let err = agent_for_cfg(
        &write_file(&tmp.path().join("c.toml"), bad),
        "--output-format json spawn --model bad -p hi",
    )
    .run()
    .await
    .unwrap_err();
    assert!(err.contains("models") || err.contains("retry") || err.contains("invalid"));
    let ran = Arc::new(AtomicBool::new(false));
    let r2 = ran.clone();
    run_hook(bad, move |_| r2.store(true, Ordering::SeqCst)).await;
    assert!(ran.load(Ordering::SeqCst));

    let p = DEFAULT_AGENT_SYSTEM_PROMPT;
    assert!(p.len() <= 2048 && ["glob", "grep", "parallel"].iter().all(|k| p.contains(k)));
    let out = Arc::new(Mutex::new((Vec::new(), String::new())));
    let o2 = out.clone();
    let tools_cfg = format!(
        "system_prompt = \"Workspace extra.\"\n[skills]\npaths = []\n\n{}\n",
        common::oss_plugins_toml(&["shell", "fs"])
    );
    run_hook(&tools_cfg, move |ctx| {
        *o2.lock().unwrap() = (
            ctx.funcs.iter().filter_map(|f| f.tool_schema().cloned()).collect(),
            ctx.system_prompt(),
        );
    })
    .await;
    {
        let (specs, sys) = &*out.lock().unwrap();
        assert!(["run_shell_command", "read_file", "edit_file", "glob", "grep"]
            .iter()
            .all(|n| specs.iter().any(|s| s["name"] == *n)));
        assert!(
            !specs.iter().any(|s| s["name"] == "emit_event"),
            "emit_event must not be registered when packages/net is not mounted"
        );
        assert!(sys.contains(p) && sys.contains("Workspace extra."));
    }

    let net_out = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let net_o2 = net_out.clone();
    let net_cfg = format!(
        "[skills]\npaths = []\n\n{}\n",
        common::oss_plugins_toml(&["net"])
    );
    run_hook(&net_cfg, move |ctx| {
        *net_o2.lock().unwrap() =
            ctx.funcs.iter().filter_map(|f| f.tool_schema().cloned()).collect();
    })
    .await;
    assert!(
        net_out.lock().unwrap().iter().any(|s| s["name"] == "emit_event"),
        "emit_event must be registered when packages/net is mounted"
    );

    assert!(agent_for_cfg(&tmp.path().join("missing.toml"), "spawn -p hi")
        .run()
        .await
        .unwrap_err()
        .contains("failed to read"));
    let sp = format!("system_prompt_path = \"{}\"\n", tmp.path().join("no_such.md").display());
    for (f, b, e) in [
        ("b.toml", "system_prompt = [".into(), "invalid TOML"),
        ("p.toml", sp.clone(), "failed to read system_prompt_path"),
        ("r.toml", format!("[roles.worker]\n{sp}"), "failed to read system_prompt_path"),
    ] {
        let p = write_file(&tmp.path().join(f), &b);
        let err = impromptu::wire_store_agent_context(
            &mut Context::default(),
            Some(&p),
            None,
            None,
            None,
            StoreWiringOpts { cfg_path: Some(&p), ..Default::default() },
        )
        .err()
        .unwrap();
        assert!(err.contains(e), "expected {e:?} in {err:?}");
    }
}

#[tokio::test] // allow_core_test
async fn agent_spawn_runs_config_sources_without_prompt_or_keep_alive() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = write_file(
        &tmp.path().join("sources.toml"),
        &format!(
            "{}\n[skills]\npaths = []\n\n[[sources]]\nstream = \"echo '{{\\\"kind\\\":\\\"external\\\",\\\"text\\\":\\\"from-bg-source\\\"}}'; echo '{{\\\"kind\\\":\\\"shutdown\\\",\\\"force\\\":false}}'\"\n",
            common::oss_plugins_toml(&["shell"])
        ),
    );
    let saw_input = Arc::new(Mutex::new(None::<String>));
    let si = Arc::clone(&saw_input);
    agent_for_cfg(&cfg, "run")
        .hook(hook_model("bg-check", move |ctx: &mut Context| {
            ctx.on("bg-spy", ["turn.start"], move |inp, _| {
                let si = Arc::clone(&si);
                async move {
                    *si.lock().unwrap() =
                        inp.event.payload["user_input"].as_str().map(str::to_string);
                    Ok(Default::default())
                }
            });
        }))
        .run()
        .await
        .unwrap();
    assert_eq!(saw_input.lock().unwrap().as_deref(), Some("from-bg-source"));
}

#[cfg(unix)]
struct DetachedDaemonReaper(Vec<std::path::PathBuf>);

#[cfg(unix)]
impl DetachedDaemonReaper {
    fn new(dbs: &[&Path]) -> Self {
        Self(dbs.iter().map(|p| p.to_path_buf()).collect())
    }
}

#[cfg(unix)]
fn terminate_pid_and_wait(pid: u32) {
    if !impromptu_core::child::is_pid_alive(pid as i32) {
        return;
    }
    let pid_s = pid.to_string();
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &pid_s])
        .stderr(std::process::Stdio::null())
        .status();
    let dl = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < dl {
        if !impromptu_core::child::is_pid_alive(pid as i32) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = std::process::Command::new("kill").args(["-KILL", &pid_s]).status();
    let kill_dl = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while std::time::Instant::now() < kill_dl && impromptu_core::child::is_pid_alive(pid as i32) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[cfg(unix)]
impl Drop for DetachedDaemonReaper {
    fn drop(&mut self) {
        for db in &self.0 {
            let sock = impromptu_store::resolve_shared_store_socket_path(db);
            let pid_path = impromptu_store::resolve_shared_store_pid_path(&sock);
            let lock_path = impromptu_store::resolve_shared_store_lock_path(&sock);
            if let Some(pid) =
                std::fs::read_to_string(&pid_path).ok().and_then(|s| s.trim().parse::<u32>().ok())
            {
                terminate_pid_and_wait(pid);
            }
            let _ = std::fs::remove_file(&sock);
            let _ = std::fs::remove_file(&pid_path);
            let _ = std::fs::remove_file(&lock_path);

            let ui_disc = impromptu_store::resolve_ui_discovery_path(db);
            let ui_lock = std::path::PathBuf::from(format!("{}.lock", ui_disc.to_string_lossy()));
            if let Some(pid) = std::fs::read_to_string(&ui_disc)
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                .and_then(|v| v["pid"].as_u64())
                .and_then(|p| u32::try_from(p).ok())
            {
                terminate_pid_and_wait(pid);
            }
            let _ = std::fs::remove_file(&ui_disc);
            let _ = std::fs::remove_file(&ui_lock);
        }
    }
}

#[tokio::test] // allow_core_test
async fn agent_with_ui_and_cli_ui_subcommand_serve_http() {
    use std::io::{BufRead, BufReader};
    use std::net::SocketAddr;
    use std::process::{Command, Stdio};

    let tmp = tempfile::tempdir().unwrap();
    let cfg = write_file(&tmp.path().join("cfg.toml"), "[skills]\npaths = []\n");
    let db = tmp.path().join("ui_bundle.db");
    let watch_dir = tmp.path().join("watch_imp");
    let watch_db = watch_dir.join("watch.db");
    #[cfg(unix)]
    let _reaper = DetachedDaemonReaper::new(&[&db, &watch_db]);
    impromptu_store::seed_store_owner_path(&db, "human:owner").unwrap();
    let _ = impromptu_store::open_store_path(&db).unwrap();

    let parsed_ui = parse_cli("agent ui --port 0");
    assert!(matches!(parsed_ui.command, Some(EngineCommand::Ui(_))));
    let parsed_flag = parse_cli("agent spawn --ui --ui-port 0");
    assert!(parsed_flag.opts.ui && parsed_flag.opts.ui_port == Some(0));

    let slot = Arc::new(Mutex::new(None::<SocketAddr>));
    let stop_ui = Arc::new(tokio::sync::Notify::new());
    let stop_ui2 = stop_ui.clone();
    let mut ui_cfg1 = impromptu_ui::ServerConfig::new(&db);
    ui_cfg1.port = 0;
    let ui_h = impromptu_ui::Ui::new(ui_cfg1).with_addr_slot(Arc::clone(&slot));
    let agent = agent_for_cfg(&cfg, &format!("--state {} spawn", db.display()))
        .hook(hook_model("ui-stop", move |ctx: &mut Context| {
            let stop_ui2 = stop_ui2.clone();
            ctx.source(move |sink, _| {
                let stop_ui2 = stop_ui2.clone();
                async move {
                    stop_ui2.notified().await;
                    sink.push(Event::new("shutdown", serde_json::json!({"force": false})));
                }
            });
        }))
        .with_ui(TestUi(ui_h.clone()));
    let run = tokio::spawn(agent.run());

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    let addr = loop {
        if let Some(addr) = ui_h.addr() {
            assert_eq!(*slot.lock().unwrap(), Some(addr));
            break addr;
        }
        assert!(tokio::time::Instant::now() < deadline, "agent.ui did not bind");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    let root = common::http::raw_http(addr, "GET", "/", &[], None).await;
    assert_eq!(root.status, 200);
    let st = common::http::raw_http(addr, "GET", "/readyz", &[], None).await;
    assert_eq!(st.status, 200);
    stop_ui.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(3), run).await.unwrap().unwrap().unwrap();

    // Verify `--ui --ui-port 0 spawn -p hi` and `agent.ui` both work alongside a prompt turn.
    let mut ui_cfg2 = impromptu_ui::ServerConfig::new(&db);
    ui_cfg2.port = 0;
    let probe_handle = impromptu_ui::Ui::new(ui_cfg2);
    let ui_probe = agent_for_cfg(&cfg, &format!("--state {} spawn -p hi", db.display()))
        .hook(hook_model("ok", |_: &mut Context| {}))
        .with_ui(TestUi(probe_handle.clone()));
    ui_probe.run().await.unwrap();
    assert!(probe_handle.addr().is_some());

    agent_for_cfg(&cfg, &format!("--state {} spawn --ui --ui-port 0 -p hi", db.display()))
        .hook(hook_model("ok", |_: &mut Context| {}))
        .run()
        .await
        .unwrap();

    // Verify `agent ui --state <db> --port 0` binary serves HTTP over loopback.
    let bin = common::find_runfile_any(&["imp"]);
    let mut ui_cmd = Command::new(&bin);
    ui_cmd
        .args(["--state", &db.to_string_lossy(), "ui", "--port", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = common::ChildProcessGroup::spawn(ui_cmd, true).unwrap();
    let (_, stdout, _) = child.take_std_pipes();
    let stdout = stdout.unwrap();
    let (url_tx, url_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(rest) = line.strip_prefix("store-ui listening on http://") {
                let _ = url_tx.send(rest.trim().to_string());
                break;
            }
        }
    });
    // Unoptimized debug `imp ui` takes ~4.8s to initialize built-in plugins before binding.
    let bound: SocketAddr = url_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("agent ui did not emit listening URL")
        .parse()
        .unwrap();
    let bin_root = common::http::raw_http(bound, "GET", "/", &[], None).await;
    assert_eq!(bin_root.status, 200);
    let bin_cfg = common::http::raw_http(bound, "GET", "/config.json", &[], None).await;
    assert_eq!(bin_cfg.status, 200, "{}", bin_cfg.body());
    let bin_cfg_json: serde_json::Value =
        serde_json::from_str(bin_cfg.body()).expect("parse /config.json");
    assert_eq!(bin_cfg_json["default_store"], "default");
    assert_eq!(
        bin_cfg_json["stores"],
        serde_json::json!([{ "id": "default", "url": "/stores/default", "proxied": true }])
    );
    let bin_hello =
        common::http::raw_http(bound, "GET", "/stores/default/api/hello", &[], None).await;
    assert_eq!(bin_hello.status, 200, "{}", bin_hello.body());
    let bin_auth =
        common::http::raw_http(bound, "GET", "/stores/default/api/auth/status", &[], None).await;
    assert_eq!(bin_auth.status, 200, "{}", bin_auth.body());
    let bin_state = common::http::raw_http(bound, "GET", "/api/state", &[], None).await;
    assert_eq!(bin_state.status, 404);
    child.kill_group();
    let _ = child.wait();

    // Verify `imp ui` CLI validation (--help, non-loopback fail-closed, rejected flags) & `--hot-reload` exec restart.
    let help_out = Command::new(&bin).args(["ui", "--help"]).output().unwrap();
    assert!(help_out.status.success());
    let help_str = String::from_utf8_lossy(&help_out.stdout);
    assert!(
        help_str.contains("--stale-secs")
            && help_str.contains("--hot-reload")
            && help_str.contains("--no-hot-reload")
    );
    for removed in ["--watch-self", "--watch-bin", "--frontend-dir"] {
        assert!(!help_str.contains(removed), "unexpected legacy flag in --help: {removed}");
        let bad = Command::new(&bin).args(["ui", removed]).output().unwrap();
        assert!(!bad.status.success(), "removed flag {removed} should fail CLI parsing");
    }
    let conflict =
        Command::new(&bin).args(["ui", "--hot-reload", "--no-hot-reload"]).output().unwrap();
    assert!(!conflict.status.success(), "--hot-reload and --no-hot-reload must conflict");
    let dbs = db.to_string_lossy().to_string();
    let bad_bind = Command::new(&bin)
        .args(["--state", &dbs, "ui", "--bind", "0.0.0.0", "--port", "7700"])
        .output()
        .unwrap();
    assert!(!bad_bind.status.success());
    let fail_rem = Command::new(&bin)
        .env_remove("IMP_UI_TOKEN")
        .env_remove("IMP_UI_AUTH_TOKEN")
        .args(["--state", &dbs, "ui", "--bind", "0.0.0.0", "--port", "0", "--allow-remote"])
        .output()
        .unwrap();
    assert!(!fail_rem.status.success());
    assert!(
        String::from_utf8_lossy(&fail_rem.stderr).contains("auth token"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&fail_rem.stderr)
    );

}

#[tokio::test] // allow_core_test
async fn agent_rejects_non_text_repl_and_exposes_net_router() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = write_file(&tmp.path().join("cfg.toml"), "[skills]\npaths = []\n");
    assert!(AgentCli::try_parse_from(["agent", "--output-format", "json", "repl"]).is_err());

    let agent = agent_for_cfg(&cfg, "run -p hi");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    agent.event_router.route("custom", move |tgt, ev| {
        let s2 = s2.clone();
        async move {
            s2.lock().unwrap().push((tgt, ev.kind));
            Ok(())
        }
    });
    agent
        .event_router
        .emit("custom://room", Event::new("ping", serde_json::Value::Null), None)
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![("custom://room".into(), "ping".into())]);

    let db_cat = tmp.path().join("cat.db");
    let st_cat = impromptu_store::open_store_path(&db_cat).unwrap();
    let mut custom = agent_for_cfg(&cfg, &format!("--state {} run -p hi", db_cat.display()))
        .hook(hook_model("ok", |_: &mut Context| {}))
        .with_ui(TestUi(impromptu_ui::Ui::with_store("").with_auto_start(false)));
    custom.fallback_principal = Some("fb-agent".into());
    custom.bin_name = Some("custom-bin".into());
    custom.print_banner = Some(false);
    custom.run().await.unwrap();
    assert!(actor_get(&st_cat, "fb-agent").unwrap().is_some());
}

#[test] // allow_core_test
fn bare_imp_exits_zero_idle_without_hanging() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    let bin = common::find_runfile_any(&["imp"]);

    for (args, expect) in [
        (&[][..], "Idle (run 'imp up' to start"),
        (&["--output-format", "json"][..], r#""status":"idle""#),
    ] {
        let mut cmd = std::process::Command::new(&bin);
        cmd.env("HOME", &home)
            .env("XDG_CONFIG_HOME", tmp.path().join("cfg"))
            .env("XDG_STATE_HOME", &state)
            .args(args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = common::ChildProcessGroup::spawn(cmd, true).unwrap();
        let (_, stdout_pipe, stderr_pipe) = child.take_std_pipes();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let status = loop {
            if let Some(st) = child.try_wait().unwrap() {
                break st;
            }
            if std::time::Instant::now() >= deadline {
                child.kill_group();
                let _ = child.wait();
                panic!("bare imp {args:?} hung past 10s deadline");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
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
        assert!(status.success(), "bare imp {args:?} failed: status={status} stderr={stderr}");
        assert!(stdout.contains(expect), "unexpected stdout for {args:?}: {stdout:?}");
    }
}

#[test] // allow_core_test
fn ui_subcommand_exposes_no_auth_and_rejects_auth_token_conflict() {
    let help = AgentCli::command()
        .find_subcommand_mut("ui")
        .expect("ui subcommand")
        .render_help()
        .to_string();
    assert!(help.contains("--no-auth"), "missing --no-auth in ui help:\n{help}");
    assert!(AgentCli::try_parse_from(["imp", "ui", "--allow-remote", "--no-auth"]).is_ok());
    assert!(AgentCli::try_parse_from([
        "imp",
        "ui",
        "--allow-remote",
        "--no-auth",
        "--auth-token-env",
        "IMP_UI_TEST_TOK"
    ])
    .is_err());
}

#[tokio::test] // allow_core_test
async fn ui_enabled_toml_starts_embedded_ui_when_backend_attached_and_fails_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("cfg.toml");
    let db = dir.path().join("s.db");
    write_file(
        &cfg,
        &format!(
            "{}\n[store]\npath = \"{}\"\n[ui]\nenabled = true\nbind = \"127.0.0.1\"\nport = 0\n",
            common::oss_plugins_toml(&[]),
            db.display()
        ),
    );
    let err = Agent::new()
        .with_cli(parse_cli(&format!("agent --config {} spawn -p hi", cfg.display())))
        .hook(hook_model("m", |_| {}))
        .run()
        .await
        .unwrap_err();
    assert!(err.contains("UI backend is not attached"), "unexpected err: {err}");

    let addr_slot = Arc::new(Mutex::new(None));
    Agent::new()
        .with_ui(TestUi(impromptu_ui::Ui::auto_disabled().with_addr_slot(Arc::clone(&addr_slot))))
        .with_cli(parse_cli(&format!(
            "agent --config {} --output-format json spawn -p hi",
            cfg.display()
        )))
        .hook(hook_model("m", |_| {}))
        .run()
        .await
        .unwrap();
    assert!(addr_slot.lock().unwrap().is_some(), "[ui].enabled = true should start embedded UI");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn default_detached_ui_peer_serves_static_host_and_is_reused() {
    use std::net::SocketAddr;
    use std::process::{Command, Stdio};

    let imp_bin = common::find_imp_binary();
    let store_bin = common::find_runfile("impromptu-store");
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("state");
    std::fs::create_dir_all(&store_dir).unwrap();
    let db = store_dir.join("store.db");
    let _reaper = DetachedDaemonReaper::new(&[&db]);
    let ui_disc = impromptu_store::resolve_ui_discovery_path(&db);
    let cfg = dir.path().join("cfg.toml");
    write_file(&cfg, &format!("{}\n[store]\npoll_ms = 50\n", common::oss_plugins_toml(&[])));
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

    let spawn_lead = |principal: &str| {
        let mut cmd = Command::new(&imp_bin);
        cmd.env("XDG_STATE_HOME", dir.path().join("state"))
            .env("XDG_CONFIG_HOME", dir.path().join("xdg_cfg"))
            .env("IMP_STORE_BIN", &store_bin)
            .env("IMP_PLUGIN_BIN_DIR", store_bin.parent().unwrap())
            .env_remove("IMP_UI_TOKEN")
            .env_remove("IMP_UI_AUTH_TOKEN")
            .args([
                "run",
                "--principal",
                principal,
                "--role",
                "lead",
                "--ui",
                "--ui-port",
                &port.to_string(),
                "--state-listen",
                "--config",
                &cfg.to_string_lossy(),
                "--state",
                &db.to_string_lossy(),
                "--keep-alive",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        common::ChildProcessGroup::spawn(cmd, true).unwrap()
    };

    let mut lead1 = spawn_lead("lead1");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    let ui_pid = loop {
        if ui_disc.is_file() {
            if let Ok(raw) = std::fs::read(&ui_disc) {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&raw) {
                    if let Some(pid) = v["pid"].as_u64() {
                        if tokio::net::TcpStream::connect(addr).await.is_ok() {
                            break pid;
                        }
                    }
                }
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "default detached UI peer did not publish discovery file"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    let cfg_r = common::http::raw_http(addr, "GET", "/config.json", &[], None).await;
    assert_eq!(cfg_r.status, 200, "{}", cfg_r.body());
    let auth_r =
        common::http::raw_http(addr, "GET", "/stores/default/api/auth/status", &[], None).await;
    assert_eq!(auth_r.status, 200, "{}", auth_r.body());
    assert_eq!(common::http::raw_http(addr, "GET", "/api/state", &[], None).await.status, 404);

    // Second `imp --ui run --keep-alive` reuses the same detached StaticUiHost peer PID.
    let mut lead2 = spawn_lead("lead2");
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    let desc2: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&ui_disc).unwrap()).unwrap();
    assert_eq!(desc2["pid"].as_u64(), Some(ui_pid), "expected detached UI peer reuse");

    lead2.kill_group();
    let _ = lead2.wait();
    lead1.kill_group();
    let _ = lead1.wait();
    let _ = Command::new("kill").args(["-TERM", &ui_pid.to_string()]).status();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn lead_agent_owns_ui_and_single_shared_store_for_ui_and_child_processes() {
    use std::net::SocketAddr;
    use std::process::{Command, Stdio};

    let imp_bin = common::find_imp_binary();
    let store_bin = common::find_runfile("impromptu-store");
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("state");
    std::fs::create_dir_all(&store_dir).unwrap();
    let db = store_dir.join("store.db");
    let _reaper = DetachedDaemonReaper::new(&[&db]);
    let sock = impromptu_store::resolve_shared_store_socket_path(&db);
    let pid_file = impromptu_store::resolve_shared_store_pid_path(&sock);
    let ui_disc = std::path::PathBuf::from(format!("{}.ui.json", db.to_string_lossy()));
    let cfg = dir.path().join("cfg.toml");
    write_file(&cfg, &format!("{}\n[store]\npoll_ms = 50\n", common::oss_plugins_toml(&[])));
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

    let stderr_tail = |path: &Path| -> String {
        let bytes = std::fs::read(path).unwrap_or_default();
        let start = bytes.len().saturating_sub(8192);
        String::from_utf8_lossy(&bytes[start..]).into_owned()
    };

    let lead_stderr_log = dir.path().join("lead.stderr.log");
    let lead_stderr_file = std::fs::File::create(&lead_stderr_log).unwrap();
    let mut cmd1 = Command::new(&imp_bin);
    cmd1.env("XDG_STATE_HOME", dir.path().join("state"))
        .env("XDG_CONFIG_HOME", dir.path().join("xdg_cfg"))
        .env("IMP_STORE_BIN", &store_bin)
        .env("IMP_PLUGIN_BIN_DIR", store_bin.parent().unwrap())
        .args([
            "run",
            "--principal",
            "lead",
            "--role",
            "lead",
            "--ui",
            "--ui-port",
            &port.to_string(),
            "--state-listen",
            "--config",
            &cfg.to_string_lossy(),
            "--state",
            &db.to_string_lossy(),
            "--keep-alive",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(lead_stderr_file));
    let mut guard = common::ChildProcessGroup::spawn(cmd1, true).unwrap();
    let lead_pid = guard.id();

    let lead_start = tokio::time::Instant::now();
    let lead_deadline = lead_start + std::time::Duration::from_secs(60);
    let mut last_lead_state = String::from("<not polled>");
    loop {
        if let Ok(Some(st)) = guard.try_wait() {
            panic!(
                "lead exited early ({st}) after {:?}; last_state={last_lead_state}; stderr:\n{}",
                lead_start.elapsed(),
                stderr_tail(&lead_stderr_log)
            );
        }
        if sock.exists() && tokio::net::TcpStream::connect(addr).await.is_ok() {
            let r = common::http::raw_http(addr, "GET", "/readyz", &[], None).await;
            if r.status == 200 {
                if let Ok(st) = impromptu_store::open_store_path(&db) {
                    if actor_get(&st, "lead").ok().flatten().is_some() {
                        break;
                    }
                }
                last_lead_state = "readyz=200 waiting for actor lead".into();
            } else {
                last_lead_state = format!("status={} body={}", r.status, r.body());
            }
        } else {
            last_lead_state = format!("sock_exists={}", sock.exists());
        }
        assert!(
            tokio::time::Instant::now() < lead_deadline,
            "timed out waiting for lead + UI + store socket after {:?}; last_state={last_lead_state}; stderr:\n{}",
            lead_start.elapsed(),
            stderr_tail(&lead_stderr_log)
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let shared_store = impromptu_store::Store::from_backend(Arc::new(
        impromptu_store::RpcStoreBackend::connect_unix(
            &sock,
            impromptu_store::StoreOpenParams {
                target: db.to_string_lossy().into_owned(),
                ..Default::default()
            },
        )
        .expect("connect shared store"),
    ));
    let spawn_ev = shared_store
        .emit_event(
            &impromptu_store::Caller::new("human:owner"),
            "agent.spawn",
            "supervisor:lead",
            Some(serde_json::json!({
                "principal": "worker1",
                "role": "worker",
                "keep_alive": true,
                "tags": [impromptu_swarm::TAG_USER_CREATED, impromptu_swarm::TAG_STANDING],
            })),
        )
        .expect("emit agent.spawn");

    let worker_start = tokio::time::Instant::now();
    let worker_deadline = worker_start + std::time::Duration::from_secs(60);
    let mut last_worker_state = String::from("<not polled>");
    loop {
        if let Ok(Some(st)) = guard.try_wait() {
            panic!(
                "lead exited early ({st}) while waiting for worker1 after {:?}; spawn_ev={spawn_ev:?}; last_state={last_worker_state}; stderr:\n{}",
                worker_start.elapsed(),
                stderr_tail(&lead_stderr_log)
            );
        }
        let lead_up = actor_get(&shared_store, "lead").ok().flatten().is_some();
        let w1_up = actor_get(&shared_store, "worker1").ok().flatten().is_some();
        last_worker_state = format!("lead={lead_up} worker1={w1_up}");
        if lead_up && w1_up {
            break;
        }
        assert!(
            tokio::time::Instant::now() < worker_deadline,
            "timed out waiting for worker1 online after {:?}; spawn_ev={spawn_ev:?}; last_state={last_worker_state}; stderr:\n{}",
            worker_start.elapsed(),
            stderr_tail(&lead_stderr_log)
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // Count `impromptu-store` processes whose cmdline references our isolated socket path,
    // polling briefly so a freshly registered `worker1` finishes fork+exec before checking cmdline.
    let sock_str = sock.to_string_lossy().to_string();
    let proc_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let (store_pids_for_sock, worker1_pid) = loop {
        let mut store_pids_for_sock = Vec::new();
        let mut child_pids_of_lead = Vec::new();
        for ent in std::fs::read_dir("/proc").unwrap().flatten() {
            let Ok(pid) = ent.file_name().to_string_lossy().parse::<u32>() else { continue };
            let Ok(stat) = std::fs::read_to_string(ent.path().join("stat")) else { continue };
            let Some(rparen) = stat.rfind(')') else { continue };
            let ppid =
                stat[rparen + 2..].split_whitespace().nth(1).and_then(|s| s.parse::<u32>().ok());
            if ppid == Some(lead_pid) {
                let cmd = std::fs::read_to_string(ent.path().join("cmdline")).unwrap_or_default();
                child_pids_of_lead.push((pid, cmd.replace('\0', " ")));
            }
            let Ok(cmd) = std::fs::read_to_string(ent.path().join("cmdline")) else { continue };
            if cmd.contains(&sock_str) {
                store_pids_for_sock.push((pid, cmd.replace('\0', " ")));
            }
        }
        if let Some(pid) = child_pids_of_lead
            .iter()
            .find(|(_, c)| c.contains("--principal worker1"))
            .map(|(pid, _)| *pid)
        {
            break (store_pids_for_sock, pid);
        }
        if tokio::time::Instant::now() >= proc_deadline {
            panic!(
                "expected worker1 as child of lead ({lead_pid}), got {child_pids_of_lead:?}; stderr:\n{}",
                stderr_tail(&lead_stderr_log)
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };
    assert_eq!(
        store_pids_for_sock.len(),
        1,
        "expected exactly 1 shared impromptu-store listening on {sock_str}, got {store_pids_for_sock:?}"
    );
    let store_pid_before = std::fs::read_to_string(&pid_file)
        .expect("store pid file written")
        .trim()
        .parse::<u32>()
        .unwrap();
    let ui_pid_before = serde_json::from_str::<serde_json::Value>(
        &std::fs::read_to_string(&ui_disc).expect("ui discovery file written"),
    )
    .unwrap()["pid"]
        .as_u64()
        .unwrap();

    // While lead is alive, a second independent `imp` process discovers and reuses both shared
    // peers with zero duplicates, and disconnecting/exiting lead2 must NOT stop either peer.
    let lead2_stderr_log = dir.path().join("lead2.stderr.log");
    let lead2_stderr_file = std::fs::File::create(&lead2_stderr_log).unwrap();
    let mut cmd2 = Command::new(&imp_bin);
    cmd2.env("XDG_STATE_HOME", dir.path().join("state"))
        .env("XDG_CONFIG_HOME", dir.path().join("xdg_cfg"))
        .env("IMP_STORE_BIN", &store_bin)
        .env("IMP_PLUGIN_BIN_DIR", store_bin.parent().unwrap())
        .args([
            "run",
            "--principal",
            "lead2",
            "--role",
            "lead",
            "--ui",
            "--ui-port",
            &port.to_string(),
            "--state-listen",
            "--config",
            &cfg.to_string_lossy(),
            "--state",
            &db.to_string_lossy(),
            "--keep-alive",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(lead2_stderr_file));
    let mut guard2 = common::ChildProcessGroup::spawn(cmd2, true).unwrap();
    let lead2_start = tokio::time::Instant::now();
    let dl2 = lead2_start + std::time::Duration::from_secs(30);
    let mut last_lead2_state = String::from("<not polled>");
    loop {
        if let Ok(Some(st)) = guard2.try_wait() {
            panic!(
                "lead2 exited early ({st}) after {:?}; last_state={last_lead2_state}; stderr:\n{}",
                lead2_start.elapsed(),
                stderr_tail(&lead2_stderr_log)
            );
        }
        let r = common::http::raw_http(addr, "GET", "/readyz", &[], None).await;
        if r.status == 200 {
            let up = actor_get(&shared_store, "lead2").ok().flatten().is_some();
            last_lead2_state = format!("readyz=200 lead2={up}");
            if up {
                break;
            }
        } else {
            last_lead2_state = format!("status={} body={}", r.status, r.body());
        }
        assert!(
            tokio::time::Instant::now() < dl2,
            "lead2 did not register with shared peers after {:?}; last_state={last_lead2_state}; lead2 stderr:\n{}\nlead stderr:\n{}",
            lead2_start.elapsed(),
            stderr_tail(&lead2_stderr_log),
            stderr_tail(&lead_stderr_log)
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let store_pid_after =
        std::fs::read_to_string(&pid_file).unwrap().trim().parse::<u32>().unwrap();
    let ui_pid_after =
        serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&ui_disc).unwrap())
            .unwrap()["pid"]
            .as_u64()
            .unwrap();
    assert_eq!(store_pid_after, store_pid_before, "lead2 must reuse shared store daemon");
    assert_eq!(ui_pid_after, ui_pid_before, "lead2 must reuse shared UI daemon");
    let lead2_pid = guard2.id();
    kill_term(lead2_pid);
    let stop2_dl = std::time::Instant::now() + std::time::Duration::from_secs(25);
    while std::time::Instant::now() < stop2_dl {
        if guard2.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    if guard2.try_wait().unwrap().is_none() {
        let out = std::process::Command::new("ps")
            .args(["-L", "-p", &lead2_pid.to_string(), "-o", "pid,tid,stat,wchan:32,comm"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        let stack = std::fs::read_to_string(format!("/proc/{lead2_pid}/stack")).unwrap_or_default();
        let syscall =
            std::fs::read_to_string(format!("/proc/{lead2_pid}/syscall")).unwrap_or_default();
        panic!("lead2 (pid={lead2_pid}) did not exit on SIGTERM:\n{out}\nsyscall: {syscall}\nstack:\n{stack}");
    }
    assert!(
        sock.exists() && std::os::unix::net::UnixStream::connect(&sock).is_ok(),
        "shared store daemon must survive secondary client (lead2) exit while lead lives"
    );
    let hz_after_lead2 = common::http::raw_http(addr, "GET", "/healthz", &[], None).await;
    assert_eq!(
        hz_after_lead2.status, 200,
        "shared UI daemon must survive secondary client (lead2) exit while lead lives"
    );

    // Cleanly terminate owning lead: worker1, store daemon, and UI daemon must all exit cleanly.
    kill_term(lead_pid);
    let stop_dl = std::time::Instant::now() + std::time::Duration::from_secs(25);
    while std::time::Instant::now() < stop_dl {
        if guard.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    assert!(guard.try_wait().unwrap().is_some(), "lead did not exit on SIGTERM");
    let wait_dead = |pid: u32, label: &str| {
        let dl = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < dl {
            let alive = impromptu_core::child::is_pid_alive(pid as i32)
                && !std::fs::read_to_string(format!("/proc/{pid}/stat"))
                    .ok()
                    .and_then(|s| s.rsplit_once(')').map(|(_, r)| r.trim_start().starts_with('Z')))
                    .unwrap_or(false);
            if !alive {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        panic!("{label} (pid={pid}) leaked after owning lead (pid={lead_pid}) exited on SIGTERM");
    };
    wait_dead(worker1_pid, "worker1");
    wait_dead(store_pid_before, "shared store daemon");
    wait_dead(ui_pid_before as u32, "shared UI daemon");
    assert!(!sock.exists(), "shared store socket should be removed when owning lead exits");
}

#[cfg(target_os = "linux")]
fn kill_term(pid: u32) {
    let _ = std::process::Command::new("kill").args(["-TERM", &pid.to_string()]).status();
}

#[cfg(unix)]
#[tokio::test]
async fn lead_fatal_error_flushes_to_shared_store_before_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("fatal.db");
    let _reaper = DetachedDaemonReaper::new(&[&db]);
    let sock = impromptu_store::resolve_shared_store_socket_path(&db);
    let cfg = dir.path().join("cfg.toml");
    write_file(
        &cfg,
        &format!(
            "{}\n[store]\npoll_ms = 50\n[roles.lead]\nerror_target = \"human\"\n",
            common::oss_plugins_toml(&[])
        ),
    );

    let err = Agent::new()
        .with_ui(TestUi(impromptu_ui::Ui::auto_disabled()))
        .with_cli(parse_cli(&format!(
            "agent spawn --principal lead --role lead --ui --ui-port 0 --state-listen --config {} --state {} --model bad -p hi",
            cfg.display(),
            db.display()
        )))
        .run()
        .await
        .unwrap_err();
    assert!(err.contains("invalid model spec"), "unexpected err: {err}");
    assert!(
        sock.exists() && std::os::unix::net::UnixStream::connect(&sock).is_ok(),
        "detached store daemon must survive fatal lead exit"
    );

    let store = impromptu_store::open_store_path(&db).unwrap();
    let events = store.events_since(0, None).unwrap();
    assert!(
        events.iter().any(|e| e.kind == "worker.error" && e.payload["status"] == "fatal_exit"),
        "expected fatal_exit worker.error flushed to shared store before teardown, got: {events:?}"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn bare_lead_without_ui_or_store_flags_spawns_zero_ui_and_store_processes() {
    use std::process::{Command, Stdio};

    let imp_bin = common::find_imp_binary();
    let store_bin = common::find_runfile("impromptu-store");
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("cfg.toml");
    write_file(&cfg, &common::oss_plugins_toml(&[]));

    // Even with `--principal lead --role lead`, omitting `--ui`/`--state`/`--state-listen`
    // must start 0 UI servers and 0 `impromptu-store` processes.
    let out = Command::new(&imp_bin)
        .env("HOME", dir.path())
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .env("XDG_CONFIG_HOME", dir.path().join("xdg_cfg"))
        .env("IMP_STORE_BIN", &store_bin)
        .env("IMP_PLUGIN_BIN_DIR", store_bin.parent().unwrap())
        .env_remove("IMP_STORE_SOCKET")
        .args(["run", "--principal", "lead", "--role", "lead", "--config", &cfg.to_string_lossy()])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stdout.contains("Idle"), "expected idle output, got: {stdout}");
    assert!(
        !stdout.contains("http://") && !stderr.contains("http://"),
        "unexpected UI URL: {stdout} {stderr}"
    );
    assert!(
        !dir.path().join("state/impromptu/store.db").exists(),
        "should not create default store.db"
    );
    assert!(
        !dir.path().join("state/impromptu/store.db.sock").exists(),
        "should not create store socket"
    );

    // Passing `--state-listen` without a SQLite store path must return a clear error.
    let err_out = Command::new(&imp_bin)
        .env("HOME", dir.path())
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .env("XDG_CONFIG_HOME", dir.path().join("xdg_cfg"))
        .env("IMP_STORE_BIN", &store_bin)
        .env("IMP_PLUGIN_BIN_DIR", store_bin.parent().unwrap())
        .env_remove("IMP_STORE_SOCKET")
        .args([
            "run",
            "--principal",
            "lead",
            "--role",
            "lead",
            "--state-listen",
            "--config",
            &cfg.to_string_lossy(),
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!err_out.status.success(), "expected --state-listen without --state to fail");
    let err_txt = String::from_utf8_lossy(&err_out.stderr);
    assert!(
        err_txt.contains("--state-listen requires a SQLite store path"),
        "unexpected stderr: {err_txt}"
    );

    // Passing `--state memory --ui` must fail fast with zero orphan detached `imp ui` spawn.
    let t0 = std::time::Instant::now();
    let mem_out = Command::new(&imp_bin)
        .env("HOME", dir.path())
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .env("XDG_CONFIG_HOME", dir.path().join("xdg_cfg"))
        .args(["--state", "memory", "--config", &cfg.to_string_lossy(), "run", "--ui", "-p", "hi"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!mem_out.status.success(), "expected --state memory --ui to fail fast");
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(3),
        "--state memory --ui must fail fast without 5s discovery timeout"
    );
    let mem_err = String::from_utf8_lossy(&mem_out.stderr);
    assert!(mem_err.contains("cannot share an in-memory store"), "unexpected stderr: {mem_err}");
}

#[test]
fn oss_binaries_build_info_flag() {
    use std::process::Command;

    let imp_bin = common::find_imp_binary();
    let out = Command::new(&imp_bin).arg("--build-info").output().unwrap();
    assert!(
        out.status.success(),
        "imp --build-info failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["package"], "impromptu");
    assert!(v["version"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(v.get("build_rev").is_some());

    let in_runfiles = std::env::var_os("TEST_SRCDIR").is_some();
    for name in [
        "impromptu-fs",
        "impromptu-feedback",
        "impromptu-knowledge",
        "impromptu-skills",
        "impromptu-store",
        "impromptu-tape",
        "impromptu-tasks",
        "impromptu-telemetry",
        "impromptu-turn",
        "impromptu-shell",
        "impromptu-workspace",
    ] {
        let bin = if in_runfiles {
            common::find_runfile(name)
        } else {
            let p = imp_bin.parent().unwrap().join(name);
            if !p.is_file() {
                continue;
            }
            p
        };
        let out = Command::new(&bin).arg("--build-info").output().unwrap();
        assert!(
            out.status.success(),
            "{name} --build-info failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(v["package"].is_string(), "{name}: {v}");
        assert!(v["version"].is_string(), "{name}: {v}");
    }
}

#[tokio::test]
async fn builtin_plugin_roots_load_with_empty_plugins_paths() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = write_file(&dir.path().join("cfg.toml"), "[plugins]\npaths = []\n");
    let fs_root = common::find_plugin_manifest("fs").parent().unwrap().to_path_buf();
    let shell_root = common::find_plugin_manifest("shell").parent().unwrap().to_path_buf();
    let out = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let o2 = out.clone();
    Agent::new()
        .with_builtin_plugin_roots([fs_root, shell_root])
        .with_cli(parse_cli(&format!("agent --config {} spawn -p hi", cfg.display())))
        .hook(hook_model("m", move |ctx| {
            *o2.lock().unwrap() =
                ctx.funcs.iter().filter_map(|f| f.tool_schema().cloned()).collect();
        }))
        .run()
        .await
        .unwrap();
    let specs = out.lock().unwrap();
    for expected in ["run_shell_command", "read_file", "edit_file", "glob", "grep"] {
        assert!(
            specs.iter().any(|s| s["name"] == expected),
            "missing builtin tool {expected} in {specs:?}"
        );
    }
}

#[test]
fn imp_upgrade_cli_check_sync_and_rollback() {
    use std::process::Command;

    let tmp = tempfile::tempdir().unwrap();
    let stage_dir = tmp.path().join("stage");
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&stage_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    let old_bin = common::write_executable(&bin_dir.join("demo-tool"), "#!/bin/sh\necho old\n");
    let _new_bin = common::write_executable(&stage_dir.join("demo-tool"), "#!/bin/sh\necho new\n");

    let check_script = common::write_executable(
        &tmp.path().join("check.sh"),
        "#!/bin/sh\necho '{\"available\":true,\"current\":\"v1\",\"latest\":\"v2\"}'\n",
    );

    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            r#"
[upgrade]
enabled = true

[upgrade.detector]
kind = "command"
argv = ["/bin/sh", "{}"]
poll_secs = 60

[upgrade.updater]
kind = "precompiled_binary"
source_dir = "{}"
bin_dir = "{}"

[upgrade.autoreload]
kind = "noop"
"#,
            check_script.display(),
            stage_dir.display(),
            bin_dir.display(),
        ),
    )
    .unwrap();

    let imp_bin = common::find_imp_binary();
    let cfg_s = cfg.to_string_lossy().to_string();

    let chk = Command::new(&imp_bin)
        .args(["--config", &cfg_s, "upgrade", "check", "--json"])
        .output()
        .unwrap();
    assert!(chk.status.success(), "check failed: {}", String::from_utf8_lossy(&chk.stderr));
    let chk_json: serde_json::Value = serde_json::from_slice(&chk.stdout).unwrap();
    assert_eq!(chk_json["available"], true);

    let sync_out = Command::new(&imp_bin)
        .args(["--config", &cfg_s, "upgrade", "sync", "--json"])
        .output()
        .unwrap();
    assert!(
        sync_out.status.success(),
        "sync failed: {}",
        String::from_utf8_lossy(&sync_out.stderr)
    );
    let sync_json: serde_json::Value = serde_json::from_slice(&sync_out.stdout).unwrap();
    assert_eq!(sync_json["changed"], true);
    assert_eq!(sync_json["new_rev"], "v2");
    assert!(std::fs::read_to_string(&old_bin).unwrap().contains("new"));

    let rb_out = Command::new(&imp_bin)
        .args([
            "--config",
            &cfg_s,
            "upgrade",
            "rollback",
            "--bin-dir",
            &bin_dir.to_string_lossy(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        rb_out.status.success(),
        "rollback failed: {}",
        String::from_utf8_lossy(&rb_out.stderr)
    );
    assert!(std::fs::read_to_string(&old_bin).unwrap().contains("old"));
}

#[tokio::test]
async fn r1_p1_oop_quota_guard_reads_state_switches_model_and_recovers_single_model_503() {
    use impromptu_core::Context;
    use impromptu::runtime::plugin_fs::load_plugins_from_config;
    use impromptu_core::plugin::resolve_bare_plugin_exe;
    use impromptu_turn::plugin::{ActiveModelSlot, ExecPlugins};
    use impromptu_turn::{ChunkSink, ContextTurnExt, Message, Model, ModelReply};
    use impromptu_turn::{run_single_turn_prompt, Turn, TurnRetry};
    use std::sync::Mutex;

    let tmp = tempfile::tempdir().unwrap();
    let models_manifest = impromptu::default_config::default_oss_plugin_roots()
        .into_iter()
        .find(|p| p.to_string_lossy().contains("models/plugin.toml"))
        .expect("resolve packages/models/plugin.toml");
    let models_bin = resolve_bare_plugin_exe("impromptu-models").expect("resolve impromptu-models");

    // 1. Live OOP `impromptu-models` (`quota_guard` with 2 candidates `mock/primary`,
    //    `mock/fallback`) + `ActiveModelSlot` + `Turn` + `TurnRetry`:
    //    `mock/primary` returns HTTP 429 -> OOP `quota_guard` reads state via `state/get`,
    //    patches `quota.mark.mock/primary` + `quota.budget.active_model = "mock/fallback"` +
    //    `model_hint.model = "mock/fallback"` (preserving `context_tokens`), sets `retry = true`,
    //    and attempt 1 invokes `mock/fallback` and succeeds; turn 2 continues routing straight
    //    to `mock/fallback` (reading `quota.budget` & `quota.mark.*` via live `state/get`)!
    let cfg_path = tmp.path().join("oop_qg.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.models]\ngrant_manifest = true\n\n[plugins.quota_guard]\nenabled = true\ncandidates = [\"mock/primary\", \"mock/fallback\"]\n",
            models_manifest.display()
        ),
    )
    .unwrap();
    let mut specs = load_plugins_from_config(Some(&cfg_path)).unwrap();
    impromptu_core::plugin::apply_host_and_config(
        &mut specs,
        &impromptu_core::plugin::HostContext {
            config_path: Some(cfg_path.clone()),
            ..Default::default()
        },
        &std::collections::BTreeMap::new(),
    );
    specs[0].cmd = vec![models_bin.to_string_lossy().into_owned()];
    let mut exec = ExecPlugins::from_specs(specs);
    exec.prepare().await.expect("prepare OOP impromptu-models");

    struct SlotDispatchModel {
        slot: ActiveModelSlot,
        seen: Arc<Mutex<Vec<String>>>,
    }
    #[async_trait::async_trait]
    impl Model for SlotDispatchModel {
        async fn complete(
            &self,
            _: &[Message],
            _: &[serde_json::Value],
            _: ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            let m = self.slot.get().unwrap_or_else(|| "unset".into());
            self.seen.lock().unwrap().push(m.clone());
            if m == "mock/primary" {
                Err("HTTP 429 rate limit exceeded".into())
            } else {
                let mut r = ModelReply { text: format!("ok-from-{m}"), ..Default::default() };
                r.meta = serde_json::json!({
                    "model": m,
                    "usage": { "input_tokens": 12, "output_tokens": 8 }
                })
                .as_object()
                .unwrap()
                .clone();
                Ok(r)
            }
        }
    }

    let slot = ActiveModelSlot::new(Some("mock/primary".into()));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut ctx = Context::new();
    ctx.plugin_state_insert(
        "model_hint",
        serde_json::json!({ "model": "mock/primary", "context_tokens": 32768 }),
    );
    ctx.extensions.insert(slot.clone());
    ctx.set_model(Arc::new(SlotDispatchModel { slot: slot.clone(), seen: Arc::clone(&seen) }));
    ctx.install(&exec).unwrap();
    Turn::default().register(&mut ctx);
    TurnRetry::default().register(&mut ctx);

    let out1 = run_single_turn_prompt(&mut ctx, "turn1")
        .await
        .expect("OOP quota_guard MUST fail over from mock/primary to mock/fallback");
    assert_eq!(out1, "ok-from-mock/fallback");
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["mock/primary".to_string(), "mock/fallback".to_string()]
    );
    let hint = ctx.plugin_state_get("model_hint").expect("model_hint patched");
    assert_eq!(hint["model"], serde_json::json!("mock/fallback"));
    assert_eq!(
        hint["context_tokens"],
        serde_json::json!(32768),
        "model_hint failover update must preserve existing context_tokens"
    );
    assert!(
        ctx.plugin_state_get("quota.mark.mock/primary").is_some(),
        "OOP quota_guard must persist quota.mark.mock/primary"
    );
    let budget = ctx.plugin_state_get("quota.budget").expect("quota.budget patched");
    assert_eq!(budget["active_model"], serde_json::json!("mock/fallback"));
    assert_eq!(budget["total_tokens"], serde_json::json!(20));

    // Turn 2: spawn a brand-new OOP `impromptu-models` process (zero in-process memory of turn 1!)
    // with `quota.mark.mock/primary` + `model_hint = "mock/primary"` in host state -> OOP
    // `quota_guard` MUST read `quota.mark.mock/primary` via live `state/get` on `model.call` and
    // switch `model_hint` + `ActiveModelSlot` straight to `mock/fallback` BEFORE calling the model!
    let saved_mark = ctx.plugin_state_get("quota.mark.mock/primary").unwrap();
    drop(ctx);
    exec.shutdown().await;
    let mut specs_t2 = load_plugins_from_config(Some(&cfg_path)).unwrap();
    impromptu_core::plugin::apply_host_and_config(
        &mut specs_t2,
        &impromptu_core::plugin::HostContext {
            config_path: Some(cfg_path.clone()),
            ..Default::default()
        },
        &std::collections::BTreeMap::new(),
    );
    specs_t2[0].cmd = vec![models_bin.to_string_lossy().into_owned()];
    let mut exec_t2 = ExecPlugins::from_specs(specs_t2);
    exec_t2.prepare().await.expect("prepare fresh OOP impromptu-models for turn 2");
    slot.set(Some("mock/primary".into()));
    let mut ctx = Context::new();
    ctx.plugin_state_insert("quota.mark.mock/primary", saved_mark);
    ctx.plugin_state_insert(
        "model_hint",
        serde_json::json!({ "model": "mock/primary", "context_tokens": 32768 }),
    );
    ctx.extensions.insert(slot.clone());
    ctx.set_model(Arc::new(SlotDispatchModel { slot: slot.clone(), seen: Arc::clone(&seen) }));
    ctx.install(&exec_t2).unwrap();
    Turn::default().register(&mut ctx);
    TurnRetry::default().register(&mut ctx);
    let out2 = run_single_turn_prompt(&mut ctx, "turn2")
        .await
        .expect("turn2 pre-call failover via live state/get on fresh OOP child");
    assert_eq!(out2, "ok-from-mock/fallback");
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["mock/primary".to_string(), "mock/fallback".to_string(), "mock/fallback".to_string(),]
    );
    drop(ctx);
    exec_t2.shutdown().await;

    // 2. Default-enabled OOP `quota_guard` (empty candidates) + `Turn` + `TurnRetry`:
    //    transient HTTP 503 without `Retry-After` on attempt 0 MUST NOT veto attempt 1!
    let cfg_single = tmp.path().join("oop_qg_single.toml");
    std::fs::write(
        &cfg_single,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.models]\ngrant_manifest = true\n",
            models_manifest.display()
        ),
    )
    .unwrap();
    let mut s2 = load_plugins_from_config(Some(&cfg_single)).unwrap();
    s2[0].cmd = vec![models_bin.to_string_lossy().into_owned()];
    let mut exec2 = ExecPlugins::from_specs(s2);
    exec2.prepare().await.unwrap();

    struct TransientOnce(std::sync::atomic::AtomicUsize);
    #[async_trait::async_trait]
    impl Model for TransientOnce {
        async fn complete(
            &self,
            _: &[Message],
            _: &[serde_json::Value],
            _: ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Err("[model_error status=503 retryable=true] HTTP 503 temporarily overloaded"
                    .into())
            } else {
                Ok(ModelReply { text: "recovered-single".into(), ..Default::default() })
            }
        }
    }
    let mut ctx2 = Context::new();
    ctx2.plugin_state_insert("model_hint", serde_json::json!({ "model": "gemini/single" }));
    ctx2.set_model(Arc::new(TransientOnce(std::sync::atomic::AtomicUsize::new(0))));
    ctx2.install(&exec2).unwrap();
    Turn::default().register(&mut ctx2);
    TurnRetry::default().register(&mut ctx2);
    let rec = run_single_turn_prompt(&mut ctx2, "hello")
        .await
        .expect("default OOP quota_guard must let TurnRetry recover transient 503");
    assert_eq!(rec, "recovered-single");
    assert!(
        ctx2.plugin_state_get("quota.mark.gemini/single").is_none(),
        "successful retry must clear quota.mark.gemini/single"
    );
    drop(ctx2);
    exec2.shutdown().await;
}

#[test]
fn r1_p2_imp_inspect_tool_honors_tool_policy_disabled() {
    let tmp = tempfile::tempdir().unwrap();
    let fs_manifest = impromptu::default_config::default_oss_plugin_roots()
        .into_iter()
        .find(|p| p.to_string_lossy().contains("fs/plugin.toml"))
        .expect("resolve packages/fs/plugin.toml");
    let cfg_path = tmp.path().join("tp_off.toml");
    let target_file = tmp.path().join("allowed.txt");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.fs]\ngrant_manifest = true\n\n[plugins.tool_policy]\nenabled = false\ndeny = [\"edit_file\"]\n\n[plugins.safe_fs]\njail_roots = [\"{}\"]\n",
            fs_manifest.display(),
            tmp.path().display()
        ),
    )
    .unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_imp"))
        .args([
            "--config",
            &cfg_path.to_string_lossy(),
            "inspect",
            "tool",
            "edit_file",
            &serde_json::json!({
                "file_path": target_file.to_string_lossy(),
                "new_string": "dry"
            })
            .to_string(),
            "--json",
        ])
        .output()
        .expect("run imp inspect tool");
    assert!(
        out.status.success(),
        "inspect tool with tool_policy.enabled=false must allow write_file: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let rep: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rep["permitted"], serde_json::json!(true), "report: {rep}");
    assert_eq!(rep["valid"], serde_json::json!(true), "report: {rep}");
    assert!(!target_file.exists(), "inspect dry-run must never mutate disk");
}

#[cfg(target_os = "linux")]
#[tokio::test] // allow_core_test
async fn imp_keep_alive_and_plugin_tree_reap_on_drop_and_parent_sigkill() {
    use std::process::{Command, Stdio};

    let imp_bin = common::find_imp_binary();
    let store_bin = common::find_runfile("impromptu-store");
    let dir = tempfile::tempdir().unwrap();
    let cfg = write_file(
        &dir.path().join("cfg.toml"),
        &format!("{}\n[store]\npoll_ms = 50\n", common::oss_plugins_toml(&["fs", "shell"])),
    );

    let live_child_pids = |ppid: u32| -> Vec<u32> {
        let mut out = Vec::new();
        for ent in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Ok(pid) = ent.file_name().to_string_lossy().parse::<u32>() else { continue };
            let Ok(stat) = std::fs::read_to_string(ent.path().join("stat")) else { continue };
            let Some(rparen) = stat.rfind(')') else { continue };
            let mut fields = stat[rparen + 2..].split_whitespace();
            let state = fields.next().unwrap_or("");
            let p_ppid = fields.next().and_then(|s| s.parse::<u32>().ok());
            if p_ppid == Some(ppid) && state != "Z" && state != "X" {
                out.push(pid);
            }
        }
        out
    };

    // 1. Dropping `ChildProcessGroup` without manual wait/kill reaps both `imp --keep-alive` and its OOP plugin tree.
    let db1 = dir.path().join("drop.db");
    let mut cmd1 = Command::new(&imp_bin);
    cmd1.env("XDG_STATE_HOME", dir.path().join("state1"))
        .env("XDG_CONFIG_HOME", dir.path().join("xdg1"))
        .env("IMP_STORE_BIN", &store_bin)
        .env("IMP_PLUGIN_BIN_DIR", store_bin.parent().unwrap())
        .args([
            "run",
            "--principal",
            "drop-lead",
            "--role",
            "lead",
            "--config",
            &cfg.to_string_lossy(),
            "--state",
            &db1.to_string_lossy(),
            "--keep-alive",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let group1 = common::ChildProcessGroup::spawn(cmd1, true).unwrap();
    let lead1_pid = group1.id();
    let dl1 = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let child_plugins_1 = loop {
        let kids = live_child_pids(lead1_pid);
        if kids.len() >= 2 {
            break kids;
        }
        assert!(
            tokio::time::Instant::now() < dl1,
            "expected >=2 OOP plugin children under imp (got {kids:?})"
        );
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    };
    drop(group1);
    let reap_dl1 = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < reap_dl1
        && (impromptu_core::child::is_pid_alive(lead1_pid as i32)
            || child_plugins_1.iter().any(|p| impromptu_core::child::is_pid_alive(*p as i32)))
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        !impromptu_core::child::is_pid_alive(lead1_pid as i32),
        "imp root pid={lead1_pid} survived ChildProcessGroup::drop"
    );
    for p in &child_plugins_1 {
        assert!(
            !impromptu_core::child::is_pid_alive(*p as i32),
            "plugin child pid={p} survived ChildProcessGroup::drop"
        );
    }

    // 2. With `IMP_DIE_WITH_PARENT=1`, killing the parent via SIGKILL causes `imp --keep-alive` and its plugin children to exit cleanly.
    let db2 = dir.path().join("pdeath.db");
    let pid_file = dir.path().join("imp_child.pid");
    let mut sh_cmd = Command::new("sh");
    sh_cmd
        .env("XDG_STATE_HOME", dir.path().join("state2"))
        .env("XDG_CONFIG_HOME", dir.path().join("xdg2"))
        .env("IMP_STORE_BIN", &store_bin)
        .env("IMP_PLUGIN_BIN_DIR", store_bin.parent().unwrap())
        .env("IMP_DIE_WITH_PARENT", "1")
        .args([
            "-c",
            "\"$1\" run --principal worker1 --role worker --config \"$2\" --state \"$3\" --keep-alive & echo $! > \"$4\"; wait",
            "sh",
            &imp_bin.to_string_lossy(),
            &cfg.to_string_lossy(),
            &db2.to_string_lossy(),
            &pid_file.to_string_lossy(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut sh_child = sh_cmd.spawn().unwrap();
    let dl2 = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let (imp_child_pid, child_plugins_2) = loop {
        if let Ok(raw) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = raw.trim().parse::<u32>() {
                let kids = live_child_pids(pid);
                if kids.len() >= 2 {
                    break (pid, kids);
                }
            }
        }
        assert!(
            tokio::time::Instant::now() < dl2,
            "timed out waiting for imp + plugin tree under sh parent"
        );
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    };
    let _ = sh_child.kill();
    let _ = sh_child.wait();
    let reap_dl2 = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while std::time::Instant::now() < reap_dl2
        && (impromptu_core::child::is_pid_alive(imp_child_pid as i32)
            || child_plugins_2.iter().any(|p| impromptu_core::child::is_pid_alive(*p as i32)))
    {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        !impromptu_core::child::is_pid_alive(imp_child_pid as i32),
        "imp pid={imp_child_pid} stayed alive as orphan after parent SIGKILL with IMP_DIE_WITH_PARENT=1"
    );
    for p in &child_plugins_2 {
        assert!(
            !impromptu_core::child::is_pid_alive(*p as i32),
            "plugin child pid={p} stayed alive after parent SIGKILL"
        );
    }
}

#[tokio::test]
async fn agent_wiring_installs_tier3_tool_authorizer_and_model_swap_guard() {
    use impromptu_core::{Func, Output, Plugin};
    use impromptu_turn::{DoorClass, ToolAuthorizer, ToolCall, TurnState};
    use serde_json::json;

    struct ProbePlugin {
        seen: Arc<Mutex<Option<Vec<String>>>>,
        swap_err: Arc<Mutex<Option<String>>>,
        slash_ok: Arc<Mutex<bool>>,
    }
    impl Plugin for ProbePlugin {
        fn name(&self) -> &'static str {
            "tier3_probe"
        }
        fn register(&self, ctx: &mut Context) -> Result<(), String> {
            let seen = Arc::clone(&self.seen);
            let swap_err = Arc::clone(&self.swap_err);
            let slash_ok = Arc::clone(&self.slash_ok);
            ctx.funcs.push(Func::on("tier3_probe.turn", ["turn.start"], move |inp, _| {
                let seen = Arc::clone(&seen);
                let swap_err = Arc::clone(&swap_err);
                let slash_ok = Arc::clone(&slash_ok);
                async move {
                    if let Some(c) = inp.ctx() {
                        if let Some(auth) = c.extensions.get::<Arc<dyn ToolAuthorizer>>() {
                            let st = TurnState {
                                tool_specs: vec![
                                    json!({"name": "read_file"}),
                                    json!({"name": "agent_spawn"}),
                                    json!({"name": "agent_stop"}),
                                    json!({"name": "model_swap"}),
                                ],
                                ..TurnState::default()
                            };
                            *seen.lock().unwrap() =
                                auth.filter_tool_names(&st, &std::collections::BTreeMap::new());
                            let call = ToolCall {
                                id: "t1".into(),
                                name: "model_swap".into(),
                                args: json!({"model": "m2"}),
                                signature: None,
                            };
                            *swap_err.lock().unwrap() = auth
                                .check_call(&st, &call, DoorClass::OneWay)
                                .await
                                .err();
                        }
                        let swap_guard = c
                            .funcs
                            .iter()
                            .find(|f| f.name == "models.swap_guard")
                            .expect("models.swap_guard installed")
                            .clone();
                        let ctx_arc = inp.ctx.as_ref().expect("ctx arc").clone();
                        let spoofed_ev = Event::new(
                            "model.swap",
                            json!({"model": "m2", "reason": "slash_command"}),
                        );
                        let spoof_res = swap_guard
                            .invoke(
                                impromptu_core::Input::new("models.swap_guard", spoofed_ev, 1)
                                    .with_ctx(ctx_arc.clone()),
                                None,
                            )
                            .await;
                        assert!(
                            spoof_res.as_ref().is_err_and(|e| {
                                e.contains("Tier 3") || e.contains("permission denied")
                            }),
                            "spoofed reason=slash_command without trusted_swap meta must be blocked: {spoof_res:?}"
                        );
                        let slash_ev = Event::new(
                            "model.swap",
                            json!({"model": "m2", "reason": "slash_command"}),
                        )
                        .with_meta(json!({"trusted_swap": true}));
                        let guard_res = swap_guard
                            .invoke(
                                impromptu_core::Input::new("models.swap_guard", slash_ev, 2)
                                    .with_ctx(ctx_arc),
                                None,
                            )
                            .await;
                        *slash_ok.lock().unwrap() = guard_res.is_ok();
                    }
                    Ok(Output::default())
                }
            }));
            Ok(())
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let store_path = tmp.path().join("wiring_tier3.db");
    let cfg = tmp.path().join("config.toml");
    std::fs::write(&cfg, "[plugins]\npaths = []\n\n[skills]\npaths = []\n").unwrap();

    let seen = Arc::new(Mutex::new(None));
    let swap_err = Arc::new(Mutex::new(None));
    let slash_ok = Arc::new(Mutex::new(false));
    let cli = AgentCli::try_parse_from([
        "agent",
        "--config",
        &cfg.to_string_lossy(),
        "--state",
        &store_path.to_string_lossy(),
        "--output-format",
        "json",
        "run",
        "--model",
        "bad",
        "-p",
        "hi",
    ])
    .unwrap();
    let probe = ProbePlugin {
        seen: Arc::clone(&seen),
        swap_err: Arc::clone(&swap_err),
        slash_ok: Arc::clone(&slash_ok),
    };
    let _ = Agent::new()
        .with_cli(cli)
        .hook(move |ctx| {
            probe.register(ctx).unwrap();
        })
        .run()
        .await;

    let visible = seen.lock().unwrap().clone().expect("ToolAuthorizer installed in ctx.extensions");
    assert!(visible.iter().any(|n| n == "read_file"), "visible={visible:?}");
    assert!(!visible.iter().any(|n| n == "agent_spawn"), "visible={visible:?}");
    assert!(!visible.iter().any(|n| n == "agent_stop"), "visible={visible:?}");
    assert!(!visible.iter().any(|n| n == "model_swap"), "visible={visible:?}");
    assert!(swap_err.lock().unwrap().is_some(), "model_swap must be refused for agent");
    assert!(*slash_ok.lock().unwrap(), "slash_command model.swap must not be blocked by swap_guard");
}

#[tokio::test]
async fn wiring_rbac_disabled_config_allows_tier3_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        "[plugins]\npaths = []\n\n[skills]\npaths = []\n\n[tools]\nallow = [\"*\"]\n\n[plugins.rbac]\nenabled = false\n",
    )
    .unwrap();

    let seen: Arc<Mutex<Option<Vec<String>>>> = Arc::new(Mutex::new(None));
    let seen_cb = Arc::clone(&seen);
    let cli = AgentCli::try_parse_from([
        "agent",
        "--config",
        &cfg.to_string_lossy(),
        "--output-format",
        "json",
        "run",
        "--model",
        "bad",
        "-p",
        "hi",
    ])
    .unwrap();
    let _ = Agent::new()
        .with_cli(cli)
        .hook(move |ctx| {
            let seen_cb = Arc::clone(&seen_cb);
            ctx.funcs.push(impromptu_core::Func::on(
                "rbac_disabled_probe",
                ["turn.start"],
                move |inp, _| {
                    let seen_cb = Arc::clone(&seen_cb);
                    async move {
                        if let Some(c) = inp.ctx() {
                            let doors = std::collections::BTreeMap::from([
                                ("read_file".to_string(), impromptu_turn::DoorClass::Read),
                                ("agent_spawn".to_string(), impromptu_turn::DoorClass::OneWay),
                                ("model_swap".to_string(), impromptu_turn::DoorClass::OneWay),
                            ]);
                            let auth = c
                                .extensions
                                .get::<Arc<dyn impromptu_turn::ToolAuthorizer>>()
                                .expect("ToolAuthorizer");
                            *seen_cb.lock().unwrap() =
                                auth.filter_tool_names(&c.turn_state(), &doors);
                        }
                        Ok(impromptu_core::Output::default())
                    }
                },
            ));
        })
        .run()
        .await;

    let visible = seen.lock().unwrap().clone().expect("filtered tools");
    assert!(visible.iter().any(|n| n == "agent_spawn"), "rbac disabled must expose Tier-3 tools: {visible:?}");
    assert!(visible.iter().any(|n| n == "model_swap"), "rbac disabled must expose Tier-3 tools: {visible:?}");
}

#[test]
fn retry_etxtbsy_recovers_transient_busy_and_propagates_non_busy_or_exhausted() {
    use std::io::{Error, ErrorKind};

    let mut attempts = 0usize;
    let val = common::retry_etxtbsy(|| {
        attempts += 1;
        if attempts < 3 {
            Err(Error::from(ErrorKind::ExecutableFileBusy))
        } else {
            Ok(42usize)
        }
    })
    .unwrap();
    assert_eq!(val, 42);
    assert_eq!(attempts, 3);

    let mut non_busy_attempts = 0usize;
    let non_busy = common::retry_etxtbsy::<()>(|| {
        non_busy_attempts += 1;
        Err(Error::from(ErrorKind::NotFound))
    })
    .unwrap_err();
    assert_eq!(non_busy.kind(), ErrorKind::NotFound);
    assert_eq!(non_busy_attempts, 1, "non-ETXTBSY errors must not retry");

    let mut exhausted_attempts = 0usize;
    let exhausted = common::retry_etxtbsy::<()>(|| {
        exhausted_attempts += 1;
        Err(Error::from(ErrorKind::ExecutableFileBusy))
    })
    .unwrap_err();
    assert_eq!(exhausted.kind(), ErrorKind::ExecutableFileBusy);
    assert!(exhausted_attempts > 1, "ETXTBSY should retry until bounded budget");
}

#[test]
fn copy_executable_resolves_symlinks_and_preserves_source_mode() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::process::Command;

    let tmp = tempfile::tempdir().unwrap();

    // Executable reached via symlink: stages a regular file (never a symlink)
    // and preserves the source's read-only 0o555 mode.
    let ro_src = common::write_executable(&tmp.path().join("ro.sh"), "#!/bin/sh\necho ro-ok\n");
    std::fs::set_permissions(&ro_src, std::fs::Permissions::from_mode(0o555)).unwrap();
    let link = tmp.path().join("ro-link.sh");
    std::os::unix::fs::symlink(&ro_src, &link).unwrap();
    let ro_dst = tmp.path().join("iso/ro-dst.sh");
    common::copy_executable(&link, &ro_dst);
    let ro_dst_meta = std::fs::symlink_metadata(&ro_dst).unwrap();
    assert!(!ro_dst_meta.file_type().is_symlink(), "must not stage a symlink");
    assert_eq!(std::fs::metadata(&ro_src).unwrap().permissions().mode() & 0o777, 0o555);
    assert_eq!(ro_dst_meta.ino(), std::fs::metadata(&ro_src).unwrap().ino());
    let ro_out = common::retry_etxtbsy(|| Command::new(&ro_dst).output()).unwrap();
    assert!(ro_out.status.success());
    assert_eq!(String::from_utf8_lossy(&ro_out.stdout), "ro-ok\n");

    // Non-executable source: exercises the out-of-process `cp` fallback, sets
    // 0o755 on the staged copy, and leaves the source inode and mode intact.
    let plain_src = tmp.path().join("plain.sh");
    std::fs::write(&plain_src, "#!/bin/sh\necho plain-ok\n").unwrap();
    std::fs::set_permissions(&plain_src, std::fs::Permissions::from_mode(0o644)).unwrap();
    let plain_dst = tmp.path().join("iso/plain-dst.sh");
    common::copy_executable(&plain_src, &plain_dst);
    let plain_dst_meta = std::fs::symlink_metadata(&plain_dst).unwrap();
    assert_ne!(plain_dst_meta.ino(), std::fs::metadata(&plain_src).unwrap().ino());
    assert_eq!(plain_dst_meta.permissions().mode() & 0o777, 0o755);
    assert_eq!(std::fs::metadata(&plain_src).unwrap().permissions().mode() & 0o777, 0o644);
    let plain_out = Command::new(&plain_dst).output().unwrap();
    assert!(plain_out.status.success());
    assert_eq!(String::from_utf8_lossy(&plain_out.stdout), "plain-ok\n");
}

fn isolated_style_imp_cmd(tmp: &Path) -> std::process::Command {
    let home = tmp.join("home");
    let state = tmp.join("state");
    let cfg = tmp.join("cfg");
    for d in [&home, &state, &cfg] {
        std::fs::create_dir_all(d).unwrap();
    }
    let mut cmd = common::agent_cmd(&home, &state);
    cmd.env("XDG_CONFIG_HOME", &cfg)
        .env("TERM", "xterm-256color")
        .env("LC_ALL", "C.UTF-8")
        .env("COLUMNS", "80")
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("FORCE_COLOR")
        .env_remove("IMP_AGENT")
        .env_remove("IMP_CONFIG")
        .env_remove("IMP_REPO_URL");
    cmd
}

#[test] // allow_core_test
fn cli_help_is_commands_first_concise_and_preserves_runtime_flags() {
    let tmp = tempfile::tempdir().unwrap();
    for cols in ["80", "92"] {
        let out = isolated_style_imp_cmd(tmp.path())
            .env("COLUMNS", cols)
            .arg("--help")
            .output()
            .unwrap();
        assert!(out.status.success(), "stderr={}", String::from_utf8_lossy(&out.stderr));
        let text = String::from_utf8_lossy(&out.stdout);
        let cmd_pos = text.find("Lifecycle:").expect("missing Lifecycle: heading");
        let svc_pos = text.find("Services:").expect("missing Services: heading");
        let cfg_pos = text.find("Configure:").expect("missing Configure: heading");
        let ver_pos = text.find("Verify:").expect("missing Verify: heading");
        let opt_pos = text.find("Options:").expect("missing Options: heading");
        assert!(
            cmd_pos < svc_pos && svc_pos < cfg_pos && cfg_pos < ver_pos && ver_pos < opt_pos,
            "expected Lifecycle: < Services: < Configure: < Verify: < Options:\n{text}"
        );
        let line_count = text.lines().count();
        assert!(
            line_count <= 36,
            "imp --help at COLUMNS={cols} should fit in <= 36 lines, got {line_count}:\n{text}"
        );
        if cols == "80" {
            for (idx, line) in text.lines().enumerate() {
                let w = impromptu::cli::style::visible_width(line);
                assert!(w <= 80, "line {} exceeds 80 cols ({w}): {line:?}", idx + 1);
            }
        }
        let headings: Vec<&str> = text[cmd_pos..opt_pos]
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with(' '))
            .collect();
        assert_eq!(
            headings,
            vec!["Lifecycle:", "Services:", "Configure:", "Verify:"],
            "unexpected command headings in imp --help:\n{text}"
        );
        for retired in ["Workspace:", "Connect & Extend:", "Commands:"] {
            assert!(!text.contains(retired), "retired heading `{retired}` in:\n{text}");
        }
        fn section_cmds(slice: &str) -> Vec<&str> {
            slice
                .lines()
                .filter_map(|l| l.strip_prefix("  ")?.split_whitespace().next())
                .filter(|t| !t.starts_with('-'))
                .collect()
        }
        assert_eq!(
            section_cmds(&text[cmd_pos..svc_pos]),
            vec!["up", "down", "status", "doctor", "upgrade", "version"]
        );
        assert_eq!(section_cmds(&text[svc_pos..cfg_pos]), vec!["state", "ui", "agent", "mcp"]);
        assert_eq!(
            section_cmds(&text[cfg_pos..ver_pos]),
            vec!["pair", "secret", "pkg", "automation"]
        );
        assert_eq!(section_cmds(&text[ver_pos..opt_pos]), vec!["map", "test"]);
        let visible_cmds = section_cmds(&text[cmd_pos..opt_pos]);
        assert_eq!(
            visible_cmds,
            vec![
                "up",
                "down",
                "status",
                "doctor",
                "upgrade",
                "version",
                "state",
                "ui",
                "agent",
                "mcp",
                "pair",
                "secret",
                "pkg",
                "automation",
                "map",
                "test",
            ],
            "unexpected visible commands in imp --help:\n{text}"
        );
        assert!(
            text[cmd_pos..svc_pos]
                .lines()
                .any(|l| l.starts_with("  up ") && l.contains("(re)start Impromptu (auto-configures on first run)")),
            "expected `up` line to say `(re)start Impromptu (auto-configures on first run)`:\n{text}"
        );
        for flag in ["--config", "--json", "--agent", "--verbose"] {
            assert!(text[opt_pos..].contains(flag), "missing {flag} in imp --help Options:\n{text}");
        }
        // `--state` appears in `ui`'s summary (`embedded --state or remote --endpoint`),
        // never as a root `Options:` flag.
        assert!(!text[opt_pos..].contains("--state"), "leaked --state in imp --help Options:\n{text}");
        for hidden_flag in ["--store", "--output-format", "--model", "--principal", "--role"] {
            assert!(!text.contains(hidden_flag), "leaked {hidden_flag} in imp --help:\n{text}");
        }
        assert!(!text.contains("\x1b[") && !text.contains('\r'), "piped help leaked ANSI/CR");
    }

    // Subcommand help is also Commands-first and compact.
    let pkg_help = isolated_style_imp_cmd(tmp.path()).args(["pkg", "--help"]).output().unwrap();
    assert!(pkg_help.status.success());
    let pkg_text = String::from_utf8_lossy(&pkg_help.stdout);
    assert!(pkg_text.find("Commands:").unwrap() < pkg_text.find("Options:").unwrap());
    assert!(
        pkg_text.lines().count() <= 40,
        "imp pkg --help too long ({}):\n{pkg_text}",
        pkg_text.lines().count()
    );

    // `imp run --help` reveals all demoted global runtime flags, and `imp help` still works.
    let run_help = isolated_style_imp_cmd(tmp.path()).args(["run", "--help"]).output().unwrap();
    assert!(run_help.status.success());
    let run_text = String::from_utf8_lossy(&run_help.stdout);
    assert!(run_text.contains("Runtime Options:"), "missing Runtime Options:\n{run_text}");
    for flag in [
        "--stack",
        "--timeout",
        "--skills",
        "--bashrc",
        "--states",
        "--principal",
        "--scope-id",
        "--scope-token-env",
        "--fork",
        "--output-schema",
        "--ui-port",
        "--state-listen",
        "--context-tokens",
        "--role",
        "--resume",
    ] {
        assert!(run_text.contains(flag), "imp run --help missing `{flag}`:\n{run_text}");
    }
    let help_sub = isolated_style_imp_cmd(tmp.path()).args(["help", "status"]).output().unwrap();
    assert!(help_sub.status.success());

    // Every moved runtime flag remains 100% parseable on `imp run`.
    let parsed = AgentCli::try_parse_from([
        "imp",
        "run",
        "--stack",
        "base",
        "--timeout",
        "30",
        "--skills",
        "/tmp/skills.json",
        "--bashrc",
        "/tmp/rc",
        "--states",
        "aux=/tmp/aux.db",
        "--principal",
        "lead",
        "--scope-id",
        "sc_1",
        "--scope-token-env",
        "IMP_SCOPE_TOK",
        "--output-schema",
        "{}",
        "--ui-port",
        "7711",
        "--state-listen",
        "--context-tokens",
        "64000",
        "--role",
        "worker",
        "--resume",
        "sess-1",
        "-p",
        "hi",
    ])
    .expect("all legacy runtime flags must parse");
    assert_eq!(parsed.context_tokens, Some(64000));
    assert!(parsed.opts.store_listen);
    assert_eq!(parsed.opts.ui_port, Some(7711));
    assert_eq!(parsed.opts.scope_id.as_deref(), Some("sc_1"));
}

#[test] // allow_core_test
fn cli_style_modes_no_color_agent_forced_color_and_ascii_fallback() {
    use serde_json::Value;
    let tmp = tempfile::tempdir().unwrap();

    // (b) NO_COLOR=1 overrides CLICOLOR_FORCE=1 and FORCE_COLOR=1 with zero ANSI/CR.
    for args in [
        &["--help"][..],
        &["status"],
        &["version"],
        &["inspect"],
        &["status", "--check"],
        &["upgrade", "status"],
        &["up", "--init-only", "--dry-run"],
        &["upgrade", "check"],
    ] {
        let out = isolated_style_imp_cmd(tmp.path())
            .env("NO_COLOR", "1")
            .env("CLICOLOR_FORCE", "1")
            .env("FORCE_COLOR", "1")
            .args(args)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stdout.contains("\x1b[") && !stdout.contains('\r'), "NO_COLOR stdout {args:?}: {stdout:?}");
        assert!(!stderr.contains("\x1b[") && !stderr.contains('\r'), "NO_COLOR stderr {args:?}: {stderr:?}");
    }

    // (c) --agent and IMP_AGENT=1 emit compact, ANSI-free, valid JSON and beat CLICOLOR_FORCE=1.
    let scope_db = tmp.path().join("scope.db").to_string_lossy().into_owned();
    for args in [
        vec!["--agent", "status"],
        vec!["--agent", "version"],
        vec!["--agent", "version", "--short"],
        vec!["--agent", "pkg", "list"],
        vec!["--agent", "pkg", "setup", "gemini"],
        vec!["--agent", "inspect"],
        vec!["--agent", "inspect", "graph"],
        vec!["--agent", "status", "--check"],
        vec!["--agent", "upgrade", "status"],
        vec!["--agent", "up", "--init-only", "--dry-run"],
        vec!["--agent", "pair", "--list"],
        vec!["--agent", "--state", &scope_db, "state", "scope", "create", "demo"],
    ] {
        let out = isolated_style_imp_cmd(tmp.path())
            .env("CLICOLOR_FORCE", "1")
            .args(&args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stdout.contains("\x1b[") && !stdout.contains('\r'), "agent stdout {args:?}: {stdout:?}");
        assert!(!stderr.contains("\x1b[") && !stderr.contains('\r'), "agent stderr {args:?}: {stderr:?}");
        assert_eq!(stdout.lines().count(), 1, "expected compact 1-line JSON for {args:?}: {stdout}");
        let parsed: Value = serde_json::from_str(stdout.trim())
            .unwrap_or_else(|e| panic!("invalid JSON for {args:?}: {e}\n{stdout}"));
        assert!(parsed.is_object(), "expected JSON object for {args:?}: {parsed}");
    }
    let secret_list = isolated_style_imp_cmd(tmp.path())
        .env("CLICOLOR_FORCE", "1")
        .args(["--agent", "secret", "list"])
        .output()
        .unwrap();
    assert!(secret_list.status.success(), "{}", String::from_utf8_lossy(&secret_list.stderr));
    let secret_stdout = String::from_utf8_lossy(&secret_list.stdout);
    assert_eq!(secret_stdout.lines().count(), 1, "got: {secret_stdout}");
    assert!(serde_json::from_str::<Value>(secret_stdout.trim()).unwrap().is_array());

    // IMP_AGENT=1 matches --agent and preserves schema parity with pretty `--json`.
    let env_agent = isolated_style_imp_cmd(tmp.path())
        .env("IMP_AGENT", "1")
        .env("CLICOLOR_FORCE", "1")
        .arg("status")
        .output()
        .unwrap();
    assert!(env_agent.status.success());
    let env_stdout = String::from_utf8_lossy(&env_agent.stdout);
    assert_eq!(env_stdout.lines().count(), 1);
    let pretty_json = isolated_style_imp_cmd(tmp.path())
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(pretty_json.status.success());
    let pretty_stdout = String::from_utf8_lossy(&pretty_json.stdout);
    assert!(pretty_stdout.lines().count() > 1, "--json should stay pretty-printed");
    assert_eq!(
        serde_json::from_str::<Value>(env_stdout.trim()).unwrap(),
        serde_json::from_str::<Value>(pretty_stdout.trim()).unwrap()
    );

    // Explicit `--output-format text` overrides `--agent` JSON promotion while staying ANSI-free.
    let agent_text = isolated_style_imp_cmd(tmp.path())
        .env("CLICOLOR_FORCE", "1")
        .args(["--agent", "--output-format", "text", "status"])
        .output()
        .unwrap();
    assert!(agent_text.status.success());
    let agent_text_out = String::from_utf8_lossy(&agent_text.stdout);
    assert!(agent_text_out.starts_with("Config:"), "got: {agent_text_out:?}");
    assert!(!agent_text_out.contains("\x1b["));

    // Structured `imp.error@v1` envelopes for runtime and clap parse errors under `--agent`.
    let rt_err = isolated_style_imp_cmd(tmp.path())
        .env("CLICOLOR_FORCE", "1")
        .args(["--agent", "upgrade", "check"])
        .output()
        .unwrap();
    assert_eq!(rt_err.status.code(), Some(1));
    let rt_stderr = String::from_utf8_lossy(&rt_err.stderr);
    assert!(!rt_stderr.contains("\x1b[") && !rt_stderr.contains('\r'));
    let rt_json: Value = serde_json::from_str(rt_stderr.trim()).expect("runtime error JSON");
    assert_eq!(rt_json["ok"], false);
    assert_eq!(rt_json["schema"], "imp.error@v1");
    assert_eq!(rt_json["code"], "E_CONFIG");
    assert_eq!(rt_json["exit_code"], 1);
    assert!(rt_json["hint"].as_str().is_some_and(|h| !h.is_empty()));

    let parse_err = isolated_style_imp_cmd(tmp.path())
        .env("CLICOLOR_FORCE", "1")
        .args(["--agent", "no-such-subcmd"])
        .output()
        .unwrap();
    assert_eq!(parse_err.status.code(), Some(2));
    let parse_stderr = String::from_utf8_lossy(&parse_err.stderr);
    assert!(!parse_stderr.contains("\x1b[") && !parse_stderr.contains('\r'));
    let parse_json: Value = serde_json::from_str(parse_stderr.trim()).expect("parse error JSON");
    assert_eq!(parse_json["ok"], false);
    assert_eq!(parse_json["schema"], "imp.error@v1");
    assert_eq!(parse_json["code"], "INVALID_INPUT");
    assert_eq!(parse_json["exit_code"], 2);
    assert!(parse_json["hint"].as_str().is_some_and(|h| !h.is_empty()));

    // Missing required arg preserves `<SOURCE>` continuation line and targets `imp install --help`.
    let missing_arg = isolated_style_imp_cmd(tmp.path())
        .args(["--agent", "pkg", "install"])
        .output()
        .unwrap();
    assert_eq!(missing_arg.status.code(), Some(2));
    let ma_json: Value =
        serde_json::from_slice(&missing_arg.stderr).expect("missing-arg error JSON");
    assert!(
        ma_json["message"].as_str().is_some_and(|m| m.contains("<SOURCE>")),
        "expected <SOURCE> in message: {ma_json}"
    );
    assert!(
        ma_json["hint"].as_str().is_some_and(|h| h.contains("install --help")),
        "expected install --help hint: {ma_json}"
    );

    // Invalid enum value preserves `[possible values: ...]` continuation line.
    let bad_fmt = isolated_style_imp_cmd(tmp.path())
        .args(["--agent", "--output-format", "bogus"])
        .output()
        .unwrap();
    assert_eq!(bad_fmt.status.code(), Some(2));
    let bf_json: Value = serde_json::from_slice(&bad_fmt.stderr).expect("bad-fmt error JSON");
    assert!(
        bf_json["message"].as_str().is_some_and(|m| m.contains("[possible values:")),
        "expected possible values in message: {bf_json}"
    );

    // Missing subcommand reports a missing subcommand (not the `about` text) and points to `<sub> --help`.
    // (`upgrade` is intentionally excluded because bare `imp upgrade` is now a direct action.)
    for sub in ["pkg", "secret"] {
        let missing_sub = isolated_style_imp_cmd(tmp.path())
            .args(["--agent", sub])
            .output()
            .unwrap();
        assert_eq!(missing_sub.status.code(), Some(2), "sub={sub}");
        let ms_json: Value =
            serde_json::from_slice(&missing_sub.stderr).expect("missing-sub error JSON");
        assert!(
            ms_json["message"]
                .as_str()
                .is_some_and(|m| m.contains("missing required subcommand") && m.contains(sub)),
            "sub={sub}: {ms_json}"
        );
        assert!(
            ms_json["hint"].as_str().is_some_and(|h| h.contains(&format!("{sub} --help"))),
            "sub={sub}: {ms_json}"
        );
    }

    // (d) Forced color emits styled ANSI + Unicode glyphs cleanly, still 0 `\r` on pipes.
    let color_help = isolated_style_imp_cmd(tmp.path())
        .env("CLICOLOR_FORCE", "1")
        .arg("--help")
        .output()
        .unwrap();
    let ch = String::from_utf8_lossy(&color_help.stdout);
    assert!(ch.contains("\x1b[") && ch.contains('◆') && ch.contains('▸'), "got:\n{ch}");
    assert!(!ch.contains('\r'));

    let color_status = isolated_style_imp_cmd(tmp.path())
        .env("CLICOLOR_FORCE", "1")
        .arg("status")
        .output()
        .unwrap();
    let cs = String::from_utf8_lossy(&color_status.stdout);
    assert!(cs.contains("\x1b[") && cs.contains('╭') && cs.contains('◆') && cs.contains('╰'), "got:\n{cs}");
    assert!(!cs.contains('\r') && !String::from_utf8_lossy(&color_status.stderr).contains('\r'));

    let color_err = isolated_style_imp_cmd(tmp.path())
        .env("CLICOLOR_FORCE", "1")
        .args(["upgrade", "check"])
        .output()
        .unwrap();
    let ce = String::from_utf8_lossy(&color_err.stderr);
    assert!(ce.contains("\x1b[") && ce.contains('✗') && ce.contains("hint:"), "got:\n{ce}");

    // LC_ALL=C degrades cleanly to pure ASCII with aligned <= 80-col card borders.
    let ascii_status = isolated_style_imp_cmd(tmp.path())
        .env("CLICOLOR_FORCE", "1")
        .env("LC_ALL", "C")
        .env("COLUMNS", "80")
        .arg("status")
        .output()
        .unwrap();
    let as_plain = impromptu::cli::style::strip_ansi(&String::from_utf8_lossy(&ascii_status.stdout));
    assert!(as_plain.is_ascii(), "expected pure ASCII under LC_ALL=C:\n{as_plain}");
    let card_lines: Vec<&str> = as_plain
        .lines()
        .filter(|l| l.starts_with('+') || l.starts_with('|'))
        .collect();
    assert!(card_lines.len() >= 4, "missing ASCII card:\n{as_plain}");
    let w0 = card_lines[0].len();
    assert!(w0 <= 80 && card_lines.iter().all(|l| l.len() == w0), "jagged ASCII card:\n{as_plain}");

    let ascii_help = isolated_style_imp_cmd(tmp.path())
        .env("LC_ALL", "C")
        .arg("--help")
        .output()
        .unwrap();
    let ah = String::from_utf8_lossy(&ascii_help.stdout);
    assert!(ah.is_ascii(), "expected pure ASCII help under LC_ALL=C:\n{ah}");
}

#[test] // allow_core_test
fn cli_token_env_helpers_reject_invalid_unset_empty_and_control_without_echoing() {
    use impromptu::{read_cli_token_from_env, validate_cli_env_var_name};

    assert_eq!(
        validate_cli_env_var_name("--auth-token-env", "  IMP_VALID_TOK_1 ").unwrap(),
        "IMP_VALID_TOK_1"
    );
    for bad in ["sk-secret-raw-999", "123BAD", "TOK=val", "Bearer xyz", "", "   "] {
        let err = validate_cli_env_var_name("--bearer-token-env", bad).unwrap_err();
        assert!(err.contains("--bearer-token-env"), "err={err}");
        if !bad.trim().is_empty() {
            assert!(!err.contains(bad), "raw input leaked in error: {err}");
        }
        let read_err = read_cli_token_from_env("--bearer-token-env", bad).unwrap_err();
        if !bad.trim().is_empty() {
            assert!(!read_err.contains(bad), "raw input leaked in read error: {read_err}");
        }
    }

    let unset_var = "IMP_TEST_CL2_TOK_UNSET_9A7F";
    std::env::remove_var(unset_var);
    let unset_err = read_cli_token_from_env("--auth-token-env", unset_var).unwrap_err();
    assert!(unset_err.contains("is not set"), "err={unset_err}");

    let empty_var = "IMP_TEST_CL2_TOK_EMPTY_9A7F";
    std::env::set_var(empty_var, "   \t  ");
    let empty_err = read_cli_token_from_env("--auth-token-env", empty_var).unwrap_err();
    std::env::remove_var(empty_var);
    assert!(empty_err.contains("is empty"), "err={empty_err}");

    let ctrl_var = "IMP_TEST_CL2_TOK_CTRL_9A7F";
    std::env::set_var(ctrl_var, "tok-a\ntok-b");
    let ctrl_err = read_cli_token_from_env("--auth-token-env", ctrl_var).unwrap_err();
    std::env::remove_var(ctrl_var);
    assert!(ctrl_err.contains("control characters"), "err={ctrl_err}");
    assert!(!ctrl_err.contains("tok-a"), "token leaked: {ctrl_err}");

    let ok_var = "IMP_TEST_CL2_TOK_OK_9A7F";
    std::env::set_var(ok_var, "  tok-clean-123\n");
    let val = read_cli_token_from_env("--auth-token-env", ok_var).unwrap();
    std::env::remove_var(ok_var);
    assert_eq!(val, "tok-clean-123");
}

#[test] // allow_core_test
fn cli_cl3_help_has_zero_store_flags_or_deleted_commands_and_redacts_debug() {
    let mut root = AgentCli::command();
    root.build();
    let mut visible: Vec<&str> = root
        .get_subcommands()
        .filter(|c| !c.is_hide_set() && c.get_name() != "help")
        .map(clap::Command::get_name)
        .collect();
    visible.sort_unstable();
    assert_eq!(
        visible,
        [
            "agent",
            "automation",
            "doctor",
            "down",
            "map",
            "mcp",
            "pair",
            "pkg",
            "secret",
            "state",
            "status",
            "test",
            "ui",
            "up",
            "upgrade",
            "version",
        ]
    );
    let mut hidden: Vec<&str> = root
        .get_subcommands()
        .filter(|c| c.is_hide_set() && c.get_name() != "help")
        .map(clap::Command::get_name)
        .collect();
    hidden.sort_unstable();
    assert_eq!(hidden, ["inspect", "run", "serve"]);

    fn check_help(cmd: &mut clap::Command, path: &str) {
        for (kind, text) in [
            ("short", cmd.render_help().to_string()),
            ("long", cmd.render_long_help().to_string()),
        ] {
            for forbidden in [
                "--store",
                "--default-store",
                "--secondary-store",
                "imp store",
                "imp setup",
                "imp scope",
                "imp emit",
                "imp internal",
                "imp pair create",
                "imp install",
            ] {
                assert!(
                    !text.contains(forbidden),
                    "`{path}` {kind} help leaked `{forbidden}`:\n{text}"
                );
            }
            if !path.starts_with("imp serve") {
                assert!(
                    !text.contains("imp serve"),
                    "`{path}` {kind} help leaked `imp serve`:\n{text}"
                );
            }
        }
        for sub in cmd.get_subcommands_mut() {
            if sub.get_name() == "help" {
                continue;
            }
            let child = format!("{path} {}", sub.get_name());
            check_help(sub, &child);
        }
    }
    check_help(&mut root, "imp");

    // Hidden 1-release `--store` alias still parses for installed v0.0.2569 service units.
    let legacy_up = AgentCli::try_parse_from(["imp", "up", "--supervised", "--store", "/tmp/s.db"])
        .expect("hidden --store alias on up");
    assert_eq!(legacy_up.opts.store.as_deref(), Some(Path::new("/tmp/s.db")));
    let canon_up = AgentCli::try_parse_from(["imp", "up", "--supervised", "--state", "/tmp/s.db"])
        .expect("canonical --state on up");
    assert_eq!(canon_up.opts.store.as_deref(), Some(Path::new("/tmp/s.db")));

    // `EngineCommand::Debug` redacts `bearer_token_env`.
    let raw_secret = "sk-secret-raw-999";
    let serve_cmd = EngineCommand::Serve {
        command: None,
        http: Some("127.0.0.1:0".into()),
        unix: None,
        bearer_token_env: Some(raw_secret.into()),
    };
    let dbg = format!("{serve_cmd:?}");
    assert!(!dbg.contains(raw_secret), "EngineCommand::Debug leaked bearer_token_env: {dbg}");

    // `--json` overrides explicit `--output-format jsonl`.
    assert_eq!(
        parse_cli("agent --output-format jsonl --json status").opts.output_format,
        OutputFormat::Json
    );

    // Non-UTF-8 env var reports invalid UTF-8 without leaking or panicking.
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let bad_utf8_var = "IMP_TEST_CL3_TOK_NONUTF8_9A7F";
        std::env::set_var(bad_utf8_var, std::ffi::OsStr::from_bytes(b"tok-\xff-bad"));
        let err = impromptu::read_cli_token_from_env("--auth-token-env", bad_utf8_var).unwrap_err();
        std::env::remove_var(bad_utf8_var);
        assert!(err.contains("UTF-8"), "expected UTF-8 error, got: {err}");
        assert!(!err.contains("tok-"), "non-UTF-8 token leaked: {err}");
    }
}

#[test] // allow_core_test
fn cli_top_level_services_and_hidden_serve_shim_parity() {
    let cases: &[&[&str]] = &[
        &["state", "--http", "127.0.0.1:7710", "--state", "/tmp/s.db", "--service", "--dry-run"],
        &["state", "--state", "/tmp/s.db", "seed", "--backend", "sqlite", "--dry-run", "--json"],
        &["state", "backup", "--backend", "sqlite", "--source", "/tmp/s.db", "--out-dir", "/tmp/bak", "--json"],
        &["state", "migrate", "--cutover", "--dry-run", "--yes"],
        &["state", "mirror", "--status", "--json"],
        &[
            "state",
            "--principal",
            "human:alice",
            "--scope-id",
            "proj-a",
            "--scope-token-env",
            "IMP_SCOPE_TOK",
            "scope",
            "create",
            "proj-a",
            "--state",
            "/tmp/s.db",
        ],
        &["ui", "--state", "/tmp/s.db", "--port", "7711", "--state-listen", "--principal", "lead", "--service"],
        &["ui", "--listen", "127.0.0.1:7712", "--endpoint", "primary=http://127.0.0.1:7710", "--default-state", "primary"],
        &[
            "agent",
            "--state-url",
            "http://127.0.0.1:7710",
            "--state-token-env",
            "IMP_AGENT_TOK",
            "--name",
            "w1",
            "--role",
            "worker",
            "--principal",
            "agent:w1",
            "--scope-id",
            "proj-a",
            "--scope-token-env",
            "IMP_SCOPE_TOK",
            "--service",
        ],
    ];
    for tail in cases {
        let mut top_argv = vec!["imp"];
        top_argv.extend_from_slice(tail);
        let mut shim_argv = vec!["imp", "serve"];
        shim_argv.extend_from_slice(tail);

        let top = AgentCli::try_parse_from(&top_argv)
            .unwrap_or_else(|e| panic!("top-level parse failed for {top_argv:?}: {e}"));
        let shim = AgentCli::try_parse_from(&shim_argv)
            .unwrap_or_else(|e| panic!("hidden serve shim parse failed for {shim_argv:?}: {e}"));

        let top_cmd = top.command.expect("top cmd");
        let shim_cmd = shim.command.expect("shim cmd");
        assert!(top_cmd.is_service_command() && shim_cmd.is_service_command());
        assert!(!matches!(top_cmd, EngineCommand::Serve { .. }), "{top_argv:?}");
        assert!(matches!(shim_cmd, EngineCommand::Serve { command: Some(_), .. }), "{shim_argv:?}");
        assert!(impromptu::is_headless(&top_cmd, OutputFormat::Text));
        assert!(impromptu::is_headless(&shim_cmd, OutputFormat::Text));
        assert_eq!(top_cmd.as_state_args(), shim_cmd.as_state_args(), "{tail:?}");
        assert_eq!(top_cmd.as_ui_args(), shim_cmd.as_ui_args(), "{tail:?}");
        assert_eq!(top_cmd.as_agent_args(), shim_cmd.as_agent_args(), "{tail:?}");
        assert_eq!(top_cmd, shim_cmd.into_canonical_service(), "{tail:?}");
        assert_eq!(top.opts, shim.opts, "opts mismatch for {tail:?}");
        assert_eq!(top.role, shim.role, "role mismatch for {tail:?}");
    }

    // Confirm runtime scope opts are actually populated (not both None) on top-level `state`/`agent`.
    let scoped_state = AgentCli::try_parse_from([
        "imp", "state", "--principal", "human:alice", "--scope-id", "sc-1",
        "--scope-token-env", "IMP_SCOPE_TOK", "scope", "show", "sc-1",
    ])
    .unwrap();
    assert_eq!(scoped_state.opts.principal.as_deref(), Some("human:alice"));
    assert_eq!(scoped_state.opts.scope_id.as_deref(), Some("sc-1"));
    assert_eq!(scoped_state.opts.scope_token_env.as_deref(), Some("IMP_SCOPE_TOK"));

    let scoped_agent = AgentCli::try_parse_from([
        "imp", "agent", "--state-url", "http://127.0.0.1:7710", "--role", "worker",
        "--principal", "agent:w1", "--scope-id", "sc-1", "--scope-token-env", "IMP_SCOPE_TOK",
    ])
    .unwrap();
    assert_eq!(scoped_agent.opts.principal.as_deref(), Some("agent:w1"));
    assert_eq!(scoped_agent.opts.scope_id.as_deref(), Some("sc-1"));
    assert_eq!(scoped_agent.opts.scope_token_env.as_deref(), Some("IMP_SCOPE_TOK"));
    assert_eq!(scoped_agent.role, None);

    // Execute real binary: top-level `imp state {seed,scope,backup}` and hidden `imp serve` shim.
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state/parity.db");
    let db_s = db.to_str().unwrap();
    let bak_dir = tmp.path().join("backups");
    let bak_s = bak_dir.to_str().unwrap();

    let seed_top = isolated_style_imp_cmd(tmp.path())
        .args(["--state", db_s, "state", "seed", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(seed_top.status.success(), "stderr={}", String::from_utf8_lossy(&seed_top.stderr));
    let seed_shim = isolated_style_imp_cmd(tmp.path())
        .args(["--state", db_s, "serve", "state", "seed", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(seed_shim.status.success(), "stderr={}", String::from_utf8_lossy(&seed_shim.stderr));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&seed_top.stdout).unwrap(),
        serde_json::from_slice::<serde_json::Value>(&seed_shim.stdout).unwrap()
    );

    let sc_create = isolated_style_imp_cmd(tmp.path())
        .args(["--state", db_s, "state", "scope", "create", "demo", "--json"])
        .output()
        .unwrap();
    assert!(sc_create.status.success(), "stderr={}", String::from_utf8_lossy(&sc_create.stderr));
    let sc_show_shim = isolated_style_imp_cmd(tmp.path())
        .args(["--state", db_s, "serve", "state", "scope", "show", "demo", "--json"])
        .output()
        .unwrap();
    assert!(sc_show_shim.status.success(), "stderr={}", String::from_utf8_lossy(&sc_show_shim.stderr));

    let bak = isolated_style_imp_cmd(tmp.path())
        .args(["state", "backup", "--backend", "sqlite", "--source", db_s, "--out-dir", bak_s, "--json"])
        .output()
        .unwrap();
    assert!(bak.status.success(), "stderr={}", String::from_utf8_lossy(&bak.stderr));

    for svc in ["state", "ui", "agent"] {
        let out = isolated_style_imp_cmd(tmp.path()).args(["serve", svc, "--help"]).output().unwrap();
        assert!(out.status.success(), "serve {svc} --help: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test] // allow_core_test
fn cli_version_and_status_commit_metadata_contract() {
    use impromptu::cli::style::strip_ansi;
    use impromptu::cli::version::{is_valid_commit_sha, DEFAULT_REPO_URL};
    use serde_json::Value;

    let tmp = tempfile::tempdir().unwrap();

    // 1. `imp --version` stays exact `imp <version>` (release smoke-test contract).
    let ver_json_out = isolated_style_imp_cmd(tmp.path())
        .args(["version", "--json"])
        .output()
        .unwrap();
    assert!(ver_json_out.status.success(), "{}", String::from_utf8_lossy(&ver_json_out.stderr));
    let ver_json: Value = serde_json::from_slice(&ver_json_out.stdout).expect("version json");
    let semver = ver_json["version"].as_str().expect("version string");
    assert!(!semver.is_empty());
    let flag_ver = isolated_style_imp_cmd(tmp.path()).arg("--version").output().unwrap();
    assert!(flag_ver.status.success());
    assert_eq!(String::from_utf8_lossy(&flag_ver.stdout).trim(), format!("imp {semver}"));

    // 2. `imp version --json` and `--agent` match and expose full structured metadata.
    let ver_agent_out = isolated_style_imp_cmd(tmp.path())
        .env("CLICOLOR_FORCE", "1")
        .args(["--agent", "version"])
        .output()
        .unwrap();
    assert!(ver_agent_out.status.success());
    let ver_agent_str = String::from_utf8_lossy(&ver_agent_out.stdout);
    assert_eq!(ver_agent_str.lines().count(), 1, "agent version must be compact: {ver_agent_str}");
    assert!(!ver_agent_str.contains('\x1b'));
    assert_eq!(serde_json::from_str::<Value>(ver_agent_str.trim()).unwrap(), ver_json);
    assert_eq!(ver_json["package"], "impromptu");
    assert_eq!(ver_json["os"], std::env::consts::OS);
    assert_eq!(ver_json["arch"], std::env::consts::ARCH);
    assert!(ver_json["profile"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(ver_json["dirty"].is_boolean());
    assert!(ver_json["exe_path"].as_str().is_some_and(|s| !s.is_empty()));
    for key in ["commit", "commit_short", "commit_url", "build_time", "target", "rustc"] {
        assert!(ver_json.get(key).is_some(), "missing key `{key}` in {ver_json}");
    }
    let feats = ver_json["features"].as_array().expect("features array");
    assert!(feats.iter().any(|f| f == "ui"), "expected embedded ui feature in {feats:?}");
    assert!(ver_json["builtin_packages"].as_array().is_some_and(|a| !a.is_empty()));

    // 3. `imp version --short`, `--commit`, `--commit-url`, and mutual exclusion.
    let short_out = isolated_style_imp_cmd(tmp.path()).args(["version", "--short"]).output().unwrap();
    assert!(short_out.status.success());
    let short_str = String::from_utf8_lossy(&short_out.stdout);
    assert_eq!(short_str.lines().count(), 1);
    assert!(!short_str.contains('\x1b'));
    let commit_out = isolated_style_imp_cmd(tmp.path()).args(["version", "--commit"]).output().unwrap();
    let url_out = isolated_style_imp_cmd(tmp.path()).args(["version", "--commit-url"]).output().unwrap();
    if let Some(sha) = ver_json["commit"].as_str() {
        assert!(is_valid_commit_sha(sha), "invalid commit sha: {sha}");
        let expected_url = format!("{DEFAULT_REPO_URL}/commit/{sha}");
        assert_eq!(ver_json["commit_url"].as_str(), Some(expected_url.as_str()));
        assert!(commit_out.status.success());
        assert_eq!(String::from_utf8_lossy(&commit_out.stdout).trim(), sha);
        assert!(url_out.status.success());
        assert_eq!(String::from_utf8_lossy(&url_out.stdout).trim(), expected_url);
        assert!(short_str.trim().starts_with(&format!("{semver} (")));
    } else {
        assert!(ver_json["commit_short"].is_null() && ver_json["commit_url"].is_null());
        assert_eq!(short_str.trim(), semver);
        assert!(!commit_out.status.success(), "--commit should fail when unstamped");
        assert!(!url_out.status.success(), "--commit-url should fail when unstamped");
    }
    let conflict = isolated_style_imp_cmd(tmp.path())
        .args(["version", "--short", "--commit"])
        .output()
        .unwrap();
    assert!(!conflict.status.success());

    // 4. `imp version` ASCII card alignment under LC_ALL=C + COLUMNS=80.
    let ver_ascii = isolated_style_imp_cmd(tmp.path())
        .env("CLICOLOR_FORCE", "1")
        .env("LC_ALL", "C")
        .env("COLUMNS", "80")
        .arg("version")
        .output()
        .unwrap();
    assert!(ver_ascii.status.success());
    let ver_ascii_raw = String::from_utf8_lossy(&ver_ascii.stdout);
    assert!(!ver_ascii_raw.contains("\x1b]8;"), "piped output must not emit OSC 8");
    let ver_ascii_plain = strip_ansi(&ver_ascii_raw);
    assert!(ver_ascii_plain.is_ascii(), "expected ASCII:\n{ver_ascii_plain}");
    let vcard: Vec<&str> =
        ver_ascii_plain.lines().filter(|l| l.starts_with('+') || l.starts_with('|')).collect();
    assert!(vcard.len() >= 6 && vcard[0].len() <= 80 && vcard.iter().all(|l| l.len() == vcard[0].len()));

    // 5. Stopped `imp status --json` preserves all existing keys + additive commit fields.
    let st_out = isolated_style_imp_cmd(tmp.path()).args(["status", "--json"]).output().unwrap();
    assert!(st_out.status.success(), "{}", String::from_utf8_lossy(&st_out.stderr));
    let st: Value = serde_json::from_slice(&st_out.stdout).expect("status json");
    for key in [
        "config_path",
        "packages_dir",
        "lockfile_path",
        "installed_count",
        "packages",
        "providers",
        "cli_version",
        "triad",
        "slots",
        "commit",
        "commit_short",
        "commit_url",
        "commit_dirty",
        "cli_commit",
    ] {
        assert!(st.get(key).is_some(), "missing status key `{key}` in {st}");
    }
    assert_eq!(st["commit"], ver_json["commit"]);
    assert_eq!(st["commit_short"], ver_json["commit_short"]);
    assert_eq!(st["commit_url"], ver_json["commit_url"]);
    assert!(st["triad"]["commit"].is_null());

    let st_plain_out = isolated_style_imp_cmd(tmp.path())
        .env("NO_COLOR", "1")
        .env("CLICOLOR_FORCE", "1")
        .arg("status")
        .output()
        .unwrap();
    assert!(st_plain_out.status.success());
    let st_plain = String::from_utf8_lossy(&st_plain_out.stdout);
    assert!(!st_plain.contains('\x1b'), "NO_COLOR leaked escape: {st_plain:?}");
    assert!(st_plain.contains("Commit:    "), "missing Commit line:\n{st_plain}");
    assert!(!st_plain.contains("commit/unknown"), "broken commit URL:\n{st_plain}");

    // 6. Live `imp status` against a mock supervisor reporting a dirty 40-hex commit SHA:
    //    verifies default URL, custom IMP_REPO_URL normalization, invalid IMP_REPO_URL
    //    fail-closed, NO_COLOR plain text, and untruncated 86-char URL in 80-col human output.
    #[cfg(unix)]
    {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::{UnixListener, UnixStream};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let sock_tmp = if tmp.path().join("run/supervise.sock").as_os_str().len() < 88 {
            tempfile::Builder::new().prefix("is").tempdir_in(tmp.path()).unwrap()
        } else {
            tempfile::Builder::new().prefix("imp-st-").tempdir_in("/tmp").unwrap()
        };
        let run_dir = sock_tmp.path().join("run");
        std::fs::create_dir_all(&run_dir).unwrap();
        let sock_path = run_dir.join("supervise.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let srv_sha = "0123456789abcdef0123456789abcdef01234567";
        let status_line = serde_json::json!({
            "ok": true,
            "op": "status",
            "phase": "running",
            "supervisor_pid": 4242,
            "commit": format!("{srv_sha}-dirty"),
            "ready": true,
            "processes": [],
        })
        .to_string();
        let ps_line = serde_json::json!({ "ok": true, "op": "ps", "processes": [] }).to_string();
        let handle = std::thread::spawn(move || {
            for conn in listener.incoming() {
                if stop_bg.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(mut stream) = conn else { break };
                let mut req = String::new();
                let _ = BufReader::new(&mut stream).read_line(&mut req);
                let reply = if req.contains("\"ps\"") { &ps_line } else { &status_line };
                let _ = writeln!(stream, "{reply}");
            }
        });

        let data_dir = sock_tmp.path().to_str().unwrap();
        let live_json_out = isolated_style_imp_cmd(tmp.path())
            .args(["status", "--data-dir", data_dir, "--json"])
            .output()
            .unwrap();
        assert!(live_json_out.status.success(), "{}", String::from_utf8_lossy(&live_json_out.stderr));
        let live: Value = serde_json::from_slice(&live_json_out.stdout).unwrap();
        let expected_url = format!("{DEFAULT_REPO_URL}/commit/{srv_sha}");
        assert_eq!(live["commit"], srv_sha);
        assert_eq!(live["commit_short"], "0123456789ab");
        assert_eq!(live["commit_url"], expected_url);
        assert_eq!(live["commit_dirty"], true);
        assert_eq!(live["triad"]["commit"], srv_sha);

        let custom_out = isolated_style_imp_cmd(tmp.path())
            .env("IMP_REPO_URL", "https://github.com/acme/impromptu-fork.git/")
            .args(["status", "--data-dir", data_dir, "--json"])
            .output()
            .unwrap();
        assert!(custom_out.status.success());
        let custom: Value = serde_json::from_slice(&custom_out.stdout).unwrap();
        assert_eq!(
            custom["commit_url"],
            format!("https://github.com/acme/impromptu-fork/commit/{srv_sha}")
        );

        let bad_repo_out = isolated_style_imp_cmd(tmp.path())
            .env("IMP_REPO_URL", "file:///tmp/local-repo")
            .args(["status", "--data-dir", data_dir, "--json"])
            .output()
            .unwrap();
        assert!(bad_repo_out.status.success());
        let bad_repo: Value = serde_json::from_slice(&bad_repo_out.stdout).unwrap();
        assert_eq!(bad_repo["commit"], srv_sha);
        assert!(bad_repo["commit_url"].is_null());

        let live_plain_out = isolated_style_imp_cmd(tmp.path())
            .env("NO_COLOR", "1")
            .args(["status", "--data-dir", data_dir])
            .output()
            .unwrap();
        assert!(live_plain_out.status.success());
        let live_plain = String::from_utf8_lossy(&live_plain_out.stdout);
        assert!(!live_plain.contains('\x1b'));
        assert!(live_plain.contains("0123456789ab-dirty"), "got:\n{live_plain}");
        assert!(live_plain.contains(&expected_url), "got:\n{live_plain}");

        let live_human_out = isolated_style_imp_cmd(tmp.path())
            .env("CLICOLOR_FORCE", "1")
            .env("LC_ALL", "C")
            .env("COLUMNS", "80")
            .args(["status", "--data-dir", data_dir])
            .output()
            .unwrap();
        assert!(live_human_out.status.success());
        let live_human_raw = String::from_utf8_lossy(&live_human_out.stdout);
        assert!(!live_human_raw.contains("\x1b]8;"));
        let live_human = strip_ansi(&live_human_raw);
        assert!(live_human.is_ascii());
        assert!(live_human.contains("0123456789ab-dirty"), "got:\n{live_human}");
        assert!(live_human.contains(&expected_url), "URL truncated:\n{live_human}");

        stop.store(true, Ordering::Relaxed);
        let _ = UnixStream::connect(&sock_path);
        let _ = handle.join();
    }
}

#[tokio::test]
async fn static_ui_host_loopback_auto_bearer_rejects_forwarded_and_shuts_off_on_s1_to_s2() {
    use std::io::{BufRead, BufReader};
    use std::net::SocketAddr;
    use std::process::{Command, Stdio};

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let stores = tmp.path().join("stores");
    std::fs::create_dir_all(&stores).unwrap();
    let db = stores.join("solo_ui.db");

    let bin = common::find_runfile_any(&["imp"]);
    let mut ui_cmd = Command::new(&bin);
    ui_cmd
        .env("HOME", &home)
        .env("IMP_STATE_DIR", &state)
        .env_remove("IMP_UI_TOKEN")
        .env_remove("IMP_UI_AUTH_TOKEN")
        .env_remove("IMP_STORE_SOCKET")
        .env_remove("IMP_STORE_AUTH_TOKEN")
        .args(["--state", &db.to_string_lossy(), "ui", "--port", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = common::ChildProcessGroup::spawn(ui_cmd, true).unwrap();
    let (_, stdout, _) = child.take_std_pipes();
    let stdout = stdout.unwrap();
    let (url_tx, url_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(rest) = line.strip_prefix("store-ui listening on http://") {
                let _ = url_tx.send(rest.trim().to_string());
                break;
            }
        }
    });
    let bound: SocketAddr = url_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("imp ui did not emit listening URL")
        .parse()
        .unwrap();

    // 1. S = 1 direct unforwarded loopback authenticates via upstream loopback_auto_bearer.
    let direct =
        common::http::raw_http(bound, "GET", "/stores/default/api/auth/status", &[], None).await;
    assert_eq!(direct.status, 200, "S=1 direct loopback: {}", direct.body());
    let direct_json: serde_json::Value =
        serde_json::from_str(direct.body()).expect("parse /api/auth/status");
    assert_eq!(direct_json["principal"], "human:owner", "{direct_json}");

    // 2. Forwarded ingress (X-Forwarded-For, and hop-by-hop Connection smuggling) is rejected 401.
    let xff = common::http::raw_http(
        bound,
        "GET",
        "/stores/default/api/auth/status",
        &[("x-forwarded-for", "203.0.113.9")],
        None,
    )
    .await;
    assert_eq!(xff.status, 401, "x-forwarded-for must be rejected: {}", xff.body());
    let xff_conn = common::http::raw_http(
        bound,
        "GET",
        "/stores/default/api/auth/status",
        &[
            ("x-forwarded-for", "203.0.113.9"),
            ("connection", "x-forwarded-for, via"),
        ],
        None,
    )
    .await;
    assert_eq!(
        xff_conn.status,
        401,
        "x-forwarded-for with Connection hop-by-hop strip must be rejected: {}",
        xff_conn.body()
    );

    // 3. Adding a second active owner mid-process (S = 1 -> 2) shuts off auto-bearer with zero restart.
    impromptu_store::seed_store_owner_path(&db, "human:bob").expect("seed second owner");
    let after_s2 =
        common::http::raw_http(bound, "GET", "/stores/default/api/auth/status", &[], None).await;
    assert_eq!(
        after_s2.status,
        401,
        "S=2 direct loopback must immediately reject auto-bearer: {}",
        after_s2.body()
    );

    child.kill_group();
    let _ = child.wait();
}
