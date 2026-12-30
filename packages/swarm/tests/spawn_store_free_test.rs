//! Behavioral verification of Store-free `Spawn`, `SpawnLimits`, and `process`
//! (`cargo test -p impromptu_swarm --no-default-features` — zero `impromptu_store` import).

use agent_test_common::{reply_calls, reply_text, run_turn, tc, MockModel};
use async_trait::async_trait;
use impromptu_core::{Context, Event, Input, Output, Plugin};
use impromptu_swarm::{
    parse_agent_uri, AgentListArgs, AgentReloadArgs, AgentSendArgs, AgentSpawnArgs, AgentStartArgs,
    AgentStopArgs, ChildSpec, EscalationAction, RemoteHandle, RemoteTransport, Spawn, SpawnConfig,
    SpawnFileConfig, SpawnLimits, SpawnWorkspace, ENV_PARENT_AGENT_ID, ENV_SPAWN_DEPTH,
    ENV_STORE_ADMIN_TOKEN, ENV_STORE_AUTH_TOKEN, EVENT_AGENT_MESSAGE, EVENT_LOOP_BREAKER_ESCALATE,
    EVENT_SPAWN_BEFORE, EVENT_SPAWN_EXITED, EVENT_SPAWN_STARTED, EVENT_TRACE_ESCALATION,
    EVENT_TRACE_SPAWN_CIRCUIT_OPEN, EVENT_TURN_ERROR, INPROC_SCHEME, PROC_SCHEME,
    SPAWN_LIMITS_NAME, SPAWN_NAME, STATE_SPAWN_COUNTS,
};
use impromptu_turn::Turn;
use impromptu_turn::{ContextTurnExt, FuncToolExt, ToolCall};
use impromptu_workspace::{
    resolve_input_cwd, MergeStrategy, Workspace, WorkspaceConfig, WorkspaceGcReq, WorkspaceListReq,
    WorkspaceMergeReq,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn write_exec_script(path: &Path, body: &str) {
    std::fs::write(path, body.as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

struct FakeRemote {
    spawned: Mutex<Vec<String>>,
    sent: Mutex<Vec<(String, String, Value)>>,
    stopped: Mutex<Vec<String>>,
}

#[async_trait]
impl RemoteTransport for FakeRemote {
    fn schemes(&self) -> &[&str] {
        &["remote"]
    }

    async fn spawn(&self, _parent: &str, spec: &ChildSpec) -> Result<RemoteHandle, String> {
        self.spawned.lock().unwrap().push(spec.principal.clone());
        let endpoint = if spec.target.is_empty() {
            format!("remote://{}", spec.principal)
        } else {
            spec.target.clone()
        };
        Ok(RemoteHandle { endpoint, metadata: json!({"transport": "fake"}) })
    }

    async fn send(
        &self,
        _child_id: &str,
        handle: &RemoteHandle,
        event: Event,
    ) -> Result<(), String> {
        self.sent.lock().unwrap().push((handle.endpoint.clone(), event.kind, event.payload));
        Ok(())
    }

    async fn stop(
        &self,
        _child_id: &str,
        handle: &RemoteHandle,
        _grace: Duration,
    ) -> Result<(), String> {
        self.stopped.lock().unwrap().push(handle.endpoint.clone());
        Ok(())
    }
}

async fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if pred() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    false
}

#[test]
fn parse_agent_uri_and_strict_config_validation() {
    assert_eq!(parse_agent_uri("agent://worker1").unwrap(), "worker1");
    assert_eq!(parse_agent_uri("worker_2").unwrap(), "worker_2");
    assert!(parse_agent_uri("agent://").is_err());
    assert!(parse_agent_uri("human://alice").is_err());
    assert!(parse_agent_uri("agent://../escape").is_err());

    let ok_limits = SpawnLimits::from_config_value(&json!({
        "max_children": 4,
        "max_depth": 3,
        "initial_backoff_ms": 100
    }))
    .unwrap();
    assert_eq!(ok_limits.max_children, 4);
    assert_eq!(ok_limits.max_depth, 3);
    assert!(
        SpawnLimits::from_config_value(&json!({"unknown_key": 1})).is_err(),
        "SpawnLimits must reject unknown config keys"
    );
    assert!(
        SpawnFileConfig::from_config_value(&json!({"bogus": true})).is_err(),
        "SpawnFileConfig must reject unknown config keys"
    );
}

#[tokio::test]
async fn store_free_subagent_fork_and_agent_scheme_roundtrip() {
    let model = Arc::new(MockModel::scripted(vec![
        reply_text("direct-reply"),
        reply_calls(vec![
            tc(
                "sp",
                "agent_spawn",
                json!({"principal": "sub1", "mode": "subagent", "keep_alive": true}),
            ),
            tc("sd", "agent_send", json!({"principal": "sub1", "text": "ping-sub"})),
            tc("ls", "agent_list", json!({})),
            tc("st", "agent_stop", json!({"principal": "sub1", "delete": true})),
        ]),
        reply_text("all-good"),
        reply_text("sub1-reply"),
    ]));

    let mut ctx = Context::with_model(model);
    Turn::default().register(&mut ctx);
    let child_seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let cs = Arc::clone(&child_seen);
    ctx.on("child.capture", ["turn.done"], move |inp: Input, _| {
        let cs = Arc::clone(&cs);
        async move {
            if let Some(t) = inp.event.payload["reply"].as_str() {
                cs.lock().unwrap().push(t.to_string());
            }
            Ok(Output::default())
        }
    });

    let limits = SpawnLimits::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "root".into(),
        default_scheme: INPROC_SCHEME.into(),
        ..SpawnConfig::default()
    });
    assert_eq!(limits.name(), SPAWN_LIMITS_NAME);
    assert_eq!(spawn.name(), SPAWN_NAME);
    let handle = spawn.handle();
    limits.register(&mut ctx).unwrap();
    spawn.register(&mut ctx).unwrap();

    // Direct `agent://` emit on a live subagent also routes cleanly without any Store.
    handle.sync_context(&ctx);
    handle
        .tool_spawn(AgentSpawnArgs {
            principal: Some("direct".into()),
            target: None,
            keep_alive: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    ctx.emit(
        Event::new(EVENT_AGENT_MESSAGE, json!({"text": "via-uri"})),
        Some(&["agent://direct"]),
    )
    .await
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(2), || {
            child_seen.lock().unwrap().iter().any(|s| s == "direct-reply")
        })
        .await,
        "expected agent://direct delivery without Store"
    );
    handle
        .tool_stop(AgentStopArgs { principal: "direct".into(), delete: Some(true), reason: None })
        .await
        .unwrap();

    let state = run_turn(ctx, "drive tools").await.unwrap();
    assert!(state.messages.iter().any(|m| m.content == "all-good"));
    assert_eq!(handle.active_count(), 0);
    let _ = AgentListArgs::default();
    let _ = AgentSendArgs { principal: "x".into(), text: "y".into(), kind: None, data: None };
}

#[tokio::test]
async fn store_free_process_explicit_workspace_and_token_scrubbing() {
    let dir = tempfile::tempdir().unwrap();
    let base_dir = dir.path().join("base");
    std::fs::create_dir_all(&base_dir).unwrap();
    std::fs::write(base_dir.join("seed.txt"), "base-seed\n").unwrap();
    let out_file = dir.path().join("child.out");
    let script = dir.path().join("child.sh");
    write_exec_script(
        &script,
        &format!(
            "#!/usr/bin/env sh\nset -eu\nprintf 'pwd=%s\\nparent=%s\\ndepth=%s\\nadmin=%s\\nauth=%s\\nargs=%s\\n' \
             \"$(pwd)\" \"${{{p}:-}}\" \"${{{d}:-}}\" \
             \"${{{adm}:-}}\" \"${{{auth}:-}}\" \"$*\" > \"{out}\"\nprintf 'child-dirty' > scratch.txt\n",
            p = ENV_PARENT_AGENT_ID,
            d = ENV_SPAWN_DEPTH,
            adm = ENV_STORE_ADMIN_TOKEN,
            auth = ENV_STORE_AUTH_TOKEN,
            out = out_file.display(),
        ),
    );

    let ws_plugin = Workspace::new(WorkspaceConfig {
        root_dir: dir.path().join("ws_root"),
        ..WorkspaceConfig::default()
    });
    let mut default_env = BTreeMap::new();
    default_env.insert(ENV_STORE_ADMIN_TOKEN.into(), "admin-secret-must-never-leak".into());
    default_env.insert(ENV_STORE_AUTH_TOKEN.into(), "parent-token-must-scrub".into());

    let mut ctx = Context::default();
    let limits = SpawnLimits::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead0".into(),
        depth: 1,
        default_scheme: PROC_SCHEME.into(),
        allow_custom_cmd: true,
        imp_binary: script,
        cwd: base_dir.clone(),
        state_dir: Some(dir.path().join("state")),
        default_env,
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    ws_plugin.register(&mut ctx).unwrap();
    limits.register(&mut ctx).unwrap();
    spawn.register(&mut ctx).unwrap();
    handle.sync_context(&ctx);

    let spawned = handle
        .tool_spawn(AgentSpawnArgs {
            principal: Some("iso1".into()),
            target: Some("proc://iso1".into()),
            workspace: Some(SpawnWorkspace {
                backend: Some("tempdir".into()),
                name: Some("iso1-ws".into()),
                fork: true,
                ..Default::default()
            }),
            keep_alive: Some(false),
            prompt: Some("work".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(spawned["workspace_id"], "iso1-ws");
    assert_eq!(spawned["workspace_uri"], "workspace://tempdir/iso1-ws");
    assert_eq!(spawned["workspace_backend"], "tempdir");
    let ws_path = std::path::PathBuf::from(spawned["cwd"].as_str().unwrap());

    assert!(
        wait_until(Duration::from_secs(3), || handle.active_count() == 0).await,
        "child must exit cleanly"
    );
    // Non-prescriptive: child exit never auto-deletes or auto-merges the workspace.
    assert_eq!(std::fs::read_to_string(ws_path.join("seed.txt")).unwrap(), "base-seed\n");
    assert_eq!(std::fs::read_to_string(ws_path.join("scratch.txt")).unwrap(), "child-dirty");
    assert!(!base_dir.join("scratch.txt").exists(), "parent cwd must remain untouched");

    let canonical_ws = std::fs::canonicalize(&ws_path).unwrap();
    let report = std::fs::read_to_string(&out_file).unwrap();
    assert!(
        report.contains(&format!("pwd={}\n", ws_path.display()))
            || report.contains(&format!("pwd={}\n", canonical_ws.display())),
        "{report}"
    );
    assert!(report.contains("parent=lead0\n"), "{report}");
    assert!(report.contains("depth=2\n"), "{report}");
    assert!(report.contains("admin=\n"), "admin secret leaked to child:\n{report}");
    assert!(report.contains("auth=\n"), "parent auth token leaked without bridge:\n{report}");
    assert!(!report.contains("secret"), "secret leaked in argv or env:\n{report}");
}

#[tokio::test]
async fn store_free_remote_transport_spawn_send_stop() {
    let remote = Arc::new(FakeRemote {
        spawned: Mutex::new(Vec::new()),
        sent: Mutex::new(Vec::new()),
        stopped: Mutex::new(Vec::new()),
    });
    let mut ctx = Context::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "root".into(),
        default_scheme: "remote".into(),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    spawn.register(&mut ctx).unwrap();
    handle.sync_context(&ctx);

    let res = handle
        .tool_spawn(AgentSpawnArgs {
            principal: Some("cap1".into()),
            target: Some("remote://capsule-1".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(res["endpoint"], "remote://capsule-1");
    assert_eq!(handle.list(Some("remote"), false).len(), 1);

    ctx.emit(Event::new("task.assign", json!({"id": "t-1"})), Some(&["agent://cap1"]))
        .await
        .unwrap();
    assert_eq!(remote.sent.lock().unwrap().len(), 1);
    assert_eq!(remote.sent.lock().unwrap()[0].0, "remote://capsule-1");
    assert_eq!(remote.sent.lock().unwrap()[0].1, "task.assign");

    handle
        .tool_stop(AgentStopArgs {
            principal: "cap1".into(),
            delete: Some(true),
            reason: Some("done".into()),
        })
        .await
        .unwrap();
    assert_eq!(*remote.stopped.lock().unwrap(), vec!["remote://capsule-1"]);
    assert_eq!(handle.active_count(), 0);
}

#[tokio::test]
async fn spawn_limits_enforces_children_depth_backoff_and_circuit_breaker() {
    let limits = SpawnLimits {
        max_children: 1,
        max_depth: 3,
        initial_backoff_ms: 200,
        max_backoff_ms: 1_000,
        max_rapid_crashes: 2,
        stable_uptime_secs: 30,
    };
    assert_eq!(limits.backoff_ms_for(1), 200);
    assert_eq!(limits.backoff_ms_for(2), 400);
    assert_eq!(limits.backoff_ms_for(5), 1_000);

    let mut ctx = Context::default();
    let trace_open = Arc::new(Mutex::new(Vec::<Value>::new()));
    let to_c = Arc::clone(&trace_open);
    ctx.on("cap_circuit", [EVENT_TRACE_SPAWN_CIRCUIT_OPEN], move |inp: Input, _| {
        to_c.lock().unwrap().push(inp.event.payload);
        async { Ok(Output::default()) }
    });
    limits.register(&mut ctx).unwrap();

    // Build simple in-memory state runner over the registered SpawnLimits Func.
    let state: Arc<Mutex<BTreeMap<String, Value>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let sf: impromptu_core::StateFn = {
        let st = Arc::clone(&state);
        Arc::new(move |k: String| {
            let v = st.lock().unwrap().get(&k).cloned();
            Box::pin(async move { Ok(v) })
        })
    };
    let lf = ctx.funcs.iter().find(|f| f.name == SPAWN_LIMITS_NAME).unwrap().clone();
    let fire = |ev: Event| {
        let (lf, sf, st) = (lf.clone(), sf.clone(), Arc::clone(&state));
        async move {
            let inp = Input {
                event: ev,
                seq: 1,
                name: SPAWN_LIMITS_NAME.into(),
                cancel: impromptu_core::CancellationToken::new(),
                ctx: None,
            };
            let out = lf.invoke(inp, Some(sf)).await?;
            let mut g = st.lock().unwrap();
            for (k, v) in &out.state_patch {
                match v {
                    Some(val) => {
                        g.insert(k.clone(), val.clone());
                    }
                    None => {
                        g.remove(k);
                    }
                }
            }
            drop(g);
            Ok::<Output, String>(out)
        }
    };

    // 1. Depth veto (child_depth == max_depth == 3 rejected).
    let derr = fire(Event::new(
        EVENT_SPAWN_BEFORE,
        json!({"child_id": "deep", "parent_depth": 2, "child_depth": 3, "now_ms": 1_000}),
    ))
    .await
    .unwrap_err();
    assert!(derr.contains("max spawn depth"), "{derr}");

    // 2. First child starts; second child vetoed by max_children=1; is_reload allowed.
    fire(Event::new(
        EVENT_SPAWN_BEFORE,
        json!({"child_id": "c1", "parent_depth": 0, "child_depth": 1, "now_ms": 1_000}),
    ))
    .await
    .unwrap();
    fire(Event::new(EVENT_SPAWN_STARTED, json!({"child_id": "c1", "now_ms": 1_000})))
        .await
        .unwrap();
    assert!(fire(Event::new(
        EVENT_SPAWN_BEFORE,
        json!({"child_id": "c2", "parent_depth": 0, "child_depth": 1, "now_ms": 1_010}),
    ))
    .await
    .unwrap_err()
    .contains("max child"));
    fire(Event::new(
        EVENT_SPAWN_BEFORE,
        json!({"child_id": "c1", "parent_depth": 0, "child_depth": 1, "is_reload": true, "now_ms": 1_010}),
    ))
    .await
    .unwrap();

    // 3. Rapid crash #1 sets 200ms backoff; retry at +50ms vetoed; retry at +250ms succeeds.
    fire(Event::new(
        EVENT_SPAWN_EXITED,
        json!({"child_id": "c1", "clean": false, "stopped_by_parent": false, "uptime_ms": 10, "now_ms": 1_100}),
    ))
    .await
    .unwrap();
    assert!(state.lock().unwrap().contains_key(STATE_SPAWN_COUNTS));
    assert!(fire(Event::new(
        EVENT_SPAWN_BEFORE,
        json!({"child_id": "c1", "parent_depth": 0, "child_depth": 1, "now_ms": 1_150}),
    ))
    .await
    .unwrap_err()
    .contains("backoff"));
    fire(Event::new(
        EVENT_SPAWN_BEFORE,
        json!({"child_id": "c1", "parent_depth": 0, "child_depth": 1, "now_ms": 1_350}),
    ))
    .await
    .unwrap();
    fire(Event::new(EVENT_SPAWN_STARTED, json!({"child_id": "c1", "now_ms": 1_350})))
        .await
        .unwrap();

    // 4. Rapid crash #2 opens circuit breaker and emits `trace.spawn_circuit_open`;
    //    even after backoff, spawn is vetoed until `reset_circuit: true`.
    let out2 = fire(Event::new(
        EVENT_SPAWN_EXITED,
        json!({"child_id": "c1", "clean": false, "stopped_by_parent": false, "uptime_ms": 5, "now_ms": 1_360}),
    ))
    .await
    .unwrap();
    assert!(
        out2.emit.iter().any(|d| d.kind == EVENT_TRACE_SPAWN_CIRCUIT_OPEN),
        "expected trace.spawn_circuit_open emit, got {:?}",
        out2.emit
    );
    assert!(fire(Event::new(
        EVENT_SPAWN_BEFORE,
        json!({"child_id": "c1", "parent_depth": 0, "child_depth": 1, "now_ms": 99_000}),
    ))
    .await
    .unwrap_err()
    .contains("circuit"));
    fire(Event::new(
        EVENT_SPAWN_BEFORE,
        json!({"child_id": "c1", "parent_depth": 0, "child_depth": 1, "reset_circuit": true, "now_ms": 99_000}),
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn loop_breaker_escalate_and_turn_error_emit_trace_escalation() {
    let mut ctx = Context::default();
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen_c = Arc::clone(&seen);
    ctx.on("cap_esc", [EVENT_TRACE_ESCALATION], move |inp: Input, _| {
        seen_c.lock().unwrap().push(inp.event.payload);
        async { Ok(Output::default()) }
    });
    Spawn::new(SpawnConfig {
        self_principal: "worker7".into(),
        escalation: EscalationAction::NotifyParent,
        ..SpawnConfig::default()
    })
    .register(&mut ctx)
    .unwrap();

    ctx.source(|sink, _| async move {
        sink.push(Event::new(
            EVENT_LOOP_BREAKER_ESCALATE,
            json!({"reason": "stuck repeating tool", "iterations": 6}),
        ));
        sink.push(Event::new(EVENT_TURN_ERROR, json!({"error": "rate limit exhausted"})));
        tokio::time::sleep(Duration::from_millis(40)).await;
        sink.push(Event::new("shutdown", json!({})));
    });
    tokio::time::timeout(Duration::from_secs(3), ctx.run()).await.unwrap().unwrap();

    let got = seen.lock().unwrap().clone();
    assert!(
        got.len() >= 2,
        "expected escalation traces for loop_breaker.escalate and turn.error, got {got:?}"
    );
}

fn has_git_binary() -> bool {
    if std::process::Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success())
    {
        return true;
    }
    let require = std::env::var("IMP_REQUIRE_GIT").ok().as_deref() == Some("1")
        || std::env::var_os("CARGO").is_some();
    assert!(!require, "`git` binary is required in PATH for GitWorktree tests");
    false
}

fn init_test_source(repo: &Path, use_git: bool) {
    std::fs::create_dir_all(repo).unwrap();
    if !use_git {
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        return;
    }
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test"],
        &["config", "commit.gpgsign", "false"],
    ] {
        let out = std::process::Command::new("git").args(args).current_dir(repo).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    for args in [&["add", "README.md"][..], &["commit", "-m", "initial"]] {
        let out = std::process::Command::new("git").args(args).current_dir(repo).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

fn find_workspace_oop_bin() -> std::path::PathBuf {
    if let Ok(rel) = std::env::var("IMP_WORKSPACE_BIN_REL") {
        let p = std::path::PathBuf::from(&rel);
        if p.is_file() {
            return std::fs::canonicalize(p).unwrap();
        }
        if let (Ok(srcdir), Ok(ws)) =
            (std::env::var("TEST_SRCDIR"), std::env::var("TEST_WORKSPACE"))
        {
            let runfile = std::path::PathBuf::from(srcdir).join(ws).join(&rel);
            if runfile.is_file() {
                return runfile;
            }
        }
    }
    if let Some(bin) = impromptu_workspace::find_workspace_bin() {
        return bin;
    }
    if let Ok(exe) = std::env::current_exe() {
        for target_dir in exe.ancestors().skip(1).take(6) {
            let cand = target_dir.join("impromptu-workspace");
            if cand.is_file() {
                return cand;
            }
        }
    }
    panic!("impromptu-workspace binary not found");
}

#[tokio::test]
async fn t28_spawn_workspace_decoupled_default_explicit_cwd_git_worktree_reload_and_policy() {
    let use_git = has_git_binary();
    let ws_backend = if use_git { "git_worktree" } else { "tempdir" };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_test_source(&repo, use_git);
    let explicit_dir = tmp.path().join("explicit_child_cwd");
    std::fs::create_dir_all(&explicit_dir).unwrap();

    // 1. Fail closed when `workspace` is explicitly requested without `workspace_create` loaded.
    let spawn_no_ws = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        cwd: repo.clone(),
        allow_custom_cmd: true,
        ..SpawnConfig::default()
    });
    let h_no_ws = spawn_no_ws.handle();
    let mut bare_ctx = Context::default();
    spawn_no_ws.register(&mut bare_ctx).unwrap();
    h_no_ws.sync_context(&bare_ctx);
    let err = h_no_ws
        .tool_spawn(AgentSpawnArgs {
            principal: Some("need_ws".into()),
            target: Some("proc://need_ws".into()),
            workspace: Some(SpawnWorkspace {
                backend: Some(ws_backend.into()),
                ..Default::default()
            }),
            cmd: Some(vec!["/bin/sh".into(), "-c".into(), "true".into()]),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(
        err.contains(&format!("workspace backend '{ws_backend}' unavailable"))
            && err.contains("workspace_create"),
        "unexpected missing-backend error: {err}"
    );
    let auto_err = h_no_ws
        .tool_spawn(AgentSpawnArgs {
            principal: Some("need_auto_ws".into()),
            target: Some("proc://need_auto_ws".into()),
            workspace: Some(SpawnWorkspace::default()),
            cmd: Some(vec!["/bin/sh".into(), "-c".into(), "true".into()]),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(auto_err.contains("workspace_create"), "unexpected error: {auto_err}");

    // 2. Register real `Workspace` (`GitWorktree` + `TempDir`) with zero cross-plugin imports.
    let ws = Workspace::new(WorkspaceConfig {
        root_dir: tmp.path().join("workspaces"),
        ..WorkspaceConfig::default()
    });
    let mut ctx = Context::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        cwd: repo.clone(),
        allow_custom_cmd: true,
        reload_drain_timeout_secs: 1,
        ..SpawnConfig::default()
    });
    let h = spawn.handle();
    ws.register(&mut ctx).unwrap();
    spawn.register(&mut ctx).unwrap();
    h.sync_context(&ctx);

    // 2a. Default `agent_spawn` (`workspace: None, cwd: None`) inherits parent cwd and creates 0 workspaces.
    let default_pwd = tmp.path().join("default_pwd.txt");
    h.tool_spawn(AgentSpawnArgs {
        principal: Some("inherit_w".into()),
        target: Some("proc://inherit_w".into()),
        cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("pwd > '{}'", default_pwd.display()),
        ]),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(wait_until(Duration::from_secs(3), || h.active_count() == 0).await);
    assert_eq!(
        std::fs::canonicalize(std::fs::read_to_string(&default_pwd).unwrap().trim()).unwrap(),
        std::fs::canonicalize(&repo).unwrap()
    );
    assert!(
        ws.list(WorkspaceListReq::default()).await.unwrap().is_empty(),
        "default spawn must create zero workspaces"
    );

    // 2b. Explicit `cwd` binds directory directly and creates 0 workspaces.
    let explicit_pwd = tmp.path().join("explicit_pwd.txt");
    h.tool_spawn(AgentSpawnArgs {
        principal: Some("explicit_w".into()),
        target: Some("proc://explicit_w".into()),
        cwd: Some(explicit_dir.to_string_lossy().into_owned()),
        cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("pwd > '{}'", explicit_pwd.display()),
        ]),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(wait_until(Duration::from_secs(3), || h.active_count() == 0).await);
    assert_eq!(
        std::fs::canonicalize(std::fs::read_to_string(&explicit_pwd).unwrap().trim()).unwrap(),
        std::fs::canonicalize(&explicit_dir).unwrap()
    );
    assert!(ws.list(WorkspaceListReq::default()).await.unwrap().is_empty());

    // 2c. Passing both `cwd` and `workspace` fails closed without provisioning.
    let both_err = h
        .tool_spawn(AgentSpawnArgs {
            principal: Some("both_w".into()),
            target: Some("proc://both_w".into()),
            cwd: Some(explicit_dir.to_string_lossy().into_owned()),
            workspace: Some(SpawnWorkspace {
                backend: Some(ws_backend.into()),
                name: Some("must-not-exist".into()),
                ..Default::default()
            }),
            cmd: Some(vec!["/bin/sh".into(), "-c".into(), "true".into()]),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(both_err.contains("cannot specify both 'cwd' and 'workspace'"), "{both_err}");
    assert!(ws.list(WorkspaceListReq::default()).await.unwrap().is_empty());

    // 2d. Explicit `workspace` provisions a real git worktree, preserves it across `reload()`,
    //     `stop()`, and `start()`, and never auto-merges or auto-deletes until explicit calls.
    let wt_log = tmp.path().join("wt_pwd.log");
    // Keep the readiness marker outside the git worktree and commit only once so `reload()`
    // re-running `child_cmd` cannot race `tool_stop()` and leave untracked files or index locks.
    let wt_ready = tmp.path().join("wt.ready");
    let child_cmd = if use_git {
        format!(
            "pwd >> '{}' && if [ ! -f feature.txt ]; then \
             printf 'from-child\\n' > feature.txt && \
             git add feature.txt && (git diff --cached --quiet || git commit -m 'child feat'); \
             fi && printf 'ok\\n' > '{}' && sleep 15",
            wt_log.display(),
            wt_ready.display()
        )
    } else {
        format!("pwd >> '{}' && printf 'from-child\\n' > feature.txt && sleep 15", wt_log.display())
    };
    let wt_reply = h
        .tool_spawn(AgentSpawnArgs {
            principal: Some("wt_w".into()),
            target: Some("proc://wt_w".into()),
            workspace: Some(SpawnWorkspace {
                backend: Some(ws_backend.into()),
                name: Some("feat-wt".into()),
                branch: use_git.then(|| "feat/wt".into()),
                fork: !use_git,
                ..Default::default()
            }),
            cmd: Some(vec!["/bin/sh".into(), "-c".into(), child_cmd]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(wt_reply["workspace_id"], "feat-wt");
    assert_eq!(wt_reply["workspace_uri"], format!("workspace://{ws_backend}/feat-wt"));
    assert_eq!(wt_reply["workspace_backend"], ws_backend);
    let wt_path = std::path::PathBuf::from(wt_reply["cwd"].as_str().unwrap());
    let marker = if use_git { wt_ready } else { wt_path.join("feature.txt") };
    assert!(wait_until(Duration::from_secs(3), || marker.is_file()).await);

    let rep = h
        .reload(AgentReloadArgs {
            principals: Some(vec!["wt_w".into()]),
            drain_timeout_secs: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(rep.reloaded, 1, "reload report: {rep:?}");
    assert!(
        wait_until(Duration::from_secs(3), || {
            std::fs::read_to_string(&wt_log).map(|s| s.lines().count() >= 2).unwrap_or(false)
        })
        .await
    );
    h.tool_stop(AgentStopArgs { principal: "wt_w".into(), ..Default::default() }).await.unwrap();
    // Restart from saved spec reuses `wt_path` without provisioning a second workspace.
    h.tool_start(AgentStartArgs {
        principal: "wt_w".into(),
        cmd: Some(vec!["/bin/sh".into(), "-c".into(), format!("pwd >> '{}'", wt_log.display())]),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(wait_until(Duration::from_secs(3), || h.active_count() == 0).await);

    let lines: Vec<std::path::PathBuf> = std::fs::read_to_string(&wt_log)
        .unwrap()
        .lines()
        .map(|l| std::fs::canonicalize(l.trim()).unwrap())
        .collect();
    let canon_wt = std::fs::canonicalize(&wt_path).unwrap();
    assert_eq!(lines, vec![canon_wt.clone(), canon_wt.clone(), canon_wt]);
    let listed = ws.list(WorkspaceListReq::default()).await.unwrap();
    assert_eq!(listed.len(), 1, "reload/stop/start must preserve the single worktree: {listed:?}");
    assert!(!repo.join("feature.txt").exists(), "Spawn must never auto-merge into parent repo");

    // Caller explicitly merges & garbage-collects.
    let merged = ws
        .merge(WorkspaceMergeReq {
            id: "feat-wt".into(),
            into: None,
            strategy: MergeStrategy::FastForward,
            message: None,
        })
        .await
        .unwrap();
    assert!(merged.ok, "explicit merge failed: {merged:?}");
    assert_eq!(std::fs::read_to_string(repo.join("feature.txt")).unwrap(), "from-child\n");
    let gc = ws
        .gc(WorkspaceGcReq { id: Some("feat-wt".into()), force: !use_git, prune_clean: false })
        .await
        .unwrap();
    assert_eq!(gc.removed, vec!["feat-wt"]);

    // 2e. Parent `ToolAuthorizer` denying `workspace_create` blocks `agent_spawn(workspace=...)`.
    struct DenyWorkspaceCreate;
    impl impromptu_turn::ToolAuthorizer for DenyWorkspaceCreate {
        fn filter_tool_names(
            &self,
            _: &impromptu_turn::TurnState,
            _: &std::collections::BTreeMap<String, impromptu_turn::DoorClass>,
        ) -> Option<Vec<String>> {
            None
        }
        fn check_call<'a>(
            &'a self,
            _: &'a impromptu_turn::TurnState,
            call: &'a ToolCall,
            _: impromptu_turn::DoorClass,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>>
        {
            let denied = call.name == "workspace_create";
            Box::pin(async move {
                if denied {
                    Err("tool 'workspace_create' denied by policy".into())
                } else {
                    Ok(())
                }
            })
        }
    }
    let mut denied_ctx = ctx.clone();
    let deny_auth: Arc<dyn impromptu_turn::ToolAuthorizer> = Arc::new(DenyWorkspaceCreate);
    denied_ctx.extensions.insert(deny_auth);
    h.sync_context(&denied_ctx);
    let denied = h
        .tool_spawn(AgentSpawnArgs {
            principal: Some("denied_w".into()),
            target: Some("proc://denied_w".into()),
            workspace: Some(SpawnWorkspace {
                backend: Some("tempdir".into()),
                name: Some("blocked-ws".into()),
                ..Default::default()
            }),
            cmd: Some(vec!["/bin/sh".into(), "-c".into(), "true".into()]),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(denied.contains("workspace_create"), "expected policy denial, got: {denied}");
    assert!(ws.list(WorkspaceListReq::default()).await.unwrap().is_empty());
}

#[tokio::test]
async fn t28_subagents_and_oop_impromptu_workspace_isolate_cwd_without_global_race() {
    use impromptu_core::plugin::{plugin_spec_from_manifest_toml, PluginPolicyConfig};
    use impromptu_core::Func;
    use impromptu_turn::plugin::ExecPlugins;
    use impromptu_turn::ContextToolExt;

    let use_git = has_git_binary();
    let ws_backend = if use_git { "git_worktree" } else { "tempdir" };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_test_source(&repo, use_git);

    // 1. Two concurrent `inproc://` children with explicit `workspace` receive distinct
    //    per-context trusted `cwd`s seen by `resolve_input_cwd` with zero `set_current_dir`.
    let seen_cwds: Arc<Mutex<BTreeMap<String, std::path::PathBuf>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    let seen_c = seen_cwds.clone();
    let model = Arc::new(MockModel::dynamic(|msgs| {
        let already_probed = msgs.iter().any(|m| !m.calls.is_empty());
        if already_probed {
            reply_text("sub done")
        } else {
            reply_calls(vec![tc("p", "probe_cwd", json!({}))])
        }
    }));
    let ws = Workspace::new(WorkspaceConfig {
        root_dir: tmp.path().join("sub_ws"),
        ..WorkspaceConfig::default()
    });
    let mut ctx = Context::default();
    ctx.set_model(model);
    Turn::default().register(&mut ctx);
    ws.register(&mut ctx).unwrap();
    ctx.tool(Func::tool(
        json!({
            "name": "probe_cwd",
            "description": "read per-context cwd",
            "parameters": { "type": "object", "properties": {} },
        }),
        move |inp| {
            let seen = seen_c.clone();
            async move {
                let sid = inp
                    .ctx
                    .as_ref()
                    .and_then(|c| {
                        c.trusted().get("spawn_id").and_then(Value::as_str).map(str::to_string)
                    })
                    .unwrap_or_default();
                let resolved = resolve_input_cwd(None, &inp, None).map_err(|e| e.to_string())?;
                seen.lock().unwrap().insert(sid, resolved.clone());
                Ok(Output::text(resolved.to_string_lossy().into_owned()))
            }
        },
    ));
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "root".into(),
        cwd: repo.clone(),
        default_scheme: INPROC_SCHEME.into(),
        ..SpawnConfig::default()
    });
    let h = spawn.handle();
    spawn.register(&mut ctx).unwrap();
    h.sync_context(&ctx);

    let r1 = h
        .tool_spawn(AgentSpawnArgs {
            principal: Some("sub1".into()),
            target: None,
            workspace: Some(SpawnWorkspace {
                backend: Some(ws_backend.into()),
                name: Some("sub-wt-1".into()),
                ..Default::default()
            }),
            prompt: Some("go 1".into()),
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    let r2 = h
        .tool_spawn(AgentSpawnArgs {
            principal: Some("sub2".into()),
            target: None,
            workspace: Some(SpawnWorkspace {
                backend: Some(ws_backend.into()),
                name: Some("sub-wt-2".into()),
                ..Default::default()
            }),
            prompt: Some("go 2".into()),
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(wait_until(Duration::from_secs(3), || h.active_count() == 0).await);
    let recorded = seen_cwds.lock().unwrap().clone();
    assert_eq!(recorded.get("sub1").unwrap().to_str(), r1["cwd"].as_str());
    assert_eq!(recorded.get("sub2").unwrap().to_str(), r2["cwd"].as_str());
    assert_ne!(recorded.get("sub1"), recorded.get("sub2"));
    assert_eq!(ws.list(WorkspaceListReq::default()).await.unwrap().len(), 2);

    // 2. End-to-end OOP parity: `Spawn` invokes real `impromptu-workspace` over NDJSON stdio RPC.
    let oop_bin = find_workspace_oop_bin();
    let oop_root = tmp.path().join("oop_ws");
    let cfg_path = tmp.path().join("oop.toml");
    std::fs::write(&cfg_path, format!("[workspace]\nroot_dir = '{}'\n", oop_root.display()))
        .unwrap();
    let policy = PluginPolicyConfig { grant_manifest: true, ..Default::default() };
    let mut spec = plugin_spec_from_manifest_toml(
        "workspace",
        include_str!("../../workspace/plugin.toml"),
        tmp.path().to_path_buf(),
        &policy,
    )
    .unwrap();
    spec.cmd = vec![
        oop_bin.to_string_lossy().into_owned(),
        "--config".into(),
        cfg_path.to_string_lossy().into_owned(),
    ];
    let mut exec = ExecPlugins::from_specs(vec![spec]);
    exec.prepare().await.expect("handshake impromptu-workspace");

    let mut oop_ctx = Context::default();
    let oop_spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        cwd: repo.clone(),
        allow_custom_cmd: true,
        ..SpawnConfig::default()
    });
    let oop_h = oop_spawn.handle();
    exec.register(&mut oop_ctx);
    oop_spawn.register(&mut oop_ctx).unwrap();
    oop_h.sync_context(&oop_ctx);

    let oop_pwd = tmp.path().join("oop_pwd.txt");
    let oop_res = oop_h
        .tool_spawn(AgentSpawnArgs {
            principal: Some("oop_child".into()),
            target: Some("proc://oop_child".into()),
            workspace: Some(SpawnWorkspace {
                backend: Some(ws_backend.into()),
                name: Some("oop-wt".into()),
                ..Default::default()
            }),
            cmd: Some(vec![
                "/bin/sh".into(),
                "-c".into(),
                format!("pwd > '{}'", oop_pwd.display()),
            ]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(wait_until(Duration::from_secs(3), || oop_h.active_count() == 0).await);
    assert_eq!(oop_res["workspace_uri"], format!("workspace://{ws_backend}/oop-wt"));
    let oop_wt_path = std::path::PathBuf::from(oop_res["cwd"].as_str().unwrap());
    assert!(oop_wt_path.is_dir(), "OOP worktree must persist after child exit");
    assert_eq!(
        std::fs::canonicalize(std::fs::read_to_string(&oop_pwd).unwrap().trim()).unwrap(),
        std::fs::canonicalize(&oop_wt_path).unwrap()
    );
    drop(oop_ctx);
}

#[tokio::test]
async fn uri_inferred_topology_boundary_validation_and_multi_scheme_routing() {
    use impromptu_swarm::{
        parse_target_uri, validate_endpoint_uri, InprocForkMode, InprocLifetime, InprocOptions,
        InprocStateMode, InprocWorkspaceMode, STDIO_SCHEME, UNIX_SCHEME,
    };

    // 1. E1: Strict URI boundary validation rejects empty, relative, bare, flag-prefixed,
    // traversal, fragment, whitespace, and unknown-query URIs without silent fallback.
    for bad in [
        "",
        "   ",
        "relative",
        "worker1",
        "/abs/path.sock",
        "://missing",
        "1bad://host",
        "inproc",
        "inproc://",
        "inproc://--flag",
        "inproc://w1#frag",
        "inproc://w1?unknown_opt=1",
        "inproc://w1?lifetime=forever",
        "proc://",
        "proc://w1?extra=1",
        "stdio://",
        "stdio://rel/bin",
        "unix://",
        "unix://relative/path.sock",
        "unix:///tmp/../escape.sock",
        "unix:///tmp/a.sock?foo=1",
        "agent://",
        "agent://w1#f",
        "http://",
        "https://bad host/hook",
        "ui://",
        "ui://-flag",
        "ui://a/../b",
    ] {
        assert!(
            parse_target_uri(bad).is_err() && validate_endpoint_uri(bad).is_err(),
            "expected invalid URI '{bad}' to be rejected"
        );
    }
    // Case-insensitive RFC 3986 scheme normalization.
    assert_eq!(parse_target_uri("INPROC://w_case").unwrap().scheme(), INPROC_SCHEME);
    assert_eq!(parse_target_uri("PROC://p_case").unwrap().canonical_endpoint(), "proc://p_case");
    assert_eq!(parse_target_uri("UNIX:///tmp/ok.sock").unwrap().scheme(), UNIX_SCHEME);
    assert_eq!(parse_target_uri("HTTPS://hooks.example.com/a").unwrap().scheme(), "https");

    // Declarative `[spawn]` + `[spawn.inproc]` TOML config + strict unknown-key rejection.
    let parsed_cfg = SpawnFileConfig::from_config_value(&json!({
        "default_scheme": "inproc",
        "inproc": {
            "lifetime": "detached",
            "fork_mode": "cold",
            "state_mode": "rpc",
            "workspace": "worktree",
            "strip_role_tools": false
        }
    }))
    .unwrap();
    assert_eq!(parsed_cfg.default_scheme, "inproc");
    assert_eq!(parsed_cfg.inproc.lifetime, InprocLifetime::Detached);
    assert_eq!(parsed_cfg.inproc.fork_mode, InprocForkMode::Cold);
    assert_eq!(parsed_cfg.inproc.state_mode, InprocStateMode::Rpc);
    assert_eq!(parsed_cfg.inproc.workspace, InprocWorkspaceMode::Worktree);
    assert!(!parsed_cfg.inproc.strip_role_tools);
    assert!(SpawnFileConfig::from_config_value(&json!({"default_mode": "process"})).is_err());

    // 2. Multi-scheme dispatch on a single Spawn: `inproc://`, `proc://`, `stdio://`, `unix://`,
    // `https://` (registered EmitRouter handler, zero OS subprocess), and two disjoint
    // `RemoteTransport` schemes (`capsule://` + `ssh://`), plus fail-closed rejection on
    // unregistered schemes (`ftp://`), `agent://` spawn target, `inproc` on non-`inproc://`,
    // conflicting `inproc` query vs struct, and `stdio://` when `allow_custom_cmd = false`.
    struct SchemeRemote {
        scheme: &'static str,
        events: Mutex<Vec<(String, String)>>,
    }
    #[async_trait]
    impl RemoteTransport for SchemeRemote {
        fn schemes(&self) -> &[&str] {
            std::slice::from_ref(&self.scheme)
        }
        async fn spawn(&self, _parent: &str, spec: &ChildSpec) -> Result<RemoteHandle, String> {
            Ok(RemoteHandle { endpoint: spec.target.clone(), metadata: json!({}) })
        }
        async fn send(&self, id: &str, h: &RemoteHandle, ev: Event) -> Result<(), String> {
            self.events.lock().unwrap().push((format!("{id}@{}", h.endpoint), ev.kind));
            Ok(())
        }
        async fn stop(&self, _id: &str, _h: &RemoteHandle, _g: Duration) -> Result<(), String> {
            Ok(())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let https_hits: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let cap_remote = Arc::new(SchemeRemote { scheme: "capsule", events: Mutex::new(Vec::new()) });
    let ssh_remote = Arc::new(SchemeRemote { scheme: "ssh", events: Mutex::new(Vec::new()) });

    // `stdio://` gated off by default (`allow_custom_cmd = false`).
    let locked_spawn = Spawn::new(SpawnConfig {
        self_principal: "root".into(),
        allow_custom_cmd: false,
        ..SpawnConfig::default()
    });
    let mut locked_ctx = Context::with_model(Arc::new(MockModel::static_reply("ok")));
    locked_ctx.install(&locked_spawn).unwrap();
    locked_spawn.handle().sync_context(&locked_ctx);
    assert!(locked_spawn
        .handle()
        .tool_spawn(AgentSpawnArgs {
            target: Some("stdio:///bin/cat".into()),
            ..Default::default()
        })
        .await
        .is_err());

    let mut ctx = Context::with_model(Arc::new(MockModel::static_reply("pong")));
    ctx.install(&Turn::default()).unwrap();
    let hh = Arc::clone(&https_hits);
    ctx.on_emit("https", move |inp, _| {
        let hh = Arc::clone(&hh);
        async move {
            hh.lock().unwrap().push((inp.name, inp.event.payload));
            Ok(Output::default())
        }
    });
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "root".into(),
        allow_custom_cmd: true,
        remotes: vec![cap_remote.clone(), ssh_remote.clone()],
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    ctx.install(&spawn).unwrap();
    handle.sync_context(&ctx);

    // Fail-closed unregistered scheme, `agent://` spawn target, non-inproc `inproc` options,
    // and conflicting query vs struct `inproc` options.
    for bad_args in [
        AgentSpawnArgs {
            target: Some("ftp://unregistered.example/a".into()),
            ..Default::default()
        },
        AgentSpawnArgs { target: Some("agent://w1".into()), ..Default::default() },
        AgentSpawnArgs {
            target: Some("proc://p_bad".into()),
            inproc: Some(InprocOptions::default()),
            ..Default::default()
        },
        AgentSpawnArgs {
            target: Some("https://hooks.example.com/bad".into()),
            inproc: Some(InprocOptions::default()),
            ..Default::default()
        },
        AgentSpawnArgs {
            target: Some("inproc://conflict?fork_mode=cold".into()),
            inproc: Some(InprocOptions { fork_mode: InprocForkMode::Warm, ..Default::default() }),
            ..Default::default()
        },
    ] {
        assert!(handle.tool_spawn(bad_args).await.is_err());
    }
    assert_eq!(handle.active_count(), 0, "rejected spawns must leave 0 active children");

    // External `https://` actor registration: zero local subprocess, routes via `EmitRouter`.
    let ext_https = handle
        .tool_spawn(AgentSpawnArgs {
            principal: Some("ext_hook".into()),
            target: Some("https://hooks.example.com/agents/ext_hook".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(ext_https["scheme"], "https");
    assert!(ext_https["pid"].is_null());
    handle
        .deliver_agent_event("ext_hook", Event::new("agent.message", json!({"text": "wake-https"})))
        .await
        .unwrap();
    assert_eq!(
        https_hits.lock().unwrap().as_slice(),
        &[("https://hooks.example.com/agents/ext_hook".to_string(), json!({"text": "wake-https"}))]
    );

    // External `unix:///path.sock` actor registration: real UnixListener, zero local subprocess.
    let sock_path = dir.path().join("ext.sock");
    let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
    let recv_task = tokio::spawn(async move {
        use tokio::io::AsyncReadExt as _;
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = String::new();
        stream.read_to_string(&mut buf).await.unwrap();
        serde_json::from_str::<Event>(buf.trim()).unwrap()
    });
    let unix_uri = format!("unix://{}", sock_path.display());
    let ext_unix = handle
        .tool_spawn(AgentSpawnArgs {
            principal: Some("ext_sock".into()),
            target: Some(unix_uri.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(ext_unix["scheme"], UNIX_SCHEME);
    assert!(ext_unix["pid"].is_null());
    handle
        .deliver_agent_event("ext_sock", Event::new("agent.message", json!({"text": "wake-unix"})))
        .await
        .unwrap();
    let got_unix = tokio::time::timeout(Duration::from_secs(3), recv_task).await.unwrap().unwrap();
    assert_eq!(got_unix.payload["text"], "wake-unix");

    // Supervised `stdio://` subprocess receives newline-delimited JSON event over stdin.
    let stdio_out = dir.path().join("stdio.jsonl");
    let stdio_script = dir.path().join("stdio_echo.sh");
    write_exec_script(
        &stdio_script,
        &format!("#!/usr/bin/env sh\nhead -n 1 > \"{}\"\n", stdio_out.display()),
    );
    let stdio_uri = format!("stdio://{}", stdio_script.display());
    let stdio_res = handle
        .tool_spawn(AgentSpawnArgs {
            principal: Some("stdio_w".into()),
            target: Some(stdio_uri),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(stdio_res["scheme"], STDIO_SCHEME);
    handle
        .deliver_agent_event("stdio_w", Event::new("agent.message", json!({"text": "over-stdio"})))
        .await
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(3), || {
            std::fs::read_to_string(&stdio_out).ok().is_some_and(|s| s.contains("over-stdio"))
        })
        .await
    );

    // Two distinct `RemoteTransport` schemes dispatch strictly by URI scheme without collision.
    handle
        .tool_spawn(AgentSpawnArgs {
            principal: Some("cap_a".into()),
            target: Some("capsule://cpl-42".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    handle
        .tool_spawn(AgentSpawnArgs {
            principal: Some("ssh_b".into()),
            target: Some("ssh://devbox-7".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    ctx.emit(Event::new("ping.cap", json!({})), Some(&["capsule://cpl-42"])).await.unwrap();
    ctx.emit(Event::new("ping.ssh", json!({})), Some(&["ssh://devbox-7"])).await.unwrap();
    assert_eq!(
        cap_remote.events.lock().unwrap().as_slice(),
        &[("cap_a@capsule://cpl-42".into(), "ping.cap".into())]
    );
    assert_eq!(
        ssh_remote.events.lock().unwrap().as_slice(),
        &[("ssh_b@ssh://devbox-7".into(), "ping.ssh".into())]
    );

    handle.shutdown_all().await;
}

#[tokio::test]
async fn inproc_lifetimes_warm_vs_cold_fork_mid_turn_trim_workspace_and_role_stripping() {
    use impromptu_core::{state_get, CancellationToken, EventQueue, Func};
    use impromptu_swarm::{
        InprocForkMode, InprocLifetime, InprocOptions, InprocStateMode, InprocWorkspaceMode,
    };
    use impromptu_turn::{
        ContextToolExt, Message, Model, ModelReply, StatePatch, StreamChunk, ToolCall,
    };
    use impromptu_workspace::{Workspace, WorkspaceConfig};

    // 1. E2: `parent_scoped` (default) vs `detached` lifetime on parent `CancellationToken` cancel,
    // plus `Warm` (default, CoW-inheriting completed history + fork-point `fs.read_set` while
    // trimming any dangling mid-turn `ToolCall`) vs `Cold` (clean history + clean `fs.read_set`,
    // preserving `tainted = true`).
    type SeenCall = (String, Vec<Message>, Vec<String>);
    type ChildProbe = (Option<Value>, bool, Option<String>);
    struct InspectModel {
        seen: Arc<Mutex<Vec<SeenCall>>>,
    }
    #[async_trait]
    impl Model for InspectModel {
        async fn complete(
            &self,
            msgs: &[Message],
            tools: &[Value],
            _stream: &mut (dyn FnMut(StreamChunk) + Send),
        ) -> Result<ModelReply, String> {
            let last_txt = msgs.last().map(|m| m.content.clone()).unwrap_or_default();
            let tool_names: Vec<String> = tools
                .iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
                .collect();
            self.seen.lock().unwrap().push((last_txt.clone(), msgs.to_vec(), tool_names));
            if let Some(last) = msgs.last() {
                if !last.results.is_empty() {
                    let summary: Vec<(String, bool, String)> = last
                        .results
                        .iter()
                        .map(|r| match &r.output {
                            Ok(v) => (r.id.clone(), true, v.clone()),
                            Err(e) => (r.id.clone(), false, e.clone()),
                        })
                        .collect();
                    return Ok(ModelReply {
                        text: format!("results:{}", serde_json::to_string(&summary).unwrap()),
                        ..Default::default()
                    });
                }
            }
            if last_txt.starts_with("probe restricted tools") {
                return Ok(ModelReply {
                    calls: vec![
                        ToolCall {
                            id: "call-read".into(),
                            name: "read_file".into(),
                            args: json!({}),
                            signature: None,
                        },
                        ToolCall {
                            id: "call-edit".into(),
                            name: "edit_file".into(),
                            args: json!({}),
                            signature: None,
                        },
                        ToolCall {
                            id: "call-shell".into(),
                            name: "run_shell_command".into(),
                            args: json!({}),
                            signature: None,
                        },
                        ToolCall {
                            id: "call-spawn".into(),
                            name: "agent_spawn".into(),
                            args: json!({ "target": "inproc://nested" }),
                            signature: None,
                        },
                    ],
                    ..Default::default()
                });
            }
            Ok(ModelReply { text: format!("ack:{last_txt}"), ..Default::default() })
        }
    }

    let seen = Arc::new(Mutex::new(Vec::new()));
    let parent_shutdown = CancellationToken::new();
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[roles.reviewer.tool_policy]
deny = ["edit_file", "run_shell_command"]
"#,
    )
    .unwrap();

    // Initialize a real git repo for `workspace = worktree` and `workspace = clone`.
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("hello.txt"), "base\n").unwrap();
    let git_ok = has_git_binary();
    if git_ok {
        for args in [
            &["init"][..],
            &["config", "user.email", "t@example.com"],
            &["config", "user.name", "Tester"],
            &["config", "commit.gpgsign", "false"],
            &["add", "hello.txt"],
            &["commit", "-m", "init"],
        ] {
            let st =
                std::process::Command::new("git").args(args).current_dir(&repo).output().unwrap();
            assert!(st.status.success(), "git {args:?} failed");
        }
    }

    let mut parent_ctx = Context::with_model(Arc::new(InspectModel { seen: Arc::clone(&seen) }));
    parent_ctx.enable_memory_state();
    parent_ctx.install(&Turn::default()).unwrap();
    parent_ctx
        .install(&Workspace::new(WorkspaceConfig {
            root_dir: dir.path().join("ws_store"),
            ..WorkspaceConfig::default()
        }))
        .unwrap();
    // Register read + write + shell tools and a state/workspace probe hook.
    let state_probes: Arc<Mutex<BTreeMap<String, ChildProbe>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    let sp = Arc::clone(&state_probes);
    parent_ctx.on("probe.child", ["turn.start"], move |inp, state| {
        let sp = Arc::clone(&sp);
        async move {
            let Some(ref c) = inp.ctx else {
                return Ok(Output::default());
            };
            let id =
                c.trusted().get("spawn_id").and_then(Value::as_str).unwrap_or("parent").to_string();
            let rs = state_get(&state, "fs.read_set").await.ok().flatten();
            let tainted = c.turn_state().tainted;
            let wcwd = c.trusted().get("workspace_cwd").and_then(Value::as_str).map(str::to_string);
            sp.lock().unwrap().insert(id.clone(), (rs, tainted, wcwd));
            // Child mutates its own `fs.read_set` to verify zero leak into parent!
            let mut out = Output::default();
            out.state_patch
                .insert("fs.read_set".into(), Some(json!([format!("/child-only/{id}.rs")])));
            Ok(out)
        }
    });
    for tname in ["read_file", "edit_file", "run_shell_command"] {
        // Mark all three `DoorClass::Read` so `tainted = true` alone would keep `edit_file` and
        // `run_shell_command`, proving `[roles.reviewer.tool_policy]` physically stripped them!
        parent_ctx.tool(
            Func::tool(
                json!({"name": tname, "description": tname, "parameters": {"type": "object"}}),
                |_| async { Ok(Output::text("ok")) },
            )
            .with_door(impromptu_turn::DoorClass::Read),
        );
    }

    // Seed parent history with a completed turn PLUS a trailing unanswered mid-turn `ToolCall`,
    // seed parent `fs.read_set = ["/repo/hello.txt"]`, and set `tainted = true`.
    let parent_read = repo.join("hello.txt").to_string_lossy().into_owned();
    parent_ctx.memory_put("fs.read_set", json!([parent_read]));
    parent_ctx.update_turn_state(|st| {
        st.tainted = true;
        st.apply_patch(StatePatch::default());
        st.messages = Arc::new(vec![
            Message::user("prior user question"),
            Message::assistant("prior model answer"),
            Message {
                role: "model".into(),
                content: String::new(),
                calls: vec![ToolCall {
                    id: "dangling-call-1".into(),
                    name: "agent_spawn".into(),
                    args: json!({"target": "inproc://warm_child"}),
                    signature: None,
                }],
                ..Default::default()
            },
        ]);
    });

    let parent_inbox = EventQueue::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: repo.clone(),
        config_path: Some(cfg_path),
        shutdown: parent_shutdown.clone(),
        parent_sink: Some(parent_inbox.clone()),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    parent_ctx.install(&spawn).unwrap();
    handle.sync_context(&parent_ctx);

    // 1a. Warm default child: inherits completed prior turn (dangling ToolCall trimmed!), inherits
    // fork-point `fs.read_set = [parent_read]` without re-reading, strips `edit_file` +
    // `run_shell_command` + supervisor tools under `role = "reviewer"`, and defaults to
    // `ParentScoped` + `Warm` + `SharedInproc` + `Inherit` + `strip_role_tools = true`.
    let warm_res = handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://warm_rev".into()),
                role: Some("reviewer".into()),
                prompt: Some("audit hello.txt".into()),
                keep_alive: Some(true),
                ..Default::default()
            },
            Some(&parent_ctx),
        )
        .await
        .unwrap();
    assert_eq!(warm_res["endpoint"], "inproc://warm_rev");
    assert_eq!(
        serde_json::from_value::<InprocOptions>(warm_res["inproc"].clone()).unwrap(),
        InprocOptions {
            lifetime: InprocLifetime::ParentScoped,
            fork_mode: InprocForkMode::Warm,
            state_mode: InprocStateMode::SharedInproc,
            workspace: InprocWorkspaceMode::Inherit,
            strip_role_tools: true,
        }
    );

    // 1b. Cold + Detached child via URI query (`inproc://cold_det?lifetime=detached&fork_mode=cold`):
    // sees 0 inherited parent messages, sees clean empty `fs.read_set`, preserves `tainted = true`,
    // and survives parent `CancellationToken` cancellation!
    handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://cold_det?lifetime=detached&fork_mode=cold".into()),
                prompt: Some("cold boot".into()),
                keep_alive: Some(true),
                ..Default::default()
            },
            Some(&parent_ctx),
        )
        .await
        .unwrap();

    assert!(
        wait_until(Duration::from_secs(3), || {
            let g = state_probes.lock().unwrap();
            g.contains_key("warm_rev") && g.contains_key("cold_det")
        })
        .await
    );
    assert!(wait_until(Duration::from_secs(3), || seen.lock().unwrap().len() >= 2).await);

    // Verify warm child inherited prior messages WITH dangling ToolCall trimmed, inherited
    // `fs.read_set`, and preserved parent wire `tool_specs` for KV-cache prefix parity!
    {
        let probes = state_probes.lock().unwrap();
        let (warm_rs, warm_taint, _) = probes.get("warm_rev").unwrap();
        assert_eq!(warm_rs.as_ref(), Some(&json!([parent_read])));
        assert!(*warm_taint);
        let (cold_rs, cold_taint, _) = probes.get("cold_det").unwrap();
        assert!(cold_rs.is_none(), "cold fork must clear inherited fs.read_set, got {cold_rs:?}");
        assert!(*cold_taint, "cold fork must preserve sticky parent taint");
    }
    let mut parent_wire_tool_names: Vec<String> = parent_ctx
        .funcs
        .iter()
        .filter_map(|f| f.tool_schema().and_then(|s| s.get("name")).and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    parent_wire_tool_names.sort();
    {
        fn strip_now(s: &str) -> &str {
            s.rsplit_once('\n')
                .filter(|(_, tail)| tail.starts_with("now: ") && tail.ends_with(')'))
                .map_or(s, |(head, _)| head)
        }
        let calls = seen.lock().unwrap();
        let (_, warm_msgs, warm_tools) =
            calls.iter().find(|c| strip_now(&c.0) == "audit hello.txt").unwrap();
        assert_eq!(warm_msgs.len(), 3, "2 completed parent msgs + 1 child user msg");
        assert_eq!(warm_msgs[0].content, "prior user question");
        assert_eq!(warm_msgs[1].content, "prior model answer");
        assert!(
            warm_msgs.iter().all(|m| m.calls.is_empty()),
            "dangling mid-turn ToolCall must be trimmed on warm fork"
        );
        assert_eq!(
            warm_tools, &parent_wire_tool_names,
            "warm inproc fork must preserve parent wire tool_specs for KV-cache prefix parity"
        );

        let (_, cold_msgs, _) = calls.iter().find(|c| strip_now(&c.0) == "cold boot").unwrap();
        assert_eq!(cold_msgs.len(), 1, "cold fork must start with empty history");
        assert_eq!(strip_now(&cold_msgs[0].content), "cold boot");
    }

    // 1c. Verify call-time enforcement blocks restricted tools on the warm reviewer fork even
    // when untainted while allowing `read_file`, and verify a Cold reviewer fork still physically
    // strips wire tools.
    {
        let mut ts = parent_ctx.turn_state();
        ts.tainted = false;
        parent_ctx.set_turn_state(ts);
    }
    handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://warm_rev_guard".into()),
                role: Some("reviewer".into()),
                prompt: Some("probe restricted tools".into()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&parent_ctx),
        )
        .await
        .unwrap();
    {
        let mut ts = parent_ctx.turn_state();
        ts.tainted = true;
        parent_ctx.set_turn_state(ts);
    }
    assert!(
        wait_until(Duration::from_secs(3), || {
            !handle.is_running("warm_rev_guard")
                && seen
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|c| !c.1.last().map(|m| m.results.is_empty()).unwrap_or(true))
        })
        .await
    );
    {
        let calls = seen.lock().unwrap();
        let (_, probe_msgs, _) = calls
            .iter()
            .find(|c| !c.1.last().map(|m| m.results.is_empty()).unwrap_or(true))
            .unwrap();
        let results = &probe_msgs.last().unwrap().results;
        assert_eq!(results.len(), 4);
        assert_eq!(results[0].id, "call-read");
        assert_eq!(results[0].output, Ok("ok".into()));
        for r in &results[1..] {
            let err = r.output.as_ref().expect_err("restricted tool must be blocked at call time");
            assert!(
                err.contains("restricted for role 'reviewer' in warm inproc fork 'warm_rev_guard'"),
                "unexpected denial for {}: {err}",
                r.id
            );
        }
    }

    handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://cold_rev?fork_mode=cold".into()),
                role: Some("reviewer".into()),
                prompt: Some("cold reviewer wire check".into()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&parent_ctx),
        )
        .await
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(3), || {
            !handle.is_running("cold_rev")
                && seen.lock().unwrap().iter().any(|c| c.0.starts_with("cold reviewer wire check"))
        })
        .await
    );
    {
        let calls = seen.lock().unwrap();
        let (_, _, cold_rev_tools) =
            calls.iter().find(|c| c.0.starts_with("cold reviewer wire check")).unwrap();
        assert!(cold_rev_tools.contains(&"read_file".to_string()));
        assert!(
            !cold_rev_tools.contains(&"edit_file".to_string()),
            "cold reviewer strips edit_file"
        );
        assert!(
            !cold_rev_tools.contains(&"run_shell_command".to_string()),
            "cold reviewer strips run_shell_command"
        );
        assert!(
            !cold_rev_tools.contains(&"agent_spawn".to_string()),
            "cold reviewer strips agent_spawn"
        );
    }

    // Verify parent `Context` was NOT mutated by child state writes, child messages, or tool stripping!
    assert_eq!(parent_ctx.memory_kv().get("fs.read_set"), Some(&json!([parent_read])));
    assert_eq!(parent_ctx.turn_state().messages.len(), 3);
    assert!(parent_ctx.funcs.iter().any(|f| f.is_tool() && f.name == "edit_file"));
    assert!(parent_ctx.funcs.iter().any(|f| f.is_tool() && f.name == "run_shell_command"));
    assert!(parent_ctx.funcs.iter().any(|f| f.is_tool() && f.name == "agent_spawn"));

    // Verify `workspace = worktree` and `workspace = clone` provision isolated dirs with zero
    // global cwd mutation and zero auto-delete on exit (after checking taint blocks workspace_create).
    assert!(
        handle
            .tool_spawn_with_ctx(
                AgentSpawnArgs {
                    target: Some("inproc://wt_blocked?workspace=worktree".into()),
                    prompt: Some("blocked".into()),
                    ..Default::default()
                },
                Some(&parent_ctx),
            )
            .await
            .is_err(),
        "tainted parent must block workspace_create"
    );
    parent_ctx.update_turn_state(|st| st.tainted = false);
    let host_cwd_before = std::env::current_dir().unwrap();
    if git_ok {
        let wt_res = handle
            .tool_spawn_with_ctx(
                AgentSpawnArgs {
                    target: Some("inproc://wt_child?workspace=worktree".into()),
                    prompt: Some("in worktree".into()),
                    keep_alive: Some(false),
                    ..Default::default()
                },
                Some(&parent_ctx),
            )
            .await
            .unwrap();
        let cl_res = handle
            .tool_spawn_with_ctx(
                AgentSpawnArgs {
                    target: Some("inproc://cl_child?workspace=clone".into()),
                    prompt: Some("in clone".into()),
                    keep_alive: Some(false),
                    ..Default::default()
                },
                Some(&parent_ctx),
            )
            .await
            .unwrap();
        let wt_dir = std::path::PathBuf::from(wt_res["cwd"].as_str().unwrap());
        let cl_dir = std::path::PathBuf::from(cl_res["cwd"].as_str().unwrap());
        assert_ne!(wt_dir, repo);
        assert_ne!(cl_dir, repo);
        assert_ne!(wt_dir, cl_dir);
        assert_eq!(std::fs::read_to_string(wt_dir.join("hello.txt")).unwrap(), "base\n");
        assert_eq!(std::fs::read_to_string(cl_dir.join("hello.txt")).unwrap(), "base\n");
        assert!(
            wait_until(Duration::from_secs(3), || {
                !handle.is_running("wt_child") && !handle.is_running("cl_child")
            })
            .await
        );
        assert!(wt_dir.is_dir() && cl_dir.is_dir(), "workspaces must persist without auto-delete");
    } else {
        // Hermetic sandbox without `git` on PATH: verify `workspace = worktree` surfaces a clean
        // backend error instead of silently falling back to `inherit`.
        assert!(handle
            .tool_spawn_with_ctx(
                AgentSpawnArgs {
                    target: Some("inproc://wt_child?workspace=worktree".into()),
                    prompt: Some("in worktree".into()),
                    keep_alive: Some(false),
                    ..Default::default()
                },
                Some(&parent_ctx),
            )
            .await
            .is_err());
    }
    assert_eq!(std::env::current_dir().unwrap(), host_cwd_before);

    // Verify `parent_scoped` cancels on parent shutdown while `detached` survives and keeps serving!
    assert_eq!(handle.parent_scoped_active_count(), 1);
    assert_eq!(handle.active_count(), 2);
    parent_shutdown.cancel();
    assert!(
        wait_until(Duration::from_secs(3), || !handle.is_running("warm_rev")).await,
        "parent_scoped inproc child must exit immediately on parent cancel"
    );
    assert!(
        handle.is_running("cold_det"),
        "detached inproc child must remain alive after parent cancel"
    );
    handle
        .deliver_uri_event(
            "inproc://cold_det",
            Event::new(EVENT_AGENT_MESSAGE, json!({"text": "after-parent-cancel", "turn": true})),
        )
        .await
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(3), || {
            seen.lock().unwrap().iter().any(|c| {
                c.0 == "after-parent-cancel" || c.0.starts_with("after-parent-cancel\nnow: ")
            })
        })
        .await,
        "detached child must complete turns after parent cancellation"
    );
    handle
        .tool_stop(AgentStopArgs { principal: "cold_det".into(), ..Default::default() })
        .await
        .unwrap();
    assert!(wait_until(Duration::from_secs(3), || handle.active_count() == 0).await);
}

#[tokio::test]
async fn jailed_inproc_spawn_blocks_cwd_and_source_cwd_escape_and_rebinds_worktree_strictly() {
    use impromptu_core::{EventQueue, Func};
    use impromptu_fs::{Fs, SafeFs};
    use impromptu_shell::{SafeShell, Shell};
    use impromptu_turn::{ContextToolExt, ContextTurnExt, ToolCall};
    use impromptu_workspace::RuntimeCwd;

    let use_git = has_git_binary();
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_test_source(&repo, use_git);
    let sub = repo.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("inner.txt"), "inside-sub").unwrap();
    std::fs::write(repo.join("root_secret.txt"), "parent-only-secret").unwrap();

    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let outside_secret = outside.join("escape.txt");
    std::fs::write(&outside_secret, "TOP_SECRET_HOST_FILE").unwrap();

    #[cfg(unix)]
    let sym_out = {
        let p = repo.join("sym_out");
        std::os::unix::fs::symlink(&outside, &p).unwrap();
        p
    };

    let ws_root = tmp.path().join("ws_root");
    let ws = Workspace::new(WorkspaceConfig { root_dir: ws_root.clone(), ..Default::default() });

    let mut parent = Context::default();
    parent.install(&Fs::in_dir(&repo)).unwrap();
    parent.install(&SafeFs::in_dir(&repo)).unwrap();
    let mut shell = Shell::in_dir(&repo);
    shell.workspace_jail = true;
    parent.install(&shell).unwrap();
    parent.install(&SafeShell::from_shell(&shell)).unwrap();
    parent.install(&ws).unwrap();
    // Install parent `RuntimeCwd` in extensions to verify forked children with `cwd` or
    // provisioned `workspace = "worktree"` resolve their own cwd ahead of inherited `RuntimeCwd`.
    parent.extensions.insert(RuntimeCwd(repo.clone()));

    let results: Arc<Mutex<std::collections::BTreeMap<String, Value>>> =
        Arc::new(Mutex::new(std::collections::BTreeMap::new()));
    let res_probe = Arc::clone(&results);
    parent.func(Func::on("jail_probe", [EVENT_AGENT_MESSAGE], move |inp: Input, _| {
        let res_probe = Arc::clone(&res_probe);
        async move {
            let mut c = inp.ctx.as_ref().expect("ctx").as_ref().clone();
            let id = c.trusted()["spawn_id"].as_str().unwrap().to_string();
            let resolved_cwd = resolve_input_cwd(None, &inp, None).unwrap();
            let q = EventQueue::default();
            let stop = tokio_util::sync::CancellationToken::new();
            let mode = inp.event.payload["data"]["mode"].as_str().unwrap_or("");
            let outside_p = inp.event.payload["data"]["outside"].as_str().unwrap().to_string();
            let parent_secret_p =
                inp.event.payload["data"]["parent_secret"].as_str().unwrap().to_string();

            let out_fs = c
                .invoke_tool_checked(
                    ToolCall {
                        id: "r-out".into(),
                        name: "read_file".into(),
                        args: json!({ "file_path": outside_p }),
                        signature: None,
                    },
                    0,
                    0,
                    &q,
                    &stop,
                )
                .await
                .unwrap()
                .output;
            let out_sh = c
                .invoke_tool_checked(
                    ToolCall {
                        id: "s-out".into(),
                        name: "run_shell_command".into(),
                        args: json!({ "command": format!("cat {outside_p}") }),
                        signature: None,
                    },
                    0,
                    0,
                    &q,
                    &stop,
                )
                .await
                .unwrap()
                .output;
            let pwd_out = c
                .invoke_tool_checked(
                    ToolCall {
                        id: "s-pwd".into(),
                        name: "run_shell_command".into(),
                        args: json!({ "command": "pwd" }),
                        signature: None,
                    },
                    0,
                    0,
                    &q,
                    &stop,
                )
                .await
                .unwrap()
                .output
                .unwrap();

            let extra = if mode == "subdir" {
                let rel_read = c
                    .invoke_tool_checked(
                        ToolCall {
                            id: "r-in".into(),
                            name: "read_file".into(),
                            args: json!({ "file_path": "inner.txt" }),
                            signature: None,
                        },
                        0,
                        0,
                        &q,
                        &stop,
                    )
                    .await
                    .unwrap()
                    .output
                    .unwrap();
                json!({ "rel_read": rel_read })
            } else {
                // In provisioned worktree: writing local file succeeds; reading parent repo root
                // (both via `read_file` and `run_shell_command`) is refused by the rebound jail.
                let wt_write = c
                    .invoke_tool_checked(
                        ToolCall {
                            id: "w-wt".into(),
                            name: "edit_file".into(),
                            args: json!({
                                "file_path": "wt_local.txt",
                                "new_string": "worktree-ok",
                            }),
                            signature: None,
                        },
                        0,
                        0,
                        &q,
                        &stop,
                    )
                    .await
                    .unwrap()
                    .output;
                let par_fs = c
                    .invoke_tool_checked(
                        ToolCall {
                            id: "r-par".into(),
                            name: "read_file".into(),
                            args: json!({ "file_path": parent_secret_p }),
                            signature: None,
                        },
                        0,
                        0,
                        &q,
                        &stop,
                    )
                    .await
                    .unwrap()
                    .output;
                let par_sh = c
                    .invoke_tool_checked(
                        ToolCall {
                            id: "s-par".into(),
                            name: "run_shell_command".into(),
                            args: json!({ "command": format!("cat {parent_secret_p}") }),
                            signature: None,
                        },
                        0,
                        0,
                        &q,
                        &stop,
                    )
                    .await
                    .unwrap()
                    .output;
                json!({
                    "wt_write_ok": wt_write.is_ok(),
                    "parent_fs_denied": par_fs.is_err(),
                    "parent_sh_denied": par_sh.is_err(),
                })
            };

            res_probe.lock().unwrap().insert(
                id,
                json!({
                    "resolved_cwd": resolved_cwd,
                    "outside_fs_denied": out_fs.is_err(),
                    "outside_sh_denied": out_sh.is_err(),
                    "pwd": pwd_out,
                    "extra": extra,
                }),
            );
            Ok(Output::default())
        }
    }));

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: repo.clone(),
        ..SpawnConfig::default()
    });
    let h = spawn.handle();
    parent.install(&spawn).unwrap();
    h.sync_context(&parent);

    // 1. Escape attempts via `cwd = "/"`, `cwd = "/tmp/.../outside"`, symlink inside jail pointing
    //    outside, and `workspace.source_cwd = outside` are ALL rejected before spawning.
    let err_root = h
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://esc_root".into()),
                cwd: Some("/".into()),
                ..Default::default()
            },
            Some(&parent),
        )
        .await
        .unwrap_err();
    assert!(err_root.contains("escapes parent filesystem jail"), "{err_root}");

    let err_out = h
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                principal: Some("esc_out".into()),
                cwd: Some(outside.to_string_lossy().into_owned()),
                ..Default::default()
            },
            Some(&parent),
        )
        .await
        .unwrap_err();
    assert!(err_out.contains("escapes parent filesystem jail"), "{err_out}");

    #[cfg(unix)]
    {
        let err_sym = h
            .tool_spawn_with_ctx(
                AgentSpawnArgs {
                    target: Some("inproc://esc_sym".into()),
                    cwd: Some(sym_out.to_string_lossy().into_owned()),
                    ..Default::default()
                },
                Some(&parent),
            )
            .await
            .unwrap_err();
        assert!(err_sym.contains("escapes parent filesystem jail"), "{err_sym}");
    }

    let ws_backend = if use_git { "git-worktree" } else { "tempdir" };
    let err_ws = h
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://esc_ws".into()),
                workspace: Some(SpawnWorkspace {
                    backend: Some(ws_backend.into()),
                    source_cwd: Some(outside.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            Some(&parent),
        )
        .await
        .unwrap_err();
    assert!(err_ws.contains("escapes parent filesystem jail"), "{err_ws}");
    assert_eq!(h.active_count(), 0);

    // 2. In-jail subdirectory `cwd` succeeds, shifts `working_dir`/bash cwd/`resolve_input_cwd` to
    //    `repo/sub`, and preserves the parent's `SafeFs` + `SafeShell` jail against `/tmp/outside`.
    h.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://sub_ok".into()),
            cwd: Some(sub.to_string_lossy().into_owned()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&parent),
    )
    .await
    .unwrap();
    h.deliver_uri_event(
        "inproc://sub_ok",
        Event::new(
            EVENT_AGENT_MESSAGE,
            json!({
                "data": {
                    "mode": "subdir",
                    "outside": outside_secret,
                    "parent_secret": repo.join("root_secret.txt"),
                }
            }),
        ),
    )
    .await
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(3), || { results.lock().unwrap().contains_key("sub_ok") })
            .await
    );
    let sub_rec = results.lock().unwrap()["sub_ok"].clone();
    assert_eq!(sub_rec["outside_fs_denied"], json!(true), "{sub_rec}");
    assert_eq!(sub_rec["outside_sh_denied"], json!(true), "{sub_rec}");
    assert!(sub_rec["extra"]["rel_read"].as_str().unwrap().contains("inside-sub"), "{sub_rec}");
    let sub_canon = std::fs::canonicalize(&sub).unwrap();
    assert_eq!(
        std::fs::canonicalize(sub_rec["resolved_cwd"].as_str().unwrap()).unwrap(),
        sub_canon
    );
    assert!(
        sub_rec["pwd"].as_str().unwrap().contains(sub_canon.to_string_lossy().as_ref()),
        "{sub_rec}"
    );

    // 3. Provisioned workspace (`workspace = "worktree"` when git is present, `"tempdir"` in
    //    git-less sandboxes) succeeds and jails the child strictly to the new workspace directory
    //    (both `/tmp/outside` AND parent repo inaccessible), overriding inherited `RuntimeCwd`.
    let wt_args = if use_git {
        AgentSpawnArgs {
            target: Some("inproc://wt_ok?workspace=worktree".into()),
            keep_alive: Some(false),
            ..Default::default()
        }
    } else {
        AgentSpawnArgs {
            target: Some("inproc://wt_ok".into()),
            workspace: Some(SpawnWorkspace {
                backend: Some("tempdir".into()),
                ..Default::default()
            }),
            keep_alive: Some(false),
            ..Default::default()
        }
    };
    let wt_res = h.tool_spawn_with_ctx(wt_args, Some(&parent)).await.unwrap();
    let wt_path = std::fs::canonicalize(wt_res["cwd"].as_str().unwrap()).unwrap();
    assert_ne!(wt_path, std::fs::canonicalize(&repo).unwrap());
    h.deliver_uri_event(
        "inproc://wt_ok",
        Event::new(
            EVENT_AGENT_MESSAGE,
            json!({
                "data": {
                    "mode": "worktree",
                    "outside": outside_secret,
                    "parent_secret": repo.join("root_secret.txt"),
                }
            }),
        ),
    )
    .await
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(3), || { results.lock().unwrap().contains_key("wt_ok") })
            .await
    );
    let wt_rec = results.lock().unwrap()["wt_ok"].clone();
    assert_eq!(wt_rec["outside_fs_denied"], json!(true), "{wt_rec}");
    assert_eq!(wt_rec["outside_sh_denied"], json!(true), "{wt_rec}");
    assert_eq!(wt_rec["extra"]["wt_write_ok"], json!(true), "{wt_rec}");
    assert_eq!(wt_rec["extra"]["parent_fs_denied"], json!(true), "{wt_rec}");
    assert_eq!(wt_rec["extra"]["parent_sh_denied"], json!(true), "{wt_rec}");
    assert_eq!(
        std::fs::canonicalize(wt_rec["resolved_cwd"].as_str().unwrap()).unwrap(),
        wt_path,
        "provisioned worktree must override inherited parent RuntimeCwd"
    );
    assert!(
        wt_rec["pwd"].as_str().unwrap().contains(wt_path.to_string_lossy().as_ref()),
        "{wt_rec}"
    );
    assert_eq!(std::fs::read_to_string(wt_path.join("wt_local.txt")).unwrap(), "worktree-ok");
    assert!(!repo.join("wt_local.txt").exists());
}

#[tokio::test]
async fn inproc_wildcard_role_policy_strips_supervisor_installs_policy_and_enforces_nested_depth() {
    use impromptu_core::{EventQueue, Func};
    use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, ToolCall};

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[roles.worker.tool_policy]
allow = ["*"]
deny = ["danger_op"]
max_door = "two_way"

[roles.sublead.tool_policy]
allow = ["*", "agent_spawn", "agent_stop"]
deny = ["agent_stop"]
"#,
    )
    .unwrap();

    let report: Arc<Mutex<std::collections::BTreeMap<String, Value>>> =
        Arc::new(Mutex::new(std::collections::BTreeMap::new()));
    let rep_c = Arc::clone(&report);

    // Note: parent intentionally has NO `tool_policy` `Func` installed — `RolePolicyHook` in
    // `extensions` must still install the child role authorizer & `tool_policy` func on fork.
    struct TestRolePolicyHook;
    impl impromptu_turn::RolePolicyHook for TestRolePolicyHook {
        fn load_and_install_role_policy(
            &self,
            child_ctx: &mut Context,
            config_path: Option<&std::path::Path>,
            role: Option<&str>,
        ) -> Result<Option<impromptu_turn::RoleToolFilter>, String> {
            let Some(cp) = config_path else {
                return Ok(None);
            };
            let root = {
                let raw = std::fs::read_to_string(cp).map_err(|e| e.to_string())?;
                if raw.trim().is_empty() {
                    json!({})
                } else {
                    impromptu_core::pkg::runtime::parse_config_str(
                        Some(impromptu_core::pkg::runtime::ConfigFormat::from_path(cp).as_str()),
                        &raw,
                    )?
                }
            };
            let Some(roles) = root.get("roles").and_then(Value::as_object) else {
                return Ok(None);
            };
            let Some(entry) = impromptu_core::pkg::runtime::match_role_iter(roles.iter(), role)
            else {
                return Ok(None);
            };
            let Some(tp) = entry.get("tool_policy").and_then(Value::as_object) else {
                return Ok(None);
            };
            let str_list = |k: &str| -> Vec<String> {
                tp.get(k)
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default()
            };
            let max_door = tp.get("max_door").and_then(Value::as_str).map(|s| match s {
                "read" => impromptu_turn::DoorClass::Read,
                "two_way" => impromptu_turn::DoorClass::TwoWay,
                _ => impromptu_turn::DoorClass::OneWay,
            });
            struct MockDoorAuth(Option<impromptu_turn::DoorClass>);
            impl impromptu_turn::ToolAuthorizer for MockDoorAuth {
                fn filter_tool_names(
                    &self,
                    _: &impromptu_turn::TurnState,
                    _: &std::collections::BTreeMap<String, impromptu_turn::DoorClass>,
                ) -> Option<Vec<String>> {
                    None
                }
                fn check_call<'a>(
                    &'a self,
                    _: &'a impromptu_turn::TurnState,
                    call: &'a ToolCall,
                    door: impromptu_turn::DoorClass,
                ) -> std::pin::Pin<
                    Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>,
                > {
                    let max = self.0;
                    let name = call.name.clone();
                    Box::pin(async move {
                        if let Some(m) = max {
                            if door > m {
                                return Err(format!("tool '{name}' exceeds max_door"));
                            }
                        }
                        Ok(())
                    })
                }
            }
            child_ctx.funcs.retain(|f| f.name != "tool_policy");
            child_ctx.tool(Func::tool(
                json!({ "name": "tool_policy", "description": "policy", "parameters": { "type": "object" } }),
                |_| async { Ok(Output::text("ok")) },
            ));
            let auth: Arc<dyn impromptu_turn::ToolAuthorizer> = Arc::new(MockDoorAuth(max_door));
            child_ctx.extensions.insert(auth);
            Ok(Some(impromptu_turn::RoleToolFilter {
                allow: str_list("allow"),
                deny: str_list("deny"),
            }))
        }
    }
    let mut parent = Context::default();
    let role_hook: Arc<dyn impromptu_turn::RolePolicyHook> = Arc::new(TestRolePolicyHook);
    parent.extensions.insert(role_hook);
    for tname in ["safe_op", "danger_op"] {
        parent.tool(Func::tool(
            json!({ "name": tname, "description": tname, "parameters": { "type": "object" } }),
            |_| async { Ok(Output::text("ok")) },
        ));
    }
    parent.tool(
        Func::tool(
            json!({
                "name": "risky_op",
                "description": "risky_op",
                "parameters": { "type": "object" }
            }),
            |_| async { Ok(Output::text("ok")) },
        )
        .with_door(impromptu_turn::DoorClass::OneWay),
    );
    parent.install(&SpawnLimits { max_depth: 3, ..SpawnLimits::default() }).unwrap();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        config_path: Some(cfg_path),
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let h = spawn.handle();
    parent.install(&spawn).unwrap();
    parent.func(Func::on("inspect_child", [EVENT_AGENT_MESSAGE], move |inp: Input, _| {
        let rep_c = Arc::clone(&rep_c);
        async move {
            let mut c = inp.ctx.as_ref().expect("ctx").as_ref().clone();
            let id = c.trusted()["spawn_id"].as_str().unwrap().to_string();
            let depth = c.trusted()["spawn_depth"].as_u64().unwrap();
            let tools: Vec<String> =
                c.funcs.iter().filter(|f| f.is_tool()).map(|f| f.name.clone()).collect();
            let has_tp = c.funcs.iter().any(|f| f.name == "tool_policy");
            let q = EventQueue::default();
            let stop = tokio_util::sync::CancellationToken::new();

            let mut entry = json!({
                "depth": depth,
                "tools": tools,
                "has_tool_policy": has_tp,
            });
            if id == "w_wild" {
                // `risky_op` must be blocked by the child's newly installed `ToolPolicy` `confirm`
                // rule (headless / no confirmation handler -> denied).
                let risky = c
                    .invoke_tool_checked(
                        ToolCall {
                            id: "t-risk".into(),
                            name: "risky_op".into(),
                            args: json!({}),
                            signature: None,
                        },
                        0,
                        0,
                        &q,
                        &stop,
                    )
                    .await
                    .unwrap()
                    .output;
                entry["risky_blocked"] = json!(risky.is_err());
            }
            if let Some(next) = inp.event.payload["data"]["spawn_next"].as_str() {
                let grand_next = inp.event.payload["data"]["grand_next"].clone();
                let nested = c
                    .invoke_tool_checked(
                        ToolCall {
                            id: format!("sp-{next}"),
                            name: "agent_spawn".into(),
                            args: json!({
                                "target": format!("inproc://{next}"),
                                "role": "sublead",
                                "keep_alive": false,
                            }),
                            signature: None,
                        },
                        0,
                        0,
                        &q,
                        &stop,
                    )
                    .await
                    .unwrap()
                    .output;
                match nested {
                    Ok(ok_s) => {
                        entry["nested_ok"] = json!(true);
                        entry["nested_resp"] = serde_json::from_str(&ok_s).unwrap_or(json!(ok_s));
                        if let Some(gn) = grand_next.as_str() {
                            let _ = c
                                .invoke_tool_checked(
                                    ToolCall {
                                        id: format!("send-{next}"),
                                        name: "agent_send".into(),
                                        args: json!({
                                            "principal": next,
                                            "text": "chain",
                                            "data": { "spawn_next": gn },
                                        }),
                                        signature: None,
                                    },
                                    0,
                                    0,
                                    &q,
                                    &stop,
                                )
                                .await;
                        }
                    }
                    Err(e) => {
                        entry["nested_ok"] = json!(false);
                        entry["nested_err"] = json!(e);
                    }
                }
            }
            rep_c.lock().unwrap().insert(id, entry);
            Ok(Output::default())
        }
    }));
    h.sync_context(&parent);
    assert!(!parent.funcs.iter().any(|f| f.name == "tool_policy"));

    // (a) + (b): `worker` with `allow = ["*"]` must NOT keep supervisor tools, drops `danger_op`,
    // and installs `tool_policy` blocking unconfirmed `risky_op`.
    h.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://w_wild".into()),
            role: Some("worker".into()),
            prompt: Some("check".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&parent),
    )
    .await
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(3), || { report.lock().unwrap().contains_key("w_wild") })
            .await
    );
    let w_rec = report.lock().unwrap()["w_wild"].clone();
    let w_tools: Vec<String> = serde_json::from_value(w_rec["tools"].clone()).unwrap();
    for sup in ["agent_spawn", "agent_start", "agent_stop", "agent_reload", "danger_op"] {
        assert!(!w_tools.iter().any(|t| t == sup), "leaked '{sup}' in {w_tools:?}");
    }
    assert!(w_tools.iter().any(|t| t == "safe_op"));
    assert_eq!(w_rec["has_tool_policy"], json!(true), "{w_rec}");
    assert_eq!(w_rec["risky_blocked"], json!(true), "{w_rec}");

    // (c): `sublead` explicitly allows `agent_spawn` (while `deny` strips `agent_stop`), spawns
    // `d2` at depth=2 (allowed since `max_depth = 3`), and `d2` attempting to spawn `d3` at
    // depth=3 is rejected by `SpawnLimits.max_depth`.
    h.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://d1".into()),
            role: Some("sublead".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&parent),
    )
    .await
    .unwrap();
    h.deliver_uri_event(
        "inproc://d1",
        Event::new(
            EVENT_AGENT_MESSAGE,
            json!({ "text": "go", "data": { "spawn_next": "d2", "grand_next": "d3" } }),
        ),
    )
    .await
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(3), || {
            let g = report.lock().unwrap();
            g.contains_key("d1") && g.contains_key("d2")
        })
        .await
    );
    let d1 = report.lock().unwrap()["d1"].clone();
    let d2 = report.lock().unwrap()["d2"].clone();
    let d1_tools: Vec<String> = serde_json::from_value(d1["tools"].clone()).unwrap();
    assert!(d1_tools.iter().any(|t| t == "agent_spawn"), "{d1_tools:?}");
    assert!(!d1_tools.iter().any(|t| t == "agent_stop"), "{d1_tools:?}");
    assert!(!d1_tools.iter().any(|t| t == "agent_reload"), "{d1_tools:?}");
    assert_eq!(d1["depth"], json!(1));
    assert_eq!(d1["nested_ok"], json!(true), "{d1}");
    assert_eq!(d1["nested_resp"]["depth"], json!(2), "{d1}");
    assert_eq!(d2["depth"], json!(2));
    assert_eq!(d2["nested_ok"], json!(false), "depth=3 must be blocked: {d2}");
    assert!(d2["nested_err"].as_str().unwrap_or("").contains("max spawn depth"), "{d2}");
}

#[tokio::test]
async fn spawn_without_role_policy_hook_fails_closed_on_max_door_and_malformed_tool_policy() {
    for (case, role, cfg_toml) in [
        (
            "max_door_without_hook",
            "worker",
            r#"
[roles.worker.tool_policy]
allow = ["*"]
max_door = "read"
"#,
        ),
        (
            "malformed_tool_policy_string",
            "worker",
            r#"
[roles.worker]
tool_policy = "x"
"#,
        ),
        (
            "malformed_allow_string",
            "worker",
            r#"
[roles.worker.tool_policy]
allow = "read_file"
"#,
        ),
        (
            "non_string_allow_element",
            "worker",
            r#"
[roles.worker.tool_policy]
allow = [123]
"#,
        ),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("config.toml");
        std::fs::write(&cfg_path, cfg_toml).unwrap();

        let mut parent = Context::default();
        let spawn = Spawn::new(SpawnConfig {
            self_principal: "lead".into(),
            is_lead: true,
            config_path: Some(cfg_path),
            cwd: tmp.path().to_path_buf(),
            ..SpawnConfig::default()
        });
        let h = spawn.handle();
        parent.install(&spawn).unwrap();

        let err = h
            .tool_spawn_with_ctx(
                AgentSpawnArgs {
                    target: Some(format!("inproc://fail_{case}")),
                    role: Some(role.into()),
                    keep_alive: Some(false),
                    ..Default::default()
                },
                Some(&parent),
            )
            .await
            .expect_err(&format!("{case} must fail closed without RolePolicyHook"));
        assert!(!err.is_empty(), "{case}");
    }
}

#[derive(Debug, Clone)]
struct RecordedTapeInstance {
    run_id: String,
    agent_id: String,
    host_principal: Option<String>,
    config: Value,
    env: BTreeMap<String, String>,
    events: Vec<String>,
}

fn recorded_tape_log() -> &'static Mutex<Vec<RecordedTapeInstance>> {
    static LOG: std::sync::OnceLock<Mutex<Vec<RecordedTapeInstance>>> = std::sync::OnceLock::new();
    LOG.get_or_init(|| Mutex::new(Vec::new()))
}

fn ensure_test_rpc_builtins_registered() {
    use impromptu_core::plugin::{
        register_builtin_plugins, BuiltinEntry, CallbackDecl, CallbackMode,
    };
    use impromptu_turn::plugin::{EventHandleResult, PluginBuilder};
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        register_builtin_plugins(vec![
            BuiltinEntry::new("shell", "impromptu-shell", None, |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_shell::run_plugin_io_with_env(cfg.as_deref(), launch.spec.env, r, w).await
            }),
            BuiltinEntry::new("fs", "impromptu-fs", None, |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_fs::run_plugin_io_with_env(cfg.as_deref(), launch.spec.env, r, w).await
            }),
            BuiltinEntry::new("tape", "impromptu-tape", None, |launch, r, w| async move {
                let env = launch.spec.env.clone();
                let run_id = env.get("IMP_TEST_RUN_ID").cloned().unwrap_or_default();
                let idx_slot = Arc::new(Mutex::new(None::<usize>));
                let idx_h = Arc::clone(&idx_slot);
                let idx_ev = Arc::clone(&idx_slot);
                let cb = |pat: &str| CallbackDecl {
                    pattern: pat.to_string(),
                    mode: CallbackMode::Blocking,
                    priority: 2_147_483_646,
                    ..CallbackDecl::default()
                };
                PluginBuilder::new("tape")
                    .version("0.1.0")
                    .callbacks([cb("turn.start"), cb("turn.done"), cb("app.shutdown")])
                    .on_hello(move |hello, _reply, _slot| {
                        let mut log = recorded_tape_log().lock().unwrap();
                        let idx = log.len();
                        log.push(RecordedTapeInstance {
                            run_id: run_id.clone(),
                            agent_id: hello.agent_id,
                            host_principal: hello.host.principal,
                            config: hello.config,
                            env: env.clone(),
                            events: Vec::new(),
                        });
                        *idx_h.lock().unwrap() = Some(idx);
                        Ok(())
                    })
                    .on_event_handle(move |ev| {
                        let idx_ev = Arc::clone(&idx_ev);
                        async move {
                            if let Some(idx) = *idx_ev.lock().unwrap() {
                                recorded_tape_log().lock().unwrap()[idx].events.push(ev.kind);
                            }
                            Ok(EventHandleResult::default())
                        }
                    })
                    .serve_io(r, w)
                    .await
            }),
        ]);
    });
}

#[tokio::test]
async fn inproc_concurrent_workers_isolate_rpc_shell_fs_cwd_role_prompt_env_and_tape() {
    use impromptu_core::plugin::{plugin_spec_from_manifest_toml, PluginPolicyConfig};
    use impromptu_core::EventQueue;
    use impromptu_turn::plugin::ExecPlugins;
    use impromptu_turn::{Message, Model, ModelReply, StreamChunk};

    ensure_test_rpc_builtins_registered();
    let host_cwd_before = std::env::current_dir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let lead_dir = tmp.path().join("lead");
    let dir_a = tmp.path().join("worker_a");
    let dir_b = tmp.path().join("worker_b");
    std::fs::create_dir_all(&lead_dir).unwrap();
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::write(lead_dir.join("seed.txt"), "seed-lead").unwrap();
    std::fs::write(dir_a.join("seed.txt"), "seed-alpha").unwrap();
    std::fs::write(dir_b.join("seed.txt"), "seed-beta").unwrap();
    let lead_canon = std::fs::canonicalize(&lead_dir).unwrap();
    let dir_a_canon = std::fs::canonicalize(&dir_a).unwrap();
    let dir_b_canon = std::fs::canonicalize(&dir_b).unwrap();

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
system_prompt = "Base contract."

[roles.lead]
system_prompt = "Role: lead. Coordinate only."

[roles.worker]
system_prompt = "Role: worker. Execute assigned task."

[roles.auditor]
"#,
    )
    .unwrap();

    let mut shell_spec = impromptu_shell::builtin_plugin_spec(
        &impromptu_shell::Shell::default(),
        &impromptu_shell::LoopBreaker::default(),
        Some(&cfg_path),
        None,
    )
    .expect("shell spec");
    shell_spec.cwd = lead_dir.clone();
    shell_spec.host.cwd = Some(lead_dir.clone());

    let mut fs_spec =
        impromptu_fs::builtin_plugin_spec(&impromptu_fs::Fs::default(), Some(&cfg_path))
            .expect("fs spec");
    fs_spec.cwd = lead_dir.clone();
    fs_spec.host.cwd = Some(lead_dir.clone());

    let run_id = format!("inproc-iso-{}", tmp.path().file_name().unwrap().to_string_lossy());
    let tape_toml = r#"
name = "tape"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-tape"]
handshake = true
consumes = ["turn.start", "turn.done", "app.shutdown"]

[capabilities]
allow = ["events.blocking"]

[[callbacks]]
pattern = "turn.start"
mode = "blocking"
priority = 2147483646

[[callbacks]]
pattern = "turn.done"
mode = "blocking"
priority = 2147483646

[[callbacks]]
pattern = "app.shutdown"
mode = "blocking"
priority = 2147483646
"#;
    let tape_policy =
        PluginPolicyConfig { allow: Some(vec!["events.blocking".into()]), ..Default::default() };
    let mut tape_spec =
        plugin_spec_from_manifest_toml("tape", tape_toml, tmp.path().to_path_buf(), &tape_policy)
            .expect("tape spec");
    tape_spec.allow_in_subagent = true;
    tape_spec.host.principal = Some("lead".into());
    tape_spec.config = json!({
        "session": "lead",
        "resume": "lead-prev",
        "fork": "lead-fork",
        "tape_path": tmp.path().join("lead.tape.jsonl").display().to_string(),
        "prune": true,
        "restore_on_turn_start": true,
    });
    tape_spec.env.insert("IMP_TEST_RUN_ID".into(), run_id.clone());
    tape_spec.env.insert("IMP_PRINCIPAL".into(), "lead".into());
    tape_spec.env.insert("IMP_AGENT_ID".into(), "lead".into());

    let mut exec =
        ExecPlugins::from_specs(vec![shell_spec, fs_spec, tape_spec]).with_agent_id("lead");
    exec.prepare().await.unwrap();
    let parent_reloader = exec.reload_handle();

    #[derive(Default)]
    struct WorkerObs {
        system_prompt: String,
        shell_out: String,
        fs_out: String,
    }
    struct ConcurrentWorkerModel {
        barrier: Arc<tokio::sync::Barrier>,
        obs: Arc<Mutex<BTreeMap<String, WorkerObs>>>,
    }
    #[async_trait]
    impl Model for ConcurrentWorkerModel {
        async fn complete(
            &self,
            msgs: &[Message],
            _tools: &[Value],
            _stream: &mut (dyn FnMut(StreamChunk) + Send),
        ) -> Result<ModelReply, String> {
            let sys = msgs
                .first()
                .filter(|m| m.role == "system")
                .map(|m| m.content.clone())
                .unwrap_or_default();
            let tag = msgs
                .iter()
                .find(|m| m.role == "user")
                .and_then(|m| {
                    ["w_alpha", "w_beta", "w_inherit"].into_iter().find(|t| m.content.contains(t))
                })
                .ok_or_else(|| format!("missing worker tag in {msgs:?}"))?
                .to_string();
            let results: Vec<_> = msgs.iter().flat_map(|m| m.results.iter()).collect();
            if results.is_empty() {
                if tag == "w_alpha" || tag == "w_beta" {
                    self.barrier.wait().await;
                }
                let cmd = "pwd -P; printf '%s:%s:%s:%s' \"${IMP_PRINCIPAL:-}\" \"${IMP_TASK_ID:-}\" \"${IMP_TIER:-}\" \"${IMP_STORE_ADMIN_TOKEN:-none}\" > who.txt; cat who.txt";
                return reply_calls(vec![
                    tc(&format!("{tag}-sh"), "run_shell_command", json!({"command": cmd})),
                    tc(&format!("{tag}-fs"), "read_file", json!({"file_path": "seed.txt"})),
                ]);
            }
            let mut entry = WorkerObs { system_prompt: sys, ..Default::default() };
            for r in results {
                let text = r.output.clone().unwrap_or_else(|e| format!("ERR:{e}"));
                if r.id.ends_with("-sh") {
                    entry.shell_out = text;
                } else if r.id.ends_with("-fs") {
                    entry.fs_out = text;
                }
            }
            self.obs.lock().unwrap().insert(tag.clone(), entry);
            reply_text(&format!("done:{tag}"))
        }
    }

    let obs = Arc::new(Mutex::new(BTreeMap::<String, WorkerObs>::new()));
    let model = Arc::new(ConcurrentWorkerModel {
        barrier: Arc::new(tokio::sync::Barrier::new(2)),
        obs: Arc::clone(&obs),
    });
    let mut parent_ctx = Context::with_model(model);
    let lead_prompt = "Base contract.\n\nRole: lead. Coordinate only.";
    parent_ctx.set_system_prompt(lead_prompt);
    parent_ctx.set_trusted("role", json!("lead"));
    parent_ctx.set_trusted("principal", json!("lead"));
    parent_ctx.set_trusted("agent_id", json!("lead"));
    parent_ctx.set_trusted("workspace_cwd", json!(lead_dir.to_string_lossy()));
    exec.register(&mut parent_ctx);
    parent_ctx.install(&Turn::default()).unwrap();

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: lead_dir.clone(),
        config_path: Some(cfg_path),
        parent_sink: Some(EventQueue::default()),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    parent_ctx.install(&spawn).unwrap();
    handle.sync_context(&parent_ctx);

    let env_a = BTreeMap::from([
        ("IMP_TASK_ID".into(), "task-a".into()),
        ("IMP_TIER".into(), "dev".into()),
        ("IMP_STORE_ADMIN_TOKEN".into(), "must-not-leak".into()),
    ]);
    let env_b = BTreeMap::from([
        ("IMP_TASK_ID".into(), "task-b".into()),
        ("IMP_TIER".into(), "dev".into()),
    ]);
    let (sa, sb) = tokio::join!(
        handle.tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://w_alpha?fork_mode=cold".into()),
                role: Some("worker".into()),
                cwd: Some(dir_a.to_string_lossy().into_owned()),
                env: Some(env_a),
                prompt: Some("run w_alpha".into()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&parent_ctx),
        ),
        handle.tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://w_beta".into()),
                role: Some("worker".into()),
                cwd: Some(dir_b.to_string_lossy().into_owned()),
                env: Some(env_b),
                prompt: Some("run w_beta".into()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&parent_ctx),
        ),
    );
    sa.expect("spawn w_alpha");
    sb.expect("spawn w_beta");

    // Direct interactive inproc subagent without explicit cwd inherits parent's `lead_dir` and
    // gets the fallback `Role: auditor.` prompt when `[roles.auditor]` omits `system_prompt`.
    handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://w_inherit".into()),
                role: Some("auditor".into()),
                prompt: Some("run w_inherit".into()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&parent_ctx),
        )
        .await
        .expect("spawn w_inherit");

    assert!(
        wait_until(Duration::from_secs(10), || {
            obs.lock().unwrap().len() == 3 && handle.list(None, false).is_empty()
        })
        .await,
        "timed out waiting for 3 inproc workers to finish (obs={}, active={:?})",
        obs.lock().unwrap().len(),
        handle.list(None, false)
    );

    let map = std::mem::take(&mut *obs.lock().unwrap());
    let expected_worker_sys = "Base contract.\n\nRole: worker. Execute assigned task.";
    let a = map.get("w_alpha").unwrap();
    assert_eq!(a.system_prompt, expected_worker_sys);
    assert!(!a.system_prompt.contains("Role: lead."));
    assert!(
        a.shell_out.lines().any(|l| l.trim() == dir_a_canon.to_string_lossy()),
        "w_alpha pwd mismatch:\n{}",
        a.shell_out
    );
    assert!(a.fs_out.contains("seed-alpha"), "w_alpha fs_out={}", a.fs_out);
    assert_eq!(std::fs::read_to_string(dir_a.join("who.txt")).unwrap(), "w_alpha:task-a:dev:none");

    let b = map.get("w_beta").unwrap();
    assert_eq!(b.system_prompt, expected_worker_sys);
    assert!(!b.system_prompt.contains("Role: lead."));
    assert!(
        b.shell_out.lines().any(|l| l.trim() == dir_b_canon.to_string_lossy()),
        "w_beta pwd mismatch:\n{}",
        b.shell_out
    );
    assert!(b.fs_out.contains("seed-beta"), "w_beta fs_out={}", b.fs_out);
    assert_eq!(std::fs::read_to_string(dir_b.join("who.txt")).unwrap(), "w_beta:task-b:dev:none");

    let inh = map.get("w_inherit").unwrap();
    assert_eq!(inh.system_prompt, "Base contract.\n\nRole: auditor.");
    assert!(!inh.system_prompt.contains("Role: lead."));
    assert!(
        inh.shell_out.lines().any(|l| l.trim() == lead_canon.to_string_lossy()),
        "w_inherit must inherit parent cwd ({}), got:\n{}",
        lead_canon.display(),
        inh.shell_out
    );
    assert!(inh.fs_out.contains("seed-lead"), "w_inherit fs_out={}", inh.fs_out);
    assert_eq!(std::fs::read_to_string(lead_dir.join("who.txt")).unwrap(), "w_inherit:::none");

    // Parent context and host process cwd remain untouched.
    assert_eq!(parent_ctx.system_prompt(), lead_prompt);
    assert_eq!(std::env::current_dir().unwrap(), host_cwd_before);

    // Each inproc child received its own rebound `oop.tape` instance with its own principal and
    // cleared parent tape path/resume; `lead`'s tape received zero child events or shutdown.
    let tapes: Vec<RecordedTapeInstance> = recorded_tape_log()
        .lock()
        .unwrap()
        .iter()
        .filter(|t| t.run_id == run_id)
        .cloned()
        .collect();
    let lead_tape = tapes.iter().find(|t| t.agent_id == "lead").expect("lead tape");
    assert!(
        lead_tape.events.is_empty(),
        "child events must not bleed into lead's tape: {:?}",
        lead_tape.events
    );
    for wid in ["w_alpha", "w_beta", "w_inherit"] {
        let wt = tapes
            .iter()
            .find(|t| t.agent_id == wid)
            .unwrap_or_else(|| panic!("missing rebound tape instance for {wid}; saw {tapes:?}"));
        assert_eq!(wt.host_principal.as_deref(), Some(wid));
        assert_eq!(wt.config.get("session"), Some(&json!(wid)));
        assert_eq!(wt.config.get("prune"), Some(&json!(false)));
        assert_eq!(wt.config.get("restore_on_turn_start"), Some(&json!(false)));
        assert!(wt.config.get("resume").is_none(), "{wid} inherited resume: {}", wt.config);
        assert!(wt.config.get("fork").is_none(), "{wid} inherited fork: {}", wt.config);
        assert!(wt.config.get("tape_path").is_none(), "{wid} inherited tape_path: {}", wt.config);
        assert_eq!(wt.env.get("IMP_PRINCIPAL").map(String::as_str), Some(wid));
        assert_eq!(wt.env.get("IMP_AGENT_ID").map(String::as_str), Some(wid));
        assert!(wt.events.contains(&"turn.start".to_string()), "{wid} events={:?}", wt.events);
        assert!(wt.events.contains(&"turn.done".to_string()), "{wid} events={:?}", wt.events);
        assert!(wt.events.contains(&"app.shutdown".to_string()), "{wid} events={:?}", wt.events);
    }

    parent_reloader.shutdown_all().await;
}

#[tokio::test]
async fn rpc_fs_plugin_rebinds_safe_fs_jail_for_provisioned_workspace_cwd() {
    use impromptu_core::EventQueue;
    use impromptu_turn::plugin::ExecPlugins;
    use impromptu_turn::ContextToolExt;
    use tokio_util::sync::CancellationToken;

    ensure_test_rpc_builtins_registered();
    let tmp = tempfile::tempdir().unwrap();
    let lead_dir = tmp.path().join("lead");
    let ws_a = tmp.path().join("ws_a");
    std::fs::create_dir_all(&lead_dir).unwrap();
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::write(lead_dir.join("lead_only.txt"), "lead-secret").unwrap();
    std::fs::write(ws_a.join("note.txt"), "hello-ws").unwrap();

    let mut fs_spec = impromptu_fs::builtin_plugin_spec(&impromptu_fs::Fs::in_dir(&lead_dir), None)
        .expect("jailed fs spec");
    fs_spec.cwd = lead_dir.clone();
    let mut exec = ExecPlugins::from_specs(vec![fs_spec]);
    exec.prepare().await.unwrap();
    let reloader = exec.reload_handle();

    let mut parent = Context::default();
    exec.register(&mut parent);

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

    // Provisioned `workspace_cwd` rebinds SafeFs jail_roots and working_dir to `ws_a`.
    let mut ctx_ws = parent.fork();
    ctx_ws.set_trusted("workspace_cwd", json!(ws_a.to_string_lossy()));
    let got = call(&mut ctx_ws, "read_file", json!({"file_path": "note.txt"}))
        .await
        .expect("read relative note.txt inside rebound workspace_cwd");
    assert!(got.contains("hello-ws"), "got: {got}");
    call(
        &mut ctx_ws,
        "edit_file",
        json!({"file_path": "note.txt", "old_string": "hello-ws", "new_string": "edited-ws"}),
    )
    .await
    .expect("edit relative note.txt after read inside rebound workspace_cwd");
    assert_eq!(std::fs::read_to_string(ws_a.join("note.txt")).unwrap(), "edited-ws");

    let denied_lead = call(
        &mut ctx_ws,
        "read_file",
        json!({"file_path": lead_dir.join("lead_only.txt").to_string_lossy()}),
    )
    .await
    .expect_err("rebound workspace_cwd must not read parent lead_dir");
    assert!(!denied_lead.is_empty());

    // Arbitrary `spawn_cwd` shifts working_dir only and MUST NOT escape parent `lead_dir` jail.
    let mut ctx_spawn = parent.fork();
    ctx_spawn.set_trusted("spawn_cwd", json!(ws_a.to_string_lossy()));
    let denied_escape = call(&mut ctx_spawn, "read_file", json!({"file_path": "note.txt"}))
        .await
        .expect_err("spawn_cwd must not escape parent SafeFs jail");
    assert!(!denied_escape.is_empty());

    reloader.shutdown_all().await;
}

#[test]
fn swarm_embedded_manifest_includes_omnibox_contract_and_keeps_ui_out_of_crate() {
    let parsed: Value = impromptu_core::pkg::runtime::parse_toml_str(
        impromptu_swarm::SWARM_PLUGIN_TOML,
    )
    .expect("parse embedded swarm plugin.toml");
    assert_eq!(parsed["name"], json!(impromptu_swarm::PLUGIN_NAME));
    assert_eq!(parsed["ui"]["omnibox"]["enabled"], json!(true));
    assert!(
        parsed["ui"]["omnibox"]["node_tags"].as_array().is_some_and(|xs| xs.len() >= 4),
        "swarm plugin.toml must declare curated node_tags"
    );
    assert!(
        parsed["ui"]["omnibox"]["exclude_tags"].as_array().is_some_and(|xs| !xs.is_empty()),
        "swarm plugin.toml must declare exclude_tags"
    );
    if let Some(lib_rs) = option_env!("CARGO_MANIFEST_DIR")
        .map(|d| std::path::Path::new(d).join("src/lib.rs"))
        .filter(|p| p.is_file())
    {
        let raw_lib = std::fs::read_to_string(&lib_rs).expect("read packages/swarm/src/lib.rs");
        assert!(
            !raw_lib.contains("EMBEDDED_UI_ASSETS") && !raw_lib.contains("include_bytes!(\"../ui/"),
            "packages/swarm/src/lib.rs must keep compiled UI assets out of the plugin crate",
        );
    }
}

#[tokio::test]
async fn inproc_and_proc_spawn_applies_effort_token_job_and_allowed_peers_with_monotonic_clamping()
{
    use impromptu_core::{CancellationToken, Output};
    use impromptu_turn::{ChunkSink, Message, Model, ModelReply, ReasoningEffort, Turn};
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("economy_spawn.toml");
    std::fs::write(
        &cfg_path,
        r#"
[agents.worker]
effort = "medium"
token_job = "coding"
allowed_peers = ["lead", "peer_a"]
[agents.worker.config]
system_prompt = "Role: worker."
"#,
    )
    .unwrap();

    #[derive(Debug, Default)]
    struct Obs {
        trusted_effort: Option<String>,
        trusted_token_job: Option<String>,
        trusted_peers: Option<Vec<String>>,
    }

    struct CaptureModel(Arc<Mutex<BTreeMap<String, Option<ReasoningEffort>>>>);
    #[async_trait::async_trait]
    impl Model for CaptureModel {
        async fn complete(
            &self,
            _msgs: &[Message],
            _tools: &[Value],
            _on_chunk: ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            unreachable!("complete_with_effort should be called")
        }
        async fn complete_with_effort(
            &self,
            msgs: &[Message],
            _tools: &[Value],
            effort: Option<ReasoningEffort>,
            _cancel: CancellationToken,
            _on_chunk: ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            let key = msgs
                .iter()
                .rev()
                .find_map(|m| {
                    if m.content.contains("tag:w_narrow") {
                        Some("w_narrow".to_string())
                    } else if m.content.contains("tag:w_widen") {
                        Some("w_widen".to_string())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "unknown".into());
            self.0.lock().unwrap().insert(key, effort);
            reply_text("done")
        }
    }

    let model_obs = Arc::new(Mutex::new(BTreeMap::<String, Option<ReasoningEffort>>::new()));
    let ctx_obs = Arc::new(Mutex::new(BTreeMap::<String, Obs>::new()));
    let mut parent_ctx = Context::with_model(Arc::new(CaptureModel(Arc::clone(&model_obs))));
    parent_ctx.set_trusted("role", json!("lead"));
    parent_ctx.set_trusted("principal", json!("lead"));
    parent_ctx.set_trusted("agent_id", json!("lead"));
    parent_ctx.set_trusted("effort", json!("medium"));
    parent_ctx.set_trusted("allowed_peers", json!(["lead", "peer_a", "w_narrow", "w_widen"]));
    let co = Arc::clone(&ctx_obs);
    parent_ctx.on("probe", ["step.done"], move |inp, _| {
        let co = Arc::clone(&co);
        async move {
            if let Some(c) = inp.ctx() {
                let t = c.trusted();
                let pid = t.get("principal").and_then(Value::as_str).unwrap_or("?").to_string();
                let trusted_effort = t.get("effort").and_then(Value::as_str).map(str::to_string);
                let trusted_token_job =
                    t.get("token_job").and_then(Value::as_str).map(str::to_string);
                let trusted_peers = t.get("allowed_peers").and_then(Value::as_array).map(|xs| {
                    xs.iter().filter_map(|v| v.as_str().map(str::to_string)).collect::<Vec<_>>()
                });
                co.lock()
                    .unwrap()
                    .insert(pid, Obs { trusted_effort, trusted_token_job, trusted_peers });
            }
            Ok(Output::default())
        }
    });
    parent_ctx.install(&Turn::default()).unwrap();

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        config_path: Some(cfg_path.clone()),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    parent_ctx.install(&spawn).unwrap();
    handle.sync_context(&parent_ctx);

    // 1. Spawn `w_narrow` with narrower `effort = "low"`, `token_job = "scouting"`, `allowed_peers = ["lead"]`.
    let out_narrow = handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://w_narrow".into()),
                role: Some("worker".into()),
                effort: Some(ReasoningEffort::Low),
                token_job: Some(impromptu_turn::TokenJob::Scouting),
                allowed_peers: Some(vec!["lead".into(), "not_in_parent".into()]),
                prompt: Some("tag:w_narrow".into()),
                keep_alive: Some(true),
                ..Default::default()
            },
            Some(&parent_ctx),
        )
        .await
        .expect("spawn w_narrow");
    assert_eq!(out_narrow["effort"], json!("low"));
    assert_eq!(out_narrow["token_job"], json!("scouting"));
    assert_eq!(out_narrow["allowed_peers"], json!(["lead"]));

    // 2. Spawn `w_widen` requesting `effort = "high"` & `allowed_peers = ["peer_a", "rogue"]` ->
    //    clamped to parent/role ceiling `medium` and intersection `["peer_a"]`.
    let out_widen = handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://w_widen".into()),
                role: Some("worker".into()),
                effort: Some(ReasoningEffort::High),
                allowed_peers: Some(vec!["peer_a".into(), "rogue".into()]),
                prompt: Some("tag:w_widen".into()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&parent_ctx),
        )
        .await
        .expect("spawn w_widen");
    assert_eq!(out_widen["effort"], json!("medium"));
    assert_eq!(out_widen["token_job"], json!("coding"));
    assert_eq!(out_widen["allowed_peers"], json!(["peer_a"]));

    assert!(
        wait_until(Duration::from_secs(5), || {
            let g = ctx_obs.lock().unwrap();
            let m = model_obs.lock().unwrap();
            g.contains_key("w_narrow")
                && g.contains_key("w_widen")
                && m.contains_key("w_narrow")
                && m.contains_key("w_widen")
        })
        .await,
        "timed out waiting for inproc workers: ctx_obs={:?} model_obs={:?}",
        *ctx_obs.lock().unwrap(),
        *model_obs.lock().unwrap()
    );

    {
        let m = model_obs.lock().unwrap();
        assert_eq!(m["w_narrow"], Some(ReasoningEffort::Low));
        assert_eq!(m["w_widen"], Some(ReasoningEffort::Medium));
    }

    {
        let map = ctx_obs.lock().unwrap();
        let n = &map["w_narrow"];
        assert_eq!(n.trusted_effort.as_deref(), Some("low"));
        assert_eq!(n.trusted_token_job.as_deref(), Some("scouting"));
        assert_eq!(n.trusted_peers.as_deref(), Some(&["lead".to_string()][..]));

        let w = &map["w_widen"];
        assert_eq!(w.trusted_effort.as_deref(), Some("medium"));
        assert_eq!(w.trusted_token_job.as_deref(), Some("coding"));
        assert_eq!(w.trusted_peers.as_deref(), Some(&["peer_a".to_string()][..]));
    }

    // 3. `allowed_peers` enforcement on `deliver_uri_event_with_ctx` from child context:
    //    `w_narrow` can message `agent://lead` (in `allowed_peers`) and fails closed on `agent://peer_a`.
    let mut narrow_ctx = Context::default();
    narrow_ctx.set_trusted("principal", json!("w_narrow"));
    narrow_ctx.set_trusted("allowed_peers", json!(["lead"]));
    let err = handle
        .deliver_uri_event_with_ctx(
            Some(&narrow_ctx),
            "agent://peer_a",
            impromptu_core::Event::new("agent.message", json!({ "text": "hi" })),
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("allowed_peers") || err.contains("denied") || err.contains("not allowed"),
        "expected peer ACL error, got: {err}"
    );

    // 4. `proc://` spawn writes `effort`, `token_job`, and `allowed_peers` into `--config` overlay.
    let proc_dir = tmp.path().join("proc_overlay_ws");
    std::fs::create_dir_all(&proc_dir).unwrap();
    let argv_dump = proc_dir.join("argv.txt");
    let overlay_copy = proc_dir.join("overlay_copy.toml");
    let fake_imp = proc_dir.join("fake_imp.sh");
    std::fs::write(
        &fake_imp,
        format!(
            r#"#!/bin/sh
printf '%s\n' "$@" > "{0}"
prev=""
for a in "$@"; do
  if [ "$prev" = "--config" ]; then
    cp "$a" "{1}.tmp" && mv "{1}.tmp" "{1}"
  fi
  prev="$a"
done
"#,
            argv_dump.display(),
            overlay_copy.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_imp, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut proc_spawn_cfg = SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: proc_dir.clone(),
        config_path: Some(cfg_path.clone()),
        imp_binary: fake_imp,
        ..SpawnConfig::default()
    };
    proc_spawn_cfg.state_dir = Some(proc_dir.join("state"));
    let proc_spawn = Spawn::new(proc_spawn_cfg);
    let proc_handle = proc_spawn.handle();
    let _ = proc_handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("proc://p_overlay".into()),
                role: Some("worker".into()),
                cwd: Some(proc_dir.to_string_lossy().into_owned()),
                effort: Some(ReasoningEffort::Low),
                token_job: Some(impromptu_turn::TokenJob::Scouting),
                allowed_peers: Some(vec!["lead".into()]),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&parent_ctx),
        )
        .await
        .expect("spawn proc://p_overlay");
    assert!(
        wait_until(Duration::from_secs(5), || overlay_copy.is_file()).await,
        "timed out waiting for proc:// overlay copy"
    );
    let overlay_txt = std::fs::read_to_string(&overlay_copy).unwrap();
    let overlay_val: Value = impromptu_core::pkg::runtime::parse_toml_str(&overlay_txt).unwrap();
    assert_eq!(overlay_val["turn"]["effort"], json!("low"));
    assert_eq!(overlay_val["turn"]["token_job"], json!("scouting"));
    assert_eq!(overlay_val["spawn"]["allowed_peers"], json!(["lead"]));
    proc_handle.shutdown_all().await;

    // 5. P1-1: spoofable trailing segment on unregistered `unix://` / `https://` URIs must fail
    //    closed when caller has `allowed_peers = ["lead"]` (only registered endpoints match).
    for spoofed_uri in ["unix:///tmp/untrusted/lead.sock", "https://example.invalid/hooks/lead"] {
        let err = handle
            .deliver_uri_event_with_ctx(
                Some(&narrow_ctx),
                spoofed_uri,
                impromptu_core::Event::new("agent.message", json!({ "text": "hi" })),
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("allowed_peers") || err.contains("unregistered endpoint"),
            "expected unregistered URI ACL denial for {spoofed_uri}, got: {err}"
        );
    }

    // 6. P1-4: `agent://` canonicalization & multi-role ACL checks.
    assert_eq!(
        impromptu_swarm::normalize_allowed_peers_list(
            &["agent://lead".into(), "Role:Reviewer".into()],
            "test.allowed_peers",
        )
        .unwrap(),
        vec!["lead", "role:reviewer"]
    );
    assert!(impromptu_swarm::is_peer_allowed_roles(&["lead".into()], "agent://lead", &[],));
    assert!(impromptu_swarm::is_peer_allowed_roles(
        &["role:reviewer".into()],
        "worker2",
        &["worker".into(), "reviewer".into()],
    ));

    // 7. P1-3: `[plugins.turn] effort` participates in monotonic ceiling clamping on both
    //    `resolve_role_spawn_bounds` and `TurnRuntime::from_config_path` + `proc://` overlay.
    let pt_dir = tmp.path().join("plugins_turn_ceiling");
    std::fs::create_dir_all(&pt_dir).unwrap();
    let pt_cfg = pt_dir.join("config.toml");
    std::fs::write(
        &pt_cfg,
        r#"
[turn]
effort = "high"

[plugins.turn]
effort = "low"
token_job = "scouting"
"#,
    )
    .unwrap();
    let pt_root: Value = impromptu_core::pkg::runtime::parse_toml_str(
        &std::fs::read_to_string(&pt_cfg).unwrap(),
    )
    .unwrap();
    let pt_bounds = impromptu_swarm::resolve_role_spawn_bounds(&pt_root, &pt_cfg, None).unwrap();
    assert_eq!(pt_bounds.effort, Some(ReasoningEffort::Low));
    assert_eq!(pt_bounds.token_job, Some(impromptu_turn::TokenJob::Scouting));
    let pt_rt = impromptu_turn::TurnRuntime::from_config_path(Some(&pt_cfg));
    assert_eq!(pt_rt.config.effort, Some(ReasoningEffort::Low));

    let pt_overlay_copy = pt_dir.join("overlay_copy.toml");
    let pt_fake_imp = pt_dir.join("fake_imp.sh");
    std::fs::write(
        &pt_fake_imp,
        format!(
            r#"#!/bin/sh
prev=""
for a in "$@"; do
  if [ "$prev" = "--config" ]; then
    cp "$a" "{0}.tmp" && mv "{0}.tmp" "{0}"
  fi
  prev="$a"
done
"#,
            pt_overlay_copy.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&pt_fake_imp, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let pt_high_base = pt_dir.join("high_base.toml");
    std::fs::write(
        &pt_high_base,
        r#"
[plugins.turn]
effort = "high"
"#,
    )
    .unwrap();
    let mut pt_spawn_cfg = SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: pt_dir.clone(),
        config_path: Some(pt_high_base.clone()),
        imp_binary: pt_fake_imp,
        ..SpawnConfig::default()
    };
    pt_spawn_cfg.state_dir = Some(pt_dir.join("state"));
    let pt_spawn = Spawn::new(pt_spawn_cfg);
    let pt_handle = pt_spawn.handle();
    let _ = pt_handle
        .tool_spawn(AgentSpawnArgs {
            target: Some("proc://p_pt_low".into()),
            cwd: Some(pt_dir.to_string_lossy().into_owned()),
            effort: Some(ReasoningEffort::Low),
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .expect("spawn proc://p_pt_low");
    assert!(
        wait_until(Duration::from_secs(5), || pt_overlay_copy.is_file()).await,
        "timed out waiting for proc://p_pt_low overlay copy"
    );
    let pt_child_rt = impromptu_turn::TurnRuntime::from_config_path(Some(&pt_overlay_copy));
    assert_eq!(pt_child_rt.config.effort, Some(ReasoningEffort::Low));
    pt_handle.shutdown_all().await;

    handle.shutdown_all().await;
}

#[tokio::test]
async fn proc_spawn_strips_credentialed_store_uri_from_argv_into_env() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let cfg_path = dir.join("config.toml");
    std::fs::write(&cfg_path, "[store]\nbackend = \"postgres\"\n").unwrap();
    let dump_path = dir.join("child_dump.txt");
    let fake_imp = dir.join("fake_imp.sh");
    write_exec_script(
        &fake_imp,
        &format!(
            "#!/bin/sh\n\
             {{\n\
               printf 'ARGV:'; for a in \"$@\"; do printf ' [%s]' \"$a\"; done; printf '\\n'\n\
               printf 'TARGET=%s\\n' \"${{IMP_STORE_TARGET:-}}\"\n\
             }} > '{}.tmp'\n\
             mv '{}.tmp' '{}'\n",
            dump_path.display(),
            dump_path.display(),
            dump_path.display(),
        ),
    );

    let secret = "s3cr3t_pg_argv_pw_452";
    let pg_url = format!("postgres://imp:{secret}@127.0.0.1:55439/app?sslmode=verify-full");
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: dir.clone(),
        config_path: Some(cfg_path.clone()),
        state_dir: Some(dir.join("state")),
        imp_binary: fake_imp.clone(),
        default_process_args: vec![
            "--state".into(),
            pg_url.clone(),
            "--timeout".into(),
            "60".into(),
        ],
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    let _ = handle
        .tool_spawn(AgentSpawnArgs {
            target: Some("proc://w_pg_secret".into()),
            role: Some("worker".into()),
            cwd: Some(dir.to_string_lossy().into_owned()),
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .expect("spawn proc://w_pg_secret");
    assert!(
        wait_until(Duration::from_secs(5), || dump_path.is_file()).await,
        "timed out waiting for child_dump.txt"
    );
    let dumped = std::fs::read_to_string(&dump_path).unwrap();
    let argv_line = dumped.lines().find(|l| l.starts_with("ARGV:")).unwrap();
    let target_line = dumped.lines().find(|l| l.starts_with("TARGET=")).unwrap();
    assert!(
        !argv_line.contains(secret) && !argv_line.contains("[--state]"),
        "credentialed --state leaked into child argv: {argv_line}"
    );
    assert!(argv_line.contains("[--timeout] [60]"), "{argv_line}");
    assert!(argv_line.contains(&format!("[--config] [{}]", cfg_path.display())), "{argv_line}");
    assert_eq!(target_line, format!("TARGET={pg_url}"));

    // Overlay child config path also strips credentialed --state.
    std::fs::remove_file(&dump_path).unwrap();
    let _ = handle
        .tool_spawn(AgentSpawnArgs {
            target: Some("proc://w_pg_overlay".into()),
            role: Some("worker".into()),
            cwd: Some(dir.to_string_lossy().into_owned()),
            system_prompt: Some("overlay worker".into()),
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .expect("spawn proc://w_pg_overlay");
    assert!(wait_until(Duration::from_secs(5), || dump_path.is_file()).await);
    let ov_dump = std::fs::read_to_string(&dump_path).unwrap();
    let ov_argv = ov_dump.lines().find(|l| l.starts_with("ARGV:")).unwrap();
    assert!(!ov_argv.contains(secret) && !ov_argv.contains("[--state]"), "{ov_argv}");
    handle.shutdown_all().await;

    // SQLite --state remains intact in argv.
    std::fs::remove_file(&dump_path).unwrap();
    let sqlite_path = dir.join("store.db");
    let sq_spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: dir.clone(),
        config_path: Some(cfg_path.clone()),
        state_dir: Some(dir.join("state_sq")),
        imp_binary: fake_imp.clone(),
        default_process_args: vec!["--state".into(), sqlite_path.to_string_lossy().into_owned()],
        ..SpawnConfig::default()
    });
    let sq_handle = sq_spawn.handle();
    let _ = sq_handle
        .tool_spawn(AgentSpawnArgs {
            target: Some("proc://w_sq".into()),
            cwd: Some(dir.to_string_lossy().into_owned()),
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .expect("spawn proc://w_sq");
    assert!(wait_until(Duration::from_secs(5), || dump_path.is_file()).await);
    let sq_dump = std::fs::read_to_string(&dump_path).unwrap();
    assert!(
        sq_dump.contains(&format!("[--state] [{}]", sqlite_path.display())),
        "SQLite --state must remain in argv: {sq_dump}"
    );
    sq_handle.shutdown_all().await;

    // Credentialed --states (and hidden 1-release --stores alias) fail closed without leaking.
    for (idx, flag) in ["--states", "--stores"].into_iter().enumerate() {
        let bad_stores_spawn = Spawn::new(SpawnConfig {
            self_principal: "lead".into(),
            is_lead: true,
            cwd: dir.clone(),
            config_path: Some(cfg_path.clone()),
            state_dir: Some(dir.join(format!("state_bad_{idx}"))),
            imp_binary: fake_imp.clone(),
            default_process_args: vec![flag.into(), format!("alt={pg_url}")],
            ..SpawnConfig::default()
        });
        let bad_handle = bad_stores_spawn.handle();
        let err = bad_handle
            .tool_spawn(AgentSpawnArgs {
                target: Some(format!("proc://w_bad_{idx}")),
                cwd: Some(dir.to_string_lossy().into_owned()),
                keep_alive: Some(false),
                ..Default::default()
            })
            .await
            .expect_err("credentialed --states/--stores must fail closed");
        assert!(!err.contains(secret), "{flag} error leaked secret: {err}");
        bad_handle.shutdown_all().await;
    }
}

#[tokio::test]
async fn m1_3d1_proc_spawn_rewrites_store_args_to_origin_and_scrubs_primary_env() {
    use impromptu_swarm::{
        BeforeSpawnPatch, DeployStoreBinding, SpawnExtension, StoreAccessMode,
    };

    // Store-free build preserves StoreAccessMode & DeployStoreBinding helper parity.
    assert_eq!(StoreAccessMode::Ro.as_str(), "ro");
    assert_eq!(StoreAccessMode::Rw.as_str(), "rw");
    assert!(StoreAccessMode::Ro.is_read_only());
    assert!(!StoreAccessMode::Rw.is_read_only());
    assert!(!DeployStoreBinding::default().mirrors_children());
    let rw_opt_in = DeployStoreBinding {
        mode: StoreAccessMode::Rw,
        mirror_children: Some(true),
        ..Default::default()
    };
    assert!(rw_opt_in.mirrors_children());
    assert!(!rw_opt_in.mirrors_children_with_mode(StoreAccessMode::Ro));
    assert!(
        !DeployStoreBinding {
            mode: StoreAccessMode::Ro,
            mirror_children: Some(true),
            ..Default::default()
        }
        .mirrors_children()
    );

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let personal_db = dir.join("personal.db");
    let team_a_db = dir.join("team-a.db");
    let team_b_db = dir.join("team-b.db");
    let cfg_path = dir.join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[stores.personal]\npath = \"{}\"\nprimary = true\n\n\
             [stores.team-a]\npath = \"{}\"\n\n\
             [stores.team-b]\npath = \"{}\"\n",
            personal_db.display(),
            team_a_db.display(),
            team_b_db.display(),
        ),
    )
    .unwrap();
    let dump_path = dir.join("dump.txt");
    let fake_imp = dir.join("fake_imp.sh");
    write_exec_script(
        &fake_imp,
        &format!(
            "#!/bin/sh\n\
             {{\n\
               printf 'ARGV:'; for a in \"$@\"; do printf ' [%s]' \"$a\"; done; printf '\\n'\n\
               printf 'TARGET_SET=%s\\n' \"${{IMP_STORE_TARGET+yes}}\"\n\
               printf 'TARGET=%s\\n' \"${{IMP_STORE_TARGET:-}}\"\n\
               printf 'PATH_SET=%s\\n' \"${{IMP_STORE_PATH+yes}}\"\n\
               printf 'SOCK_SET=%s\\n' \"${{IMP_STORE_SOCKET+yes}}\"\n\
               printf 'SOCK_BE_SET=%s\\n' \"${{IMP_STORE_SOCKET_BACKEND+yes}}\"\n\
               printf 'SCOPE_SET=%s\\n' \"${{IMP_STORE_SCOPE+yes}}\"\n\
               printf 'AUTH_SCOPE_SET=%s\\n' \"${{IMP_STORE_AUTH_SCOPE+yes}}\"\n\
               printf 'SIBLINGS_SET=%s\\n' \"${{IMP_STORE_ALLOWED_SIBLINGS+yes}}\"\n\
               printf 'PROOTS_SET=%s\\n' \"${{IMP_STORE_PLUGIN_ROOTS+yes}}\"\n\
               printf 'PG_URL_SET=%s\\n' \"${{IMP_POSTGRES_URL+yes}}\"\n\
               printf 'PG_DIRECT_SET=%s\\n' \"${{IMP_POSTGRES_DIRECT_URL+yes}}\"\n\
               printf 'PG_DB_SET=%s\\n' \"${{IMP_POSTGRES_DATABASE+yes}}\"\n\
               printf 'PG_TARGET_SET=%s\\n' \"${{IMP_POSTGRES_TARGET+yes}}\"\n\
               printf 'PG_SCOPE_SET=%s\\n' \"${{IMP_POSTGRES_SCOPE+yes}}\"\n\
               printf 'PG_SCHEMA_SET=%s\\n' \"${{IMP_POSTGRES_SCHEMA+yes}}\"\n\
               printf 'CUSTOM_URL_SET=%s\\n' \"${{IMP_CUSTOMDB_URL+yes}}\"\n\
               printf 'CUSTOM_DB_SET=%s\\n' \"${{IMP_CUSTOMDB_DATABASE+yes}}\"\n\
               printf 'STORE_BIN=%s\\n' \"${{IMP_STORE_BIN:-}}\"\n\
               printf 'PG_STORE_BIN=%s\\n' \"${{IMP_POSTGRES_STORE_BIN:-}}\"\n\
               printf 'AUTH_SET=%s\\n' \"${{IMP_STORE_AUTH_TOKEN+yes}}\"\n\
               printf 'AUTH=%s\\n' \"${{IMP_STORE_AUTH_TOKEN:-}}\"\n\
               printf 'ORIGIN=%s\\n' \"${{IMP_ORIGIN_STORE_ALIAS:-}}\"\n\
               printf 'PARENT=%s\\n' \"${{IMP_PARENT_AGENT_ID:-}}\"\n\
             }} > '{}.tmp'\n\
             mv '{}.tmp' '{}'\n",
            dump_path.display(),
            dump_path.display(),
            dump_path.display(),
        ),
    );

    let mut default_env = std::collections::BTreeMap::new();
    default_env.insert("IMP_STORE_TARGET".into(), personal_db.to_string_lossy().into_owned());
    default_env.insert("IMP_STORE_PATH".into(), personal_db.to_string_lossy().into_owned());
    default_env.insert("IMP_STORE_SOCKET".into(), "/tmp/personal.sock".into());
    default_env.insert("IMP_STORE_SOCKET_BACKEND".into(), "sqlite".into());
    default_env.insert("IMP_STORE_SCOPE".into(), "personal-scope".into());
    default_env.insert("IMP_STORE_AUTH_SCOPE".into(), "personal-auth-scope".into());
    default_env.insert("IMP_STORE_ALLOWED_SIBLINGS".into(), "personal-sib".into());
    default_env.insert("IMP_STORE_PLUGIN_ROOTS".into(), "/tmp/personal-plugins".into());
    default_env.insert("IMP_POSTGRES_URL".into(), "postgres://u:pw@127.0.0.1/personal".into());
    default_env.insert("IMP_POSTGRES_DIRECT_URL".into(), "postgres://u:pw@127.0.0.1/direct".into());
    default_env.insert("IMP_POSTGRES_DATABASE".into(), "personal".into());
    default_env.insert("IMP_POSTGRES_TARGET".into(), "personal-tgt".into());
    default_env.insert("IMP_POSTGRES_SCOPE".into(), "personal-pg-scope".into());
    default_env.insert("IMP_POSTGRES_SCHEMA".into(), "personal_schema".into());
    default_env.insert("IMP_STORE_BIN".into(), "/opt/bin/impromptu-store".into());
    default_env.insert("IMP_POSTGRES_STORE_BIN".into(), "/opt/bin/impromptu-pg-store".into());
    default_env.insert("IMP_STORE_AUTH_TOKEN".into(), "personal-default-tok".into());

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: dir.clone(),
        config_path: Some(cfg_path.clone()),
        state_dir: Some(dir.join("state")),
        imp_binary: fake_imp.clone(),
        default_env,
        default_process_args: vec![
            "--state".into(),
            personal_db.to_string_lossy().into_owned(),
            "--states".into(),
            format!("team-a:agent:alice--lead={}", team_a_db.display()),
            format!("--states=team-b={}", team_b_db.display()),
            "--timeout".into(),
            "45".into(),
        ],
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    let stores_map = json!({
        "personal": {
            "path": personal_db.to_string_lossy(),
            "primary": true,
            "mode": "rw",
            "profile": "personal",
            "remote": false,
            "store_uid": "11111111111111111111111111111111"
        },
        "team-a": {
            "principal": "agent:alice--lead",
            "path": team_a_db.to_string_lossy(),
            "primary": false,
            "mode": "rw",
            "profile": "shared",
            "remote": false,
            "store_uid": "22222222222222222222222222222222"
        },
        "team-b": {
            "path": team_b_db.to_string_lossy(),
            "primary": false,
            "mode": "ro",
            "profile": "shared",
            "remote": true,
            "store_uid": "33333333333333333333333333333333"
        }
    });

    // 1. Personal turn: keeps only personal --state; strips both --states <v> and --states=<v>.
    let mut personal_ctx = Context::default();
    personal_ctx.set_trusted("stores", stores_map.clone());
    personal_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "personal",
            "origin_profile": "personal",
            "allowed_read": ["personal", "team-a", "team-b"],
            "allowed_write": ["personal"],
        }),
    );
    handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("proc://w_personal".into()),
                cwd: Some(dir.to_string_lossy().into_owned()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&personal_ctx),
        )
        .await
        .expect("spawn personal child");
    assert!(wait_until(Duration::from_secs(5), || dump_path.is_file()).await);
    let p_dump = std::fs::read_to_string(&dump_path).unwrap();
    let p_argv = p_dump.lines().find(|l| l.starts_with("ARGV:")).unwrap();
    assert!(
        p_argv.contains(&format!("[--state] [{}]", personal_db.display())),
        "personal child must receive personal --state: {p_argv}"
    );
    assert!(
        !p_argv.contains("--states")
            && !p_argv.contains("team-a")
            && !p_argv.contains("team-b"),
        "personal child must not inherit --states siblings: {p_argv}"
    );
    assert!(p_argv.contains("[--timeout] [45]"), "{p_argv}");
    assert!(p_dump.contains("AUTH_SET=\n"), "default_env auth token must stay stripped: {p_dump}");
    assert!(p_dump.lines().any(|l| l == "PARENT=lead"), "{p_dump}");
    // Overlay config (when base config declares multiple stores) must omit sibling stores.
    let p_overlay = dir.join("state/w_personal/child.config.toml");
    assert!(p_overlay.is_file(), "expected narrowed child overlay config: {p_argv}");
    assert!(
        !dir.join("state/store").exists(),
        "primary spawn must not create state/store namespace"
    );
    let p_ov_txt = std::fs::read_to_string(&p_overlay).unwrap();
    assert!(
        !p_ov_txt.contains("team-a") && !p_ov_txt.contains("team-b"),
        "personal overlay leaked sibling stores: {p_ov_txt}"
    );

    // 2. Non-primary team-a turn (with hook_env attempting to pass personal token/target and
    //    ext_env NOT supplying a team-a token): rewrites --state strictly to team-a and strips
    //    personal's IMP_STORE_* env vars.
    let mut hook_ctx = Context::default();
    hook_ctx.on("inject_hook_tok", [impromptu_swarm::EVENT_SPAWN_BEFORE], |inp, _| async move {
        let p = inp.event.payload["principal"].as_str().unwrap_or("");
        let mut out = Output::default();
        out.state_patch.insert(
            format!("{}{p}", impromptu_swarm::STATE_SPAWN_ENV_PREFIX),
            Some(json!({
                "IMP_STORE_AUTH_TOKEN": "personal-hook-tok",
                "IMP_STORE_TARGET": "/tmp/personal-hook.db",
            })),
        );
        Ok(out)
    });
    handle.sync_context(&hook_ctx);

    let mut team_ctx = Context::default();
    team_ctx.set_trusted("stores", stores_map.clone());
    team_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
        }),
    );
    std::fs::remove_file(&dump_path).unwrap();
    handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("proc://w_team_a".into()),
                cwd: Some(dir.to_string_lossy().into_owned()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&team_ctx),
        )
        .await
        .expect("spawn team-a child");
    assert!(wait_until(Duration::from_secs(5), || dump_path.is_file()).await);
    let t_dump = std::fs::read_to_string(&dump_path).unwrap();
    let t_argv = t_dump.lines().find(|l| l.starts_with("ARGV:")).unwrap();
    assert!(
        t_argv.contains(&format!("[--state] [{}]", team_a_db.display())),
        "team-a child must receive team-a --state: {t_argv}"
    );
    assert!(
        !t_argv.contains("--states")
            && !t_argv.contains("personal.db")
            && !t_argv.contains("team-b"),
        "team-a child must not inherit personal or team-b args: {t_argv}"
    );
    for expected in [
        "TARGET_SET=",
        "PATH_SET=",
        "SOCK_SET=",
        "SOCK_BE_SET=",
        "SCOPE_SET=",
        "AUTH_SCOPE_SET=",
        "SIBLINGS_SET=",
        "PROOTS_SET=",
        "PG_URL_SET=",
        "PG_DIRECT_SET=",
        "PG_DB_SET=",
        "PG_TARGET_SET=",
        "PG_SCOPE_SET=",
        "PG_SCHEMA_SET=",
        "STORE_BIN=/opt/bin/impromptu-store",
        "PG_STORE_BIN=/opt/bin/impromptu-pg-store",
        "AUTH_SET=",
        "ORIGIN=team-a",
        "PARENT=alice--lead",
    ] {
        assert!(
            t_dump.lines().any(|l| l == expected),
            "expected '{expected}' in team-a child env dump:\n{t_dump}"
        );
    }
    let t_overlay = dir
        .join("state/store/team-a/u-22222222222222222222222222222222/w_team_a/child.config.toml");
    assert!(t_overlay.is_file(), "expected narrowed team-a child overlay config: {t_argv}");
    assert!(
        !dir.join("state/w_team_a").exists(),
        "non-primary team-a spawn must not create primary state/w_team_a"
    );
    let t_ov_txt = std::fs::read_to_string(&t_overlay).unwrap();
    assert!(
        !t_ov_txt.contains("personal.db") && !t_ov_txt.contains("team-b"),
        "team-a overlay leaked personal/sibling stores: {t_ov_txt}"
    );
    assert!(
        t_ov_txt.contains("profile = \"shared\""),
        "team-a overlay must preserve shared profile: {t_ov_txt}"
    );

    // 3. Background spawn (caller_ctx = None) even after syncing a team-a base_ctx stays on
    //    primary personal (never misrouted onto team-a).
    handle.sync_context(&team_ctx);
    std::fs::remove_file(&dump_path).unwrap();
    handle
        .tool_spawn(AgentSpawnArgs {
            target: Some("proc://w_bg".into()),
            cwd: Some(dir.to_string_lossy().into_owned()),
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .expect("spawn background child");
    assert!(wait_until(Duration::from_secs(5), || dump_path.is_file()).await);
    let bg_dump = std::fs::read_to_string(&dump_path).unwrap();
    let bg_argv = bg_dump.lines().find(|l| l.starts_with("ARGV:")).unwrap();
    assert!(
        bg_argv.contains(&format!("[--state] [{}]", personal_db.display()))
            && !bg_argv.contains("--states")
            && !bg_argv.contains("team-a"),
        "background spawn must stay on primary personal: {bg_argv}"
    );

    // 4. Malformed turn_store fails closed, and --state=<v> + credentialed primary never leaks
    //    into a team-a child (nor does a credentialed team-a URI enter argv).
    let mut bad_ctx = Context::default();
    bad_ctx.set_trusted("stores", stores_map);
    bad_ctx.set_trusted("turn_store", json!({ "origin_alias": "unknown-store" }));
    assert!(
        handle
            .tool_spawn_with_ctx(
                AgentSpawnArgs {
                    target: Some("proc://w_unknown".into()),
                    cwd: Some(dir.to_string_lossy().into_owned()),
                    keep_alive: Some(false),
                    ..Default::default()
                },
                Some(&bad_ctx),
            )
            .await
            .is_err(),
        "unknown origin_alias must fail closed"
    );
    handle.shutdown_all().await;

    struct TeamTokenExt;
    #[async_trait::async_trait]
    impl SpawnExtension for TeamTokenExt {
        async fn before_spawn(
            &self,
            _parent: &str,
            _spec: &impromptu_swarm::ChildSpec,
            _child_depth: u32,
            _is_reload: bool,
        ) -> Result<BeforeSpawnPatch, String> {
            let mut env = std::collections::BTreeMap::new();
            env.insert("IMP_STORE_AUTH_TOKEN".into(), "team-a-scoped-tok".into());
            env.insert("IMP_ORIGIN_STORE_ALIAS".into(), "team-a".into());
            Ok(BeforeSpawnPatch { env, ..Default::default() })
        }
    }

    let pri_secret = "pri_pw_never_leak_99";
    let team_secret = "team_pw_env_only_88";
    let pri_url = format!("postgres://u:{pri_secret}@127.0.0.1:5432/personal");
    let team_url = format!("postgres://u:{team_secret}@team.example.com:5432/teama");
    let simple_cfg = dir.join("simple.toml");
    std::fs::write(&simple_cfg, "[store]\nbackend = \"postgres\"\n").unwrap();
    let eq_spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: dir.clone(),
        config_path: Some(simple_cfg),
        state_dir: Some(dir.join("state_eq")),
        imp_binary: fake_imp,
        default_process_args: vec![
            format!("--state={pri_url}"),
            format!("--store={pri_url}"),
            format!("--states=team-b={}", team_b_db.display()),
            format!("--stores=team-b={}", team_b_db.display()),
        ],
        ..SpawnConfig::default()
    });
    let eq_handle = eq_spawn.handle();
    eq_handle.set_extension(Some(Arc::new(TeamTokenExt)));
    let mut pg_team_ctx = Context::default();
    pg_team_ctx.set_trusted(
        "stores",
        json!({
            "personal": { "path": pri_url, "primary": true, "mode": "rw", "profile": "personal" },
            "team-a": { "path": team_url, "primary": false, "mode": "rw", "profile": "shared", "remote": true },
        }),
    );
    pg_team_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
        }),
    );
    std::fs::remove_file(&dump_path).unwrap();
    eq_handle
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("proc://w_team_pg".into()),
                cwd: Some(dir.to_string_lossy().into_owned()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&pg_team_ctx),
        )
        .await
        .expect("spawn credentialed team-a child");
    assert!(wait_until(Duration::from_secs(5), || dump_path.is_file()).await);
    let pg_dump = std::fs::read_to_string(&dump_path).unwrap();
    let pg_argv = pg_dump.lines().find(|l| l.starts_with("ARGV:")).unwrap();
    assert!(
        !pg_argv.contains(pri_secret)
            && !pg_argv.contains(team_secret)
            && !pg_argv.contains("--state") && !pg_argv.contains("--store"),
        "credentialed URI leaked into argv: {pg_argv}"
    );
    assert!(!pg_dump.contains(pri_secret), "primary secret leaked into team-a env: {pg_dump}");
    assert!(pg_dump.lines().any(|l| l == format!("TARGET={team_url}")), "{pg_dump}");
    assert!(pg_dump.lines().any(|l| l == "AUTH=team-a-scoped-tok"), "{pg_dump}");
    let pg_ov = dir.join("state_eq/store/team-a/unpinned/w_team_pg/child.config.toml");
    assert!(pg_ov.is_file(), "expected narrowed overlay for non-primary pg child: {pg_argv}");
    assert!(
        !dir.join("state_eq/w_team_pg").exists(),
        "non-primary pg spawn must not create primary state_eq/w_team_pg"
    );
    let txt = std::fs::read_to_string(&pg_ov).unwrap();
    assert!(!txt.contains(team_secret) && !txt.contains(pri_secret), "{txt}");

    // 5. spec.env cannot override IMP_STORE_* on a non-primary spawn, and generic
    //    IMP_<SCHEME>_{URL,DATABASE,...} for a custom primary URI scheme is scrubbed,
    //    while an untagged extension token is not forwarded to a non-primary child.
    struct UntaggedPrimaryTokenExt;
    #[async_trait::async_trait]
    impl SpawnExtension for UntaggedPrimaryTokenExt {
        async fn before_spawn(
            &self,
            _parent: &str,
            _spec: &impromptu_swarm::ChildSpec,
            _child_depth: u32,
            _is_reload: bool,
        ) -> Result<BeforeSpawnPatch, String> {
            let mut env = std::collections::BTreeMap::new();
            env.insert("IMP_STORE_AUTH_TOKEN".into(), "untagged-primary-tok".into());
            env.insert("IMP_PARENT_AGENT_ID".into(), "spoof-parent".into());
            Ok(BeforeSpawnPatch { env, ..Default::default() })
        }
    }
    eq_handle.set_extension(Some(Arc::new(UntaggedPrimaryTokenExt)));
    let mut custom_ctx = Context::default();
    custom_ctx.set_trusted(
        "stores",
        json!({
            "personal": { "path": "customdb://proj/personal", "primary": true, "mode": "rw", "profile": "personal" },
            "team-a": { "principal": "agent:alice--custom", "path": team_a_db.to_string_lossy(), "primary": false, "mode": "rw", "profile": "shared" },
        }),
    );
    custom_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
        }),
    );
    let mut spec_env = std::collections::BTreeMap::new();
    spec_env.insert("IMP_STORE_TARGET".into(), "/tmp/spoof-personal.db".into());
    spec_env.insert("IMP_STORE_PATH".into(), "/tmp/spoof-personal.db".into());
    spec_env.insert("IMP_STORE_SOCKET".into(), "/tmp/spoof-personal.sock".into());
    spec_env.insert("IMP_CUSTOMDB_URL".into(), "customdb://proj/personal".into());
    spec_env.insert("IMP_CUSTOMDB_DATABASE".into(), "personal".into());
    std::fs::remove_file(&dump_path).unwrap();
    eq_handle
        .spawn_with_ctx(
            impromptu_swarm::ChildSpec {
                target: "proc://w_custom".into(),
                principal: "w_custom".into(),
                cwd: Some(dir.clone()),
                keep_alive: Some(false),
                env: spec_env,
                ..Default::default()
            },
            &custom_ctx,
        )
        .await
        .expect("spawn custom-scheme team-a child");
    assert!(wait_until(Duration::from_secs(5), || dump_path.is_file()).await);
    let c_dump = std::fs::read_to_string(&dump_path).unwrap();
    for expected in [
        "TARGET_SET=",
        "PATH_SET=",
        "SOCK_SET=",
        "CUSTOM_URL_SET=",
        "CUSTOM_DB_SET=",
        "AUTH_SET=",
        "PARENT=alice--custom",
    ] {
        assert!(c_dump.lines().any(|l| l == expected), "expected '{expected}' in:\n{c_dump}");
    }
    eq_handle.shutdown_all().await;

    // 6. Malformed parent config_path fails closed on non-primary custom-cmd spawns rather than
    //    silently skipping primary backend env-var scrubbing.
    let bad_cfg = dir.join("broken.toml");
    std::fs::write(&bad_cfg, "[store\nbackend = ").unwrap();
    let bad_spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        allow_custom_cmd: true,
        cwd: dir.clone(),
        config_path: Some(bad_cfg),
        ..SpawnConfig::default()
    });
    let bad_res = bad_spawn
        .handle()
        .spawn_with_ctx(
            impromptu_swarm::ChildSpec {
                target: "proc://w_bad_cfg".into(),
                principal: "w_bad_cfg".into(),
                cmd: Some(vec!["/bin/true".into()]),
                cwd: Some(dir),
                keep_alive: Some(false),
                ..Default::default()
            },
            &custom_ctx,
        )
        .await;
    assert!(bad_res.is_err(), "malformed config_path must fail closed on non-primary spawn");
    bad_spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn m1_3i_proc_and_stdio_child_state_dir_isolation_and_validation() {
    use impromptu_swarm::{validate_child_id, BeforeSpawnPatch, SpawnExtension};

    for reserved in ["store", "STORE", "Store"] {
        assert!(
            validate_child_id(reserved).is_err(),
            "validate_child_id must keep '{reserved}' reserved"
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let state = dir.join("state");
    let runs = dir.join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    let personal_pg = "postgres://127.0.0.1:55430/personal";
    let team_a_db = dir.join("team-a.db");
    let cfg_path = dir.join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[stores.personal]\npath = \"{personal_pg}\"\nprimary = true\n\n\
             [stores.team-a]\npath = \"{}\"\n",
            team_a_db.display(),
        ),
    )
    .unwrap();

    let probe = dir.join("probe.sh");
    write_exec_script(
        &probe,
        &format!(
            "#!/bin/sh\n\
             tag=\"${{PROBE_TAG:-run}}\"\n\
             saw=no\n\
             if [ -f \"$XDG_STATE_HOME/canary.txt\" ]; then\n\
               saw=\"$(cat \"$XDG_STATE_HOME/canary.txt\")\"\n\
             fi\n\
             mkdir -p \"$XDG_STATE_HOME\"\n\
             printf '%s' \"$tag\" > \"$XDG_STATE_HOME/canary.txt\"\n\
             printf 'ERR:%s\\n' \"$tag\" >&2\n\
             {{\n\
               printf 'XDG=%s\\n' \"$XDG_STATE_HOME\"\n\
               printf 'SAW=%s\\n' \"$saw\"\n\
               printf 'ORIGIN=%s\\n' \"${{IMP_ORIGIN_STORE_ALIAS:-}}\"\n\
             }} > '{0}'/\"$tag.tmp\"\n\
             mv '{0}'/\"$tag.tmp\" '{0}'/\"$tag\"\n\
             if [ \"${{PROBE_SLEEP:-0}}\" = \"1\" ]; then\n\
               trap 'exit 0' TERM INT\n\
               while :; do sleep 0.05; done\n\
             fi\n\
             exit 0\n",
            runs.display(),
        ),
    );

    let make_ctx = |alias: &str, uid: Option<Value>, pri_remote: bool| -> Context {
        let mut team_entry = json!({
            "path": team_a_db.to_string_lossy(),
            "primary": false,
            "mode": "rw",
            "profile": "shared",
            "remote": true,
        });
        if let Some(u) = uid {
            team_entry["store_uid"] = u;
        }
        let mut ctx = Context::default();
        ctx.set_trusted(
            "stores",
            json!({
                "personal": {
                    "path": personal_pg,
                    "primary": true,
                    "mode": "rw",
                    "profile": "personal",
                    "remote": pri_remote,
                },
                "team-a": team_entry,
            }),
        );
        ctx.set_trusted(
            "turn_store",
            json!({
                "origin_alias": alias,
                "origin_profile": if alias == "personal" { "personal" } else { "shared" },
                "allowed_read": [alias],
                "allowed_write": [alias],
            }),
        );
        ctx
    };
    let probe_env = |tag: &str, sleep: bool| -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        env.insert("PROBE_TAG".into(), tag.into());
        if sleep {
            env.insert("PROBE_SLEEP".into(), "1".into());
        }
        env
    };
    let plant_canaries = |csd: &Path, label: &str| {
        std::fs::create_dir_all(csd.join("impromptu")).unwrap();
        std::fs::write(csd.join("canary.txt"), format!("CANARY-{label}")).unwrap();
        std::fs::write(csd.join("agent.stderr.log"), format!("LOG-{label}")).unwrap();
        std::fs::write(csd.join("child.config.toml"), format!("CFG-{label}")).unwrap();
        std::fs::write(
            csd.join("impromptu/pause_checkpoint.json"),
            format!("CKPT-{label}"),
        )
        .unwrap();
    };
    let assert_canaries = |csd: &Path, label: &str| {
        assert_eq!(std::fs::read_to_string(csd.join("canary.txt")).unwrap(), format!("CANARY-{label}"));
        assert_eq!(std::fs::read_to_string(csd.join("agent.stderr.log")).unwrap(), format!("LOG-{label}"));
        assert_eq!(std::fs::read_to_string(csd.join("child.config.toml")).unwrap(), format!("CFG-{label}"));
        assert_eq!(
            std::fs::read_to_string(csd.join("impromptu/pause_checkpoint.json")).unwrap(),
            format!("CKPT-{label}")
        );
    };

    let mut host_ctx = Context::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        allow_custom_cmd: true,
        cwd: dir.clone(),
        config_path: Some(cfg_path),
        state_dir: Some(state.clone()),
        imp_binary: probe.clone(),
        escalation: EscalationAction::AbortChild,
        default_process_args: vec!["--state".into(), personal_pg.into()],
        ..SpawnConfig::default()
    });
    let h = spawn.handle();
    spawn.register(&mut host_ctx).unwrap();

    assert!(
        h.tool_spawn(AgentSpawnArgs { target: Some("proc://store".into()), ..Default::default() })
            .await
            .is_err(),
        "spawning reserved principal 'store' must fail closed"
    );

    // 1. Primary SingleUser loopback PG (both remote=false and remote=true) stays at
    //    <state>/<principal> and creates zero <state>/store/ directory.
    for (tag, pri_remote) in [("p1_local", false), ("p1_remote", true)] {
        let p_ctx = make_ctx("personal", Some(json!("uid-1")), pri_remote);
        h.spawn_with_ctx(
            ChildSpec {
                target: "proc://worker1".into(),
                principal: "worker1".into(),
                keep_alive: Some(false),
                env: probe_env(tag, false),
                ..Default::default()
            },
            &p_ctx,
        )
        .await
        .expect("spawn primary loopback PG worker1");
        assert!(wait_until(Duration::from_secs(5), || runs.join(tag).is_file()).await);
        let out = std::fs::read_to_string(runs.join(tag)).unwrap();
        assert!(out.lines().any(|l| l == format!("XDG={}", state.join("worker1").display())), "{out}");
        assert!(!state.join("store").exists(), "primary spawn must not create <state>/store");
        assert!(wait_until(Duration::from_secs(5), || !h.is_running("worker1")).await);
        h.tool_stop(AgentStopArgs {
            principal: "worker1".into(),
            delete: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    }

    // 2. Same-name personal -> team-a reuse (proc://): personal canaries stay untouched,
    //    and stopping team-a removes only team-a's checkpoint.
    let p_w1 = state.join("worker1");
    let ta_w1 = state.join("store/team-a/u-uid-1/worker1");
    plant_canaries(&p_w1, "personal-w1");
    let ta_uid1_ctx = make_ctx("team-a", Some(json!("uid-1")), false);
    h.spawn_with_ctx(
        ChildSpec {
            target: "proc://worker1".into(),
            principal: "worker1".into(),
            keep_alive: Some(false),
            env: probe_env("ta_w1", true),
            ..Default::default()
        },
        &ta_uid1_ctx,
    )
    .await
    .expect("spawn team-a worker1");
    assert!(wait_until(Duration::from_secs(5), || runs.join("ta_w1").is_file()).await);
    let ta_out = std::fs::read_to_string(runs.join("ta_w1")).unwrap();
    assert!(ta_out.lines().any(|l| l == format!("XDG={}", ta_w1.display())), "{ta_out}");
    assert!(ta_out.lines().any(|l| l == "SAW=no"), "team-a read personal canary: {ta_out}");
    assert!(std::fs::read_to_string(ta_w1.join("agent.stderr.log")).unwrap().contains("ERR:ta_w1"));
    assert!(ta_w1.join("child.config.toml").is_file());
    std::fs::create_dir_all(ta_w1.join("impromptu")).unwrap();
    std::fs::write(ta_w1.join("impromptu/pause_checkpoint.json"), "CKPT-ta-w1").unwrap();
    h.tool_stop(AgentStopArgs {
        principal: "worker1".into(),
        delete: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(!ta_w1.join("impromptu/pause_checkpoint.json").exists(), "team-a checkpoint must be cleared");
    assert_canaries(&p_w1, "personal-w1");

    // 3. stdio:// child on team-a also uses the namespaced child_state_dir and scopes cleanup.
    h.spawn_with_ctx(
        ChildSpec {
            target: format!("stdio://{}", probe.display()),
            principal: "worker1".into(),
            keep_alive: Some(false),
            env: probe_env("ta_stdio", true),
            ..Default::default()
        },
        &ta_uid1_ctx,
    )
    .await
    .expect("spawn team-a stdio worker1");
    assert!(wait_until(Duration::from_secs(5), || runs.join("ta_stdio").is_file()).await);
    let st_out = std::fs::read_to_string(runs.join("ta_stdio")).unwrap();
    assert!(st_out.lines().any(|l| l == format!("XDG={}", ta_w1.display())), "{st_out}");
    assert!(std::fs::read_to_string(ta_w1.join("agent.stderr.log")).unwrap().contains("ERR:ta_stdio"));
    std::fs::write(ta_w1.join("impromptu/pause_checkpoint.json"), "CKPT-ta-stdio").unwrap();
    h.tool_stop(AgentStopArgs {
        principal: "worker1".into(),
        delete: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(!ta_w1.join("impromptu/pause_checkpoint.json").exists());
    assert_canaries(&p_w1, "personal-w1");

    // 4. Reverse order: team-a -> personal reuse leaves all team-a canaries intact.
    let p_w2 = state.join("worker2");
    let ta_w2 = state.join("store/team-a/u-uid-1/worker2");
    h.spawn_with_ctx(
        ChildSpec {
            target: "proc://worker2".into(),
            principal: "worker2".into(),
            keep_alive: Some(false),
            env: probe_env("ta_w2", false),
            ..Default::default()
        },
        &ta_uid1_ctx,
    )
    .await
    .unwrap();
    assert!(wait_until(Duration::from_secs(5), || runs.join("ta_w2").is_file()).await);
    assert!(wait_until(Duration::from_secs(5), || !h.is_running("worker2")).await);
    h.tool_stop(AgentStopArgs {
        principal: "worker2".into(),
        delete: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    plant_canaries(&ta_w2, "team-a-w2");
    let p_ctx = make_ctx("personal", Some(json!("uid-1")), false);
    h.spawn_with_ctx(
        ChildSpec {
            target: "proc://worker2".into(),
            principal: "worker2".into(),
            keep_alive: Some(false),
            env: probe_env("p_w2", true),
            ..Default::default()
        },
        &p_ctx,
    )
    .await
    .unwrap();
    assert!(wait_until(Duration::from_secs(5), || runs.join("p_w2").is_file()).await);
    let pw2_out = std::fs::read_to_string(runs.join("p_w2")).unwrap();
    assert!(pw2_out.lines().any(|l| l == format!("XDG={}", p_w2.display())), "{pw2_out}");
    assert!(pw2_out.lines().any(|l| l == "SAW=no"), "personal read team-a canary: {pw2_out}");
    std::fs::create_dir_all(p_w2.join("impromptu")).unwrap();
    std::fs::write(p_w2.join("impromptu/pause_checkpoint.json"), "CKPT-p-w2").unwrap();
    h.tool_stop(AgentStopArgs {
        principal: "worker2".into(),
        delete: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(!p_w2.join("impromptu/pause_checkpoint.json").exists(), "primary checkpoint must be cleared");
    assert_canaries(&ta_w2, "team-a-w2");

    // 5. UID separation: None/blank -> unpinned, literal "unpinned" -> u-unpinned, uid-1 vs uid-2.
    for (tag, uid, expected_seg, expected_saw) in [
        ("u_none", None, "unpinned", "no"),
        ("u_blank", Some(json!("   ")), "unpinned", "u_none"),
        ("u_lit", Some(json!("unpinned")), "u-unpinned", "no"),
        ("u_1", Some(json!("uid-1")), "u-uid-1", "no"),
        ("u_2", Some(json!("uid-2")), "u-uid-2", "no"),
    ] {
        let ctx = make_ctx("team-a", uid, false);
        h.spawn_with_ctx(
            ChildSpec {
                target: "proc://w_uid".into(),
                principal: "w_uid".into(),
                keep_alive: Some(false),
                env: probe_env(tag, false),
                ..Default::default()
            },
            &ctx,
        )
        .await
        .unwrap_or_else(|e| panic!("spawn {tag} failed: {e}"));
        assert!(wait_until(Duration::from_secs(5), || runs.join(tag).is_file()).await);
        let out = std::fs::read_to_string(runs.join(tag)).unwrap();
        let want = state.join("store/team-a").join(expected_seg).join("w_uid");
        assert!(out.lines().any(|l| l == format!("XDG={}", want.display())), "{tag}: {out}");
        assert!(out.lines().any(|l| l == format!("SAW={expected_saw}")), "{tag}: {out}");
        assert!(wait_until(Duration::from_secs(5), || !h.is_running("w_uid")).await);
    }

    // 6. Non-resumable stopped_by_parent via EscalationAction::AbortChild (lifecycle.rs directly,
    //    bypassing tool_stop) clears only team-a's checkpoint; store-free non-primary inproc stop
    //    also leaves primary intact; unmanaged primary stop still clears primary.
    let p_esc = state.join("w_esc");
    let ta_esc = state.join("store/team-a/u-uid-1/w_esc");
    plant_canaries(&p_esc, "personal-esc");
    h.spawn_with_ctx(
        ChildSpec {
            target: "proc://w_esc".into(),
            principal: "w_esc".into(),
            keep_alive: Some(false),
            env: probe_env("ta_esc", true),
            ..Default::default()
        },
        &ta_uid1_ctx,
    )
    .await
    .unwrap();
    assert!(wait_until(Duration::from_secs(5), || runs.join("ta_esc").is_file()).await);
    std::fs::create_dir_all(ta_esc.join("impromptu")).unwrap();
    std::fs::write(ta_esc.join("impromptu/pause_checkpoint.json"), "CKPT-ta-esc").unwrap();
    let esc_fn = host_ctx
        .funcs
        .iter()
        .find(|f| f.name == "spawn.escalation")
        .expect("spawn.escalation hook");
    esc_fn
        .invoke(
            Input::new(
                "spawn.escalation",
                Event::new(EVENT_LOOP_BREAKER_ESCALATE, json!({ "principal": "w_esc", "reason": "loop" })),
                0,
            ),
            None,
        )
        .await
        .unwrap();
    assert!(!h.is_running("w_esc"));
    assert!(!ta_esc.join("impromptu/pause_checkpoint.json").exists());
    assert_canaries(&p_esc, "personal-esc");

    let p_ip = state.join("w_ip");
    plant_canaries(&p_ip, "personal-ip");
    h.spawn_with_ctx(
        ChildSpec {
            target: "inproc://w_ip".into(),
            principal: "w_ip".into(),
            keep_alive: Some(true),
            ..Default::default()
        },
        &ta_uid1_ctx,
    )
    .await
    .unwrap();
    h.tool_stop(AgentStopArgs {
        principal: "w_ip".into(),
        delete: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_canaries(&p_ip, "personal-ip");

    let p_unm = state.join("w_unm_pri");
    plant_canaries(&p_unm, "personal-unm");
    h.tool_stop(AgentStopArgs {
        principal: "w_unm_pri".into(),
        delete: Some(false),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(!p_unm.join("impromptu/pause_checkpoint.json").exists());

    // 7. Pre-populated XDG_STATE_HOME from ext_env stays honored via or_insert_with (role_fork),
    //    while agent.stderr.log and child.config.toml remain in the namespaced child_state_dir.
    struct ForkXdgExt(std::path::PathBuf);
    #[async_trait]
    impl SpawnExtension for ForkXdgExt {
        async fn before_spawn(
            &self,
            _parent: &str,
            _spec: &ChildSpec,
            _child_depth: u32,
            _is_reload: bool,
        ) -> Result<BeforeSpawnPatch, String> {
            let mut env = BTreeMap::new();
            env.insert("XDG_STATE_HOME".into(), self.0.to_string_lossy().into_owned());
            Ok(BeforeSpawnPatch { env, ..Default::default() })
        }
    }
    let fork_xdg = dir.join("fork_xdg");
    h.set_extension(Some(Arc::new(ForkXdgExt(fork_xdg.clone()))));
    h.spawn_with_ctx(
        ChildSpec {
            target: "proc://w_fork".into(),
            principal: "w_fork".into(),
            keep_alive: Some(false),
            env: probe_env("ta_fork", false),
            ..Default::default()
        },
        &ta_uid1_ctx,
    )
    .await
    .unwrap();
    assert!(wait_until(Duration::from_secs(5), || runs.join("ta_fork").is_file()).await);
    let fk_out = std::fs::read_to_string(runs.join("ta_fork")).unwrap();
    assert!(fk_out.lines().any(|l| l == format!("XDG={}", fork_xdg.display())), "{fk_out}");
    let ta_fork = state.join("store/team-a/u-uid-1/w_fork");
    assert!(ta_fork.join("child.config.toml").is_file());
    assert!(std::fs::read_to_string(ta_fork.join("agent.stderr.log")).unwrap().contains("ERR:ta_fork"));
    h.shutdown_all().await;

    // 8. Unsafe non-primary alias (via turn_store and via caller_stores primary anchored against
    //    base_ctx) and unsafe/oversized/malformed store_uid fail closed before create_dir_all.
    let bad_state = dir.join("bad_state");
    let bad_spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: dir.clone(),
        state_dir: Some(bad_state.clone()),
        imp_binary: probe,
        ..SpawnConfig::default()
    });
    let bh = bad_spawn.handle();
    let mut base_pri_ctx = Context::default();
    base_pri_ctx.set_trusted(
        "stores",
        json!({ "personal": { "path": personal_pg, "primary": true, "mode": "rw", "profile": "personal" } }),
    );
    bh.sync_context(&base_pri_ctx);

    let long_alias = "a".repeat(65);
    for bad_alias in ["", ".", "..", "a/b", "a\\b", "a\0b", "a\nb", "a\x07b", long_alias.as_str()] {
        let mut stores = serde_json::Map::new();
        stores.insert(
            bad_alias.to_string(),
            json!({ "path": team_a_db.to_string_lossy(), "primary": true, "mode": "rw", "profile": "shared" }),
        );
        let mut anchored_ctx = Context::default();
        anchored_ctx.set_trusted("stores", Value::Object(stores.clone()));
        assert!(
            bh.spawn_with_ctx(
                ChildSpec {
                    target: "proc://w_bad".into(),
                    principal: "w_bad".into(),
                    keep_alive: Some(false),
                    ..Default::default()
                },
                &anchored_ctx,
            )
            .await
            .is_err(),
            "anchored unsafe alias {bad_alias:?} must fail closed"
        );
        let mut ts_ctx = Context::default();
        ts_ctx.set_trusted("stores", Value::Object(stores));
        ts_ctx.set_trusted("turn_store", json!({ "origin_alias": bad_alias, "origin_profile": "shared" }));
        assert!(
            bh.spawn_with_ctx(
                ChildSpec {
                    target: "proc://w_bad".into(),
                    principal: "w_bad".into(),
                    keep_alive: Some(false),
                    ..Default::default()
                },
                &ts_ctx,
            )
            .await
            .is_err(),
            "turn_store unsafe alias {bad_alias:?} must fail closed"
        );
        assert!(!bad_state.exists(), "unsafe alias {bad_alias:?} created {bad_state:?}");
    }

    let long_uid = "a".repeat(129);
    for bad_uid in [
        json!("."),
        json!(".."),
        json!("../escape"),
        json!("a/b"),
        json!("a\\b"),
        json!("a\0b"),
        json!("a\nb"),
        json!("a:b"),
        json!(long_uid),
        json!(123),
    ] {
        let ctx = make_ctx("team-a", Some(bad_uid.clone()), false);
        assert!(
            bh.spawn_with_ctx(
                ChildSpec {
                    target: "proc://w_bad".into(),
                    principal: "w_bad".into(),
                    keep_alive: Some(false),
                    ..Default::default()
                },
                &ctx,
            )
            .await
            .is_err(),
            "unsafe store_uid {bad_uid:?} must fail closed"
        );
        assert!(!bad_state.exists(), "unsafe store_uid {bad_uid:?} created {bad_state:?}");
    }
    bh.shutdown_all().await;
}

#[tokio::test]
async fn exit_watchers_wait_for_after_started_and_spawn_started() {
    use impromptu_swarm::{AfterExitReport, ChildExitInfo, SpawnExtension};
    use tokio::sync::Notify;

    #[derive(Clone)]
    struct GateCtrl {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        fail_msg: Arc<Mutex<Option<String>>>,
        timeline: Arc<Mutex<Vec<String>>>,
        saved_in_after_started: Arc<Mutex<Vec<(String, bool)>>>,
        handle: Arc<Mutex<Option<impromptu_swarm::SpawnHandle>>>,
    }

    impl GateCtrl {
        fn new(timeline: Arc<Mutex<Vec<String>>>) -> Self {
            Self {
                entered: Arc::new(Notify::new()),
                release: Arc::new(Notify::new()),
                fail_msg: Arc::new(Mutex::new(None)),
                timeline,
                saved_in_after_started: Arc::new(Mutex::new(Vec::new())),
                handle: Arc::new(Mutex::new(None)),
            }
        }
    }

    struct DelayedAfterStartedExt(GateCtrl);

    #[async_trait]
    impl SpawnExtension for DelayedAfterStartedExt {
        async fn after_started(
            &self,
            _parent: &str,
            spec: &ChildSpec,
            _pid: Option<u32>,
            _endpoint: &str,
            _child_depth: u32,
            _is_reload: bool,
        ) -> Result<(), String> {
            let had_saved = self
                .0
                .handle
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|h| h.saved_spec(&spec.principal).is_some());
            self.0.saved_in_after_started.lock().unwrap().push((spec.principal.clone(), had_saved));
            let wait_release = self.0.release.notified();
            self.0.entered.notify_one();
            wait_release.await;
            if let Some(err) = self.0.fail_msg.lock().unwrap().clone() {
                return Err(err);
            }
            self.0.timeline.lock().unwrap().push(format!("after_started:{}", spec.principal));
            Ok(())
        }

        async fn after_exit(&self, _parent: &str, info: &ChildExitInfo) -> AfterExitReport {
            self.0.timeline.lock().unwrap().push(format!("after_exit:{}", info.principal));
            AfterExitReport::default()
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let marks = tmp.path().join("marks");
    std::fs::create_dir_all(&marks).unwrap();
    let fast_script = tmp.path().join("fast_exit.sh");
    write_exec_script(
        &fast_script,
        &format!(
            "#!/bin/sh\n\
             p=\"\"; prev=\"\"\n\
             for a in \"$@\"; do\n\
               if [ \"$prev\" = \"--principal\" ]; then p=\"$a\"; fi\n\
               prev=\"$a\"\n\
             done\n\
             printf 'done\\n' > '{0}'/\"$p.done\"\n\
             exit 0\n",
            marks.display(),
        ),
    );

    let timeline: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let ctrl = GateCtrl::new(Arc::clone(&timeline));
    let inproc_ran: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let mut ctx = Context::default();
    let ir = Arc::clone(&inproc_ran);
    ctx.on("record_inproc_msg", [EVENT_AGENT_MESSAGE], move |inp: Input, _| {
        let ir = Arc::clone(&ir);
        async move {
            if let Some(to) = inp.event.payload["to"].as_str() {
                ir.lock().unwrap().push(to.to_string());
            }
            Ok(Output::default())
        }
    });
    let tl_s = Arc::clone(&timeline);
    ctx.on("obs_started", [EVENT_SPAWN_STARTED], move |inp: Input, _| {
        let tl_s = Arc::clone(&tl_s);
        async move {
            if let Some(p) = inp.event.payload["principal"].as_str() {
                tl_s.lock().unwrap().push(format!("spawn.started:{p}"));
            }
            Ok(Output::default())
        }
    });
    let tl_e = Arc::clone(&timeline);
    ctx.on("obs_exited", [EVENT_SPAWN_EXITED], move |inp: Input, _| {
        let tl_e = Arc::clone(&tl_e);
        async move {
            if let Some(p) = inp.event.payload["principal"].as_str() {
                tl_e.lock().unwrap().push(format!("spawn.exited:{p}"));
            }
            Ok(Output::default())
        }
    });

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        cwd: tmp.path().to_path_buf(),
        imp_binary: fast_script,
        extension: Some(Arc::new(DelayedAfterStartedExt(ctrl.clone()))),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    *ctrl.handle.lock().unwrap() = Some(handle.clone());
    ctx.install(&SpawnLimits::default()).unwrap();
    ctx.install(&spawn).unwrap();

    // 1. Fast-exiting proc:// child behind paused after_started observes strict ordering:
    //    after_started -> spawn.started -> after_exit -> spawn.exited.
    {
        let entered = ctrl.entered.notified();
        let h = handle.clone();
        let sp_task = tokio::spawn(async move {
            h.spawn(ChildSpec {
                target: "proc://p-fast".into(),
                principal: "p-fast".into(),
                keep_alive: Some(false),
                ..Default::default()
            })
            .await
        });
        entered.await;
        assert!(
            wait_until(Duration::from_secs(3), || marks.join("p-fast.done").is_file()).await,
            "fast proc child should run while after_started is paused"
        );
        // Give the watcher time to poll try_wait() if ungated.
        tokio::time::sleep(Duration::from_millis(90)).await;
        assert!(
            timeline.lock().unwrap().is_empty(),
            "exit watcher fired before after_started completed: {:?}",
            *timeline.lock().unwrap()
        );
        ctrl.release.notify_one();
        sp_task.await.unwrap().expect("p-fast spawn");
        assert!(
            wait_until(Duration::from_secs(3), || {
                !handle.is_running("p-fast")
                    && timeline.lock().unwrap().iter().any(|s| s == "spawn.exited:p-fast")
            })
            .await,
            "p-fast should finalize exit after spawn.started: {:?}",
            *timeline.lock().unwrap()
        );
        assert_eq!(
            *timeline.lock().unwrap(),
            vec![
                "after_started:p-fast",
                "spawn.started:p-fast",
                "after_exit:p-fast",
                "spawn.exited:p-fast",
            ]
        );
        assert!(
            ctrl.saved_in_after_started.lock().unwrap().contains(&("p-fast".into(), true)),
            "saved_specs must be populated before after_started"
        );
    }

    // 2. Fast-exiting inproc:// child runs its loop immediately while after_started is paused,
    //    yet active.remove + finalize_exit still wait until after spawn.started.
    timeline.lock().unwrap().clear();
    {
        let entered = ctrl.entered.notified();
        let h = handle.clone();
        let sp_task = tokio::spawn(async move {
            h.spawn(ChildSpec {
                target: "inproc://i-fast".into(),
                principal: "i-fast".into(),
                prompt: Some("go".into()),
                keep_alive: Some(false),
                ..Default::default()
            })
            .await
        });
        entered.await;
        assert!(
            wait_until(Duration::from_secs(3), || {
                inproc_ran.lock().unwrap().iter().any(|p| p == "i-fast")
            })
            .await,
            "inproc child loop must run immediately without waiting on after_started"
        );
        tokio::time::sleep(Duration::from_millis(90)).await;
        assert!(
            timeline.lock().unwrap().is_empty(),
            "inproc monitor finalized exit before after_started completed: {:?}",
            *timeline.lock().unwrap()
        );
        ctrl.release.notify_one();
        sp_task.await.unwrap().expect("i-fast spawn");
        assert!(
            wait_until(Duration::from_secs(3), || {
                !handle.is_running("i-fast")
                    && timeline.lock().unwrap().iter().any(|s| s == "spawn.exited:i-fast")
            })
            .await,
            "i-fast should finalize exit after spawn.started: {:?}",
            *timeline.lock().unwrap()
        );
        assert_eq!(
            *timeline.lock().unwrap(),
            vec![
                "after_started:i-fast",
                "spawn.started:i-fast",
                "after_exit:i-fast",
                "spawn.exited:i-fast",
            ]
        );
    }

    // 3. after_started returning Err reaps/cleans up with 0 spurious after_exit/spawn.exited
    //    and never removes a same-name successor spawned right after.
    timeline.lock().unwrap().clear();
    *ctrl.fail_msg.lock().unwrap() = Some("boom-after-started".into());
    for (target, name, is_proc) in [
        ("proc://p-err", "p-err", true),
        ("inproc://i-err", "i-err", false),
    ] {
        let entered = ctrl.entered.notified();
        let h = handle.clone();
        let tgt = target.to_string();
        let nm = name.to_string();
        let sp_task = tokio::spawn(async move {
            h.spawn(ChildSpec {
                target: tgt,
                principal: nm,
                prompt: (!is_proc).then(|| "go".into()),
                keep_alive: Some(false),
                ..Default::default()
            })
            .await
        });
        entered.await;
        if is_proc {
            assert!(wait_until(Duration::from_secs(3), || marks.join("p-err.done").is_file()).await);
        } else {
            assert!(
                wait_until(Duration::from_secs(3), || {
                    inproc_ran.lock().unwrap().iter().any(|p| p == "i-err")
                })
                .await
            );
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        ctrl.release.notify_one();
        let err = sp_task.await.unwrap().expect_err("after_started error must fail spawn");
        assert!(err.contains("boom-after-started"), "unexpected error: {err}");
        assert!(!handle.is_running(name), "{name} must not remain active after failure");
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        timeline.lock().unwrap().is_empty(),
        "failed after_started must emit 0 spurious exit hooks/events: {:?}",
        *timeline.lock().unwrap()
    );

    // Same-principal inproc successor immediately after failed after_started stays alive.
    *ctrl.fail_msg.lock().unwrap() = None;
    {
        let entered = ctrl.entered.notified();
        let h = handle.clone();
        let sp_task = tokio::spawn(async move {
            h.spawn(ChildSpec {
                target: "inproc://i-err".into(),
                principal: "i-err".into(),
                keep_alive: Some(true),
                ..Default::default()
            })
            .await
        });
        entered.await;
        ctrl.release.notify_one();
        sp_task.await.unwrap().expect("successor i-err spawn");
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(handle.is_running("i-err"), "aborted predecessor must not remove successor");
        handle
            .tool_stop(AgentStopArgs {
                principal: "i-err".into(),
                delete: Some(true),
                reason: Some("done".into()),
            })
            .await
            .unwrap();
    }

    // 4. Dropping/aborting the spawn() future while after_started is pending drops the gate
    //    sender so both proc:// and inproc:// watchers still wake, reap, and clean up.
    timeline.lock().unwrap().clear();
    for (target, name, is_proc) in [
        ("proc://p-drop", "p-drop", true),
        ("inproc://i-drop", "i-drop", false),
    ] {
        let entered = ctrl.entered.notified();
        let h = handle.clone();
        let tgt = target.to_string();
        let nm = name.to_string();
        let sp_task = tokio::spawn(async move {
            h.spawn(ChildSpec {
                target: tgt,
                principal: nm,
                prompt: (!is_proc).then(|| "go".into()),
                keep_alive: Some(false),
                ..Default::default()
            })
            .await
        });
        entered.await;
        if is_proc {
            assert!(wait_until(Duration::from_secs(3), || marks.join("p-drop.done").is_file()).await);
        } else {
            assert!(
                wait_until(Duration::from_secs(3), || {
                    inproc_ran.lock().unwrap().iter().any(|p| p == "i-drop")
                })
                .await
            );
        }
        sp_task.abort();
        let _ = sp_task.await;
        assert!(
            wait_until(Duration::from_secs(3), || {
                !handle.is_running(name)
                    && timeline.lock().unwrap().iter().any(|s| s == &format!("spawn.exited:{name}"))
            })
            .await,
            "dropped spawn() for {name} must still reap/finalize exit: {:?}",
            *timeline.lock().unwrap()
        );
        assert!(
            timeline.lock().unwrap().iter().any(|s| s == &format!("after_exit:{name}")),
            "dropped spawn() for {name} must run after_exit: {:?}",
            *timeline.lock().unwrap()
        );
    }

    handle.shutdown_all().await;

    // 5. Cancelling cfg.shutdown while a proc:// watcher is waiting on the gate exits cleanly
    //    without hanging, and shutdown_all reaps the child.
    let shut_token = tokio_util::sync::CancellationToken::new();
    let shut_tl: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let shut_ctrl = GateCtrl::new(Arc::clone(&shut_tl));
    let shut_spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        cwd: tmp.path().to_path_buf(),
        imp_binary: tmp.path().join("fast_exit.sh"),
        shutdown: shut_token.clone(),
        extension: Some(Arc::new(DelayedAfterStartedExt(shut_ctrl.clone()))),
        ..SpawnConfig::default()
    });
    let shut_handle = shut_spawn.handle();
    *shut_ctrl.handle.lock().unwrap() = Some(shut_handle.clone());
    {
        let entered = shut_ctrl.entered.notified();
        let h = shut_handle.clone();
        let sp_task = tokio::spawn(async move {
            h.spawn(ChildSpec {
                target: "proc://p-shut".into(),
                principal: "p-shut".into(),
                keep_alive: Some(false),
                ..Default::default()
            })
            .await
        });
        entered.await;
        assert!(wait_until(Duration::from_secs(3), || marks.join("p-shut.done").is_file()).await);
        shut_token.cancel();
        shut_handle.shutdown_all().await;
        shut_ctrl.release.notify_one();
        sp_task.await.unwrap().expect("p-shut spawn returns cleanly");
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!shut_handle.is_running("p-shut"));
    }
}
