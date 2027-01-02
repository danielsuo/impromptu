mod support;
#[allow(unused_imports)]
use support::configure_swarm_store;
#[allow(unused_imports)]
use support::wire_store_agent_lifecycle;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use agent_test_common as common;
use common::{reply_calls, reply_text, run_turn, tc, MockModel};
use impromptu_core::{Context, Output, Plugin};

#[cfg(unix)]
fn is_pid_alive(pid: i32) -> bool {
    pid > 0 && nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}
use impromptu_turn::ContextTurnExt;
use impromptu_store::{Caller, Store};
use impromptu_swarm::{actor_get, actor_upsert, mark_actor_offline, touch_actor_heartbeat, ActorUpsertReq};
use impromptu_swarm::{
    ActorBridge, ActorBridgeConfig, AgentReloadArgs,
    CapacityWatchdogConfig, NudgeKind, ReloadItemStatus, Spawn, SpawnConfig, SpawnHandle,
    SpawnLimits, StoreWiringOpts, SwarmCapacityWatchdog, MAX_CHILDREN_PER_PARENT, PROC_SCHEME,
    MAX_SPAWN_DEPTH,
};
use impromptu_turn::Turn;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;

struct TestSupConfig {
    store: Store,
    extra_stores: Vec<Store>,
    self_principal: String,
    is_lead: bool,
    depth: usize,
    max_depth: usize,
    max_children: usize,
    state_root: PathBuf,
    default_model: Option<String>,
    child_base_args: Vec<String>,
    persistent: bool,
    fast_backoff: bool,
    bin_override: Option<PathBuf>,
    store_socket: Option<PathBuf>,
}

struct TestSup {
    spawn: Spawn,
    limits: SpawnLimits,
    bridge: ActorBridge,
}

impl TestSup {
    fn new(cfg: TestSupConfig) -> Self {
        let mut sc = SpawnConfig {
            self_principal: cfg.self_principal,
            is_lead: cfg.is_lead,
            persistent: cfg.persistent,
            depth: cfg.depth as u32,
            default_scheme: PROC_SCHEME.into(),
            allow_custom_cmd: true,
            state_dir: Some(cfg.state_root),
            default_process_args: cfg.child_base_args,
            stop_grace: Duration::from_millis(if cfg.fast_backoff { 250 } else { 2_000 }),
            ..SpawnConfig::default()
        };
        if let Some(bin) = cfg.bin_override {
            sc.imp_binary = bin;
        }
        let limits = SpawnLimits {
            max_children: cfg.max_children,
            max_depth: cfg.max_depth as u32,
            initial_backoff_ms: if cfg.fast_backoff { 50 } else { 1_000 },
            max_backoff_ms: if cfg.fast_backoff { 200 } else { 30_000 },
            max_rapid_crashes: 5,
            stable_uptime_secs: if cfg.fast_backoff { 1 } else { 60 },
        };
        let spawn = Spawn::new(sc);
        let bridge = ActorBridge::new(ActorBridgeConfig {
            store: support::wrap_test_store(cfg.store),
            store_host: Some(support::test_swarm_store_host()),
            extra_stores: cfg.extra_stores.into_iter().map(support::wrap_test_store).collect(),
            spawn: spawn.handle(),
            default_model: cfg.default_model,
            config_path: None,
            store_socket: cfg.store_socket,
            store_secret: None,
            auth_scope: None,
            human_sink: None,
            poll_control_events: cfg.persistent,
        });
        Self { spawn, limits, bridge }
    }

    fn with_watchdog(mut self, wd: CapacityWatchdogConfig) -> Self {
        self.bridge = self.bridge.with_watchdog(wd);
        self
    }

    fn reload_handle(&self) -> SpawnHandle {
        self.spawn.handle()
    }

    fn register(self, ctx: &mut Context) {
        self.spawn.handle().set_parent_sink(ctx.event_queue.clone());
        self.limits.register(ctx).unwrap();
        self.spawn.register(ctx).unwrap();
        self.bridge.register(ctx).unwrap();
    }
}

fn write_exec_script(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body.as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn mock_imp_script(dir: &Path, log_dir: &Path) -> PathBuf {
    let p = dir.join("mock_imp.sh");
    write_exec_script(
        &p,
        &format!(
            r#"#!/usr/bin/env sh
set -eu
principal=""
prev=""
oneshot=1
for a in "$@"; do
  case "$prev" in
    --principal) principal="$a" ;;
  esac
  if [ "$a" = "--keep-alive" ]; then oneshot=0; fi
  prev="$a"
done
mkdir -p "{ld}"
printf 'parent=%s\ndepth=%s\nxdg=%s\nstore_socket=%s\nargs=%s\n' \
  "${{IMP_PARENT_AGENT_ID:-}}" "${{IMP_SPAWN_DEPTH:-}}" "${{XDG_STATE_HOME:-}}" "${{IMP_STORE_SOCKET:-}}" "$*" \
  > "{ld}/$principal.env"
if [ -f "{ld}/$principal.fail" ]; then
  exit 2
fi
if [ -f "{ld}/$principal.fail_once" ]; then
  rm -f "{ld}/$principal.fail_once"
  exit 2
fi
if [ "$oneshot" = "1" ]; then
  exit 0
fi
if [ -f "{ld}/$principal.ignore_term" ]; then
  trap '' TERM
  (trap '' TERM; sleep 30) &
  gpid=$!
  printf '%s\n' "$gpid" > "{ld}/$principal.gpid"
  wait "$gpid"
  exit 0
fi
sleep 30 &
gpid=$!
printf '%s\n' "$gpid" > "{ld}/$principal.gpid"
trap 'kill "$gpid" 2>/dev/null || true; exit 0' TERM INT
while kill -0 "$gpid" 2>/dev/null; do
  if [ -f "{ld}/$principal.stop" ]; then
    kill "$gpid" 2>/dev/null || true
    exit 0
  fi
  sleep 0.05
done
"#,
            ld = log_dir.display()
        ),
    );
    p
}

async fn wait_for(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if pred() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

fn sup_cfg(
    st: &Store,
    dir: &Path,
    bin: &Path,
    principal: &str,
    is_lead: bool,
    depth: usize,
) -> TestSupConfig {
    TestSupConfig {
        store: st.clone(),
        extra_stores: Vec::new(),
        self_principal: principal.into(),
        is_lead,
        depth,
        max_depth: MAX_SPAWN_DEPTH as usize,
        max_children: MAX_CHILDREN_PER_PARENT,
        state_root: dir.join("state"),
        default_model: Some("mock/m".into()),
        child_base_args: vec!["--state".into(), dir.join("store.db").display().to_string()],
        persistent: true,
        fast_backoff: true,
        bin_override: Some(bin.to_path_buf()),
        store_socket: None,
    }
}

#[tokio::test]
async fn supervisor_spawn_start_stop_cursor_ui_events_and_shutdown_drain() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("store.db");
    impromptu_store::seed_store_owner_path(&db, "human:ui").unwrap();
    let st = impromptu_store::open_store_path(&db).unwrap();
    let log_dir = dir.path().join("logs");
    let mock_bin = mock_imp_script(dir.path(), &log_dir);

    // Pre-existing historical Store event before supervisor spawns worker1.
    let ui = Caller::new("ui");
    let pre_seq = st
        .emit_event(&ui, "note", "*", Some(json!({"text": "historical"})))
        .unwrap();

    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "s1",
            "agent_spawn",
            json!({"principal": "w1", "role": "worker", "prompt": "hi"}),
        )]),
        reply_calls(vec![tc("l1", "agent_list", json!({}))]),
        reply_calls(vec![tc("st1", "agent_stop", json!({"principal": "w1"}))]),
        reply_calls(vec![tc("r1", "agent_start", json!({"principal": "w1"}))]),
        reply_text("coordinated"),
    ]));
    let mut ctx = Context::with_model(model);
    Turn::default().register(&mut ctx);
    let wired = wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            store_override: Some(&db),
            fallback_principal: Some("lead"),
            role: Some("lead"),
            ..Default::default()
        },
    )
    .unwrap();
    let sup_st = wired.store.clone().unwrap();
    let sup = TestSup::new(sup_cfg(&support::recover_test_store(&sup_st), dir.path(), &mock_bin, "lead", true, 0));
    sup.register(&mut ctx);

    let tool_outputs: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let to_hook = Arc::clone(&tool_outputs);
    ctx.on("cap", ["tool.done"], move |i, _| {
        let out = Arc::clone(&to_hook);
        async move {
            let name = i.event.payload["call"]["name"].as_str().unwrap_or("").to_string();
            let res = i.event.payload["result"]["output"]["Ok"]
                .as_str()
                .or_else(|| i.event.payload["result"]["output"]["Err"].as_str())
                .unwrap_or("")
                .to_string();
            out.lock().unwrap().push((name, res));
            Ok(Output::default())
        }
    });
    let replies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let rep_hook = Arc::clone(&replies);
    ctx.on("rep", ["turn.done"], move |i, _| {
        let rep = Arc::clone(&rep_hook);
        async move {
            if let Some(t) = i.event.payload["reply"].as_str() {
                rep.lock().unwrap().push(t.to_string());
            }
            Ok(Output::default())
        }
    });

    // After w1 starts, trigger shutdown on w1 via its stop-file so agent_stop completes gracefully,
    // then emit UI control events (`agent.spawn` + `agent.delete`) to `supervisor:role:lead`.
    let st_bg = sup_st.clone();
    let ld_bg = log_dir.clone();
    ctx.source(move |sink, _| {
        let st = st_bg.clone();
        let ld = ld_bg.clone();
        async move {
            sink.push(impromptu_core::Event::new(
                "external",
                json!({"text": "coordinate"}),
            ));
            assert!(wait_for(Duration::from_secs(3), || ld.join("w1.gpid").exists()).await);
            // Verify Exec::tracker didn't kill supervisor's child across turn.done, then allow graceful stop.
            tokio::time::sleep(Duration::from_millis(80)).await;
            fs::write(ld.join("w1.stop"), b"1").unwrap();
            assert!(
                wait_for(Duration::from_secs(3), || {
                    actor_get(st.as_ref(), "w1")
                        .ok()
                        .flatten()
                        .is_some_and(|r| r.offline)
                })
                .await
            );
            // Wait for agent_start to re-spawn w1.
            tokio::time::sleep(Duration::from_millis(120)).await;
            // UI control event targeting supervisor:role:lead spawns w2, then deletes w2.
            st.emit_event(
                &Caller::new("human:ui"),
                "agent.spawn",
                "supervisor:role:lead",
                Some(json!({"principal": "w2", "role": "reviewer"})),
            )
            .unwrap();
            assert!(wait_for(Duration::from_secs(3), || ld.join("w2.gpid").exists()).await);
            fs::write(ld.join("w2.stop"), b"1").unwrap();
            st.emit_event(
                &Caller::new("human:ui"),
                "agent.delete",
                "supervisor:role:lead",
                Some(json!({"principal": "w2"})),
            )
            .unwrap();
            assert!(
                wait_for(Duration::from_secs(3), || {
                    actor_get(st.as_ref(), "w2").ok().flatten().is_none()
                })
                .await
            );
            tokio::time::sleep(Duration::from_millis(80)).await;
            sink.push(impromptu_core::Event::new("shutdown", json!({})));
        }
    });

    tokio::time::timeout(Duration::from_secs(10), ctx.run())
        .await
        .unwrap()
        .unwrap();
    assert!(replies.lock().unwrap().iter().any(|m| m == "coordinated"));

    // Verify child env & args (no --ui / --ui-port, lineage & isolated XDG_STATE_HOME).
    let env_txt = fs::read_to_string(log_dir.join("w1.env")).unwrap();
    assert!(env_txt.contains("parent=lead\n"), "{env_txt}");
    assert!(env_txt.contains("depth=1\n"), "{env_txt}");
    assert!(
        env_txt.contains(&format!("xdg={}", dir.path().join("state/w1").display())),
        "{env_txt}"
    );
    assert!(
        env_txt.contains("--principal w1 --role worker"),
        "{env_txt}"
    );
    assert!(
        env_txt.contains("args=run ") && env_txt.contains("--keep-alive"),
        "{env_txt}"
    );
    assert!(!env_txt.contains("--ui"), "{env_txt}");

    // Verify Store.agents seeded meta (parent_agent_id, depth, last_seq >= pre_seq) before spawn.
    let w1_row = actor_get(sup_st.as_ref(), "w1").unwrap().expect("w1 row exists");
    assert_eq!(w1_row.meta["parent_agent_id"], "lead");
    assert_eq!(w1_row.meta["depth"], 1);
    assert!(w1_row.meta["last_seq"].as_u64().unwrap() >= pre_seq.seq);
    assert!(w1_row.offline, "w1 marked offline on drain");

    // Verify agent_list enriched fields in place.
    {
        let calls = tool_outputs.lock().unwrap();
        let list_json = calls
            .iter()
            .find(|(n, _)| n == "agent_list")
            .map(|(_, r)| serde_json::from_str::<Vec<Value>>(r).unwrap())
            .expect("agent_list output");
        let w1_entry = list_json
            .iter()
            .find(|v| v["id"] == "w1")
            .expect("w1 in agent_list");
        assert!(w1_entry.get("online").is_some());
        assert!(w1_entry.get("stale").is_some());
        assert!(w1_entry.get("age_secs").is_some());
        assert!(w1_entry.get("turn_active").is_some());
        assert_eq!(w1_entry["parent_agent_id"], "lead");
        assert_eq!(w1_entry["depth"], 1);
    }

    // Verify grandchild sleep process was killed by PGID drain on supervisor shutdown.
    let gpid: i32 = fs::read_to_string(log_dir.join("w1.gpid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(wait_for(Duration::from_secs(2), || !is_pid_alive(gpid)).await);
}

#[tokio::test]
async fn supervisor_enforces_depth_limit_and_emits_agent_exit_on_unexpected_exit() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("store.db");
    impromptu_store::seed_store_owner_path(&db, "human:owner").unwrap();
    let st = impromptu_store::open_store_path(&db).unwrap();
    let log_dir = dir.path().join("logs");
    let mock_bin = mock_imp_script(dir.path(), &log_dir);

    // 1. Depth limit rejected cleanly (depth=3 => child_depth=4 >= MAX_SUPERVISOR_DEPTH=4).
    let mut ctx_deep = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "d1",
            "agent_spawn",
            json!({"principal": "too_deep"}),
        )]),
        reply_text("depth-checked"),
    ])))
    .with(|c| {
        Turn::default().register(c);
        TestSup::new(sup_cfg(&st, dir.path(), &mock_bin, "sub3", false, 3)).register(c);
    });
    let err_seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let es_hook = Arc::clone(&err_seen);
    ctx_deep.on("err", ["tool.done"], move |i, _| {
        let es = Arc::clone(&es_hook);
        async move {
            if let Some(e) = i.event.payload["result"]["output"]["Err"].as_str() {
                es.lock().unwrap().push(e.to_string());
            }
            Ok(Output::default())
        }
    });
    let st_deep = run_turn(ctx_deep, "go").await.unwrap();
    assert!(st_deep
        .messages
        .iter()
        .any(|m| m.content == "depth-checked"));
    let errs = err_seen.lock().unwrap().clone();
    assert!(
        errs.iter().any(|s| s.contains("max spawn depth")),
        "{errs:?}"
    );

    // 2. Non-persistent one-shot parent: agent_start on missing agent (even with role) fails,
    // agent_stop on unmanaged Store agent emits `shutdown`, and child exit pushes `agent.exit`
    // (monotonic expected_turns), waking Turn 2 which spawns a second child.
    actor_upsert(
        &st,
        &impromptu_store::human_caller(),
        ActorUpsertReq {
            id: Some("ext1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let mut non_pers = sup_cfg(&st, dir.path(), &mock_bin, "lead", true, 0);
    non_pers.persistent = false;
    let mut ctx_exit = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![
            tc(
                "m1",
                "agent_start",
                json!({"principal": "missing_agent", "role": "worker"}),
            ),
            tc("st_ext", "agent_stop", json!({"principal": "ext1"})),
            tc(
                "o1",
                "agent_spawn",
                json!({"principal": "oneshot1", "keep_alive": false, "prompt": "do-job"}),
            ),
        ]),
        reply_text("spawned"),
        reply_calls(vec![tc(
            "o2",
            "agent_spawn",
            json!({"principal": "oneshot2", "keep_alive": false, "prompt": "do-job-2"}),
        )]),
        reply_text("handled-exit"),
        reply_text("done-2"),
    ])))
    .with(|c| {
        Turn::default().register(c);
        TestSup::new(non_pers).register(c);
    });
    let np_errs = Arc::new(Mutex::new(Vec::<String>::new()));
    let npe_hook = Arc::clone(&np_errs);
    ctx_exit.on("npe", ["tool.done"], move |i, _| {
        let es = Arc::clone(&npe_hook);
        async move {
            if let Some(e) = i.event.payload["result"]["output"]["Err"].as_str() {
                es.lock().unwrap().push(e.to_string());
            }
            Ok(Output::default())
        }
    });
    let exit_events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let ex_hook = Arc::clone(&exit_events);
    ctx_exit.on("ex", ["agent.exit"], move |i, _| {
        let ex = Arc::clone(&ex_hook);
        async move {
            ex.lock().unwrap().push(i.event.payload.clone());
            Ok(Output::default())
        }
    });
    let exit_replies = Arc::new(Mutex::new(Vec::<String>::new()));
    let er_hook = Arc::clone(&exit_replies);
    ctx_exit.on("er", ["turn.done"], move |i, _| {
        let er = Arc::clone(&er_hook);
        async move {
            if let Some(t) = i.event.payload["reply"].as_str() {
                er.lock().unwrap().push(t.to_string());
            }
            Ok(Output::default())
        }
    });
    ctx_exit.source(move |sink, _| async move {
        sink.push(impromptu_core::Event::new(
            "external",
            json!({"text": "spawn oneshot"}),
        ));
    });
    tokio::time::timeout(Duration::from_secs(5), ctx_exit.run())
        .await
        .unwrap()
        .unwrap();
    {
        let reps = exit_replies.lock().unwrap();
        assert!(reps.iter().any(|m| m == "done-2"), "{reps:?}");
        let np_e = np_errs.lock().unwrap();
        assert!(
            np_e.iter()
                .any(|s| s.contains("agent 'missing_agent' not found")),
            "{np_e:?}"
        );
        let evs = exit_events.lock().unwrap();
        assert!(
            evs.iter()
                .any(|v| v["principal"] == "oneshot1" && v["turn"] == true),
            "{evs:?}"
        );
        assert!(
            evs.iter()
                .any(|v| v["principal"] == "oneshot2" && v["turn"] == true),
            "{evs:?}"
        );
        assert!(
            st.events_since(0, None)
                .unwrap()
                .iter()
                .any(|e| e.kind == "shutdown" && e.target == "ext1"),
            "expected shutdown event for unmanaged Store agent 'ext1'"
        );
        assert!(actor_get(&st, "ext1").unwrap().unwrap().offline);
    }

    // 3. Failed respawn from Slot::Wait marks Slot::Done(true) + emits agent.exit without busy-spinning.
    let bin_rm = dir.path().join("ephemeral_imp.sh");
    fs::copy(&mock_bin, &bin_rm).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin_rm, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(log_dir.join("respawn_fail.fail"), b"1").unwrap();
    let mut ctx_rf = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "rf1",
            "agent_spawn",
            json!({"principal": "respawn_fail"}),
        )]),
        reply_text("spawned"),
        reply_text("crashed"),
        reply_text("respawn-failed-handled"),
    ])))
    .with(|c| {
        Turn::default().register(c);
        TestSup::new(sup_cfg(&st, dir.path(), &bin_rm, "lead", true, 0)).register(c);
    });
    let rf_evs = Arc::new(Mutex::new(Vec::<Value>::new()));
    let rf_hook = Arc::clone(&rf_evs);
    ctx_rf.on("rf", ["agent.exit"], move |i, _| {
        let rf = Arc::clone(&rf_hook);
        async move {
            rf.lock().unwrap().push(i.event.payload.clone());
            Ok(Output::default())
        }
    });
    let rf_wait = Arc::clone(&rf_evs);
    let bin_rm_bg = bin_rm.clone();
    ctx_rf.source(move |sink, _| {
        let rf = Arc::clone(&rf_wait);
        let b = bin_rm_bg.clone();
        async move {
            sink.push(impromptu_core::Event::new(
                "external",
                json!({"text": "go"}),
            ));
            assert!(wait_for(Duration::from_secs(3), || !rf.lock().unwrap().is_empty()).await);
            let _ = fs::remove_file(&b);
            assert!(
                wait_for(Duration::from_secs(3), || {
                    rf.lock()
                        .unwrap()
                        .iter()
                        .any(|v| v["error"].is_string() && v["will_respawn"] == false)
                })
                .await
            );
            sink.push(impromptu_core::Event::new("shutdown", json!({})));
        }
    });
    tokio::time::timeout(Duration::from_secs(5), ctx_rf.run())
        .await
        .unwrap()
        .unwrap();
    let got_rf = rf_evs.lock().unwrap();
    assert!(
        got_rf.iter().any(|v| v["principal"] == "respawn_fail"
            && v["error"].is_string()
            && v["will_respawn"] == false),
        "{got_rf:?}"
    );
}

#[tokio::test]
async fn supervisor_handles_oneshot_failure_model_respawn_sigterm_ignore_and_wait_restart() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("store.db");
    impromptu_store::seed_store_owner_path(&db, "human:owner").unwrap();
    let st = impromptu_store::open_store_path(&db).unwrap();
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let mock_bin = mock_imp_script(dir.path(), &log_dir);

    // Pre-seed `custom1` with a custom handle and `fail_once` so it crashes into Slot::Wait,
    // `os_fail` with `keep_alive=false` & `.fail` so it exits non-zero without respawning,
    // and `stubborn` ignoring SIGTERM so stop grace timeout must kill `-pgid` via `g.kill()`.
    fs::write(log_dir.join("os_fail.fail"), b"1").unwrap();
    fs::write(log_dir.join("custom1.fail_once"), b"1").unwrap();
    fs::write(log_dir.join("stubborn.ignore_term"), b"1").unwrap();
    actor_upsert(
        &st,
        &impromptu_store::human_caller(),
        ActorUpsertReq {
            id: Some("custom1".into()),
            handles: vec![
                "agent:custom1".into(),
                "role:worker".into(),
                "team:alpha".into(),
            ],
            ..Default::default()
        },
    )
    .unwrap();

    let mut cfg = sup_cfg(&st, dir.path(), &mock_bin, "lead", true, 0);
    cfg.max_children = 2;
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "f1",
            "agent_spawn",
            json!({"principal": "os_fail", "keep_alive": false, "prompt": "fail"}),
        )]),
        reply_text("os-spawned"),
        reply_calls(vec![
            tc(
                "s1",
                "agent_spawn",
                json!({"principal": "stubborn", "role": "worker"}),
            ),
            tc(
                "c1",
                "agent_start",
                json!({"principal": "custom1", "model": "mock/custom"}),
            ),
        ]),
        reply_text("started"),
        reply_calls(vec![
            tc("c2", "agent_start", json!({"principal": "custom1"})),
            tc("st", "agent_stop", json!({"principal": "stubborn"})),
        ]),
        reply_text("done"),
    ])))
    .with(|c| {
        Turn::default().register(c);
        TestSup::new(cfg).register(c);
    });

    let exit_events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let ex_hook = Arc::clone(&exit_events);
    ctx.on("ex", ["agent.exit"], move |i, _| {
        let ex = Arc::clone(&ex_hook);
        async move {
            ex.lock().unwrap().push(i.event.payload.clone());
            Ok(Output::default())
        }
    });
    let replies = Arc::new(Mutex::new(Vec::<String>::new()));
    let rep_hook = Arc::clone(&replies);
    ctx.on("rep", ["turn.done"], move |i, _| {
        let rep = Arc::clone(&rep_hook);
        async move {
            if let Some(t) = i.event.payload["reply"].as_str() {
                rep.lock().unwrap().push(t.to_string());
            }
            Ok(Output::default())
        }
    });

    let ld = log_dir.clone();
    let st_bg = st.clone();
    let rep_bg = Arc::clone(&replies);
    ctx.source(move |sink, _| {
        let (ld, st_bg, rep_bg) = (ld.clone(), st_bg.clone(), Arc::clone(&rep_bg));
        async move {
            sink.push(impromptu_core::Event::new(
                "external",
                json!({"text": "go"}),
            ));
            assert!(
                wait_for(Duration::from_secs(4), || rep_bg
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|r| r == "done"))
                .await
            );
            // Wait for grace timeout (~300ms) to kill SIGTERM-ignoring grandchild via g.kill().
            let gpid: i32 = fs::read_to_string(ld.join("stubborn.gpid"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert!(wait_for(Duration::from_secs(3), || !is_pid_alive(gpid)).await);
            assert!(
                wait_for(Duration::from_secs(2), || actor_get(&st_bg, "stubborn")
                    .ok()
                    .flatten()
                    .is_some_and(|r| r.offline))
                .await
            );
            tokio::time::sleep(Duration::from_millis(120)).await;
            sink.push(impromptu_core::Event::new("shutdown", json!({})));
        }
    });
    tokio::time::timeout(Duration::from_secs(10), ctx.run())
        .await
        .unwrap()
        .unwrap();

    let evs = exit_events.lock().unwrap();
    let os_ev = evs
        .iter()
        .find(|v| v["principal"] == "os_fail")
        .expect("os_fail exit event");
    assert_eq!(os_ev["ok"], false);
    assert_eq!(os_ev["will_respawn"], false);
    assert_eq!(
        evs.iter().filter(|v| v["principal"] == "os_fail").count(),
        1,
        "keep_alive=false must not respawn: {evs:?}"
    );

    // Verify `custom1` preserved both its custom handle `team:alpha` and `--model mock/custom`.
    let custom_row = actor_get(&st, "custom1").unwrap().expect("custom1 row");
    assert!(
        custom_row.handles_list().iter().any(|h| h == "team:alpha"),
        "{:?}",
        custom_row.handles_list()
    );
    let custom_env = fs::read_to_string(log_dir.join("custom1.env")).unwrap();
    assert!(custom_env.contains("--model mock/custom"), "{custom_env}");
}

#[tokio::test]
async fn supervisor_forwards_shared_store_socket_env_to_children() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("lead_shared.db");
    let log_dir = dir.path().join("logs");
    let mock_bin = mock_imp_script(dir.path(), &log_dir);
    let store_bin = common::find_runfile("impromptu-store");
    let sock = impromptu_store::resolve_shared_store_socket_path(&db);

    let server = impromptu_store::SharedStoreServer::spawn(Some(&store_bin), None, &sock).unwrap();
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "s1",
            "agent_spawn",
            json!({"principal": "worker1", "role": "worker", "prompt": "hi"}),
        )]),
        reply_text("done"),
    ])));
    Turn::default().register(&mut ctx);
    let wired = wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            store_override: Some(&db),
            fallback_principal: Some("lead"),
            role: Some("lead"),
            store_socket: Some(&sock),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wired.store_socket.as_deref(), Some(sock.as_path()));
    let mut cfg = sup_cfg(
        &support::recover_test_store(wired.store.as_ref().unwrap()),
        dir.path(),
        &mock_bin,
        "lead",
        true,
        0,
    );
    cfg.store_socket = wired.store_socket.clone();
    TestSup::new(cfg).register(&mut ctx);

    let replies = Arc::new(Mutex::new(Vec::<String>::new()));
    let rep_hook = Arc::clone(&replies);
    ctx.on("rep", ["turn.done"], move |i, _| {
        let rep = Arc::clone(&rep_hook);
        async move {
            if let Some(t) = i.event.payload["reply"].as_str() {
                rep.lock().unwrap().push(t.to_string());
            }
            Ok(Output::default())
        }
    });
    let rep_bg = Arc::clone(&replies);
    ctx.source(move |sink, _| {
        let rep_bg = Arc::clone(&rep_bg);
        async move {
            sink.push(impromptu_core::Event::new(
                "external",
                json!({"text": "go"}),
            ));
            assert!(
                wait_for(Duration::from_secs(4), || rep_bg
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|r| r == "done"))
                .await
            );
            sink.push(impromptu_core::Event::new("shutdown", json!({})));
        }
    });
    tokio::time::timeout(Duration::from_secs(10), ctx.run())
        .await
        .unwrap()
        .unwrap();

    let w1_env = fs::read_to_string(log_dir.join("worker1.env")).unwrap();
    assert!(
        w1_env.contains(&format!("store_socket={}", sock.display())),
        "expected store_socket in child env, got:\n{w1_env}"
    );
    drop(wired);
    drop(server);
}

#[test]
fn capacity_watchdog_sweep_emits_cooldown_gated_checkpoint_to_escalate_nudges() {
    use {actor_upsert, ActorUpsertReq};
    use {CapacityWatchdogConfig, NudgeKind, SwarmCapacityWatchdog};
    use impromptu_store::{Caller, CommitOp, StoreOpener};

    let st = impromptu_store::RpcStoreOpener::default()
        .open(&impromptu_store::StoreTarget::Memory)
        .expect("open memory store via RPC");
    let caller = Caller::new("pm");

    // Seed two agents: w1 (busy working_on stalled node) and w2 (idle, standing).
    actor_upsert(
        &st,
        &Caller::new("w1"),
        ActorUpsertReq {
            id: Some("w1".into()),
            working_on: Some("task-stalled".into()),
            meta: Some(json!({"active_turn": true})),
            ..Default::default()
        },
    )
    .unwrap();
    actor_upsert(
        &st,
        &Caller::new("w2"),
        ActorUpsertReq {
            id: Some("w2".into()),
            handles: vec!["standing".into(), "ephemeral".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // Seed stalled node (`task-stalled`), parked node (`task-parked`), and terminal node (`task-done`).
    let ops = vec![
        CommitOp::PutNode {
            id: Some("task-stalled".into()),
            tags: vec!["task".into()],
            owner: "agent:w1".into(),
            body: json!({"title": "Stuck work", "status": "in_progress"}),
        },
        CommitOp::PutNode {
            id: Some("task-parked".into()),
            tags: vec!["task".into()],
            owner: "agent:w1".into(),
            body: json!({"title": "Parked work", "status": "in_progress", "parked_reason": "awaiting spec"}),
        },
        CommitOp::PutNode {
            id: Some("task-done".into()),
            tags: vec!["task".into()],
            owner: "agent:w1".into(),
            body: json!({"title": "Done work", "status": "done"}),
        },
    ];
    st.commit(&[], &ops).unwrap();
    let base_ms = st
        .node_query(impromptu_store::NodeQuery::default())
        .unwrap()
        .into_iter()
        .find(|n| n.id == "task-stalled")
        .unwrap()
        .updated_at;

    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        agent_stale_secs: 90,
        stall_checkpoint_secs: 300,
        stall_escalate_secs: 600,
        nudge_cooldown_secs: 180,
        ephemeral_idle_grace_secs: 60,
        escalation_target: "role:lead".into(),
        ..Default::default()
    });

    // At +350s: task-stalled gets NudgeKind::Checkpoint; task-parked & task-done are skipped; standing agent w2 never retires.
    let r1 = wd.sweep(&st, &caller, base_ms + 350_000).unwrap();
    assert_eq!(r1.nudges.len(), 1);
    assert_eq!(r1.nudges[0].node_id, "task-stalled");
    assert_eq!(r1.nudges[0].kind, NudgeKind::Checkpoint);
    assert_eq!(r1.nudges[0].target, "agent:w1");
    assert!(
        r1.retired_workers.is_empty(),
        "standing agent must never retire"
    );
    let w1_entry = r1.agents.iter().find(|a| a.principal == "w1").unwrap();
    assert_eq!(w1_entry.working_on.as_deref(), Some("task-stalled"));
    assert_eq!(w1_entry.open_node_count, 2);
    assert!(w1_entry.lease_age_secs.is_some_and(|s| s >= 350));

    // Re-sweeping at +400s (within 180s cooldown) is suppressed (including across a fresh watchdog instance!).
    let mut wd_restarted = SwarmCapacityWatchdog::new(wd.cfg.clone());
    let r2 = wd_restarted.sweep(&st, &caller, base_ms + 400_000).unwrap();
    assert!(
        r2.nudges.is_empty(),
        "cooldown must suppress duplicate nudges"
    );

    // At +650s (>= 600s escalate threshold & past cooldown): emits NudgeKind::Escalate to role:lead.
    let r3 = wd_restarted.sweep(&st, &caller, base_ms + 650_000).unwrap();
    assert!(
        r3.nudges.iter().any(|n| n.node_id == "task-stalled"
            && n.kind == NudgeKind::Escalate
            && n.target == "role:lead"),
        "expected escalate nudge, got {:?}",
        r3.nudges
    );

    // Heartbeating idle ephemeral worker still retires once continuous idle grace elapses,
    // and resets its idle clock if it briefly becomes busy.
    actor_upsert(
        &st,
        &Caller::new("eph-hb"),
        ActorUpsertReq {
            id: Some("eph-hb".into()),
            handles: vec!["ephemeral".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let t0 = base_ms + 700_000;
    let s1 = wd_restarted.sweep(&st, &caller, t0).unwrap();
    assert!(!s1.retired_workers.contains(&"eph-hb".to_string()));

    // Refresh heartbeat while idle -> still retires once continuous idle grace (60s) elapses!
    touch_actor_heartbeat(&st, "eph-hb");
    let s2 = wd_restarted.sweep(&st, &caller, t0 + 30_000).unwrap();
    assert!(!s2.retired_workers.contains(&"eph-hb".to_string()));

    // Brief active turn clears continuous idle clock.
    actor_upsert(
        &st,
        &Caller::new("eph-hb"),
        ActorUpsertReq {
            id: Some("eph-hb".into()),
            meta: Some(json!({"ephemeral": true, "active_turn": true})),
            ..Default::default()
        },
    )
    .unwrap();
    let _ = wd_restarted.sweep(&st, &caller, t0 + 40_000).unwrap();

    // Idle again -> needs full 60s continuous idle even while heartbeats keep arriving.
    actor_upsert(
        &st,
        &Caller::new("eph-hb"),
        ActorUpsertReq {
            id: Some("eph-hb".into()),
            meta: Some(json!({"ephemeral": true, "active_turn": false})),
            ..Default::default()
        },
    )
    .unwrap();
    let s3 = wd_restarted.sweep(&st, &caller, t0 + 50_000).unwrap();
    assert!(!s3.retired_workers.contains(&"eph-hb".to_string()));
    touch_actor_heartbeat(&st, "eph-hb");
    let s4 = wd_restarted.sweep(&st, &caller, t0 + 115_000).unwrap();
    assert!(
        s4.retired_workers.contains(&"eph-hb".to_string()),
        "heartbeating idle ephemeral worker must retire after continuous idle grace: {:?}",
        s4.retired_workers
    );
}

#[tokio::test]
async fn supervisor_watchdog_auto_retires_idle_ephemeral_workers_only() {
    use {actor_get, actor_upsert, ActorUpsertReq};
    use CapacityWatchdogConfig;
    use impromptu_store::Caller;

    let dir = TempDir::new().unwrap();
    let st = impromptu_store::open_store_path(dir.path().join("store.db")).unwrap();
    let log_dir = dir.path().join("logs");
    let mock_bin = mock_imp_script(dir.path(), &log_dir);

    // Seed an unrelated supervisor's ephemeral worker AND lead self-tagged ephemeral; neither
    // belongs to this supervisor's active members so neither may be stopped/deleted.
    let ext_caller = Caller::new("other-eph");
    actor_upsert(
        &st,
        &ext_caller,
        ActorUpsertReq {
            id: Some("other-eph".into()),
            handles: vec!["ephemeral".into()],
            ..Default::default()
        },
    )
    .unwrap();
    actor_upsert(
        &st,
        &Caller::new("lead"),
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["ephemeral".into()],
            ..Default::default()
        },
    )
    .unwrap();
    // `ephemeral_for:task-99` retires strictly once its bound card is `status:done`.
    st.node_put(
        &Caller::new("lead"),
        impromptu_store::NodePutReq {
            id: Some("task-99".into()),
            tags: vec!["task".into(), "status:done".into()],
            body: json!({"title": "Closed card", "status": "done"}),
            expected_version: None,
        },
    )
    .unwrap();

    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![
            tc(
                "s_perm",
                "agent_spawn",
                json!({"principal": "perm1", "role": "worker", "keep_alive": true}),
            ),
            tc(
                "s_eph",
                "agent_spawn",
                json!({"principal": "eph1", "role": "worker", "keep_alive": true, "tags": ["ephemeral", "ephemeral_for:task-99"]}),
            ),
        ]),
        reply_text("both-spawned"),
    ])))
    .with(|c| {
        Turn::default().register(c);
        TestSup::new(sup_cfg(&st, dir.path(), &mock_bin, "lead", true, 0))
            .with_watchdog(CapacityWatchdogConfig {
                enabled: true,
                sweep_interval_secs: 1,
                ephemeral_idle_grace_secs: 1,
                delete_retired_ephemeral: true,
                ..Default::default()
            })
            .register(c);
    });

    let st_arc = st.clone();
    ctx.source(move |sink, _| {
        let st_bg = st_arc.clone();
        async move {
            sink.push(impromptu_core::Event::new(
                "external",
                json!({"text": "go"}),
            ));
            // Wait for both perm1 and eph1 to register, then verify eph1 is retired & deleted while perm1 stays alive!
            assert!(
                wait_for(Duration::from_secs(4), || {
                    actor_get(&st_bg, "perm1").ok().flatten().is_some()
                        && actor_get(&st_bg, "eph1").ok().flatten().is_some()
                })
                .await
            );
            assert!(
                wait_for(Duration::from_secs(6), || {
                    actor_get(&st_bg, "perm1").ok().flatten().is_some()
                        && actor_get(&st_bg, "eph1").ok().flatten().is_none()
                })
                .await
            );
            sink.push(impromptu_core::Event::new("shutdown", json!({})));
        }
    });
    tokio::time::timeout(Duration::from_secs(10), ctx.run())
        .await
        .unwrap()
        .unwrap();

    assert!(
        actor_get(&st, "perm1").unwrap().is_some(),
        "permanent worker must stay"
    );
    assert!(
        actor_get(&st, "eph1").unwrap().is_none(),
        "idle ephemeral worker must be retired"
    );
    assert!(
        actor_get(&st, "other-eph").unwrap().is_some(),
        "unrelated supervisor's ephemeral worker must NOT be stopped/deleted"
    );
    assert!(
        actor_get(&st, "lead").unwrap().is_some(),
        "self_principal must NOT be stopped/deleted"
    );
}

#[tokio::test]
async fn rolling_agent_reload_drains_gracefully_escalates_on_timeout_and_preserves_specs() {
    use {AgentReloadArgs, ReloadItemStatus};

    let dir = TempDir::new().unwrap();
    let db = dir.path().join("store.db");
    let st = impromptu_store::open_store_path(&db).unwrap();
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    let mock_bin = dir.path().join("reload_mock.sh");
    write_exec_script(
        &mock_bin,
        &format!(
            r#"#!/usr/bin/env sh
set -eu
principal=""
prev=""
for a in "$@"; do
  case "$prev" in
    --principal) principal="$a" ;;
  esac
  prev="$a"
done
mkdir -p "{ld}"
printf '%s|%s\n' "$$" "$*" >> "{ld}/$principal.launches"
trap '' TERM
sleep 30 &
gpid=$!
while kill -0 "$gpid" 2>/dev/null; do
  if [ -f "{ld}/$principal.stop" ]; then
    rm -f "{ld}/$principal.stop"
    kill "$gpid" 2>/dev/null || true
    exit 0
  fi
  sleep 0.02
done
"#,
            ld = log_dir.display()
        ),
    );

    // Seed an offline Store agent to verify `Skipped` reporting.
    actor_upsert(
        &st,
        &Caller::new("offline_ag"),
        ActorUpsertReq {
            id: Some("offline_ag".into()),
            ..Default::default()
        },
    )
    .unwrap();
    mark_actor_offline(&st, "offline_ag");

    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![
            tc(
                "s1",
                "agent_spawn",
                json!({
                    "principal": "w1",
                    "role": "worker",
                    "model": "m-w1",
                    "prompt": "stay-sharp",
                    "tags": ["pool:gold"]
                }),
            ),
            tc(
                "s2",
                "agent_spawn",
                json!({
                    "principal": "w2",
                    "role": "planner",
                    "model": "m-w2",
                    "prompt": "plan-it",
                    "tags": ["pool:silver"]
                }),
            ),
        ]),
        reply_text("spawned"),
    ])));
    Turn::default().register(&mut ctx);
    let sup = TestSup::new(sup_cfg(&st, dir.path(), &mock_bin, "lead", true, 0));
    let reload_handle = sup.reload_handle();
    sup.register(&mut ctx);

    let st_bg = st.clone();
    let ld_bg = log_dir.clone();
    let rh_bg = reload_handle.clone();
    ctx.source(move |sink, _| {
        let st_bg = st_bg.clone();
        let ld_bg = ld_bg.clone();
        let rh_bg = rh_bg.clone();
        async move {
            sink.push(impromptu_core::Event::new("external", json!({"text": "boot"})));
            assert!(
                wait_for(Duration::from_secs(5), || {
                    ld_bg.join("w1.launches").exists() && ld_bg.join("w2.launches").exists()
                })
                .await
            );

            // 1. Invalid inputs fail closed immediately.
            assert!(rh_bg
                .reload(AgentReloadArgs {
                    drain_timeout_secs: Some(0),
                    ..Default::default()
                })
                .await
                .unwrap_err()
                .contains("drain_timeout_secs"));
            assert!(rh_bg
                .reload(AgentReloadArgs {
                    max_concurrent: Some(0),
                    ..Default::default()
                })
                .await
                .unwrap_err()
                .contains("max_concurrent"));
            assert!(rh_bg
                .reload(AgentReloadArgs {
                    principals: Some(Vec::new()),
                    ..Default::default()
                })
                .await
                .unwrap_err()
                .contains("principals"));

            // 2. Start rolling reload (`max_concurrent = 1`, `drain_timeout_secs = 1`).
            let pre_seq = st_bg.head_seq().unwrap_or(0);
            let rh_run = rh_bg.clone();
            let reload_fut = tokio::spawn(async move {
                rh_run
                    .reload(AgentReloadArgs {
                        principals: Some(vec![
                            "w1".into(),
                            "w2".into(),
                            "offline_ag".into(),
                            "missing_ag".into(),
                        ]),
                        drain_timeout_secs: Some(1),
                        max_concurrent: Some(1),
                        reason: Some("config_update".into()),
                        ..Default::default()
                    })
                    .await
            });

            // Wait until `w1` receives `shutdown` event; verify `w2` has NOT been told to shut down yet!
            assert!(
                wait_for(Duration::from_secs(3), || {
                    st_bg
                        .events_since(pre_seq, None)
                        .unwrap_or_default()
                        .iter()
                        .any(|ev| ev.kind == "shutdown" && ev.target == "w1")
                })
                .await
            );
            let mid_events = st_bg.events_since(pre_seq, None).unwrap();
            assert!(
                !mid_events
                    .iter()
                    .any(|ev| ev.kind == "shutdown" && ev.target == "w2"),
                "max_concurrent=1 must keep w2 live while w1 drains: {mid_events:?}"
            );

            // Concurrent reload attempt fails closed.
            let dup_err = rh_bg
                .reload(AgentReloadArgs::default())
                .await
                .unwrap_err();
            assert!(dup_err.contains("already in progress"), "{dup_err}");

            // Allow `w1` to exit gracefully before `drain_timeout_secs = 1`.
            fs::write(ld_bg.join("w1.stop"), b"1").unwrap();

            // Wait for `w1` to relaunch AND `w2` to then enter drain (w2 ignores stop -> hits 1s timeout -> PGID kill).
            let report = tokio::time::timeout(Duration::from_secs(6), reload_fut)
                .await
                .unwrap()
                .unwrap()
                .unwrap();

            assert!(!report.ok, "missing_ag should mark ok=false: {report:?}");
            assert_eq!(report.results.len(), 4);
            assert_eq!(report.reloaded, 2, "{report:?}");
            let r_w1 = report.results.iter().find(|r| r.principal == "w1").unwrap();
            assert_eq!(r_w1.status, ReloadItemStatus::Reloaded);
            assert!(!r_w1.escalated_sigkill, "w1 exited gracefully: {r_w1:?}");
            let s_w1 = rh_bg.saved_spec("w1").unwrap();
            assert_eq!(s_w1.role.as_deref(), Some("worker"));
            assert_eq!(s_w1.model.as_deref(), Some("m-w1"));

            let r_w2 = report.results.iter().find(|r| r.principal == "w2").unwrap();
            assert_eq!(r_w2.status, ReloadItemStatus::Reloaded);
            assert!(r_w2.escalated_sigkill, "w2 should escalate to PGID kill: {r_w2:?}");
            let s_w2 = rh_bg.saved_spec("w2").unwrap();
            assert_eq!(s_w2.role.as_deref(), Some("planner"));
            assert_eq!(s_w2.model.as_deref(), Some("m-w2"));

            assert_eq!(report.skipped, 1, "{report:?}");
            assert!(
                report
                    .results
                    .iter()
                    .any(|r| r.status == ReloadItemStatus::Skipped && r.principal == "offline_ag")
            );
            assert_eq!(report.failed, 1, "{report:?}");
            assert!(
                report
                    .results
                    .iter()
                    .any(|r| r.status == ReloadItemStatus::Failed && r.principal == "missing_ag")
            );

            // 3. Clean reload of `w1` alone returns `ok: true` with preserved specs.
            let rh_ok = rh_bg.clone();
            let single_fut = tokio::spawn(async move {
                rh_ok
                    .reload(AgentReloadArgs {
                        principals: Some(vec!["w1".into()]),
                        drain_timeout_secs: Some(1),
                        max_concurrent: Some(1),
                        reason: Some("single_check".into()),
                        ..Default::default()
                    })
                    .await
            });
            let after_seq = st_bg.head_seq().unwrap_or(0);
            assert!(
                wait_for(Duration::from_secs(3), || {
                    st_bg
                        .events_since(after_seq.saturating_sub(5), None)
                        .unwrap_or_default()
                        .iter()
                        .any(|ev| {
                            ev.kind == "shutdown"
                                && ev.target == "w1"
                                && ev.payload["detail"] == "single_check"
                        })
                })
                .await
            );
            fs::write(ld_bg.join("w1.stop"), b"1").unwrap();
            let ok_rep = single_fut.await.unwrap().unwrap();
            assert!(ok_rep.ok, "{ok_rep:?}");
            assert_eq!(ok_rep.reloaded, 1);

            sink.push(impromptu_core::Event::new("shutdown", json!({})));
        }
    });

    tokio::time::timeout(Duration::from_secs(15), ctx.run())
        .await
        .unwrap()
        .unwrap();

    // Verify preserved role, model, prompt, and Store tags across relaunches!
    let w1_lines: Vec<String> = fs::read_to_string(log_dir.join("w1.launches"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(w1_lines.len(), 3, "w1 should have initial + 2 reloads: {w1_lines:?}");
    for line in &w1_lines {
        assert!(line.contains("--role worker"), "{line}");
        assert!(line.contains("--model m-w1"), "{line}");
        assert!(line.contains("-p stay-sharp"), "{line}");
    }
    let w2_lines: Vec<String> = fs::read_to_string(log_dir.join("w2.launches"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(w2_lines.len(), 2, "w2 should have initial + 1 reload: {w2_lines:?}");
    for line in &w2_lines {
        assert!(line.contains("--role planner"), "{line}");
        assert!(line.contains("--model m-w2"), "{line}");
        assert!(line.contains("-p plan-it"), "{line}");
    }
    let w1_row = actor_get(&st, "w1").unwrap().unwrap();
    assert!(w1_row.handles_list().iter().any(|h| h == "pool:gold"));
}

#[tokio::test]
async fn agent_reload_tool_invocation_and_shutdown_cancellation() {
    use AgentReloadArgs;
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("store.db");
    let st = impromptu_store::open_store_path(&db).unwrap();
    let log_dir = dir.path().join("logs");
    let mock_bin = mock_imp_script(dir.path(), &log_dir);

    let tool_outputs: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let to_hook = Arc::clone(&tool_outputs);

    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "s1",
            "agent_spawn",
            json!({"principal": "w1", "role": "worker", "prompt": "hi"}),
        )]),
        reply_calls(vec![tc(
            "rl1",
            "agent_reload",
            json!({"principals": ["w1"], "drain_timeout_secs": 1}),
        )]),
        reply_text("reloaded-via-tool"),
    ])));
    Turn::default().register(&mut ctx);
    TestSup::new(sup_cfg(&st, dir.path(), &mock_bin, "lead", true, 0)).register(&mut ctx);
    ctx.on("cap", ["tool.done"], move |i, _| {
        let out = Arc::clone(&to_hook);
        async move {
            let name = i.event.payload["call"]["name"].as_str().unwrap_or("").to_string();
            let res = i.event.payload["result"]["output"]["Ok"]
                .as_str()
                .unwrap_or("")
                .to_string();
            out.lock().unwrap().push((name, res));
            Ok(Output::default())
        }
    });

    let ld_bg = log_dir.clone();
    let to_bg = Arc::clone(&tool_outputs);
    ctx.source(move |sink, _| {
        let ld_bg = ld_bg.clone();
        let to_bg = to_bg.clone();
        async move {
            sink.push(impromptu_core::Event::new("external", json!({"text": "go"})));
            assert!(
                wait_for(Duration::from_secs(4), || ld_bg.join("w1.gpid").exists()).await
            );
            assert!(
                wait_for(Duration::from_secs(6), || {
                    let _ = fs::write(ld_bg.join("w1.stop"), b"1");
                    to_bg
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(n, _)| n == "agent_reload")
                })
                .await
            );
            sink.push(impromptu_core::Event::new("shutdown", json!({})));
        }
    });

    tokio::time::timeout(Duration::from_secs(10), ctx.run())
        .await
        .unwrap()
        .unwrap();

    {
        let caps = tool_outputs.lock().unwrap();
        let (_, raw_reload) = caps.iter().find(|(n, _)| n == "agent_reload").unwrap();
        let rep: Value = serde_json::from_str(raw_reload).unwrap();
        assert_eq!(rep["ok"], true, "{rep}");
        assert_eq!(rep["results"][0]["principal"], "w1", "{rep}");
    }

    // Mid-flight shutdown cancellation: start reload on stubborn worker, trigger `shutdown`, verify clean Err.
    let db2 = dir.path().join("store2.db");
    let st2 = impromptu_store::open_store_path(&db2).unwrap();
    let log2 = dir.path().join("logs2");
    let mock2 = mock_imp_script(dir.path(), &log2);
    let mut ctx2 = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "s2",
            "agent_spawn",
            json!({"principal": "w_busy", "role": "worker"}),
        )]),
        reply_text("spawned2"),
    ])));
    Turn::default().register(&mut ctx2);
    let sup2 = TestSup::new(sup_cfg(&st2, dir.path(), &mock2, "lead", true, 0));
    let rh2 = sup2.reload_handle();
    sup2.register(&mut ctx2);
    let ld2 = log2.clone();
    ctx2.source(move |sink, _| {
        let ld2 = ld2.clone();
        let rh2 = rh2.clone();
        async move {
            sink.push(impromptu_core::Event::new("external", json!({"text": "go"})));
            assert!(wait_for(Duration::from_secs(4), || ld2.join("w_busy.gpid").exists()).await);
            let rh_inflight = rh2.clone();
            let fut = tokio::spawn(async move {
                rh_inflight
                    .reload(AgentReloadArgs {
                        principals: Some(vec!["w_busy".into()]),
                        drain_timeout_secs: Some(5),
                        ..Default::default()
                    })
                    .await
            });
            tokio::time::sleep(Duration::from_millis(50)).await;
            sink.push(impromptu_core::Event::new("shutdown", json!({})));
            let err = fut.await.unwrap().unwrap_err();
            assert!(err.contains("shutting down during reload"), "{err}");
        }
    });
    tokio::time::timeout(Duration::from_secs(10), ctx2.run())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn inproc_child_isolates_parent_sources_and_lifecycle_hooks_and_routes_self_emit() {
    use agent_test_common::MockModel;
    use impromptu_core::Output;
    use impromptu_turn::{ContextToolExt, FuncToolExt};
    use impromptu_store::NodePutReq;
    use impromptu_swarm::{
        actor_get, attach_error_escalation, set_working_on, AgentSpawnArgs, AgentStopArgs, StoreWiringOpts,
    };
    use impromptu_turn::Turn;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("store.db");
    let mut parent = Context::default();
    let wired = wire_store_agent_lifecycle(
        &mut parent,
        StoreWiringOpts {
            store_override: Some(&db_path),
            principal: Some("lead"),
            role: Some("lead"),
            host_shared_store: false,
            auto_shared_store: false,
            ..Default::default()
        },
    )
    .expect("wire parent store lifecycle");
    let store = wired.store.clone().expect("primary store");
    // Give parent `agent:lead` an active `working_on` edge on `task:parent-card`; an `inproc://`
    // child finishing turns or shutting down must NEVER mark `agent:lead` offline or drop this edge.
    let task_id = store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("task:parent-card".into()),
                tags: vec!["status:in_progress".into()],
                body: json!({ "title": "parent task" }),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
    impromptu_swarm::actor_upsert(
        store.as_ref(),
        &Caller::new("lead"),
        impromptu_swarm::ActorUpsertReq::default(),
    )
    .unwrap();
    set_working_on(store.as_ref(), &Caller::new("lead"), Some(&task_id)).unwrap();
    let _ = attach_error_escalation(
        &mut parent,
        Some(&store),
        Some("lead"),
        Some("lead"),
        Some("human:owner"),
    );

    // Parent background source that MUST NOT be re-spawned inside forked `inproc://` children.
    let parent_source_runs = Arc::new(AtomicUsize::new(0));
    let psr = Arc::clone(&parent_source_runs);
    parent.source(move |_sink, stop| {
        let psr = Arc::clone(&psr);
        async move {
            psr.fetch_add(1, Ordering::SeqCst);
            stop.cancelled().await;
        }
    });

    // Track bare/`self` `ctx.emit` delivery and child `app.shutdown` count inside Turn-driven children.
    let self_pings = Arc::new(AtomicUsize::new(0));
    let sp_c = Arc::clone(&self_pings);
    parent.on("child_self_observer", ["child.self_ping"], move |_, _| {
        sp_c.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });
    let child_shutdowns = Arc::new(Mutex::new(std::collections::BTreeMap::<String, usize>::new()));
    let csd = Arc::clone(&child_shutdowns);
    parent.on("child_shutdown_counter", ["app.shutdown"], move |inp, _| {
        if let Some(id) = inp
            .ctx
            .as_ref()
            .and_then(|c| impromptu_turn::ContextTurnExt::trusted(c.as_ref()).get("spawn_id").cloned())
            .and_then(|v| v.as_str().map(str::to_string))
        {
            *csd.lock().unwrap().entry(id).or_insert(0) += 1;
        }
        async { Ok(Output::default()) }
    });
    parent.tool(impromptu_core::Func::tool(
        json!({
            "name": "emit_self_ping",
            "description": "emit bare child.self_ping",
            "parameters": { "type": "object" },
        }),
        |inp| async move {
            let c = inp.ctx.as_ref().expect("ctx");
            let receipts = c
                .emit(impromptu_core::Event::new("child.self_ping", json!({ "ok": true })), None)
                .await?;
            Ok(Output::text(json!({ "routed": receipts.len() }).to_string()))
        },
    ));

    let model = MockModel::scripted(vec![
        // Single-shot child turn: calls `emit_self_ping`, then finishes.
        reply_calls(vec![tc("c1", "emit_self_ping", json!({}))]),
        reply_text("oneshot-done"),
        // Persistent (`keep_alive = true`) child: completes two separate turns before explicit stop.
        reply_text("ka-turn-1"),
        reply_text("ka-turn-2"),
    ]);
    impromptu_turn::ContextTurnExt::set_model(&mut parent, Arc::new(model));
    parent.install(&Turn::default()).unwrap();

    let parent_inbox = impromptu_core::EventQueue::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        cwd: tmp.path().to_path_buf(),
        parent_sink: Some(parent_inbox.clone()),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    parent.install(&spawn).unwrap();
    let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(support::recover_test_store(&store.clone())), sh.clone()).with_store_host(support::test_swarm_store_host());
    ab_cfg.poll_control_events = true;
    parent.install(&ActorBridge::new(ab_cfg)).unwrap();
    sh.sync_context(&parent);

    // 1. Single-shot `inproc://oneshot` completes tool call (bare `ctx.emit`) + exits cleanly.
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://oneshot".into()),
            role: Some("worker".into()),
            prompt: Some("ping self".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&parent),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(4), || !sh.is_running("oneshot")).await);
    assert_eq!(
        parent_source_runs.load(Ordering::SeqCst),
        0,
        "inproc child must never re-spawn parent background sources"
    );
    assert_eq!(
        self_pings.load(Ordering::SeqCst),
        1,
        "bare/self ctx.emit inside Turn-driven inproc child must attach EmitRouter and dispatch"
    );
    assert_eq!(child_shutdowns.lock().unwrap().get("oneshot").copied(), Some(1));

    let lead_after_oneshot = actor_get(store.as_ref(), "lead").unwrap().expect("lead actor");
    assert!(
        !lead_after_oneshot.offline,
        "parent 'lead' must remain online after inproc child completes & shuts down"
    );
    assert_eq!(
        lead_after_oneshot.working_on.as_deref(),
        Some(task_id.as_str()),
        "parent working_on edge must remain intact"
    );

    // 2. Persistent `keep_alive = true` child runs 2 turns with ZERO per-turn `app.shutdown`,
    //    firing `app.shutdown` only once upon `agent_stop` — while parent stays online.
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://keeper".into()),
            role: Some("worker".into()),
            prompt: Some("first".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&parent),
    )
    .await
    .unwrap();
    let seen_replies = Arc::new(Mutex::new(Vec::<String>::new()));
    let drain_replies = || {
        while let Some(ev) = parent_inbox.try_pop() {
            if ev.kind == "agent.reply" {
                if let Some(t) = ev.payload["text"].as_str() {
                    seen_replies.lock().unwrap().push(t.to_string());
                }
            }
        }
    };
    assert!(
        wait_for(Duration::from_secs(4), || {
            drain_replies();
            seen_replies.lock().unwrap().iter().any(|t| t == "ka-turn-1")
        })
        .await
    );
    assert_eq!(
        child_shutdowns.lock().unwrap().get("keeper").copied().unwrap_or(0),
        0,
        "keep_alive=true child must not fire spurious per-turn app.shutdown"
    );
    sh.deliver_uri_event(
        "inproc://keeper",
        impromptu_core::Event::new("agent.message", json!({ "from": "lead", "text": "second" })),
    )
    .await
    .unwrap();
    assert!(
        wait_for(Duration::from_secs(4), || {
            drain_replies();
            seen_replies.lock().unwrap().iter().any(|t| t == "ka-turn-2")
        })
        .await
    );
    assert_eq!(child_shutdowns.lock().unwrap().get("keeper").copied().unwrap_or(0), 0);
    assert_eq!(parent_source_runs.load(Ordering::SeqCst), 0);

    sh.tool_stop(AgentStopArgs { principal: "keeper".into(), ..Default::default() })
        .await
        .unwrap();
    assert!(
        wait_for(Duration::from_secs(4), || {
            child_shutdowns.lock().unwrap().get("keeper").copied() == Some(1)
        })
        .await
    );
    let lead_final = actor_get(store.as_ref(), "lead").unwrap().expect("lead actor");
    assert!(!lead_final.offline, "parent 'lead' must still be online after keeper stops");
    assert_eq!(lead_final.working_on.as_deref(), Some(task_id.as_str()));
}

#[tokio::test]
async fn inproc_child_agent_send_and_human_emit_use_child_principal_in_shared_and_rpc_modes() {
    use impromptu_core::Output;
    use impromptu_turn::{ContextToolExt, ContextTurnExt, ToolCall};
    use impromptu_swarm::{actor_upsert, ActorUpsertReq, AgentSpawnArgs};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    support::configure_swarm_store(&store);
    actor_upsert(
        &store,
        &Caller::new("lead"),
        ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
    )
    .unwrap();
    actor_upsert(
        &store,
        &Caller::new("peer"),
        ActorUpsertReq { id: Some("peer".into()), ..Default::default() },
    )
    .unwrap();

    let mut parent = Context::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    parent.install(&spawn).unwrap();
    let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(store.clone()), sh.clone()).with_store_host(support::test_swarm_store_host());
    ab_cfg.store_secret = Some(vec![0x5Au8; 32]);
    parent.install(&ActorBridge::new(ab_cfg)).unwrap();

    let done = Arc::new(Mutex::new(std::collections::BTreeSet::<String>::new()));
    let done_c = Arc::clone(&done);
    parent.on("send_as_child", ["agent.message"], move |inp, _| {
        let done_c = Arc::clone(&done_c);
        async move {
            let mut c = inp.ctx.as_ref().expect("ctx").as_ref().clone();
            let me = c.trusted()["spawn_id"].as_str().unwrap().to_string();
            let q = impromptu_core::EventQueue::default();
            let stop = tokio_util::sync::CancellationToken::new();
            // 1. `agent_send` fallback to Store actor `agent:peer`.
            c.invoke_tool_checked(
                ToolCall {
                    id: "s1".into(),
                    name: "agent_send".into(),
                    args: json!({ "principal": "peer", "text": format!("from-{me}") }),
                    signature: None,
                },
                0,
                0,
                &q,
                &stop,
            )
            .await
            .unwrap()
            .output?;
            // 2. `agent_send` to `human://alice` and direct `ctx.emit` to `human://bob`.
            c.invoke_tool_checked(
                ToolCall {
                    id: "s2".into(),
                    name: "agent_send".into(),
                    args: json!({ "principal": "human://alice", "text": format!("hi-alice-{me}") }),
                    signature: None,
                },
                0,
                0,
                &q,
                &stop,
            )
            .await
            .unwrap()
            .output?;
            c.emit(
                impromptu_core::Event::new("human.ping", json!({ "who": me })),
                Some(&["human://bob"]),
            )
            .await?;
            done_c.lock().unwrap().insert(me);
            Ok(Output::default())
        }
    });
    sh.sync_context(&parent);

    for (id, uri) in [
        ("c_shared", "inproc://c_shared?state_mode=shared_inproc"),
        ("c_rpc", "inproc://c_rpc?state_mode=rpc"),
    ] {
        sh.tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some(uri.into()),
                role: Some("worker".into()),
                prompt: Some("go".into()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&parent),
        )
        .await
        .unwrap();
        assert!(wait_for(Duration::from_secs(4), || done.lock().unwrap().contains(id)).await);
        let expected_actor = format!("agent:{id}");
        let all_events = store.events_since(0, Some(500)).unwrap();
        let peer_ev = all_events
            .iter()
            .find(|e| {
                e.target == "agent:peer"
                    && e.payload["text"].as_str() == Some(&format!("from-{id}"))
            })
            .expect("peer event committed");
        assert_eq!(peer_ev.actor, expected_actor, "agent_send spoofed parent: {peer_ev:?}");
        assert_eq!(peer_ev.payload["from"], json!(id));

        let alice_ev = all_events
            .iter()
            .find(|e| {
                e.target == "human:alice"
                    && e.payload["text"].as_str() == Some(&format!("hi-alice-{id}"))
            })
            .expect("human://alice event committed");
        assert_eq!(alice_ev.actor, expected_actor, "human:// via agent_send spoofed: {alice_ev:?}");
        assert_eq!(alice_ev.payload["from"], json!(id));

        let bob_ev = all_events
            .iter()
            .find(|e| e.target == "human:bob" && e.payload["who"] == json!(id))
            .expect("human://bob event committed");
        assert_eq!(bob_ev.actor, expected_actor, "direct human:// emit spoofed: {bob_ev:?}");
    }
}

#[tokio::test]
async fn inproc_spawn_applies_spec_model_without_mutating_parent_model_or_store_state() {
    use impromptu_models::{ModelRoute, ModelRouter, Models};
    use impromptu_swarm::{actor_get, AgentSpawnArgs};
    use impromptu_turn::{run_single_turn_prompt, Turn};

    let tmp = tempfile::tempdir().unwrap();

    // Case A: `Models::new().with_candidate(...)` + `Store` bound to `agent:lead`.
    let store = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    support::configure_swarm_store(&store);
    let m_parent = Arc::new(MockModel::scripted(vec![reply_text("parent-still-on-parent-model")]));
    let m_child = Arc::new(MockModel::scripted(vec![reply_text("served-by-child-model")]));

    let mut parent = Context::default();
    parent.set_state_io(
        store.scoped_state_fn("agent:lead"),
        store.scoped_state_put_fn("agent:lead"),
    );
    store
        .scoped_state_put_fn("agent:lead")(
            [("model_hint".to_string(), Some(json!("a-parent-model")))].into(),
        )
        .await
        .unwrap();
    parent
        .install(
            &Models::new()
                .with_candidate(
                    "a-parent-model",
                    Arc::new(impromptu_turn::TurnModelAdapter(m_parent.clone())),
                )
                .with_candidate(
                    "z-child-model",
                    Arc::new(impromptu_turn::TurnModelAdapter(m_child.clone())),
                )
                .with_store(store.clone())
                .with_actor("agent:lead"),
        )
        .unwrap();
    parent.install(&Turn::default()).unwrap();
    let replies = impromptu_core::EventQueue::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        parent_sink: Some(replies.clone()),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    parent.install(&spawn).unwrap();
    parent.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()))).unwrap();
    sh.sync_context(&parent);

    // Unknown `spec.model` must fail closed and roll back pre-committed Store actor.
    let bad = sh
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://bad_m".into()),
                role: Some("worker".into()),
                model: Some("nonexistent-model".into()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&parent),
        )
        .await
        .unwrap_err();
    assert!(bad.contains("inproc model swap"), "{bad}");
    assert!(
        actor_get(&store, "bad_m").unwrap().is_none_or(|a| a.offline),
        "failed model swap must roll back pre-committed actor"
    );

    // Valid `spec.model = "z-child-model"` executes on `m_child`, writes state to `agent:good_m`,
    // and leaves `agent:lead` Store state and parent `Model` untouched.
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://good_m".into()),
            role: Some("worker".into()),
            model: Some("z-child-model".into()),
            prompt: Some("hello child".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&parent),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(4), || !sh.is_running("good_m")).await);
    assert_eq!(m_child.reqs().len(), 1, "child must execute with z-child-model");
    assert_eq!(m_parent.reqs().len(), 0, "a-parent-model must not be called for child");
    assert_eq!(
        store.scoped_state_fn("agent:good_m")("model_hint".into()).await.unwrap(),
        Some(json!({ "model": "z-child-model" }))
    );
    assert_eq!(
        store.scoped_state_fn("agent:good_m")("models.active".into()).await.unwrap().unwrap()
            ["model"],
        json!("z-child-model")
    );
    assert_eq!(
        store.scoped_state_fn("agent:lead")("model_hint".into()).await.unwrap(),
        Some(json!("a-parent-model")),
        "parent Store model_hint must remain untouched"
    );
    assert!(
        store.scoped_state_fn("agent:lead")("models.active".into()).await.unwrap().is_none(),
        "child swap must not write models.active under agent:lead"
    );
    let parent_out = run_single_turn_prompt(&mut parent, "parent check").await.unwrap();
    assert_eq!(parent_out, "parent-still-on-parent-model");
    assert_eq!(m_parent.reqs().len(), 1);

    // Case B: `Models::new().with_router(ModelRouter)` + `RouterForkSync` isolates `agent:lead`.
    let store_r = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    support::configure_swarm_store(&store_r);
    store_r
        .scoped_state_put_fn("agent:lead")(
            [("model_hint".to_string(), Some(json!("r-parent")))].into(),
        )
        .await
        .unwrap();
    let mr_parent = Arc::new(MockModel::scripted(vec![reply_text("router-parent-ok")]));
    let mr_child = Arc::new(MockModel::scripted(vec![reply_text("router-child-ok")]));
    let router = ModelRouter::new(vec![
        ModelRoute::new("r-parent", Arc::new(impromptu_turn::TurnModelAdapter(mr_parent.clone()))),
        ModelRoute::new("r-child", Arc::new(impromptu_turn::TurnModelAdapter(mr_child.clone()))),
    ]);
    let mut rctx = Context::default();
    rctx.set_state_io(
        store_r.scoped_state_fn("agent:lead"),
        store_r.scoped_state_put_fn("agent:lead"),
    );
    rctx.install(
        &Models::new().with_router(router).with_store(store_r.clone()).with_actor("agent:lead"),
    )
    .unwrap();
    rctx.install(&Turn::default()).unwrap();
    let rspawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let rsh = rspawn.handle();
    rctx.install(&rspawn).unwrap();
    rctx.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store_r.clone()), rsh.clone()).with_store_host(support::test_swarm_store_host()))).unwrap();
    rsh.sync_context(&rctx);

    rsh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://rc".into()),
            role: Some("worker".into()),
            model: Some("r-child".into()),
            prompt: Some("route me".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&rctx),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(4), || !rsh.is_running("rc")).await);
    assert_eq!(mr_child.reqs().len(), 1);
    assert_eq!(mr_parent.reqs().len(), 0);
    assert_eq!(
        store_r.scoped_state_fn("agent:rc")("model_hint".into()).await.unwrap(),
        Some(json!({ "model": "r-child" }))
    );
    assert_eq!(
        store_r.scoped_state_fn("agent:rc")("models.active".into()).await.unwrap().unwrap()
            ["model"],
        json!("r-child")
    );
    assert_eq!(
        store_r.scoped_state_fn("agent:lead")("model_hint".into()).await.unwrap(),
        Some(json!("r-parent")),
        "RouterForkSync/models.swap must not overwrite agent:lead model_hint"
    );
}

#[tokio::test]
async fn shutdown_all_marks_parent_scoped_inproc_and_remote_offline_and_preserves_detached() {
    use impromptu_core::{Event, Output};
    use impromptu_swarm::{
        actor_get, AgentSpawnArgs, AgentStopArgs, ChildSpec, RemoteHandle, RemoteTransport,
    };

    struct TestRemote {
        stopped: Arc<Mutex<Vec<String>>>,
    }
    #[async_trait::async_trait]
    impl RemoteTransport for TestRemote {
        fn schemes(&self) -> &[&str] {
            &["mockrem"]
        }
        async fn spawn(&self, _parent: &str, spec: &ChildSpec) -> Result<RemoteHandle, String> {
            Ok(RemoteHandle { endpoint: spec.target.clone(), metadata: json!({}) })
        }
        async fn send(&self, _p: &str, _h: &RemoteHandle, _e: Event) -> Result<(), String> {
            Ok(())
        }
        async fn stop(&self, p: &str, _h: &RemoteHandle, _g: Duration) -> Result<(), String> {
            self.stopped.lock().unwrap().push(p.to_string());
            Ok(())
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    support::configure_swarm_store(&store);

    let stopped_remote = Arc::new(Mutex::new(Vec::<String>::new()));
    let det_msgs = Arc::new(Mutex::new(Vec::<String>::new()));
    let dm = Arc::clone(&det_msgs);

    let mut ctx = Context::default();
    ctx.on("echo", ["agent.message"], move |inp, _| {
        if let Some(t) = inp.event.payload["text"].as_str() {
            dm.lock().unwrap().push(t.to_string());
        }
        async { Ok(Output::default()) }
    });
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        remotes: vec![Arc::new(TestRemote { stopped: Arc::clone(&stopped_remote) })],
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    ctx.install(&spawn).unwrap();
    ctx.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()))).unwrap();
    sh.sync_context(&ctx);

    // Spawn 1 ParentScoped inproc, 1 Detached inproc, and 1 Remote actor (filling role:worker = 3).
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://ps_child".into()),
            role: Some("worker".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&ctx),
    )
    .await
    .unwrap();
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://det_child?lifetime=detached".into()),
            role: Some("worker".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&ctx),
    )
    .await
    .unwrap();
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("mockrem://box/rem_child".into()),
            role: Some("worker".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&ctx),
    )
    .await
    .unwrap();

    assert!(!actor_get(&store, "ps_child").unwrap().unwrap().offline);
    assert!(!actor_get(&store, "det_child").unwrap().unwrap().offline);
    assert!(!actor_get(&store, "rem_child").unwrap().unwrap().offline);

    // `shutdown_all()` marks `ps_child` and `rem_child` offline in Store, keeps `det_child` online.
    sh.shutdown_all().await;

    assert!(
        actor_get(&store, "ps_child").unwrap().unwrap().offline,
        "ParentScoped inproc child must be marked offline on shutdown_all()"
    );
    assert!(
        actor_get(&store, "rem_child").unwrap().unwrap().offline,
        "Remote child must be marked offline on shutdown_all()"
    );
    assert_eq!(stopped_remote.lock().unwrap().as_slice(), &["rem_child".to_string()]);
    assert!(
        !actor_get(&store, "det_child").unwrap().unwrap().offline,
        "Detached inproc child must stay online across parent shutdown_all()"
    );
    sh.deliver_uri_event(
        "inproc://det_child",
        Event::new("agent.message", json!({ "text": "still-alive" })),
    )
    .await
    .unwrap();
    assert!(
        wait_for(Duration::from_secs(3), || {
            det_msgs.lock().unwrap().iter().any(|s| s == "still-alive")
        })
        .await
    );

    // Both freed `PoolCaps` (`role:worker`) slots can immediately be reused (no slot leak).
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://replacement_1".into()),
            role: Some("worker".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&ctx),
    )
    .await
    .unwrap();
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://replacement_2".into()),
            role: Some("worker".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&ctx),
    )
    .await
    .unwrap();

    sh.tool_stop(AgentStopArgs { principal: "det_child".into(), ..Default::default() })
        .await
        .unwrap();
    sh.shutdown_all().await;
}

#[cfg(unix)]
#[tokio::test]
async fn external_registration_runs_unsupervised_spawn_before_and_guards_actor_overwrite() {
    use impromptu_core::Output;
    use impromptu_swarm::{
        actor_upsert, ActorUpsertReq, AgentSpawnArgs, SpawnLimits, EVENT_SPAWN_BEFORE,
    };

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    support::configure_swarm_store(&store);
    // Pre-existing unrelated actor owned by another supervisor (`agent:other_sup`).
    actor_upsert(
        &store,
        &Caller::new("foreign"),
        ActorUpsertReq {
            id: Some("foreign".into()),
            endpoints: Some(vec!["proc://foreign".into()]),
            meta: Some(json!({ "parent": "agent:other_sup" })),
            ..Default::default()
        },
    )
    .unwrap();

    let observed_before = Arc::new(Mutex::new(Vec::<(String, bool)>::new()));
    let ob = Arc::clone(&observed_before);
    let mut ctx = Context::default();
    // `max_children = 1`: filled by 1 supervised child, yet external registration still succeeds.
    ctx.install(&SpawnLimits { max_children: 1, ..SpawnLimits::default() }).unwrap();
    ctx.on("ext_policy", [EVENT_SPAWN_BEFORE], move |inp, _| {
        let p = inp.event.payload["principal"].as_str().unwrap_or("").to_string();
        let sup = inp.event.payload["supervised"].as_bool().unwrap_or(true);
        ob.lock().unwrap().push((p.clone(), sup));
        async move {
            if p == "vetoed_ext" {
                return Err("policy denied external registration".into());
            }
            Ok(Output::default())
        }
    });
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    ctx.install(&spawn).unwrap();
    ctx.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()))).unwrap();
    sh.sync_context(&ctx);

    // Fill the single supervised slot.
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://sup_one".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&ctx),
    )
    .await
    .unwrap();

    // External registration fires `spawn.before` with `supervised = false`, bypasses `max_children`,
    // and honors custom policy vetoes.
    let sock1 = format!("unix://{}", tmp.path().join("ext1.sock").display());
    let sock2 = format!("unix://{}", tmp.path().join("ext2.sock").display());
    let reg = sh
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                principal: Some("ext_ok".into()),
                target: Some(sock1.clone()),
                ..Default::default()
            },
            Some(&ctx),
        )
        .await
        .unwrap();
    assert_eq!(reg["supervised"], json!(false));
    // Idempotent same-endpoint re-registration succeeds.
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            principal: Some("ext_ok".into()),
            target: Some(sock1.clone()),
            ..Default::default()
        },
        Some(&ctx),
    )
    .await
    .unwrap();

    // Vetoed by `spawn.before` policy hook.
    let veto = sh
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                principal: Some("vetoed_ext".into()),
                target: Some(sock2.clone()),
                ..Default::default()
            },
            Some(&ctx),
        )
        .await
        .unwrap_err();
    assert!(veto.contains("policy denied external registration"), "{veto}");

    let seen = observed_before.lock().unwrap().clone();
    assert!(seen.contains(&("sup_one".into(), true)), "{seen:?}");
    assert!(seen.contains(&("ext_ok".into(), false)), "{seen:?}");
    assert!(seen.contains(&("vetoed_ext".into(), false)), "{seen:?}");

    // Overwrite guards: different endpoint on `ext_ok`, self `lead`, and `foreign` owned by
    // another parent are all rejected.
    let clobber_ext = sh
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                principal: Some("ext_ok".into()),
                target: Some(sock2.clone()),
                ..Default::default()
            },
            Some(&ctx),
        )
        .await
        .unwrap_err();
    assert!(clobber_ext.contains("already registered"), "{clobber_ext}");

    let clobber_self = sh
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                principal: Some("lead".into()),
                target: Some(sock2.clone()),
                ..Default::default()
            },
            Some(&ctx),
        )
        .await
        .unwrap_err();
    assert!(clobber_self.contains("self principal"), "{clobber_self}");

    let clobber_foreign = sh
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                principal: Some("foreign".into()),
                target: Some(sock2),
                ..Default::default()
            },
            Some(&ctx),
        )
        .await
        .unwrap_err();
    assert!(
        clobber_foreign.contains("cannot overwrite existing actor 'foreign'"),
        "{clobber_foreign}"
    );

    sh.shutdown_all().await;
}

#[test]
fn watchdog_config_from_path_validates_strictly() {
    use impromptu_swarm::actor_bridge::DEFAULT_PAGE_OUT_IDLE_MINS;

    let def = CapacityWatchdogConfig::from_config_path(None).unwrap();
    assert!(!def.enabled);
    assert_eq!(def.page_out_idle_mins, DEFAULT_PAGE_OUT_IDLE_MINS);
    assert_eq!(DEFAULT_PAGE_OUT_IDLE_MINS, 30);

    let dir = TempDir::new().unwrap();
    let ok_p = dir.path().join("ok.toml");
    fs::write(
        &ok_p,
        "[swarm.watchdog]\nenabled = true\nsweep_interval_secs = 5\npage_out_idle_mins = 15\n",
    )
    .unwrap();
    let parsed = CapacityWatchdogConfig::from_config_path(Some(&ok_p)).unwrap();
    assert!(parsed.enabled);
    assert_eq!(parsed.sweep_interval_secs, 5);
    assert_eq!(parsed.page_out_idle_mins, 15);

    let off_p = dir.path().join("off.toml");
    fs::write(&off_p, "[swarm.watchdog]\nenabled = true\npage_out_idle_mins = 0\n").unwrap();
    assert_eq!(
        CapacityWatchdogConfig::from_config_path(Some(&off_p)).unwrap().page_out_idle_mins,
        0
    );

    for (name, body) in [
        ("unknown.toml", "[swarm.watchdog]\nunknown_opt = 1\n"),
        ("zero_sweep.toml", "[swarm.watchdog]\nsweep_interval_secs = 0\n"),
        ("bad_escalate.toml", "[swarm.watchdog]\nstall_checkpoint_secs = 200\nstall_escalate_secs = 100\n"),
        ("empty_target.toml", "[swarm.watchdog]\nescalation_target = \"  \"\n"),
    ] {
        let p = dir.path().join(name);
        fs::write(&p, body).unwrap();
        assert!(
            CapacityWatchdogConfig::from_config_path(Some(&p)).is_err(),
            "expected {name} to fail validation"
        );
    }
}

struct WatchdogTestRemote {
    starts: Mutex<Vec<String>>,
    stops: Mutex<Vec<String>>,
    sent: Mutex<Vec<(String, impromptu_core::Event)>>,
}

impl WatchdogTestRemote {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            starts: Mutex::new(Vec::new()),
            stops: Mutex::new(Vec::new()),
            sent: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait::async_trait]
impl impromptu_swarm::RemoteTransport for WatchdogTestRemote {
    fn schemes(&self) -> &[&str] {
        &["wmock"]
    }

    async fn spawn(
        &self,
        _parent: &str,
        spec: &impromptu_swarm::ChildSpec,
    ) -> Result<impromptu_swarm::RemoteHandle, String> {
        self.starts.lock().unwrap().push(spec.principal.clone());
        Ok(impromptu_swarm::RemoteHandle {
            endpoint: format!("wmock://{}", spec.principal),
            metadata: json!({}),
        })
    }

    async fn send(
        &self,
        principal: &str,
        _handle: &impromptu_swarm::RemoteHandle,
        event: impromptu_core::Event,
    ) -> Result<(), String> {
        self.sent.lock().unwrap().push((principal.to_string(), event));
        Ok(())
    }

    async fn stop(
        &self,
        principal: &str,
        _handle: &impromptu_swarm::RemoteHandle,
        _grace: Duration,
    ) -> Result<(), String> {
        self.stops.lock().unwrap().push(principal.to_string());
        Ok(())
    }
}

#[tokio::test]
async fn watchdog_closed_card_retires_only_on_done_prunes_state_and_gcs_clean_dev_workspace() {
    use impromptu_core::Func;
    use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt};
    use impromptu_store::{format_state_node_id, CommitOp, NodePutReq, STORE_PRINCIPAL};
    use impromptu_swarm::actor_bridge::{
        WatchdogActionKind, WatchdogSkipReason, EVENT_AGENT_RETIRED,
    };
    use impromptu_swarm::{AgentSpawnArgs, LockIndex, LockLease, LockMode, STATE_LOCKS_INDEX};
    use std::collections::HashSet;

    let st = impromptu_store::in_memory_store();
    let dirty_ws: Arc<Mutex<HashSet<String>>> =
        Arc::new(Mutex::new(["ws-dirty".to_string()].into_iter().collect()));
    let unmerged_ws: Arc<Mutex<HashSet<String>>> =
        Arc::new(Mutex::new(["ws-unmerged".to_string()].into_iter().collect()));
    let gc_calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));

    let mut ctx = Context::default();
    let dirty_c = Arc::clone(&dirty_ws);
    ctx.tool(
        Func::tool(
            json!({"name": "workspace_diff", "description": "diff", "parameters": {"type": "object"}}),
            move |inp| {
                let dirty_c = Arc::clone(&dirty_c);
                async move {
                    let id = inp.event.payload["id"].as_str().unwrap_or("").to_string();
                    let is_dirty = dirty_c.lock().unwrap().contains(&id);
                    Ok(Output::text(
                        json!({"id": id, "dirty": is_dirty, "changed_files": [], "patch": "", "truncated": false})
                            .to_string(),
                    ))
                }
            },
        )
        .with_door(DoorClass::Read),
    );
    let dirty_gc = Arc::clone(&dirty_ws);
    let unmerged_gc = Arc::clone(&unmerged_ws);
    let gc_rec = Arc::clone(&gc_calls);
    ctx.tool(
        Func::tool(
            json!({"name": "workspace_gc", "description": "gc", "parameters": {"type": "object"}}),
            move |inp| {
                let dirty_gc = Arc::clone(&dirty_gc);
                let unmerged_gc = Arc::clone(&unmerged_gc);
                let gc_rec = Arc::clone(&gc_rec);
                async move {
                    let id = inp.event.payload["id"].as_str().unwrap_or("").to_string();
                    let force = inp.event.payload["force"].as_bool().unwrap_or(false);
                    gc_rec.lock().unwrap().push((id.clone(), force));
                    if !force
                        && (dirty_gc.lock().unwrap().contains(&id)
                            || unmerged_gc.lock().unwrap().contains(&id))
                    {
                        return Ok(Output::text(
                            json!({"removed": [], "skipped_dirty": [id]}).to_string(),
                        ));
                    }
                    Ok(Output::text(json!({"removed": [id], "skipped_dirty": []}).to_string()))
                }
            },
        )
        .with_door(DoorClass::OneWay),
    );

    let remote = WatchdogTestRemote::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: "wmock".into(),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    ctx.install(&spawn).unwrap();
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(st.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()));
    ctx.install(&bridge).unwrap();

    let lead = Caller::new("lead");
    let seed_task = |id: &str, tags: &[&str], status: &str| {
        let mut t: Vec<String> = vec!["task".into()];
        t.extend(tags.iter().map(|s| (*s).to_string()));
        st.node_put(
            &lead,
            NodePutReq {
                id: Some(id.into()),
                tags: t,
                body: json!({"title": id, "status": status}),
                expected_version: None,
            },
        )
        .unwrap();
    };
    seed_task("task-rev", &["status:in_review"], "in_review");
    seed_task("task-app", &["status:approved"], "approved");
    seed_task("task-dual", &["status:done", "status:in_review"], "done");
    seed_task("task-dirty", &["status:done"], "done");
    seed_task("task-unmerged", &["status:done"], "done");
    seed_task("task-locked", &["status:done"], "done");
    seed_task("task-clean", &["status:done"], "done");
    seed_task("task-off", &["status:done"], "done");
    seed_task("task-prod", &["status:done"], "done");
    // Note: `task-miss` intentionally absent.

    for (w, task, ws, tier) in [
        ("w-rev", "task-rev", "ws-rev", "dev"),
        ("w-app", "task-app", "ws-app", "dev"),
        ("w-miss", "task-miss", "ws-miss", "dev"),
        ("w-dual", "task-dual", "ws-dual", "dev"),
        ("w-dirty", "task-dirty", "ws-dirty", "dev"),
        ("w-unmerged", "task-unmerged", "ws-unmerged", "dev"),
        ("w-locked", "task-locked", "ws-locked", "dev"),
        ("w-clean", "task-clean", "ws-clean", "dev"),
        ("w-prod", "task-prod", "ws-prod", "prod"),
    ] {
        sh.tool_spawn(AgentSpawnArgs {
            principal: Some(w.into()),
            target: Some(format!("wmock://{w}")),
            role: Some("worker".into()),
            tags: Some(vec!["ephemeral".into(), format!("ephemeral_for:{task}")]),
            meta: Some(json!({"workspace_id": ws, "sandbox_tier": tier})),
            keep_alive: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    }

    // Already-offline exited worker owned by `lead` (no in-memory `saved_spec`, e.g. post-restart).
    actor_upsert(
        &st,
        &Caller::new("w-off"),
        ActorUpsertReq {
            id: Some("w-off".into()),
            handles: vec!["ephemeral".into(), "ephemeral_for:task-off".into(), "sandbox:dev".into()],
            meta: Some(json!({"parent_agent_id": "agent:lead", "workspace_id": "ws-off", "sandbox_tier": "dev"})),
            ..Default::default()
        },
    )
    .unwrap();
    mark_actor_offline(&st, "w-off");

    // Seed `state:agent:<w>:*` nodes and a non-task `post` node owned by `w-clean`.
    let seed_state = |w: &str, key: &str| -> String {
        let c = Caller::new(w);
        let sid = format_state_node_id(&c.principal, key).unwrap();
        st.commit_as(
            &c,
            &[],
            &[CommitOp::PutNode {
                id: Some(sid.clone()),
                tags: vec!["state".into()],
                owner: c.principal.clone(),
                body: json!({"v": 1}),
            }],
        )
        .unwrap();
        sid
    };
    let s_clean_1 = seed_state("w-clean", "cursor");
    let s_clean_2 = seed_state("w-clean", "scratch");
    let s_off = seed_state("w-off", "notes");
    let s_rev = seed_state("w-rev", "keep");
    let s_unmerged = seed_state("w-unmerged", "keep");
    st.node_put(
        &Caller::new("w-clean"),
        NodePutReq {
            id: Some("post-by-clean".into()),
            tags: vec!["post".into()],
            body: json!({"text": "done!"}),
            expected_version: None,
        },
    )
    .unwrap();

    // Active PathLocks lease blocking `w-locked` / `task-locked`.
    let now_ms = 1_700_000_000_000i64;
    let locks_sid = format_state_node_id(STORE_PRINCIPAL, STATE_LOCKS_INDEX).unwrap();
    let idx = LockIndex {
        leases: vec![LockLease {
            lock_id: "lock-1".into(),
            holder: "agent:w-locked".into(),
            paths: vec!["src/lib.rs".into()],
            mode: LockMode::Exclusive,
            task_id: Some("task-locked".into()),
            claimed_at_ms: now_ms - 1_000,
            expires_at_ms: now_ms + 60_000,
        }],
    };
    st.commit_as(
        &Caller::store(),
        &[],
        &[CommitOp::PutNode {
            id: Some(locks_sid.clone()),
            tags: vec!["state".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!(idx),
        }],
    )
    .unwrap();

    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        ephemeral_idle_grace_secs: 0,
        page_out_idle_mins: 0,
        delete_retired_ephemeral: true,
        ..Default::default()
    });
    let r1 = bridge.run_watchdog_sweep_once(&mut wd, now_ms).await.unwrap();
    let mut retired = r1.retired.clone();
    retired.sort();
    assert_eq!(retired, vec!["w-clean", "w-off", "w-prod"], "r1={r1:?}");

    // Clean dev workspaces GC'd with `force: false`; prod workspace NEVER GC'd.
    let mut cleaned = r1.cleaned_workspaces.clone();
    cleaned.sort();
    assert_eq!(cleaned, vec!["ws-clean", "ws-off"]);
    {
        let calls = gc_calls.lock().unwrap();
        assert!(calls.iter().all(|(_, force)| !*force), "must always pass force=false: {calls:?}");
        assert!(!calls.iter().any(|(id, _)| id == "ws-prod" || id == "ws-dirty" || id == "ws-rev" || id == "ws-app" || id == "ws-locked"));
    }

    // State nodes pruned ONLY for retired workers; unmerged/in_review preserved.
    assert!(st.node_get(&s_clean_1).unwrap().is_none_or(|n| n.deleted));
    assert!(st.node_get(&s_clean_2).unwrap().is_none_or(|n| n.deleted));
    assert!(st.node_get(&s_off).unwrap().is_none_or(|n| n.deleted));
    assert!(st.node_get(&s_rev).unwrap().is_some_and(|n| !n.deleted));
    assert!(st.node_get(&s_unmerged).unwrap().is_some_and(|n| !n.deleted));
    assert!(actor_get(&st, "w-clean").unwrap().is_none());
    assert!(actor_get(&st, "w-off").unwrap().is_none());
    for kept in ["w-rev", "w-app", "w-miss", "w-dual", "w-dirty", "w-unmerged", "w-locked"] {
        assert!(actor_get(&st, kept).unwrap().is_some(), "{kept} must not be deleted");
    }
    assert!(r1.skipped.iter().any(|s| s.principal == "w-dirty"
        && s.action == WatchdogActionKind::Retire
        && s.reason == WatchdogSkipReason::DirtyWorkspace));
    assert!(r1.skipped.iter().any(|s| s.principal == "w-unmerged"
        && s.action == WatchdogActionKind::Retire
        && s.reason == WatchdogSkipReason::DirtyWorkspace));
    assert!(r1.skipped.iter().any(|s| s.principal == "w-locked"
        && s.action == WatchdogActionKind::Retire
        && s.reason == WatchdogSkipReason::ActivePathLock));
    assert!(st
        .events_since(0, Some(200))
        .unwrap()
        .iter()
        .any(|e| e.kind == EVENT_AGENT_RETIRED && e.target == "agent:w-clean"));

    // Transition `task-rev` -> `status:done`, clean `ws-dirty`, and advance past lock expiry.
    // Note: `w-unmerged` was stopped by `r1` and is now already offline on a `status:done` card,
    // so `r2` retires its dead Actor node while still leaving `ws-unmerged` untouched on disk.
    seed_task("task-rev", &["status:done"], "done");
    dirty_ws.lock().unwrap().remove("ws-dirty");
    let r2 = bridge.run_watchdog_sweep_once(&mut wd, now_ms + 120_000).await.unwrap();
    let mut retired2 = r2.retired.clone();
    retired2.sort();
    assert_eq!(retired2, vec!["w-dirty", "w-locked", "w-rev", "w-unmerged"], "r2={r2:?}");
    let mut cleaned2 = r2.cleaned_workspaces.clone();
    cleaned2.sort();
    assert_eq!(cleaned2, vec!["ws-dirty", "ws-locked", "ws-rev"], "ws-unmerged must NOT be deleted");
    assert!(st.node_get(&s_rev).unwrap().is_none_or(|n| n.deleted));
    assert!(actor_get(&st, "w-app").unwrap().is_some(), "approved card must stay alive");

    sh.shutdown_all().await;
}

#[tokio::test]
async fn watchdog_idle_page_out_guards_graceful_drain_and_repage_in_on_wake_deliver() {
    use impromptu_store::{CommitOp, Handle};
    use impromptu_swarm::actor_bridge::{
        has_live_child_processes, is_paged_out_actor, WatchdogActionKind, WatchdogSkipReason,
        EVENT_AGENT_PAGED_IN, EVENT_AGENT_PAGED_OUT,
    };
    use impromptu_swarm::attention_cap::EVENT_WAKE_DELIVER;
    use impromptu_swarm::edges::{watcher_cursor_get, watcher_cursor_set, EDGE_KIND_CLAIMS};
    use impromptu_swarm::{AgentSpawnArgs, AgentStopArgs};

    let dir = TempDir::new().unwrap();
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    // Childless bash worker that blocks on a FIFO with builtin `read -t` (0 child PIDs) and
    // records SIGTERM before exiting cleanly; optionally spawns a live child (`*.with_child`) or
    // ignores SIGTERM (`*.ignore_term`) to verify SIGKILL escalation after grace.
    let script = dir.path().join("pageable_worker.sh");
    write_exec_script(
        &script,
        &format!(
            r#"#!/bin/bash
set -u
principal=""
prev=""
for a in "$@"; do
  if [ "$prev" = "--principal" ]; then principal="$a"; fi
  prev="$a"
done
ld="{ld}"
fifo="$ld/$principal.fifo"
[ -p "$fifo" ] || mkfifo "$fifo"
exec 3<>"$fifo"
echo "START $$" >> "$ld/$principal.log"
if [ -f "$ld/$principal.with_child" ]; then
  sleep 30 &
  cpid=$!
  echo "$cpid" > "$ld/$principal.cpid"
  trap 'kill "$cpid" 2>/dev/null || true; exit 0' TERM INT
elif [ -f "$ld/$principal.ignore_term" ]; then
  trap 'echo "TERM_IGNORED" >> "$ld/$principal.log"' TERM
else
  trap 'echo "TERM_CLEAN" >> "$ld/$principal.log"; exit 0' TERM
fi
echo "$$" > "$ld/$principal.ready"
while true; do
  read -r -t 0.05 _ <&3 || true
done
"#,
            ld = log_dir.display()
        ),
    );
    fs::write(log_dir.join("p-child.with_child"), "1").unwrap();
    fs::write(log_dir.join("p-stubborn.ignore_term"), "1").unwrap();

    let st = impromptu_store::open_store_path(dir.path().join("store.db")).unwrap();
    let remote = WatchdogTestRemote::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: PROC_SCHEME.into(),
        imp_binary: script,
        state_dir: Some(dir.path().join("state")),
        stop_grace: Duration::from_millis(600),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    let mut ctx = Context::default();
    ctx.install(&spawn).unwrap();
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(st.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()));
    ctx.install(&bridge).unwrap();

    // Spawn `proc://` agents: clean idle, stubborn (ignores SIGTERM -> SIGKILL), live OS child.
    for p in ["p-idle", "p-stubborn", "p-child"] {
        sh.tool_spawn(AgentSpawnArgs {
            principal: Some(p.into()),
            target: Some(format!("proc://{p}")),
            role: Some("worker".into()),
            keep_alive: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    }
    assert!(
        wait_for(Duration::from_secs(4), || {
            ["p-idle", "p-stubborn", "p-child"]
                .iter()
                .all(|p| log_dir.join(format!("{p}.ready")).exists())
                && log_dir.join("p-child.cpid").exists()
        })
        .await,
        "proc workers did not become ready"
    );
    let pid_of = |name: &str| {
        sh.list(None, false).into_iter().find(|c| c.principal == name).and_then(|c| c.pid).unwrap()
    };
    let idle_pid = pid_of("p-idle");
    let stubborn_pid = pid_of("p-stubborn");
    let child_pid = pid_of("p-child");
    assert!(!has_live_child_processes(idle_pid), "p-idle must have zero OS children");
    assert!(has_live_child_processes(child_pid), "p-child must report live OS child");

    // Spawn `wmock://` agents: clean idle (direct push), locked (claims edge), dirty meta,
    // Store-child parent, service-exempt, and manually-stopped (must NOT re-page in).
    for (p, tags, meta) in [
        ("r-idle", vec!["standing"], json!({})),
        ("r-locked", vec![], json!({})),
        ("r-dirty", vec![], json!({"workspace_dirty": true})),
        ("r-parent", vec![], json!({})),
        ("r-svc", vec!["service"], json!({})),
        ("r-stopped", vec![], json!({})),
    ] {
        sh.tool_spawn(AgentSpawnArgs {
            principal: Some(p.into()),
            target: Some(format!("wmock://{p}")),
            role: Some("worker".into()),
            tags: Some(tags.into_iter().map(String::from).collect()),
            meta: Some(meta),
            keep_alive: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    }
    sh.tool_stop(AgentStopArgs {
        principal: "r-stopped".into(),
        delete: Some(false),
        reason: Some("manual".into()),
    })
    .await
    .unwrap();

    // Live Store child actor under `r-parent`.
    actor_upsert(
        &st,
        &Caller::new("r-sub"),
        ActorUpsertReq {
            id: Some("r-sub".into()),
            meta: Some(json!({"parent_agent_id": "agent:r-parent"})),
            ..Default::default()
        },
    )
    .unwrap();

    // Live `lock` node + `claims` edge held by `r-locked`.
    let t0 = 1_700_000_000_000i64;
    let locked_caller = Caller::new("r-locked");
    st.commit_as(
        &locked_caller,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("lock-r".into()),
                tags: vec!["lock".into()],
                owner: locked_caller.principal.clone(),
                body: json!({"paths": ["a.rs"], "expires_at_ms": t0 + 3_600_000}),
            },
            CommitOp::PutEdge {
                actor: locked_caller.principal.clone(),
                src: locked_caller.principal.clone(),
                dst: Handle::Node("lock-r".into()),
                kind: Some(EDGE_KIND_CLAIMS.into()),
            },
        ],
    )
    .unwrap();

    // Seed a persisted watcher cursor for `p-idle` at current head so we can verify an interleaved
    // `wake.deliver` right before page-out is neither skipped nor followed by a durable `shutdown`.
    let head_before = st.head_seq().unwrap();
    watcher_cursor_set(&st, "agent:p-idle", head_before).unwrap();

    // `page_out_idle_mins = 0` disables idle page-out completely.
    let mut wd_off = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        page_out_idle_mins: 0,
        ..Default::default()
    });
    let _ = bridge.run_watchdog_sweep_once(&mut wd_off, t0).await.unwrap();
    let r_off = bridge.run_watchdog_sweep_once(&mut wd_off, t0 + 3_600_000).await.unwrap();
    assert!(r_off.paged_out.is_empty());

    // Default `page_out_idle_mins = 30`: not paged out at t0 or t0 + 29m.
    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        ..Default::default()
    });
    assert_eq!(wd.cfg.page_out_idle_mins, 30);
    assert!(bridge.run_watchdog_sweep_once(&mut wd, t0).await.unwrap().paged_out.is_empty());
    assert!(bridge
        .run_watchdog_sweep_once(&mut wd, t0 + 29 * 60_000)
        .await
        .unwrap()
        .paged_out
        .is_empty());

    // Interleave an unconsumed `wake.deliver` for `p-idle` right before the page-out drain window
    // (seq = k > head_before, not yet relayed). Page-out must NOT emit a durable `shutdown` event
    // at k + 1 that would kill `p-idle` after re-page-in, and must NOT skip `k`.
    let ev_interleaved = st
        .emit_event(
            &Caller::new("lead"),
            EVENT_WAKE_DELIVER,
            "agent:p-idle",
            Some(json!({"text": "interleaved-wake"})),
        )
        .unwrap();
    assert!(ev_interleaved.seq > head_before);

    // At t0 + 30m: ONLY `p-idle`, `p-stubborn`, and `r-idle` are paged out.
    let rep = bridge.run_watchdog_sweep_once(&mut wd, t0 + 30 * 60_000).await.unwrap();
    let mut paged = rep.paged_out.clone();
    paged.sort();
    assert_eq!(paged, vec!["p-idle", "p-stubborn", "r-idle"], "rep={rep:?}");

    for (p, reason) in [
        ("p-child", WatchdogSkipReason::LiveChild),
        ("r-parent", WatchdogSkipReason::LiveChild),
        ("r-locked", WatchdogSkipReason::ActivePathLock),
        ("r-dirty", WatchdogSkipReason::DirtyWorkspace),
    ] {
        assert!(sh.is_running(p), "{p} must remain running");
        assert!(
            rep.skipped.iter().any(|s| s.principal == p
                && s.action == WatchdogActionKind::PageOut
                && s.reason == reason),
            "expected {p} skipped for {reason:?}, got {:?}",
            rep.skipped
        );
    }
    assert!(sh.is_running("r-svc"), "service agent must be exempt from idle page-out");

    // Verify graceful SIGTERM drain for `p-idle` and SIGKILL escalation for `p-stubborn`.
    assert!(!is_pid_alive(idle_pid.try_into().unwrap()));
    assert!(!is_pid_alive(stubborn_pid.try_into().unwrap()));
    let idle_log = fs::read_to_string(log_dir.join("p-idle.log")).unwrap();
    assert!(idle_log.contains("TERM_CLEAN"), "expected SIGTERM drain, got: {idle_log}");
    let stubborn_log = fs::read_to_string(log_dir.join("p-stubborn.log")).unwrap();
    assert!(stubborn_log.contains("TERM_IGNORED"), "expected SIGTERM before SIGKILL: {stubborn_log}");

    let p_idle_actor = actor_get(&st, "p-idle").unwrap().unwrap();
    assert!(p_idle_actor.offline && is_paged_out_actor(&p_idle_actor));
    assert_eq!(
        watcher_cursor_get(&st, "agent:p-idle").unwrap(),
        Some(head_before),
        "page-out must not advance past the interleaved wake.deliver"
    );
    let post_page_events = st.events_since(head_before, Some(500)).unwrap();
    assert!(
        !post_page_events.iter().any(|e| e.kind == "shutdown"
            && matches!(e.target.as_str(), "p-idle" | "agent:p-idle" | "p-stubborn" | "agent:p-stubborn")),
        "idle page-out must not append a durable Store shutdown event: {post_page_events:?}"
    );
    assert!(post_page_events
        .iter()
        .any(|e| e.kind == EVENT_AGENT_PAGED_OUT && e.target == "agent:p-idle"));

    // Manually stopped agent must NOT be re-paged in on `wake.deliver`.
    let ev_stopped = st
        .emit_event(&Caller::new("lead"), EVENT_WAKE_DELIVER, "agent:r-stopped", Some(json!({"text": "hi"})))
        .unwrap();
    assert!(!bridge.relay_wake_deliver(&ev_stopped).await.unwrap());
    assert!(!sh.is_running("r-stopped"));

    // Relaying the interleaved `wake.deliver` transparently re-pages in `p-idle` (`proc://`),
    // clears `meta.paged_out`, and leaves zero trailing `shutdown` events after `ev_interleaved`.
    assert!(bridge.relay_wake_deliver(&ev_interleaved).await.unwrap());
    assert!(sh.is_running("p-idle"));
    let p_idle_after = actor_get(&st, "p-idle").unwrap().unwrap();
    assert!(!is_paged_out_actor(&p_idle_after));
    let after_repage_events = st.events_since(head_before, Some(500)).unwrap();
    assert!(after_repage_events
        .iter()
        .any(|e| e.kind == EVENT_AGENT_PAGED_IN && e.target == "agent:p-idle"));
    assert!(!after_repage_events
        .iter()
        .any(|e| e.seq > ev_interleaved.seq && e.kind == "shutdown"));

    // `wake.deliver` transparently re-pages in `r-idle` (`wmock://`) AND pushes the event directly.
    let ev_rem = st
        .emit_event(&Caller::new("lead"), EVENT_WAKE_DELIVER, "agent:r-idle", Some(json!({"text": "ping"})))
        .unwrap();
    assert!(bridge.relay_wake_deliver(&ev_rem).await.unwrap());
    assert!(sh.is_running("r-idle"));
    assert!(!is_paged_out_actor(&actor_get(&st, "r-idle").unwrap().unwrap()));
    assert!(remote
        .sent
        .lock()
        .unwrap()
        .iter()
        .any(|(p, e)| p == "r-idle" && e.kind == EVENT_WAKE_DELIVER && e.payload["text"] == "ping"));

    sh.shutdown_all().await;
}

#[tokio::test]
async fn watchdog_page_out_serializes_with_wake_and_rechecks_stale_sweep_guards() {
    use impromptu_core::Func;
    use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt};
    use impromptu_store::{epoch_now_ms, NodePutReq};
    use impromptu_swarm::actor_bridge::{
        is_paged_out_actor, WatchdogActionKind, WatchdogSkipReason, META_LAST_TURN_MS,
    };
    use impromptu_swarm::attention_cap::EVENT_WAKE_DELIVER;
    use impromptu_swarm::{actor_patch_meta, AgentSpawnArgs};
    use tokio::sync::Notify;

    let st = impromptu_store::in_memory_store();
    let diff_entered = Arc::new(Notify::new());
    let diff_release = Arc::new(Notify::new());
    let (entered_c, release_c) = (Arc::clone(&diff_entered), Arc::clone(&diff_release));

    let mut ctx = Context::default();
    ctx.tool(
        Func::tool(
            json!({"name": "workspace_diff", "description": "diff", "parameters": {"type": "object"}}),
            move |inp| {
                let (entered_c, release_c) = (Arc::clone(&entered_c), Arc::clone(&release_c));
                async move {
                    let id = inp.event.payload["id"].as_str().unwrap_or("").to_string();
                    if id == "ws-race" {
                        entered_c.notify_one();
                        release_c.notified().await;
                    }
                    Ok(Output::text(
                        json!({"id": id, "dirty": false, "changed_files": []}).to_string(),
                    ))
                }
            },
        )
        .with_door(DoorClass::Read),
    );

    let remote = WatchdogTestRemote::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: "wmock".into(),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    ctx.install(&spawn).unwrap();
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(st.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()));
    ctx.install(&bridge).unwrap();

    // Closed tasks for the two ephemeral retirement-race workers.
    for tid in ["t-prom", "t-new"] {
        st.node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(tid.into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({"status": "done"}),
                expected_version: None,
            },
        )
        .unwrap();
    }

    for (p, tags, meta) in [
        ("r-race", vec!["standing"], json!({"workspace_id": "ws-race"})),
        ("r-wake-first", vec!["standing"], json!({})),
        ("r-exempt", vec!["standing"], json!({})),
        ("r-late-turn", vec!["standing"], json!({})),
        ("e-promoted", vec!["ephemeral", "ephemeral_for:t-prom"], json!({})),
        ("e-newtask", vec!["ephemeral", "ephemeral_for:t-new"], json!({})),
    ] {
        sh.tool_spawn(AgentSpawnArgs {
            principal: Some(p.into()),
            target: Some(format!("wmock://{p}")),
            role: Some("worker".into()),
            tags: Some(tags.into_iter().map(String::from).collect()),
            meta: Some(meta),
            keep_alive: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    }

    let now = epoch_now_ms();
    let t0 = now - 30 * 60_000;
    let lead = Caller::new("lead");
    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        ..Default::default()
    });
    let _ = wd.sweep(&st, &lead, t0).unwrap();
    let sweep = wd.sweep(&st, &lead, now).unwrap();
    for p in ["r-race", "r-wake-first", "r-exempt", "r-late-turn"] {
        assert!(sweep.paged_out_workers.contains(&p.to_string()), "missing {p}: {sweep:?}");
    }
    for p in ["e-promoted", "e-newtask"] {
        assert!(sweep.retired_workers.contains(&p.to_string()), "missing {p}: {sweep:?}");
    }

    // Mutate state between `sweep()` and `apply_watchdog_report()`:
    // 1. Direct-push wake delivered to `r-wake-first` before it sets `active_turn`.
    let ev_first = st
        .emit_event(&lead, EVENT_WAKE_DELIVER, "agent:r-wake-first", Some(json!({"text": "first"})))
        .unwrap();
    assert!(bridge.relay_wake_deliver(&ev_first).await.unwrap());
    // 2. `r-exempt` becomes `no-page-out`.
    actor_patch_meta(
        &st,
        &Caller::new("r-exempt"),
        "r-exempt",
        [("tags".into(), Some(json!(["no-page-out"])))],
        None,
    )
    .unwrap();
    // 3. `r-late-turn` finishes a short turn 5s ago.
    actor_patch_meta(
        &st,
        &Caller::new("r-late-turn"),
        "r-late-turn",
        [(META_LAST_TURN_MS.into(), Some(json!(now - 5_000)))],
        None,
    )
    .unwrap();
    // 4. `e-promoted` gains `standing` (no longer ephemeral).
    actor_patch_meta(
        &st,
        &Caller::new("e-promoted"),
        "e-promoted",
        [("tags".into(), Some(json!(["standing"])))],
        None,
    )
    .unwrap();
    // 5. `e-newtask` now owns a new open task.
    st.node_put(
        &Caller::new("e-newtask"),
        NodePutReq {
            id: Some("t-still-open".into()),
            tags: vec!["task".into(), "status:in_progress".into()],
            body: json!({"status": "in_progress"}),
            expected_version: None,
        },
    )
    .unwrap();

    // 6. Start `apply_watchdog_report` and pause `r-race` inside `workspace_diff` while holding
    //    `paging_lock` (with `is_running("r-race") == true`), then fire a concurrent wake.
    let bridge_apply = bridge.clone();
    let apply_handle = tokio::spawn(async move {
        bridge_apply.apply_watchdog_report(sweep, true, now).await
    });
    tokio::time::timeout(Duration::from_secs(5), diff_entered.notified())
        .await
        .expect("page_out_worker did not enter workspace_diff");
    assert!(sh.is_running("r-race"));

    let ev_race = st
        .emit_event(&lead, EVENT_WAKE_DELIVER, "agent:r-race", Some(json!({"text": "during-guard"})))
        .unwrap();
    let bridge_relay = bridge.clone();
    let relay_handle = tokio::spawn(async move { bridge_relay.relay_wake_deliver(&ev_race).await });

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!relay_handle.is_finished(), "relay_wake_deliver must wait on paging_lock");
    assert!(
        !remote.sent.lock().unwrap().iter().any(|(p, _)| p == "r-race"),
        "wake must not be pushed into r-race before page-out completes"
    );

    diff_release.notify_one();
    let rep = tokio::time::timeout(Duration::from_secs(5), apply_handle).await.unwrap().unwrap();
    let relayed = tokio::time::timeout(Duration::from_secs(5), relay_handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(relayed);

    // Only `r-race` paged out, and the queued `relay_wake_deliver` immediately re-paged it in and
    // delivered the wake to the fresh instance instead of dropping it.
    assert_eq!(rep.paged_out, vec!["r-race"], "rep={rep:?}");
    assert!(rep.retired.is_empty(), "rep={rep:?}");
    assert!(sh.is_running("r-race"));
    assert!(!is_paged_out_actor(&actor_get(&st, "r-race").unwrap().unwrap()));
    assert_eq!(remote.starts.lock().unwrap().iter().filter(|p| *p == "r-race").count(), 2);
    assert_eq!(remote.stops.lock().unwrap().iter().filter(|p| *p == "r-race").count(), 1);
    assert!(remote.sent.lock().unwrap().iter().any(|(p, e)| {
        p == "r-race" && e.kind == EVENT_WAKE_DELIVER && e.payload["text"] == "during-guard"
    }));

    // All five stale-sweep guards kept their actors running.
    for p in ["r-wake-first", "r-exempt", "r-late-turn", "e-promoted", "e-newtask"] {
        assert!(sh.is_running(p), "{p} must remain running");
    }
    for (p, action) in [
        ("r-wake-first", WatchdogActionKind::PageOut),
        ("r-late-turn", WatchdogActionKind::PageOut),
        ("e-newtask", WatchdogActionKind::Retire),
    ] {
        assert!(
            rep.skipped.iter().any(|s| {
                s.principal == p && s.action == action && s.reason == WatchdogSkipReason::Busy
            }),
            "expected {p} skipped as Busy for {action:?}, got {:?}",
            rep.skipped
        );
    }

    // After another full 30m idle window, `r-wake-first` can page out normally.
    let later = epoch_now_ms() + 30 * 60_000 + 2_000;
    let rep_later = bridge
        .apply_watchdog_report(
            impromptu_swarm::CapacitySweepReport {
                swept_at_ms: later,
                paged_out_workers: vec!["r-wake-first".into()],
                ..Default::default()
            },
            true,
            later,
        )
        .await;
    assert_eq!(rep_later.paged_out, vec!["r-wake-first"]);

    sh.shutdown_all().await;
}

#[tokio::test]
async fn watchdog_short_turn_between_sweeps_resets_idle_timers() {
    use impromptu_store::epoch_now_ms;
    use impromptu_swarm::actor_bridge::META_LAST_TURN_MS;
    use impromptu_swarm::{actor_patch_meta, AgentSpawnArgs};

    // 1. `wire_store_agent_lifecycle` stamps monotonic `meta.last_turn_ms` on `turn.start` /
    //    `turn.done`, while periodic `touch_actor_heartbeat` leaves it untouched.
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("turns.db");
    let model = Arc::new(MockModel::scripted(vec![reply_text("done-1"), reply_text("done-2")]));
    let mut wctx = Context::with_model(model);
    Turn::default().register(&mut wctx);
    let wired = wire_store_agent_lifecycle(
        &mut wctx,
        StoreWiringOpts {
            store_override: Some(&db),
            principal: Some("w-turn"),
            role: Some("worker"),
            register_spec: Some(impromptu_swarm::StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let wst = wired.store.unwrap();
    let before = epoch_now_ms();
    let wctx_after = run_turn(wctx, "quick task").await.unwrap();
    let _ = wctx_after;
    let ag1 = actor_get(wst.as_ref(), "w-turn").unwrap().unwrap();
    assert!(ag1.meta.get("active_turn").is_none());
    let stamped1 = ag1.meta.get(META_LAST_TURN_MS).and_then(Value::as_i64).expect("last_turn_ms");
    assert!(stamped1 >= before, "stamped1={stamped1} < before={before}");

    tokio::time::sleep(Duration::from_millis(15)).await;
    touch_actor_heartbeat(wst.as_ref(), "w-turn");
    let ag_hb = actor_get(wst.as_ref(), "w-turn").unwrap().unwrap();
    assert_eq!(ag_hb.meta.get(META_LAST_TURN_MS).and_then(Value::as_i64), Some(stamped1));

    // Monotonicity: a pre-existing higher `last_turn_ms` is never moved backwards.
    let future_ms = epoch_now_ms() + 120_000;
    actor_patch_meta(
        wst.as_ref(),
        &Caller::new("w-turn"),
        "w-turn",
        [(META_LAST_TURN_MS.into(), Some(json!(future_ms)))],
        None,
    )
    .unwrap();
    let mut wctx2 = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("done-2")])));
    Turn::default().register(&mut wctx2);
    wire_store_agent_lifecycle(
        &mut wctx2,
        StoreWiringOpts {
            store_override: Some(&db),
            principal: Some("w-turn"),
            role: Some("worker"),
            ..Default::default()
        },
    )
    .unwrap();
    run_turn(wctx2, "second quick task").await.unwrap();
    let ag2 = actor_get(wst.as_ref(), "w-turn").unwrap().unwrap();
    assert_eq!(ag2.meta.get(META_LAST_TURN_MS).and_then(Value::as_i64), Some(future_ms));

    // 2. Short turns completing entirely between two sweeps reset both `idle_since` (unbound
    //    ephemeral retirement) and `page_idle_since` (idle page-out), while heartbeats do not.
    let st = impromptu_store::in_memory_store();
    let remote = WatchdogTestRemote::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: "wmock".into(),
        remotes: vec![remote],
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    let mut ctx = Context::default();
    ctx.install(&spawn).unwrap();
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(st.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()));
    ctx.install(&bridge).unwrap();

    for (p, tags) in [
        ("e-short", vec!["ephemeral"]),
        ("r-short", vec!["standing"]),
        ("r-hb", vec!["standing"]),
    ] {
        sh.tool_spawn(AgentSpawnArgs {
            principal: Some(p.into()),
            target: Some(format!("wmock://{p}")),
            role: Some("worker".into()),
            tags: Some(tags.into_iter().map(String::from).collect()),
            keep_alive: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    }

    let t0 = 1_700_000_000_000i64;
    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        ..Default::default() // ephemeral_idle_grace_secs = 120, page_out_idle_mins = 30
    });
    let r0 = bridge.run_watchdog_sweep_once(&mut wd, t0).await.unwrap();
    assert!(r0.retired.is_empty() && r0.paged_out.is_empty());

    // `e-short` completes a 5s turn at t0 + 110s..115s between sweeps (active_turn already cleared).
    actor_patch_meta(
        &st,
        &Caller::new("e-short"),
        "e-short",
        [(META_LAST_TURN_MS.into(), Some(json!(t0 + 115_000)))],
        None,
    )
    .unwrap();
    let r1 = bridge.run_watchdog_sweep_once(&mut wd, t0 + 120_000).await.unwrap();
    assert!(r1.retired.is_empty(), "e-short must not retire 5s after a turn: {r1:?}");
    let r2 = bridge.run_watchdog_sweep_once(&mut wd, t0 + 234_000).await.unwrap();
    assert!(r2.retired.is_empty());
    let r3 = bridge.run_watchdog_sweep_once(&mut wd, t0 + 235_000).await.unwrap();
    assert_eq!(r3.retired, vec!["e-short"]);

    // `r-short` completes a 5s turn at t0 + 29m50s..29m55s; `r-hb` only heartbeats.
    let short_done = t0 + 29 * 60_000 + 55_000;
    actor_patch_meta(
        &st,
        &Caller::new("r-short"),
        "r-short",
        [(META_LAST_TURN_MS.into(), Some(json!(short_done)))],
        None,
    )
    .unwrap();
    touch_actor_heartbeat(&st, "r-hb");

    let r4 = bridge.run_watchdog_sweep_once(&mut wd, t0 + 30 * 60_000).await.unwrap();
    assert_eq!(r4.paged_out, vec!["r-hb"], "only heartbeat-only r-hb should page out: {r4:?}");
    assert!(sh.is_running("r-short"));

    let r5 = bridge.run_watchdog_sweep_once(&mut wd, short_done + 30 * 60_000 - 1_000).await.unwrap();
    assert!(r5.paged_out.is_empty());
    let r6 = bridge.run_watchdog_sweep_once(&mut wd, short_done + 30 * 60_000).await.unwrap();
    assert_eq!(r6.paged_out, vec!["r-short"]);

    sh.shutdown_all().await;
}

#[tokio::test]
async fn inproc_turn_updates_active_turn_meta_and_heartbeat_clears_stale_offline() {
    use impromptu_swarm::{
        actor_get, actor_upsert_host_spawn, touch_actor_heartbeat_online_if,
        AgentSpawnArgs, TAG_OFFLINE,
    };
    use impromptu_turn::{Turn, TURN_START_EVENT};

    let tmp = tempfile::tempdir().unwrap();
    let st = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    configure_swarm_store(&st);

    // Deterministic check: `touch_actor_heartbeat_online_if` bumps heartbeat_ms and clears stale `offline`.
    actor_upsert_host_spawn(
        &st,
        &Caller::new("hb-unit"),
        ActorUpsertReq { id: Some("hb-unit".into()), ..Default::default() },
        &[],
    )
    .unwrap();
    mark_actor_offline(&st, "hb-unit");
    let before = actor_get(&st, "hb-unit").unwrap().unwrap();
    assert!(before.offline);
    tokio::time::sleep(Duration::from_millis(2)).await;
    touch_actor_heartbeat_online_if(&st, "hb-unit", || true);
    let after = actor_get(&st, "hb-unit").unwrap().unwrap();
    assert!(!after.offline, "touch_actor_heartbeat_online_if must clear stale offline tag");
    assert!(after.heartbeat_ms >= before.heartbeat_ms);

    let (turn_entered_tx, turn_entered_rx) = tokio::sync::oneshot::channel::<()>();
    let turn_entered_tx = Arc::new(Mutex::new(Some(turn_entered_tx)));
    let (release_turn_tx, release_turn_rx) = tokio::sync::oneshot::channel::<()>();
    let release_turn_rx = Arc::new(tokio::sync::Mutex::new(Some(release_turn_rx)));

    let mut parent = Context::default();
    parent.install(&Turn::default()).unwrap();
    parent.set_model(Arc::new(MockModel::scripted(vec![reply_text("done")])));

    let inbox = impromptu_core::EventQueue::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        cwd: tmp.path().to_path_buf(),
        parent_sink: Some(inbox.clone()),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    parent.install(&spawn).unwrap();
    let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(st.clone()), sh.clone()).with_store_host(support::test_swarm_store_host());
    ab_cfg.poll_control_events = true;
    let bridge = ActorBridge::new(ab_cfg).with_inproc_heartbeat_interval(Duration::from_millis(25));
    parent.install(&bridge).unwrap();
    // Register after `ActorBridge` so `ActorBridge::handle_turn_lifecycle` handles `turn.start` first.
    parent.funcs.push(impromptu_core::Func::on(
        "test.gate_child_turn",
        [TURN_START_EVENT],
        move |inp, _| {
            let turn_entered_tx = Arc::clone(&turn_entered_tx);
            let release_turn_rx = Arc::clone(&release_turn_rx);
            async move {
                if inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id")) {
                    if let Some(tx) = turn_entered_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release_turn_rx.lock().await.take() {
                        let _ = rx.await;
                    }
                }
                Ok(Output::default())
            }
        },
    ));

    let stop_bg = parent.cancel.child_token();
    let mut bg = tokio::task::JoinSet::new();
    parent.spawn_sources(&inbox, &stop_bg, &mut bg);
    sh.sync_context(&parent);

    // Spawn a `keep_alive = true` child running an active turn so we can observe `active_turn`
    // while mid-turn, `offline` auto-clearing via `spawn_inproc_heartbeat_loop`, and clearing of
    // `active_turn` once the turn completes.
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://ep-turn-hb".into()),
            role: Some("worker".into()),
            prompt: Some("run turn".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&parent),
    )
    .await
    .unwrap();

    tokio::time::timeout(Duration::from_secs(4), turn_entered_rx).await.unwrap().unwrap();
    assert!(
        wait_for(Duration::from_secs(2), || {
            actor_get(&st, "ep-turn-hb")
                .ok()
                .flatten()
                .is_some_and(|a| a.meta.get("active_turn") == Some(&json!(true)))
        })
        .await,
        "running inproc child must persist meta.active_turn = true during turn"
    );

    // Stamp a stale `offline` tag on the running child; background heartbeat loop must clear it.
    let prev_hb = actor_get(&st, "ep-turn-hb").unwrap().unwrap().heartbeat_ms.unwrap_or(0);
    tokio::time::sleep(Duration::from_millis(5)).await;
    mark_actor_offline(&st, "ep-turn-hb");
    assert!(
        wait_for(Duration::from_secs(3), || {
            actor_get(&st, "ep-turn-hb").ok().flatten().is_some_and(|a| {
                !a.offline && a.heartbeat_ms.unwrap_or(0) > prev_hb
            })
        })
        .await,
        "inproc heartbeat loop must clear stale offline tag and advance heartbeat_ms on live child"
    );

    // Release turn and verify `active_turn` clears while `last_turn_ms` remains set.
    release_turn_tx.send(()).unwrap();
    assert!(
        wait_for(Duration::from_secs(3), || {
            actor_get(&st, "ep-turn-hb").ok().flatten().is_some_and(|a| {
                a.meta.get("active_turn").is_none()
                    && a.meta.get("last_turn_ms").and_then(Value::as_i64).is_some()
                    && !a.tags.iter().any(|t| t == TAG_OFFLINE)
            })
        })
        .await,
        "after TurnFinish, active_turn must clear while last_turn_ms stays populated"
    );

    stop_bg.cancel();
    while bg.join_next().await.is_some() {}
    sh.shutdown_all().await;
}

#[tokio::test]
async fn failed_ephemeral_inproc_spawn_rollback_deletes_actor() {
    use impromptu_models::Models;
    use impromptu_swarm::{actor_get, AgentSpawnArgs};
    use impromptu_turn::Turn;

    let tmp = tempfile::tempdir().unwrap();
    let st = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    configure_swarm_store(&st);

    let m_parent = Arc::new(MockModel::scripted(vec![reply_text("parent")]));
    let mut parent = Context::default();
    parent.set_state_io(st.scoped_state_fn("agent:lead"), st.scoped_state_put_fn("agent:lead"));
    parent
        .install(
            &Models::new()
                .with_candidate(
                    "a-parent-model",
                    Arc::new(impromptu_turn::TurnModelAdapter(m_parent)),
                )
                .with_store(st.clone())
                .with_actor("agent:lead"),
        )
        .unwrap();
    parent.install(&Turn::default()).unwrap();

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    parent.install(&spawn).unwrap();
    parent.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(st.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()))).unwrap();
    sh.sync_context(&parent);

    // Ephemeral spawn failure must delete the pre-committed actor rather than leaving an offline zombie.
    let err_eph = sh
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://fail-eph".into()),
                role: Some("worker".into()),
                model: Some("missing-model".into()),
                keep_alive: Some(false),
                tags: Some(vec!["ephemeral_for:task-999".into()]),
                ..Default::default()
            },
            Some(&parent),
        )
        .await
        .unwrap_err();
    assert!(err_eph.contains("inproc model swap"), "{err_eph}");
    assert!(
        actor_get(&st, "fail-eph").unwrap().is_none(),
        "failed ephemeral spawn must delete pre-committed actor node"
    );

    // Standing worker spawn failure keeps the actor node marked offline.
    let err_stand = sh
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://fail-standing".into()),
                role: Some("worker".into()),
                model: Some("missing-model".into()),
                keep_alive: Some(true),
                tags: Some(vec!["standing".into()]),
                ..Default::default()
            },
            Some(&parent),
        )
        .await
        .unwrap_err();
    assert!(err_stand.contains("inproc model swap"), "{err_stand}");
    let standing = actor_get(&st, "fail-standing").unwrap().expect("standing node retained");
    assert!(standing.offline, "standing rollback must mark actor offline");
}

#[tokio::test]
async fn watchdog_retires_offline_ephemeral_worker_when_bound_task_is_todo_or_reassigned() {
    use impromptu_store::CommitOp;
    use impromptu_swarm::{actor_get, actor_upsert_host_spawn, mark_actor_offline};

    let tmp = tempfile::tempdir().unwrap();
    let st = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    configure_swarm_store(&st);

    // 1. Seed three bound tasks:
    // - `task-todo`: back in `todo` (e.g. crashed before completion)
    // - `task-reassigned`: `in_progress` owned by / dispatched to `other-w`
    // - `task-live`: `in_progress` dispatched to `ep-live` (and `ep-live` is online)
    st.commit_as(
        &Caller::new("lead"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-todo".into()),
            tags: vec!["task".into(), "status:todo".into()],
            owner: "agent:lead".into(),
            body: json!({ "status": "todo", "title": "todo task" }),
        }],
    )
    .unwrap();
    st.commit_as(
        &Caller::new("other-w"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-reassigned".into()),
            tags: vec!["task".into(), "status:in_progress".into()],
            owner: "agent:other-w".into(),
            body: json!({
                "status": "in_progress",
                "title": "reassigned",
                "dispatched_worker": "other-w"
            }),
        }],
    )
    .unwrap();
    st.commit_as(
        &Caller::new("ep-live"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-live".into()),
            tags: vec!["task".into(), "status:in_progress".into()],
            owner: "agent:ep-live".into(),
            body: json!({
                "status": "in_progress",
                "title": "live",
                "dispatched_worker": "ep-live"
            }),
        }],
    )
    .unwrap();

    st.commit_as(
        &Caller::new("ep-circuit"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-circuit".into()),
            tags: vec!["task".into(), "status:blocked".into(), "circuit-open".into()],
            owner: "agent:ep-circuit".into(),
            body: json!({
                "status": "blocked",
                "title": "circuit open",
                "circuit_open": true,
                "dispatched_worker": "ep-circuit"
            }),
        }],
    )
    .unwrap();

    for (id, tid, make_offline) in [
        ("ep-todo", "task-todo", true),
        ("ep-reassigned", "task-reassigned", true),
        ("ep-circuit", "task-circuit", true),
        ("ep-live", "task-live", false),
    ] {
        actor_upsert_host_spawn(
            &st,
            &Caller::new(id),
            ActorUpsertReq {
                id: Some(id.into()),
                tags: vec![format!("ephemeral_for:{tid}")],
                handles: vec!["role:worker".into()],
                meta: Some(json!({
                    "ephemeral": true,
                    "ephemeral_for": tid,
                    "parent_agent_id": "agent:lead",
                })),
                ..Default::default()
            },
            &["role:worker".into()],
        )
        .unwrap();
        if make_offline {
            mark_actor_offline(&st, id);
        }
    }

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(st.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()));
    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        ephemeral_idle_grace_secs: 0,
        ..Default::default()
    });
    let now_ms = st.now_ms() + 10_000;
    let rep = bridge.run_watchdog_sweep_once(&mut wd, now_ms).await.unwrap();

    assert!(rep.retired.contains(&"ep-todo".to_string()), "expected ep-todo retired: {rep:?}");
    assert!(
        rep.retired.contains(&"ep-reassigned".to_string()),
        "expected ep-reassigned retired: {rep:?}"
    );
    assert!(
        rep.retired.contains(&"ep-circuit".to_string()),
        "expected ep-circuit retired on circuit-open blocked card: {rep:?}"
    );
    assert!(!rep.retired.contains(&"ep-live".to_string()), "ep-live must not retire: {rep:?}");
    assert!(actor_get(&st, "ep-todo").unwrap().is_none());
    assert!(actor_get(&st, "ep-reassigned").unwrap().is_none());
    assert!(actor_get(&st, "ep-circuit").unwrap().is_none());
    assert!(actor_get(&st, "ep-live").unwrap().is_some());
}

#[tokio::test]
async fn rollback_preserves_paged_out_and_provisioned_workspace_ephemeral_actors() {
    use impromptu_models::Models;
    use impromptu_store::CommitOp;
    use impromptu_swarm::{
        actor_get, actor_upsert_host_spawn, mark_actor_offline,
        AgentSpawnArgs, AgentStartArgs, SpawnWorkspace,
    };
    use impromptu_turn::Turn;
    use impromptu_workspace::{Workspace, WorkspaceConfig};

    let tmp = tempfile::tempdir().unwrap();
    let st = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    configure_swarm_store(&st);

    let ws_root = tmp.path().join("workspaces");
    let ws = Workspace::new(WorkspaceConfig {
        root_dir: ws_root.clone(),
        ..WorkspaceConfig::default()
    });
    let m_parent = Arc::new(MockModel::scripted(vec![reply_text("parent")]));
    let mut parent = Context::default();
    parent.set_state_io(st.scoped_state_fn("agent:lead"), st.scoped_state_put_fn("agent:lead"));
    parent
        .install(
            &Models::new()
                .with_candidate(
                    "a-parent-model",
                    Arc::new(impromptu_turn::TurnModelAdapter(m_parent)),
                )
                .with_store(st.clone())
                .with_actor("agent:lead"),
        )
        .unwrap();
    parent.install(&Turn::default()).unwrap();
    parent.install(&ws).unwrap();

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    parent.install(&spawn).unwrap();
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(st.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()));
    parent.install(&bridge).unwrap();
    sh.sync_context(&parent);

    // Case A: Paged-out ephemeral actor whose wake/page-in (`tool_start` via `maybe_page_in`) fails
    // launch (missing model) MUST remain in Store with `paged_out`, `workspace_id`, `ephemeral_for:*`,
    // and `offline = true` intact.
    actor_upsert_host_spawn(
        &st,
        &Caller::new("ep-paged"),
        ActorUpsertReq {
            id: Some("ep-paged".into()),
            tags: vec!["ephemeral".into(), "ephemeral_for:task-p1".into()],
            handles: vec!["role:worker".into()],
            endpoints: Some(vec!["inproc://ep-paged".into()]),
            spec: Some(json!({
                "role": "worker",
                "model": "missing-model",
                "keep_alive": false,
                "target": "inproc://ep-paged",
            })),
            meta: Some(json!({
                "ephemeral": true,
                "ephemeral_for": "task-p1",
                "parent_agent_id": "agent:lead",
                "paged_out": true,
                "workspace_id": "ws-preserved",
            })),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    mark_actor_offline(&st, "ep-paged");
    st.commit_as(
        &Caller::new("lead"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-p1".into()),
            tags: vec!["task".into(), "status:in_progress".into()],
            owner: "agent:lead".into(),
            body: json!({ "status": "in_progress", "title": "paged" }),
        }],
    )
    .unwrap();

    let wake_err = sh
        .tool_start(AgentStartArgs { principal: "ep-paged".into(), ..Default::default() })
        .await
        .unwrap_err();
    assert!(wake_err.contains("inproc model swap"), "{wake_err}");
    let paged_after = actor_get(&st, "ep-paged")
        .unwrap()
        .expect("paged-out ephemeral actor must NOT be deleted on failed page-in");
    assert!(paged_after.offline);
    assert_eq!(paged_after.meta.get("paged_out"), Some(&json!(true)));
    assert_eq!(paged_after.meta.get("workspace_id"), Some(&json!("ws-preserved")));
    assert!(paged_after.tags.iter().any(|t| t == "ephemeral_for:task-p1"));

    // Case B: Fresh ephemeral spawn that provisions a real `tempdir` workspace BEFORE failing
    // `launch_topology` MUST keep the offline Actor with `workspace_id` persisted in `meta`, so
    // the watchdog cleanly `workspace_gc`s the workspace and retires the Actor on the next sweep.
    st.commit_as(
        &Caller::new("lead"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-ws-fail".into()),
            tags: vec!["task".into(), "status:done".into()],
            owner: "agent:lead".into(),
            body: json!({ "status": "done", "title": "done" }),
        }],
    )
    .unwrap();
    let ws_fail_err = sh
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://ep-ws-fail".into()),
                role: Some("worker".into()),
                model: Some("missing-model".into()),
                keep_alive: Some(false),
                tags: Some(vec!["ephemeral_for:task-ws-fail".into()]),
                workspace: Some(SpawnWorkspace {
                    backend: Some("tempdir".into()),
                    name: Some("ep-ws-fail".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            Some(&parent),
        )
        .await
        .unwrap_err();
    assert!(ws_fail_err.contains("inproc model swap"), "{ws_fail_err}");
    assert!(ws_root.join("temp/ep-ws-fail").is_dir(), "provisioned workspace exists on disk");
    let ws_actor = actor_get(&st, "ep-ws-fail")
        .unwrap()
        .expect("post-provision rollback must keep actor so workspace is not orphaned");
    assert!(ws_actor.offline);
    assert_eq!(ws_actor.meta.get("workspace_id"), Some(&json!("ep-ws-fail")));

    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        ephemeral_idle_grace_secs: 0,
        ..Default::default()
    });
    let rep = bridge.run_watchdog_sweep_once(&mut wd, st.now_ms() + 10_000).await.unwrap();
    assert!(rep.retired.contains(&"ep-ws-fail".to_string()), "{rep:?}");
    assert!(rep.cleaned_workspaces.contains(&"ep-ws-fail".to_string()), "{rep:?}");
    assert!(!ws_root.join("temp/ep-ws-fail").exists(), "watchdog must GC provisioned workspace");
    assert!(actor_get(&st, "ep-ws-fail").unwrap().is_none());
}

#[tokio::test]
async fn touch_actor_heartbeat_online_if_guards_stopped_and_paged_out_actors() {
    use impromptu_swarm::{
        actor_get, actor_upsert_host_spawn, touch_actor_heartbeat_online_if,
    };

    let st = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    configure_swarm_store(&st);

    for (id, paged_out) in [("stopped-w", false), ("paged-w", true), ("live-w", false)] {
        actor_upsert_host_spawn(
            &st,
            &Caller::new(id),
            ActorUpsertReq {
                id: Some(id.into()),
                meta: Some(if paged_out { json!({ "paged_out": true }) } else { json!({}) }),
                ..Default::default()
            },
            &[],
        )
        .unwrap();
        mark_actor_offline(&st, id);
    }

    let stopped_before = actor_get(&st, "stopped-w").unwrap().unwrap();
    let paged_before = actor_get(&st, "paged-w").unwrap().unwrap();
    let live_before = actor_get(&st, "live-w").unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;

    touch_actor_heartbeat_online_if(&st, "stopped-w", || false);
    touch_actor_heartbeat_online_if(&st, "paged-w", || true);
    touch_actor_heartbeat_online_if(&st, "live-w", || true);

    let stopped_after = actor_get(&st, "stopped-w").unwrap().unwrap();
    assert!(stopped_after.offline, "still_running=false must never clear TAG_OFFLINE");
    assert_eq!(stopped_after.heartbeat_ms, stopped_before.heartbeat_ms);

    let paged_after = actor_get(&st, "paged-w").unwrap().unwrap();
    assert!(paged_after.offline, "paged_out=true must never clear TAG_OFFLINE");
    assert_eq!(paged_after.heartbeat_ms, paged_before.heartbeat_ms);

    let live_after = actor_get(&st, "live-w").unwrap().unwrap();
    assert!(!live_after.offline, "live non-paged actor must clear TAG_OFFLINE");
    assert!(live_after.heartbeat_ms > live_before.heartbeat_ms);
}

#[tokio::test]
async fn watchdog_retires_offline_ephemeral_workers_on_dirty_done_and_parked_blocked_without_deleting_dirty_workspace() {
    use impromptu_core::Func;
    use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt};
    use impromptu_store::{format_state_node_id, CommitOp, NodePutReq};
    use impromptu_swarm::actor_bridge::EVENT_AGENT_RETIRED;
    use impromptu_swarm::{
        actor_get, actor_upsert, actor_upsert_host_spawn, mark_actor_offline, TAG_USER_CREATED,
    };
    use std::collections::HashSet;

    let st = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    configure_swarm_store(&st);

    let dirty_ws: Arc<Mutex<HashSet<String>>> =
        Arc::new(Mutex::new(["dev-done-dirty-a2".to_string()].into_iter().collect()));
    let gc_calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));

    let mut ctx = Context::default();
    let dirty_d = Arc::clone(&dirty_ws);
    ctx.tool(
        Func::tool(
            json!({"name": "workspace_diff", "description": "diff", "parameters": {"type": "object"}}),
            move |inp| {
                let dirty_d = Arc::clone(&dirty_d);
                async move {
                    let id = inp.event.payload["id"].as_str().unwrap_or("").to_string();
                    let is_dirty = dirty_d.lock().unwrap().contains(&id);
                    Ok(Output::text(
                        json!({"id": id, "dirty": is_dirty, "changed_files": if is_dirty { vec!["src/lib.rs"] } else { vec![] }, "patch": "", "truncated": false})
                            .to_string(),
                    ))
                }
            },
        )
        .with_door(DoorClass::Read),
    );
    let dirty_g = Arc::clone(&dirty_ws);
    let gc_rec = Arc::clone(&gc_calls);
    ctx.tool(
        Func::tool(
            json!({"name": "workspace_gc", "description": "gc", "parameters": {"type": "object"}}),
            move |inp| {
                let dirty_g = Arc::clone(&dirty_g);
                let gc_rec = Arc::clone(&gc_rec);
                async move {
                    let id = inp.event.payload["id"].as_str().unwrap_or("").to_string();
                    let force = inp.event.payload["force"].as_bool().unwrap_or(false);
                    gc_rec.lock().unwrap().push((id.clone(), force));
                    if !force && dirty_g.lock().unwrap().contains(&id) {
                        return Ok(Output::text(
                            json!({"removed": [], "skipped_dirty": [id]}).to_string(),
                        ));
                    }
                    Ok(Output::text(json!({"removed": [id], "skipped_dirty": []}).to_string()))
                }
            },
        )
        .with_door(DoorClass::OneWay),
    );

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    ctx.install(&spawn).unwrap();
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(st.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()));
    ctx.install(&bridge).unwrap();

    let lead = Caller::new("lead");
    // 1. Done task whose offline ephemeral worker still has a dirty isolated dev workspace.
    st.node_put(
        &lead,
        NodePutReq {
            id: Some("task-done-dirty".into()),
            tags: vec!["task".into(), "status:done".into()],
            body: json!({"title": "Done with dirty jj ws", "status": "done", "dispatched_worker": "w-done-dirty-a2"}),
            expected_version: None,
        },
    )
    .unwrap();
    // 2. Parked `status:blocked` task (WITHOUT `circuit-open`) whose worker exited offline.
    st.node_put(
        &lead,
        NodePutReq {
            id: Some("task-parked-blocked".into()),
            tags: vec!["task".into(), "status:blocked".into(), "parked".into()],
            body: json!({"title": "Parked blocked", "status": "blocked", "dispatched_worker": "w-parked-a1"}),
            expected_version: None,
        },
    )
    .unwrap();
    // 3. Paged-out ephemeral worker on a blocked task MUST remain preserved.
    st.node_put(
        &lead,
        NodePutReq {
            id: Some("task-paged-blocked".into()),
            tags: vec!["task".into(), "status:blocked".into()],
            body: json!({"title": "Paged blocked", "status": "blocked"}),
            expected_version: None,
        },
    )
    .unwrap();

    actor_upsert(
        &st,
        &Caller::new("w-done-dirty-a2"),
        ActorUpsertReq {
            id: Some("w-done-dirty-a2".into()),
            handles: vec![
                "ephemeral".into(),
                "ephemeral_for:task-done-dirty".into(),
                "sandbox:dev".into(),
            ],
            meta: Some(json!({
                "parent_agent_id": "lead",
                "workspace_id": "dev-done-dirty-a2",
                "sandbox_tier": "dev",
                "workspace_dirty": true,
            })),
            ..Default::default()
        },
    )
    .unwrap();
    mark_actor_offline(&st, "w-done-dirty-a2");

    actor_upsert(
        &st,
        &Caller::new("w-parked-a1"),
        ActorUpsertReq {
            id: Some("w-parked-a1".into()),
            handles: vec![
                "ephemeral".into(),
                "ephemeral_for:task-parked-blocked".into(),
                "sandbox:dev".into(),
            ],
            meta: Some(json!({
                "parent_agent_id": "lead",
                "workspace_id": "dev-parked-a1",
                "sandbox_tier": "dev",
            })),
            ..Default::default()
        },
    )
    .unwrap();
    mark_actor_offline(&st, "w-parked-a1");

    actor_upsert(
        &st,
        &Caller::new("w-unbound-off"),
        ActorUpsertReq {
            id: Some("w-unbound-off".into()),
            handles: vec!["ephemeral".into()],
            meta: Some(json!({"parent_agent_id": "lead"})),
            ..Default::default()
        },
    )
    .unwrap();
    mark_actor_offline(&st, "w-unbound-off");

    actor_upsert(
        &st,
        &Caller::new("w-paged-blocked"),
        ActorUpsertReq {
            id: Some("w-paged-blocked".into()),
            handles: vec!["ephemeral".into(), "ephemeral_for:task-paged-blocked".into()],
            meta: Some(json!({"parent_agent_id": "lead", "paged_out": true})),
            ..Default::default()
        },
    )
    .unwrap();
    mark_actor_offline(&st, "w-paged-blocked");

    // Offline standing agents (including `user_created`) MUST NEVER be retired.
    for (id, tags) in [
        ("reviewer", vec!["role:reviewer".to_string()]),
        ("chat", vec!["role:chat".to_string()]),
        ("user-standing", vec!["role:worker".to_string(), TAG_USER_CREATED.to_string(), "ephemeral".to_string()]),
    ] {
        actor_upsert_host_spawn(
            &st,
            &Caller::new(id),
            ActorUpsertReq {
                id: Some(id.into()),
                tags: tags.clone(),
                meta: Some(json!({"parent_agent_id": "lead"})),
                ..Default::default()
            },
            &tags,
        )
        .unwrap();
        mark_actor_offline(&st, id);
    }

    // Seed state node + conversation post owned by `w-done-dirty-a2` to verify state is pruned
    // while conversation transcript survives.
    let sid = format_state_node_id("agent:w-done-dirty-a2", "turn").unwrap();
    st.commit_as(
        &Caller::new("w-done-dirty-a2"),
        &[],
        &[CommitOp::PutNode {
            id: Some(sid.clone()),
            tags: vec!["state".into()],
            owner: "agent:w-done-dirty-a2".into(),
            body: json!({"step": 9}),
        }],
    )
    .unwrap();
    st.node_put(
        &Caller::new("w-done-dirty-a2"),
        NodePutReq {
            id: Some("post-from-dirty-worker".into()),
            tags: vec!["post".into()],
            body: json!({"text": "Uploaded cl/12345 and verified tests."}),
            expected_version: None,
        },
    )
    .unwrap();

    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        ephemeral_idle_grace_secs: 0,
        page_out_idle_mins: 0,
        delete_retired_ephemeral: true,
        ..Default::default()
    });
    let rep = bridge.run_watchdog_sweep_once(&mut wd, st.now_ms() + 10_000).await.unwrap();
    let mut retired = rep.retired.clone();
    retired.sort();
    assert_eq!(retired, vec!["w-done-dirty-a2", "w-parked-a1", "w-unbound-off"], "rep={rep:?}");
    assert_eq!(rep.cleaned_workspaces, vec!["dev-parked-a1"]);

    // Verify `workspace_gc` was strictly fail-closed (`force=false`) and dirty workspace was NOT removed.
    let calls = gc_calls.lock().unwrap().clone();
    assert!(calls.iter().all(|(_, force)| !*force), "must always call force=false: {calls:?}");
    assert!(calls.iter().any(|(id, _)| id == "dev-done-dirty-a2"));
    assert!(calls.iter().any(|(id, _)| id == "dev-parked-a1"));

    // Dead ephemeral actors + their state nodes are gone; task + post + telemetry survive.
    assert!(actor_get(&st, "w-done-dirty-a2").unwrap().is_none());
    assert!(actor_get(&st, "w-parked-a1").unwrap().is_none());
    assert!(actor_get(&st, "w-unbound-off").unwrap().is_none());
    assert!(st.node_get(&sid).unwrap().is_none_or(|n| n.deleted));
    let post = st.node_get("post-from-dirty-worker").unwrap().unwrap();
    assert!(!post.deleted);
    assert_eq!(post.owner, "agent:w-done-dirty-a2");
    let task_done = st.node_get("task-done-dirty").unwrap().unwrap();
    assert_eq!(task_done.body["dispatched_worker"], "w-done-dirty-a2");

    // `agent.retired` event records `skipped_dirty_workspace` for auditability.
    let retired_ev = st
        .events_since(0, Some(500))
        .unwrap()
        .into_iter()
        .find(|e| e.kind == EVENT_AGENT_RETIRED && e.target == "agent:w-done-dirty-a2")
        .expect("expected agent.retired event for w-done-dirty-a2");
    assert_eq!(retired_ev.payload["skipped_dirty_workspace"], "dev-done-dirty-a2");

    // Paged-out ephemeral + all offline standing agents stay intact and offline.
    for kept in ["w-paged-blocked", "reviewer", "chat", "user-standing"] {
        let a = actor_get(&st, kept).unwrap().unwrap_or_else(|| panic!("{kept} must remain"));
        assert!(a.offline, "{kept} must stay visibly offline");
    }
}

#[tokio::test]
async fn watchdog_does_not_gc_workspace_reused_by_live_retry_worker() {
    use impromptu_core::Func;
    use impromptu_store::NodePutReq;
    use impromptu_swarm::{
        actor_get, actor_upsert, mark_actor_offline,
    };
    use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt};

    let st = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    configure_swarm_store(&st);

    let gc_calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let mut ctx = Context::default();
    let gc_rec = Arc::clone(&gc_calls);
    ctx.tool(
        Func::tool(
            json!({"name": "workspace_gc", "description": "gc", "parameters": {"type": "object"}}),
            move |inp| {
                let gc_rec = Arc::clone(&gc_rec);
                async move {
                    let id = inp.event.payload["id"].as_str().unwrap_or("").to_string();
                    let force = inp.event.payload["force"].as_bool().unwrap_or(false);
                    gc_rec.lock().unwrap().push((id.clone(), force));
                    Ok(Output::text(json!({"removed": [id], "skipped_dirty": []}).to_string()))
                }
            },
        )
        .with_door(DoorClass::OneWay),
    );

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    ctx.install(&spawn).unwrap();
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(st.clone()), sh).with_store_host(support::test_swarm_store_host()));
    ctx.install(&bridge).unwrap();

    let lead = Caller::new("lead");
    // Case 1: Active retry worker `worker-task-21-a2` reuses clean `dev-task-21-a1` from offline
    // attempt 1 `worker-task-21`.
    st.node_put(
        &lead,
        NodePutReq {
            id: Some("task-21".into()),
            tags: vec!["task".into(), "status:in_progress".into()],
            body: json!({
                "title": "Theme task",
                "status": "in_progress",
                "dispatched_worker": "worker-task-21-a2",
                "workspace_id": "dev-task-21-a1",
            }),
            expected_version: None,
        },
    )
    .unwrap();
    for (id, offline) in [("worker-task-21", true), ("worker-task-21-a2", false)] {
        actor_upsert(
            &st,
            &Caller::new(id),
            ActorUpsertReq {
                id: Some(id.into()),
                handles: vec![
                    "ephemeral".into(),
                    "ephemeral_for:task-21".into(),
                    "sandbox:dev".into(),
                ],
                meta: Some(json!({
                    "parent_agent_id": "lead",
                    "workspace_id": "dev-task-21-a1",
                    "sandbox_tier": "dev",
                })),
                ..Default::default()
            },
        )
        .unwrap();
        if offline {
            mark_actor_offline(&st, id);
        }
    }

    // Case 2: Non-terminal task without `workspace_id` on the task body, where a paged-out retry
    // worker still holds `dev-task-22-a1`.
    st.node_put(
        &lead,
        NodePutReq {
            id: Some("task-22".into()),
            tags: vec!["task".into(), "status:in_progress".into()],
            body: json!({
                "title": "Paged retry",
                "status": "in_progress",
                "dispatched_worker": "worker-task-22-a2",
            }),
            expected_version: None,
        },
    )
    .unwrap();
    for (id, paged_out) in [("worker-task-22", false), ("worker-task-22-a2", true)] {
        actor_upsert(
            &st,
            &Caller::new(id),
            ActorUpsertReq {
                id: Some(id.into()),
                handles: vec![
                    "ephemeral".into(),
                    "ephemeral_for:task-22".into(),
                    "sandbox:dev".into(),
                ],
                meta: Some(json!({
                    "parent_agent_id": "lead",
                    "workspace_id": "dev-task-22-a1",
                    "sandbox_tier": "dev",
                    "paged_out": paged_out,
                })),
                ..Default::default()
            },
        )
        .unwrap();
        mark_actor_offline(&st, id);
    }

    // Case 3: Non-terminal `todo` task awaiting retry still records `workspace_id: dev-task-23-a1`
    // after attempt 1 exited offline (no live `a2` actor yet).
    st.node_put(
        &lead,
        NodePutReq {
            id: Some("task-23".into()),
            tags: vec!["task".into(), "status:todo".into()],
            body: json!({
                "title": "Queued retry",
                "status": "todo",
                "workspace_id": "dev-task-23-a1",
            }),
            expected_version: None,
        },
    )
    .unwrap();
    actor_upsert(
        &st,
        &Caller::new("worker-task-23"),
        ActorUpsertReq {
            id: Some("worker-task-23".into()),
            handles: vec![
                "ephemeral".into(),
                "ephemeral_for:task-23".into(),
                "sandbox:dev".into(),
            ],
            meta: Some(json!({
                "parent_agent_id": "lead",
                "workspace_id": "dev-task-23-a1",
                "sandbox_tier": "dev",
            })),
            ..Default::default()
        },
    )
    .unwrap();
    mark_actor_offline(&st, "worker-task-23");

    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        ephemeral_idle_grace_secs: 0,
        page_out_idle_mins: 0,
        delete_retired_ephemeral: true,
        ..Default::default()
    });
    let rep = bridge.run_watchdog_sweep_once(&mut wd, st.now_ms() + 10_000).await.unwrap();
    let mut retired = rep.retired.clone();
    retired.sort();
    assert_eq!(
        retired,
        vec!["worker-task-21", "worker-task-22", "worker-task-23"],
        "superseded offline workers should still retire: {rep:?}"
    );
    assert!(
        rep.cleaned_workspaces.is_empty(),
        "must not GC workspaces reused by live/paged-out workers or active tasks: {rep:?}"
    );
    assert!(
        gc_calls.lock().unwrap().is_empty(),
        "workspace_gc must not be called for in-use workspaces: {:?}",
        *gc_calls.lock().unwrap()
    );
    assert!(actor_get(&st, "worker-task-21-a2").unwrap().is_some());
    assert!(actor_get(&st, "worker-task-22-a2").unwrap().is_some());

    // Once `task-21` reaches `done` and `worker-task-21-a2` exits offline, `dev-task-21-a1` IS GC'd.
    st.node_put(
        &lead,
        NodePutReq {
            id: Some("task-21".into()),
            tags: vec!["task".into(), "status:done".into()],
            body: json!({
                "title": "Theme task",
                "status": "done",
                "dispatched_worker": "worker-task-21-a2",
                "workspace_id": "dev-task-21-a1",
            }),
            expected_version: None,
        },
    )
    .unwrap();
    mark_actor_offline(&st, "worker-task-21-a2");
    let rep2 = bridge.run_watchdog_sweep_once(&mut wd, st.now_ms() + 20_000).await.unwrap();
    assert_eq!(rep2.retired, vec!["worker-task-21-a2"], "rep2={rep2:?}");
    assert_eq!(rep2.cleaned_workspaces, vec!["dev-task-21-a1"], "rep2={rep2:?}");
    assert_eq!(*gc_calls.lock().unwrap(), vec![("dev-task-21-a1".to_string(), false)]);
}

#[tokio::test]
async fn ephemeral_lifecycle_marks_exited_and_boot_reconciled_retired_and_hides_from_roster() {
    use impromptu_store::CommitOp;
    use impromptu_swarm::{
        actor_get, actor_upsert, actor_upsert_host_spawn, classify_actor_lifecycle,
        is_ephemeral_actor, is_retired_actor, mark_actor_offline,
        mark_actor_retired_as, roster_agent_list, touch_actor_heartbeat, ActorLifecycle,
        AgentSpawnArgs, AgentStopArgs, EVENT_AGENT_RETIRED, TAG_RETIRED,
    };

    let tmp = tempfile::tempdir().unwrap();
    let st = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    configure_swarm_store(&st);

    // Standing role & worker agents (WITHOUT explicit `standing` tag, including keep_alive: false
    // on chat/reviewer and `worker1000`/`writer`/`watchdog`) remain Standing and unretirable.
    for (id, role, tags, ka) in [
        ("lead", "lead", vec!["role:lead".into()], false),
        ("chat", "chat", vec!["role:chat".into()], false),
        ("reviewer", "reviewer", vec!["role:reviewer".into()], false),
        ("worker", "worker", vec!["role:worker".into()], false),
        ("worker1", "worker", vec!["role:worker".into()], false),
        ("worker1000", "worker", vec!["role:worker".into()], false),
        ("writer", "worker", vec!["role:worker".into()], false),
        ("watchdog", "worker", vec!["role:worker".into()], false),
    ] {
        actor_upsert_host_spawn(
            &st,
            &Caller::new(id),
            ActorUpsertReq {
                id: Some(id.into()),
                spec: Some(json!({ "keep_alive": ka, "role": role })),
                ..Default::default()
            },
            &tags,
        )
        .unwrap();
        let row = actor_get(&st, id).unwrap().unwrap();
        assert!(!is_ephemeral_actor(&row), "{id} must NOT be classified ephemeral");
        assert!(!mark_actor_retired_as(&st, None, id, Some("nope")).unwrap());
    }
    for off_id in ["chat", "reviewer", "worker", "worker1", "worker1000", "writer", "watchdog"] {
        mark_actor_offline(&st, off_id);
    }

    // Legacy task-dispatch `w-task-6243-a1` without explicit `ephemeral` tag is still ephemeral.
    // Owned by another active supervisor (`lead-other`) so `lead`'s boot reconcile leaves it live.
    actor_upsert(
        &st,
        &Caller::new("w-task-6243-a1"),
        ActorUpsertReq {
            id: Some("w-task-6243-a1".into()),
            meta: Some(json!({ "parent_agent_id": "agent:lead-other" })),
            ..Default::default()
        },
    )
    .unwrap();
    let live_w6243 = actor_get(&st, "w-task-6243-a1").unwrap().unwrap();
    assert!(is_ephemeral_actor(&live_w6243));
    assert_eq!(classify_actor_lifecycle(&live_w6243, 120, st.now_ms()), ActorLifecycle::EphemeralActive);

    // `mark_actor_retired_as` marks ephemeral workers cleanly and preserves the original reason,
    // while `touch_actor_heartbeat` refuses to revive a retired actor.
    assert!(mark_actor_retired_as(&st, None, "w-task-6243-a1", Some("turn_finished")).unwrap());
    assert!(mark_actor_retired_as(&st, None, "w-task-6243-a1", Some("second_reason")).unwrap());
    touch_actor_heartbeat(&st, "w-task-6243-a1");
    let ret_w6243 = actor_get(&st, "w-task-6243-a1").unwrap().unwrap();
    assert!(ret_w6243.offline);
    assert!(is_retired_actor(&ret_w6243));
    assert!(ret_w6243.tags.iter().any(|t| t == TAG_RETIRED));
    assert_eq!(ret_w6243.meta.get("retired").and_then(Value::as_bool), Some(true));
    assert_eq!(
        ret_w6243.meta.get("retired_reason").and_then(Value::as_str),
        Some("turn_finished")
    );
    assert_eq!(
        classify_actor_lifecycle(&ret_w6243, 120, st.now_ms()),
        ActorLifecycle::EphemeralRetired
    );

    // Unprivileged self-upsert refuses to un-retire; host-authorized respawn clears `retired` +
    // `meta.retired*` and cleanly reactivates the worker.
    assert!(actor_upsert(
        &st,
        &Caller::new("w-task-6243-a1"),
        ActorUpsertReq { id: Some("w-task-6243-a1".into()), ..Default::default() },
    )
    .is_err());
    let revived = impromptu_swarm::actor_upsert_host_spawn(
        &st,
        &Caller::new("w-task-6243-a1"),
        ActorUpsertReq { id: Some("w-task-6243-a1".into()), ..Default::default() },
        &["actor".into()],
    )
    .unwrap();
    assert!(!is_retired_actor(&revived));
    assert_eq!(classify_actor_lifecycle(&revived, 120, st.now_ms()), ActorLifecycle::EphemeralActive);

    // Live Spawn + ActorBridge: exiting an ephemeral worker with `delete=false` marks it `retired`
    // immediately on exit (so `roster_agent_list` hides it), while standing `keep_alive` stays offline.
    let remote = WatchdogTestRemote::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        cwd: tmp.path().to_path_buf(),
        default_scheme: "wmock".into(),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    let mut bridge_cfg = ActorBridgeConfig::new(support::wrap_test_store(st.clone()), sh.clone()).with_store_host(support::test_swarm_store_host());
    bridge_cfg.poll_control_events = true;
    let bridge = ActorBridge::new(bridge_cfg);
    let mut ctx = Context::default();
    ctx.install(&spawn).unwrap();
    ctx.install(&bridge).unwrap();

    sh.tool_spawn(AgentSpawnArgs {
        principal: Some("worker6244".into()),
        target: Some("wmock://worker6244".into()),
        role: Some("worker".into()),
        tags: Some(vec!["ephemeral".into(), "ephemeral_for:task-rev-1".into()]),
        keep_alive: Some(false),
        ..Default::default()
    })
    .await
    .unwrap();
    sh.tool_spawn(AgentSpawnArgs {
        principal: Some("worker-standing-2".into()),
        target: Some("wmock://worker-standing-2".into()),
        role: Some("worker".into()),
        tags: Some(vec!["standing".into()]),
        keep_alive: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();

    sh.tool_stop(AgentStopArgs {
        principal: "worker6244".into(),
        delete: Some(false),
        reason: Some("in_review_handoff".into()),
    })
    .await
    .unwrap();
    sh.tool_stop(AgentStopArgs {
        principal: "worker-standing-2".into(),
        delete: Some(false),
        reason: Some("manual_stop".into()),
    })
    .await
    .unwrap();

    let w6244 = actor_get(&st, "worker6244").unwrap().unwrap();
    assert!(w6244.offline && is_retired_actor(&w6244));
    let ws2 = actor_get(&st, "worker-standing-2").unwrap().unwrap();
    assert!(ws2.offline && !is_retired_actor(&ws2));

    // Seed offline stale `worker6245` owned by `lead` and paged-out `worker6246`, then verify
    // `reconcile_persisted_children_on_boot` marks `worker6245` retired and preserves `worker6246`.
    actor_upsert_host_spawn(
        &st,
        &Caller::new("worker6245"),
        ActorUpsertReq {
            id: Some("worker6245".into()),
            tags: vec!["ephemeral".into(), "ephemeral_for:task-rev-2".into()],
            meta: Some(json!({ "ephemeral": true, "parent_agent_id": "agent:lead" })),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    actor_upsert_host_spawn(
        &st,
        &Caller::new("worker6246"),
        ActorUpsertReq {
            id: Some("worker6246".into()),
            tags: vec!["ephemeral".into(), "paged_out".into()],
            meta: Some(json!({ "ephemeral": true, "paged_out": true, "parent_agent_id": "agent:lead" })),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    mark_actor_offline(&st, "worker6246");

    // Seed `task-rev-1` (`in_review`) and a `post` owned by an unbound offline ephemeral `worker6247`.
    st.commit_as(
        &Caller::new("worker6244"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-rev-1".into()),
            tags: vec!["task".into(), "status:in_review".into()],
            owner: "agent:worker6244".into(),
            body: json!({"title": "Review handoff", "status": "in_review", "dispatched_worker": "worker6244"}),
        }],
    )
    .unwrap();
    st.commit_as(
        &Caller::new("worker6247"),
        &[],
        &[CommitOp::PutNode {
            id: Some("post-ephemeral".into()),
            tags: vec!["post".into()],
            owner: "agent:worker6247".into(),
            body: json!({"text": "done"}),
        }],
    )
    .unwrap();
    actor_upsert_host_spawn(
        &st,
        &Caller::new("worker6247"),
        ActorUpsertReq {
            id: Some("worker6247".into()),
            tags: vec!["ephemeral".into()],
            meta: Some(json!({ "ephemeral": true, "parent_agent_id": "agent:lead" })),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    mark_actor_offline(&st, "worker6247");

    // Simulate a fresh supervisor boot on the persisted store and verify
    // `reconcile_persisted_children_on_boot` marks `worker6245` retired and preserves `worker6246`.
    let spawn2 = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        cwd: tmp.path().to_path_buf(),
        default_scheme: "wmock".into(),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let mut bcfg2 = ActorBridgeConfig::new(support::wrap_test_store(st.clone()), spawn2.handle()).with_store_host(support::test_swarm_store_host());
    bcfg2.poll_control_events = true;
    let bridge2 = ActorBridge::new(bcfg2);
    let mut ctx2 = Context::default();
    ctx2.install(&spawn2).unwrap();
    ctx2.install(&bridge2).unwrap();
    let stop_tok = ctx2.cancel.child_token();
    let inbox2 = impromptu_core::EventQueue::default();
    let mut bg2 = tokio::task::JoinSet::new();
    ctx2.spawn_sources(&inbox2, &stop_tok, &mut bg2);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if actor_get(&st, "worker6245").unwrap().as_ref().is_some_and(is_retired_actor) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for boot reconcile");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    stop_tok.cancel();
    bg2.abort_all();
    spawn2.handle().shutdown_all().await;

    let w6245 = actor_get(&st, "worker6245").unwrap().unwrap();
    assert!(w6245.offline && is_retired_actor(&w6245), "boot reconcile must retire orphaned ephemeral");
    let w6246 = actor_get(&st, "worker6246").unwrap().unwrap();
    assert!(!is_retired_actor(&w6246), "paged_out ephemeral must stay paged_out");

    // Roster list hides all retired/offline ephemeral workers (`worker6244`, `worker6245`, `worker6247`)
    // while keeping standing offline (`chat`, `reviewer`, `worker`, `worker1`, `worker1000`, `writer`,
    // `watchdog`, `worker-standing-2`), live (`lead`, `w-task-6243-a1`), and paged-out (`worker6246`).
    let mut visible: Vec<String> = roster_agent_list(&st, 120, st.now_ms())
        .unwrap()
        .into_iter()
        .map(|a| a.short_id().to_string())
        .collect();
    visible.sort();
    assert_eq!(
        visible,
        vec![
            "chat",
            "lead",
            "reviewer",
            "w-task-6243-a1",
            "watchdog",
            "worker",
            "worker-standing-2",
            "worker1",
            "worker1000",
            "worker6246",
            "writer"
        ]
    );

    // Watchdog with `delete_retired_ephemeral=false` retires unretired `worker6248` once
    // (`EVENT_AGENT_RETIRED` == 1), does NOT re-emit on subsequent sweeps, and keeps `worker6244`
    // intact while `task-rev-1` is `in_review`!
    actor_upsert_host_spawn(
        &st,
        &Caller::new("worker6248"),
        ActorUpsertReq {
            id: Some("worker6248".into()),
            tags: vec!["ephemeral".into()],
            meta: Some(json!({ "ephemeral": true, "parent_agent_id": "agent:lead" })),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    mark_actor_offline(&st, "worker6248");
    let mut wd_keep = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        ephemeral_idle_grace_secs: 0,
        delete_retired_ephemeral: false,
        ..Default::default()
    });
    let rep_keep = bridge.run_watchdog_sweep_once(&mut wd_keep, st.now_ms() + 5_000).await.unwrap();
    assert!(!rep_keep.retired.contains(&"worker6244".to_string()), "rep_keep={rep_keep:?}");
    let retired_ev_before = st
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_AGENT_RETIRED && e.target == "agent:worker6248")
        .count();
    assert_eq!(retired_ev_before, 1);
    let _rep_keep2 = bridge.run_watchdog_sweep_once(&mut wd_keep, st.now_ms() + 10_000).await.unwrap();
    let retired_ev_after = st
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_AGENT_RETIRED && e.target == "agent:worker6248")
        .count();
    assert_eq!(retired_ev_after, 1, "already-retired actor must not re-emit EVENT_AGENT_RETIRED");

    // With `delete_retired_ephemeral=true`: unbound `worker6247` (`post` only) & `worker6248` are
    // deleted, while `worker6244` (`task-rev-1` still `in_review`) stays preserved until `done`.
    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        ephemeral_idle_grace_secs: 0,
        delete_retired_ephemeral: true,
        ..Default::default()
    });
    let rep = bridge.run_watchdog_sweep_once(&mut wd, st.now_ms() + 15_000).await.unwrap();
    assert!(!rep.retired.contains(&"worker6244".to_string()), "in_review must not destructively delete: {rep:?}");
    assert!(rep.retired.contains(&"worker6247".to_string()), "rep={rep:?}");
    assert!(actor_get(&st, "worker6244").unwrap().is_some());
    assert!(actor_get(&st, "worker6247").unwrap().is_none());

    // Once `task-rev-1` flips to `done`, watchdog sweeps and deletes `worker6244` while preserving task/post.
    let task_rev = st.node_get("task-rev-1").unwrap().unwrap();
    st.commit_as(
        &Caller::new("worker6244"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-rev-1".into()),
            tags: vec!["task".into(), "status:done".into()],
            owner: task_rev.owner,
            body: json!({"title": "Review handoff", "status": "done", "dispatched_worker": "worker6244"}),
        }],
    )
    .unwrap();
    let rep2 = bridge.run_watchdog_sweep_once(&mut wd, st.now_ms() + 20_000).await.unwrap();
    assert!(rep2.retired.contains(&"worker6244".to_string()), "rep2={rep2:?}");
    assert!(actor_get(&st, "worker6244").unwrap().is_none());
    assert!(!st.node_get("task-rev-1").unwrap().unwrap().deleted);
    assert!(!st.node_get("post-ephemeral").unwrap().unwrap().deleted);

    sh.shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_paged_out_reviewer_auto_pages_in_on_in_review_reply_and_multi_cycle() {
    use impromptu_store::{epoch_now_ms, CommitOp, NodePutReq};
    use impromptu_swarm::actor_bridge::{
        is_paged_out_actor, EVENT_AGENT_PAGED_IN, EVENT_AGENT_PAGED_OUT,
    };
    use impromptu_swarm::attention_cap::{AttentionCap, EVENT_WAKE_DELIVER};
    use impromptu_swarm::edges::{watcher_cursor_get, EDGE_KIND_REVIEW_BY};
    use impromptu_tasks::{
        create_task_in_store, update_task_in_store, TaskCreateReq, TaskStatus, TaskUpdateReq,
        TasksConfig,
    };
    let _tcfg = TasksConfig::default();
    use impromptu_swarm::review_gate::{ReviewGate, ReviewMode};
    use impromptu_swarm::{
        collect_thread_activity, delivered_wake_node_id, mark_actor_offline,
        reply_in_store, ActivityPhase, AgentSpawnArgs, ReplyReq, Swarm, META_MANUALLY_STOPPED,
        TAG_RETIRED, TAG_SWARM_WAKE,
    };

    let dir = TempDir::new().unwrap();
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    // Real childless `proc://` reviewer process recording every START and clean SIGTERM.
    let script = dir.path().join("reviewer_proc.sh");
    write_exec_script(
        &script,
        &format!(
            r#"#!/bin/bash
set -u
principal=""
prev=""
for a in "$@"; do
  if [ "$prev" = "--principal" ]; then principal="$a"; fi
  prev="$a"
done
ld="{ld}"
fifo="$ld/$principal.fifo"
[ -p "$fifo" ] || mkfifo "$fifo"
exec 3<>"$fifo"
trap 'echo "TERM_CLEAN $$" >> "$ld/$principal.log"; exit 0' TERM
echo "START $$" >> "$ld/$principal.log"
while true; do
  read -r -t 0.05 _ <&3 || true
done
"#,
            ld = log_dir.display()
        ),
    );
    let start_count = |name: &str| -> usize {
        fs::read_to_string(log_dir.join(format!("{name}.log")))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("START "))
            .count()
    };

    let st = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    st.seed_owner("human:admin").unwrap();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm {
        review_gate: ReviewGate {
            default_required_approvals: 1,
            mode: ReviewMode::Pool,
            ..Default::default()
        },
        attention_cap: AttentionCap {
            enabled: true,
            window_ms: 0,
            deliver_leading_edge: true,
        },
        ..Default::default()
    })
    .unwrap();

    let admin = Caller::human("admin").unwrap();
    let lead = Caller::new("agent:lead");
    let worker = Caller::new("agent:worker1");
    for (id, role) in [("lead", "lead"), ("worker1", "worker")] {
        actor_upsert(
            &st,
            &admin,
            ActorUpsertReq {
                id: Some(id.into()),
                handles: vec![format!("agent:{id}"), format!("role:{role}")],
                ..Default::default()
            },
        )
        .unwrap();
    }
    // Non-paged-out crashed reviewer and retired reviewer (with stale `paged_out: true`).
    for (id, retired, meta) in [
        ("rev-crashed", false, json!({ "parent_agent_id": "lead" })),
        ("rev-retired", true, json!({ "parent_agent_id": "lead", "paged_out": true })),
    ] {
        actor_upsert(
            &st,
            &admin,
            ActorUpsertReq {
                id: Some(id.into()),
                handles: vec![format!("agent:{id}"), "role:reviewer".into()],
                spec: Some(json!({
                    "role": "reviewer",
                    "model": "test-model-high",
                    "target": format!("proc://{id}"),
                })),
                meta: Some(meta),
                ..Default::default()
            },
        )
        .unwrap();
        if retired {
            st.commit_as(
                &admin,
                &[],
                &[CommitOp::AddTags {
                    id: format!("agent:{id}"),
                    tags: vec![TAG_RETIRED.into()],
                    actor: admin.principal.clone(),
                }],
            )
            .unwrap();
        }
        mark_actor_offline(&st, id);
    }

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: PROC_SCHEME.into(),
        imp_binary: script,
        state_dir: Some(dir.path().join("state")),
        stop_grace: Duration::from_millis(600),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    let mut ctx = Context::default();
    ctx.install(&spawn).unwrap();
    let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(st.clone()), sh.clone()).with_store_host(support::test_swarm_store_host());
    ab_cfg.poll_control_events = true;
    let wd_cfg = CapacityWatchdogConfig {
        enabled: false, // driven deterministically via `run_watchdog_sweep_once`
        page_out_idle_mins: 30,
        ..Default::default()
    };
    let bridge = ActorBridge::new(ab_cfg).with_watchdog(wd_cfg.clone());
    ctx.install(&bridge).unwrap();
    let stop_bg = ctx.cancel.child_token();
    let inbox = impromptu_core::EventQueue::default();
    let mut bg = tokio::task::JoinSet::new();
    ctx.spawn_sources(&inbox, &stop_bg, &mut bg);
    sh.sync_context(&ctx);

    // Spawn standing `proc://reviewer` (`role:reviewer`, `keep_alive: false`).
    sh.tool_spawn(AgentSpawnArgs {
        principal: Some("reviewer".into()),
        target: Some("proc://reviewer".into()),
        role: Some("reviewer".into()),
        model: Some("test-model-high".into()),
        keep_alive: Some(false),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || start_count("reviewer") == 1).await);
    let rev0 = actor_get(&st, "reviewer").unwrap().unwrap();
    assert!(
        !rev0.tags.iter().any(|t| t == "status:starting"),
        "after_started must clear status:starting under ProtectedWrites: {rev0:?}"
    );

    let mut wd = SwarmCapacityWatchdog::new(wd_cfg);
    let t0 = epoch_now_ms();
    let reviewers_of = |tid: &str| -> Vec<String> {
        let mut v: Vec<String> = st
            .edge_list_by_kind(Some(tid), None, Some(EDGE_KIND_REVIEW_BY))
            .unwrap()
            .into_iter()
            .map(|e| e.dst)
            .collect();
        v.sort();
        v
    };
    let paged_in_count = || {
        st.events_since(0, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EVENT_AGENT_PAGED_IN && e.target == "agent:reviewer")
            .count()
    };
    // `agent.paged_in` is committed before the relay records the wake that caused it, and a sweep
    // overlapping that gap correctly skips page-out as `Busy`. `relay_wake_deliver` takes the same
    // paging lock the in-flight relay holds (already-relayed wakes are no-ops), so awaiting it for
    // every reviewer wake guarantees they are all recorded before the simulated clock jumps.
    let settle_reviewer_wakes = |since: u64| {
        let (bridge, st) = (&bridge, &st);
        async move {
            let wakes: Vec<_> = st
                .events_since(since, None)
                .unwrap()
                .into_iter()
                .filter(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:reviewer")
                .collect();
            assert!(!wakes.is_empty(), "expected reviewer wakes after seq {since}");
            for ev in &wakes {
                bridge.relay_wake_deliver(ev).await.unwrap();
            }
        }
    };

    // --- Cycle 1: idle page-out -> `task_update(in_review)` with `reviewers` omitted ---
    assert!(bridge.run_watchdog_sweep_once(&mut wd, t0).await.unwrap().paged_out.is_empty());
    let before_po1 = st.head_seq().unwrap();
    let rep1 = bridge.run_watchdog_sweep_once(&mut wd, t0 + 30 * 60_000).await.unwrap();
    assert_eq!(rep1.paged_out, vec!["reviewer"], "skipped={:?}", rep1.skipped);
    assert!(!sh.is_running("reviewer"));
    let rev_po1 = actor_get(&st, "reviewer").unwrap().unwrap();
    assert!(rev_po1.offline && is_paged_out_actor(&rev_po1));

    // Verify `meta.paged_out` was committed BEFORE `TAG_OFFLINE` (no race window) and
    // `agent.paged_out` did NOT self-wake `agent:reviewer`.
    let po1_events = st.events_since(before_po1, None).unwrap();
    assert!(po1_events.iter().any(|e| e.kind == EVENT_AGENT_PAGED_OUT && e.target == "agent:reviewer"));
    let paged_out_meta_seq = po1_events
        .iter()
        .find(|e| {
            e.target == "agent:reviewer"
                && e.kind == "node.put"
                && !e.payload["tags"]
                    .as_array()
                    .is_some_and(|ts| ts.iter().any(|t| t.as_str() == Some("offline")))
        })
        .map(|e| e.seq)
        .expect("expected pre-stop node.put stamping meta.paged_out before offline tag");
    let offline_tag_seq = po1_events
        .iter()
        .find(|e| {
            e.target == "agent:reviewer"
                && e.kind == "node.tags_added"
                && e.payload.to_string().contains("offline")
        })
        .map(|e| e.seq)
        .expect("expected node.tags_added for offline tag");
    assert!(
        paged_out_meta_seq < offline_tag_seq,
        "meta.paged_out (seq {paged_out_meta_seq}) must precede offline tag (seq {offline_tag_seq})"
    );
    assert!(
        !po1_events.iter().any(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:reviewer"),
        "agent.paged_out must not emit wake.deliver: {po1_events:?}"
    );
    // Give the 50ms control loop a couple ticks to confirm it stays paged out.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!sh.is_running("reviewer"));
    // Also attach an agent-sourced `paged_out` tag (tag representation) to verify auto-page-in
    // clears it under default `ProtectedWrites` without blocking Cycle 2's idle page-out.
    st.node_add_tags(&Caller::new("reviewer"), "agent:reviewer", vec!["paged_out".into()], None)
        .unwrap();
    assert!(actor_get(&st, "reviewer").unwrap().unwrap().tags.iter().any(|t| t == "paged_out"));

    st.node_put(
        &lead,
        NodePutReq {
            id: Some("thread-1".into()),
            tags: vec!["message".into(), "channel:main".into()],
            body: json!({ "body": "Embed channels" }),
            ..Default::default()
        },
    )
    .unwrap();
    let task1 = create_task_in_store(
        &st,
        &lead,
        TaskCreateReq {
            title: "Embed channels.js".into(),
            owner: Some("worker1".into()),
            thread_id: Some("thread-1".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    let before_rev1 = st.head_seq().unwrap();
    update_task_in_store(
        &st,
        &worker,
        &impromptu_tasks::TasksConfig::default(), TaskUpdateReq { task_id: task1.id.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(reviewers_of(&task1.id), vec!["agent:reviewer"]);
    let rev1_events = st.events_since(before_rev1, None).unwrap();
    let wake1 = rev1_events
        .iter()
        .find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:reviewer")
        .expect("WakeRouter must emit wake.deliver for paged-out reviewer");
    assert!(
        !rev1_events.iter().any(|e| e.kind == EVENT_WAKE_DELIVER
            && matches!(e.target.as_str(), "agent:rev-crashed" | "agent:rev-retired")),
        "crashed/retired reviewers must never be woken: {rev1_events:?}"
    );
    let wake_proj = st.node_get(&delivered_wake_node_id("agent:reviewer")).unwrap().unwrap();
    assert!(wake_proj.has_tag(TAG_SWARM_WAKE));

    // Activity shows `@reviewer looking…` immediately on the task's thread.
    let act1 = collect_thread_activity(&st, st.now_ms(), Default::default()).unwrap();
    assert_eq!(act1.get("thread-1").or_else(|| act1.get(&task1.id)).map(|a| a.phase), Some(ActivityPhase::Looking));
    assert!(act1.get("thread-1").or_else(|| act1.get(&task1.id)).unwrap().agents.iter().any(|a| a == "reviewer"));

    // Live `spawn_control_loop` auto-pages `reviewer` back in, clearing `offline` + `paged_out`.
    assert!(
        wait_for(Duration::from_secs(5), || {
            sh.is_running("reviewer") && start_count("reviewer") == 2 && paged_in_count() == 1
        })
        .await,
        "ActorBridge did not auto-page in reviewer on in_review"
    );
    let rev_up1 = actor_get(&st, "reviewer").unwrap().unwrap();
    assert!(
        !rev_up1.offline
            && !is_paged_out_actor(&rev_up1)
            && !rev_up1.tags.iter().any(|t| t == "paged_out" || t == "status:starting"),
        "rev_up1={rev_up1:?}"
    );
    let cur1 = watcher_cursor_get(&st, "agent:reviewer").unwrap().unwrap();
    assert!(cur1 < wake1.seq, "cursor {cur1} must stay before wake1.seq {}", wake1.seq);
    assert!(!sh.is_running("rev-crashed") && !sh.is_running("rev-retired"));

    settle_reviewer_wakes(before_rev1).await;
    // --- Cycle 2: fresh idle timer + explicit `reviewers` + rapid `store_reply` ---
    // Must NOT immediately re-page-out at `t0 + 31m` or `t0 + 60m` (`page_idle_since` reset).
    assert!(
        bridge.run_watchdog_sweep_once(&mut wd, t0 + 31 * 60_000).await.unwrap().paged_out.is_empty()
    );
    assert!(
        bridge.run_watchdog_sweep_once(&mut wd, t0 + 60 * 60_000).await.unwrap().paged_out.is_empty()
    );
    let rep2 = bridge.run_watchdog_sweep_once(&mut wd, t0 + 61 * 60_000).await.unwrap();
    assert_eq!(rep2.paged_out, vec!["reviewer"], "skipped={:?}", rep2.skipped);
    assert!(!sh.is_running("reviewer"));
    // Attach a `store`-sourced `paged_out` tag to verify the trusted host fallback clears it too
    // under default `ProtectedWrites` without blocking Cycle 3's idle page-out.
    st.node_add_tags(&Caller::store(), "agent:reviewer", vec!["paged_out".into()], None).unwrap();
    assert!(actor_get(&st, "reviewer").unwrap().unwrap().tags.iter().any(|t| t == "paged_out"));

    let task2 = create_task_in_store(
        &st,
        &lead,
        TaskCreateReq {
            title: "Second review".into(),
            owner: Some("worker1".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    let before_rev2 = st.head_seq().unwrap();
    update_task_in_store(
        &st,
        &worker,
        &impromptu_tasks::TasksConfig::default(), TaskUpdateReq { task_id: task2.id.clone(),
            status: Some(TaskStatus::InReview),
            reviewers: Some(vec!["agent:reviewer".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    reply_in_store(
        &st,
        &lead,
        ReplyReq {
            body: "PTAL task2".into(),
            thread_id: Some("thread-1".into()),
            to: vec!["role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            sh.is_running("reviewer") && start_count("reviewer") == 3 && paged_in_count() == 2
        })
        .await,
        "ActorBridge did not auto-page in reviewer on cycle 2"
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(start_count("reviewer"), 3, "rapid wakes must spawn exactly one reviewer");
    assert_eq!(paged_in_count(), 2);
    let rev_up2 = actor_get(&st, "reviewer").unwrap().unwrap();
    assert!(
        !rev_up2.offline
            && !is_paged_out_actor(&rev_up2)
            && !rev_up2.tags.iter().any(|t| t == "paged_out" || t == "status:starting"),
        "rev_up2={rev_up2:?}"
    );
    let first_wake2 = st
        .events_since(before_rev2, None)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:reviewer")
        .unwrap();
    assert!(watcher_cursor_get(&st, "agent:reviewer").unwrap().unwrap() < first_wake2.seq);

    settle_reviewer_wakes(before_rev2).await;
    // --- Cycle 3: `store_reply(to=["role:reviewer"])` alone ---
    assert!(
        bridge.run_watchdog_sweep_once(&mut wd, t0 + 62 * 60_000).await.unwrap().paged_out.is_empty()
    );
    let rep3 = bridge.run_watchdog_sweep_once(&mut wd, t0 + 92 * 60_000).await.unwrap();
    assert_eq!(rep3.paged_out, vec!["reviewer"], "skipped={:?}", rep3.skipped);
    reply_in_store(
        &st,
        &lead,
        ReplyReq {
            body: "Quick follow-up question".into(),
            thread_id: Some("thread-1".into()),
            to: vec!["role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            sh.is_running("reviewer") && start_count("reviewer") == 4 && paged_in_count() == 3
        })
        .await,
        "ActorBridge did not auto-page in reviewer on store_reply(to=[role:reviewer])"
    );
    let rev_up3 = actor_get(&st, "reviewer").unwrap().unwrap();
    assert!(!rev_up3.offline && !is_paged_out_actor(&rev_up3));

    // --- Cursor-less paged-out actor seeds `watcher_cursor` to `wake_seq - 1` ---
    actor_upsert(
        &st,
        &admin,
        ActorUpsertReq {
            id: Some("rev-nocursor".into()),
            handles: vec!["agent:rev-nocursor".into(), "role:reviewer".into()],
            spec: Some(json!({
                "role": "reviewer",
                "model": "test-model-high",
                "target": "proc://rev-nocursor",
            })),
            meta: Some(json!({
                "paged_out": true,
                "status": "paged_out",
                "parent_agent_id": "lead",
            })),
            ..Default::default()
        },
    )
    .unwrap();
    mark_actor_offline(&st, "rev-nocursor");
    assert_eq!(watcher_cursor_get(&st, "agent:rev-nocursor").unwrap(), None);
    let before_nc = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &lead,
        ReplyReq {
            body: "wake without prior cursor".into(),
            thread_id: Some("thread-1".into()),
            to: vec!["agent:rev-nocursor".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let nc_wake = st
        .events_since(before_nc, None)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:rev-nocursor")
        .expect("wake.deliver for rev-nocursor");
    assert!(
        wait_for(Duration::from_secs(5), || {
            sh.is_running("rev-nocursor") && start_count("rev-nocursor") == 1
        })
        .await,
        "rev-nocursor did not auto-page in"
    );
    // Wait out the in-flight relay (see `settle_reviewer_wakes`) so page-in has cleared `paged_out`.
    bridge.relay_wake_deliver(&nc_wake).await.unwrap();
    let expected_nc_cursor = nc_wake.payload["source_seq"]
        .as_u64()
        .filter(|&s| s > 0 && s < nc_wake.seq)
        .unwrap_or(nc_wake.seq)
        - 1;
    assert_eq!(
        watcher_cursor_get(&st, "agent:rev-nocursor").unwrap(),
        Some(expected_nc_cursor),
        "missing cursor must be seeded before the triggering wake/source_seq, not head_seq()"
    );
    let nc_up = actor_get(&st, "rev-nocursor").unwrap().unwrap();
    assert!(!nc_up.offline && !is_paged_out_actor(&nc_up));
    // Child self-registration on boot must preserve `looking…` for the unconsumed wake.
    impromptu_swarm::register_agent_spec(
        &st,
        "rev-nocursor",
        Some("reviewer"),
        &impromptu_swarm::StoreAgentSpec::default(),
        Some("test-model-high"),
    )
    .unwrap();
    let act_nc = collect_thread_activity(&st, st.now_ms(), Default::default()).unwrap();
    assert!(
        act_nc.get("thread-1").is_some_and(|a| a.agents.iter().any(|h| h == "rev-nocursor")),
        "rev-nocursor must still show looking after register_agent_spec: {act_nc:?}"
    );

    // --- Manual stop clears `paged_out` (meta + status + tag) and prevents auto-page-in ---
    impromptu_swarm::actor_patch_meta(
        &st,
        &Caller::new("rev-nocursor"),
        "rev-nocursor",
        [("paged_out".into(), Some(json!(true))), ("status".into(), Some(json!("paged_out")))],
        None,
    )
    .unwrap();
    st.node_add_tags(
        &Caller::new("rev-nocursor"),
        "agent:rev-nocursor",
        vec!["paged_out".into()],
        None,
    )
    .unwrap();
    st.emit_event(
        &admin,
        "agent.stop",
        "supervisor:lead",
        Some(json!({ "principal": "rev-nocursor", "delete": false })),
    )
    .unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            !sh.is_running("rev-nocursor")
                && actor_get(&st, "rev-nocursor").ok().flatten().is_some_and(|a| {
                    a.meta.get(META_MANUALLY_STOPPED) == Some(&json!(true))
                        && !is_paged_out_actor(&a)
                        && !a.tags.iter().any(|t| t == "paged_out" || t == "status:starting")
                })
        })
        .await,
        "manual agent.stop must stop rev-nocursor, mark manually_stopped, and clear paged_out tag/meta"
    );
    let before_silent = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &lead,
        ReplyReq {
            body: "should stay stopped".into(),
            thread_id: Some("thread-1".into()),
            to: vec!["agent:rev-nocursor".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !st.events_since(before_silent, None)
            .unwrap()
            .iter()
            .any(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:rev-nocursor")
    );
    // Manual `agent.stop(delete: false)` also clears a `store`-sourced `paged_out` tag, and a
    // direct `tool_start` (`after_started` alone, without `clear_paged_out_meta`) clears an
    // agent-sourced `paged_out` tag under default `ProtectedWrites`.
    st.node_add_tags(&Caller::store(), "agent:reviewer", vec!["paged_out".into()], None).unwrap();
    st.emit_event(
        &admin,
        "agent.stop",
        "supervisor:lead",
        Some(json!({ "principal": "reviewer", "delete": false })),
    )
    .unwrap();
    // `offline` is the exit hook's last write; restarting before it lands would be overwritten.
    assert!(
        wait_for(Duration::from_secs(5), || {
            !sh.is_running("reviewer")
                && actor_get(&st, "reviewer").ok().flatten().is_some_and(|a| {
                    a.offline
                        && a.meta.get(META_MANUALLY_STOPPED) == Some(&json!(true))
                        && !is_paged_out_actor(&a)
                        && !a.tags.iter().any(|t| t == "paged_out" || t == "status:starting")
                })
        })
        .await,
        "manual agent.stop must clear store-sourced paged_out tag under ProtectedWrites"
    );
    st.node_add_tags(&Caller::new("reviewer"), "agent:reviewer", vec!["paged_out".into()], None)
        .unwrap();
    sh.tool_start(impromptu_swarm::AgentStartArgs {
        principal: "reviewer".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let rev_restarted = actor_get(&st, "reviewer").unwrap().unwrap();
    assert!(
        !rev_restarted.offline
            && !is_paged_out_actor(&rev_restarted)
            && !rev_restarted.tags.iter().any(|t| t == "paged_out" || t == "status:starting"),
        "after_started must clear paged_out + status:starting tags: {rev_restarted:?}"
    );

    assert_eq!(start_count("rev-crashed"), 0);
    assert_eq!(start_count("rev-retired"), 0);

    stop_bg.cancel();
    while bg.join_next().await.is_some() {}
    sh.shutdown_all().await;
}

struct FlakyRemoteTransport {
    fail_remaining: Mutex<u32>,
    spawn_delay_ms: std::sync::atomic::AtomicU64,
    fail_stop: std::sync::atomic::AtomicBool,
    attempts: Mutex<Vec<String>>,
    sent: Mutex<Vec<(String, impromptu_core::Event)>>,
}

impl FlakyRemoteTransport {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            fail_remaining: Mutex::new(0),
            spawn_delay_ms: std::sync::atomic::AtomicU64::new(0),
            fail_stop: std::sync::atomic::AtomicBool::new(false),
            attempts: Mutex::new(Vec::new()),
            sent: Mutex::new(Vec::new()),
        })
    }

    fn set_fail_remaining(&self, n: u32) {
        *self.fail_remaining.lock().unwrap() = n;
    }

    fn attempts_for(&self, principal: &str) -> usize {
        self.attempts.lock().unwrap().iter().filter(|p| p.as_str() == principal).count()
    }
}

#[async_trait::async_trait]
impl impromptu_swarm::RemoteTransport for FlakyRemoteTransport {
    fn schemes(&self) -> &[&str] {
        &["flaky"]
    }

    async fn spawn(
        &self,
        _parent: &str,
        spec: &impromptu_swarm::ChildSpec,
    ) -> Result<impromptu_swarm::RemoteHandle, String> {
        use std::sync::atomic::Ordering;
        self.attempts.lock().unwrap().push(spec.principal.clone());
        let delay = self.spawn_delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        let should_fail = {
            let mut rem = self.fail_remaining.lock().unwrap();
            if *rem > 0 {
                *rem -= 1;
                true
            } else {
                false
            }
        };
        if should_fail {
            return Err(format!("transient spawn failure for {}", spec.principal));
        }
        Ok(impromptu_swarm::RemoteHandle {
            endpoint: format!("flaky://{}", spec.principal),
            metadata: json!({}),
        })
    }

    async fn send(
        &self,
        principal: &str,
        _handle: &impromptu_swarm::RemoteHandle,
        event: impromptu_core::Event,
    ) -> Result<(), String> {
        self.sent.lock().unwrap().push((principal.to_string(), event));
        Ok(())
    }

    async fn stop(
        &self,
        principal: &str,
        _handle: &impromptu_swarm::RemoteHandle,
        _grace: Duration,
    ) -> Result<(), String> {
        if self.fail_stop.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(format!("stop refused for {principal}"));
        }
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paged_out_single_flight_stop_revert_and_failed_page_in_retry_backoff_escalation() {
    use std::sync::atomic::Ordering;
    use impromptu_store::{epoch_now_ms, NodePutReq};
    use impromptu_swarm::actor_bridge::{
        is_paged_out_actor, WatchdogActionKind, WatchdogSkipReason, EVENT_AGENT_PAGE_IN_FAILED,
    };
    use impromptu_swarm::attention_cap::{AttentionCap, EVENT_WAKE_DELIVER};
    use impromptu_swarm::{
        collect_thread_activity, reply_in_store, AgentSpawnArgs, ReplyReq,
        Swarm,
    };

    let dir = TempDir::new().unwrap();
    let st = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    st.seed_owner("human:admin").unwrap();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm {
        attention_cap: AttentionCap {
            enabled: true,
            window_ms: 0,
            deliver_leading_edge: true,
        },
        ..Default::default()
    })
    .unwrap();

    let admin = Caller::human("admin").unwrap();
    let lead = Caller::new("agent:lead");
    actor_upsert(
        &st,
        &admin,
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    st.node_put(
        &lead,
        NodePutReq {
            id: Some("thread-retry".into()),
            tags: vec!["message".into(), "channel:main".into()],
            body: json!({ "body": "root" }),
            ..Default::default()
        },
    )
    .unwrap();

    let remote = FlakyRemoteTransport::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: PROC_SCHEME.into(),
        state_dir: Some(dir.path().join("state")),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    let mut ctx = Context::default();
    ctx.install(&spawn).unwrap();
    let wd_cfg = CapacityWatchdogConfig {
        enabled: false,
        page_out_idle_mins: 30,
        escalation_target: "role:lead".into(),
        ..Default::default()
    };
    let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(st.clone()), sh.clone()).with_store_host(support::test_swarm_store_host());
    ab_cfg.poll_control_events = false;
    let bridge = ActorBridge::new(ab_cfg)
        .with_watchdog(wd_cfg.clone())
        .with_page_in_retry(3, Duration::from_millis(1_000));
    ctx.install(&bridge).unwrap();

    for p in ["r-slow", "r-flaky", "r-dead"] {
        sh.tool_spawn(AgentSpawnArgs {
            principal: Some(p.into()),
            target: Some(format!("flaky://{p}")),
            role: Some("reviewer".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    }

    // 1. Page out `r-slow`, `r-flaky`, `r-dead` cleanly.
    let mut wd = SwarmCapacityWatchdog::new(wd_cfg);
    let t0 = epoch_now_ms();
    assert!(bridge.run_watchdog_sweep_once(&mut wd, t0).await.unwrap().paged_out.is_empty());
    let rep = bridge.run_watchdog_sweep_once(&mut wd, t0 + 30 * 60_000).await.unwrap();
    assert_eq!(rep.paged_out.len(), 3, "rep={rep:?}");

    let emit_reply_wake = |target: &str, body: &str| {
        let before = st.head_seq().unwrap();
        reply_in_store(
            &st,
            &lead,
            ReplyReq {
                body: body.into(),
                thread_id: Some("thread-retry".into()),
                to: vec![format!("agent:{target}")],
                ..Default::default()
            },
        )
        .unwrap();
        st.events_since(before, None)
            .unwrap()
            .into_iter()
            .find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == format!("agent:{target}"))
            .expect("wake.deliver")
    };

    // 2. Concurrent rapid wakes while `r-slow` is mid-page-in -> single-flight (1 spawn, both sent).
    let slow_before = remote.attempts_for("r-slow");
    remote.spawn_delay_ms.store(120, Ordering::SeqCst);
    let sw1 = emit_reply_wake("r-slow", "first");
    let sw2 = emit_reply_wake("r-slow", "second");
    let b1 = bridge.clone();
    let b2 = bridge.clone();
    let (res1, res2) = tokio::join!(
        async move { b1.relay_wake_deliver(&sw1).await },
        async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            b2.relay_wake_deliver(&sw2).await
        }
    );
    assert!(res1.unwrap() && res2.unwrap());
    remote.spawn_delay_ms.store(0, Ordering::SeqCst);
    assert_eq!(remote.attempts_for("r-slow"), slow_before + 1, "must spawn strictly once");
    let slow_sent: Vec<String> = remote
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|(p, _)| p == "r-slow")
        .map(|(_, e)| e.payload["summary"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(slow_sent.len(), 2, "both concurrent wakes must be delivered: {slow_sent:?}");

    // 3. Transient failure -> exponential backoff (1s, 2s) -> queued wakes preserved & delivered.
    let flaky_before = remote.attempts_for("r-flaky");
    remote.set_fail_remaining(2);
    let fw1 = emit_reply_wake("r-flaky", "flaky-one");
    let fw2 = emit_reply_wake("r-flaky", "flaky-two");
    let t_fail = epoch_now_ms();
    assert!(bridge.relay_wake_deliver(&fw1).await.is_err());
    assert_eq!(remote.attempts_for("r-flaky"), flaky_before + 1);
    let flaky_actor = actor_get(&st, "r-flaky").unwrap().unwrap();
    assert!(
        flaky_actor.offline
            && is_paged_out_actor(&flaky_actor)
            && !flaky_actor.tags.iter().any(|t| t == "status:starting"),
        "failed-spawn rollback must preserve meta.paged_out + offline and clear status:starting: {flaky_actor:?}"
    );
    // Second wake arriving during backoff is deferred (queued, no extra spawn, no error).
    assert!(!bridge.relay_wake_deliver(&fw2).await.unwrap());
    assert_eq!(remote.attempts_for("r-flaky"), flaky_before + 1);
    // Still inside 1s backoff.
    assert_eq!(bridge.retry_pending_page_ins(t_fail + 500).await, 0);
    assert_eq!(remote.attempts_for("r-flaky"), flaky_before + 1);
    // Attempt 2 at +1.2s fails (next backoff = 2s -> due at t_fail + 3.2s).
    assert_eq!(bridge.retry_pending_page_ins(t_fail + 1_200).await, 0);
    assert_eq!(remote.attempts_for("r-flaky"), flaky_before + 2);
    // Still inside 2s backoff.
    assert_eq!(bridge.retry_pending_page_ins(t_fail + 2_800).await, 0);
    assert_eq!(remote.attempts_for("r-flaky"), flaky_before + 2);
    // Attempt 3 at +3.3s succeeds and drains BOTH `fw1` and `fw2` in `seq` order!
    assert_eq!(bridge.retry_pending_page_ins(t_fail + 3_300).await, 1);
    assert_eq!(remote.attempts_for("r-flaky"), flaky_before + 3);
    assert!(sh.is_running("r-flaky"));
    let flaky_up = actor_get(&st, "r-flaky").unwrap().unwrap();
    assert!(!flaky_up.offline && !is_paged_out_actor(&flaky_up));
    let flaky_sent: Vec<String> = remote
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|(p, _)| p == "r-flaky")
        .map(|(_, e)| e.payload["summary"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(flaky_sent.len(), 2, "both queued wakes must be delivered: {flaky_sent:?}");
    assert!(flaky_sent[0].contains("flaky-one") && flaky_sent[1].contains("flaky-two"));
    assert!(
        !st.events_since(0, None).unwrap().iter().any(|e| e.kind == EVENT_AGENT_PAGE_IN_FAILED),
        "recovered transient failure must not escalate"
    );

    // 4. Exhausted retries -> emits urgent `agent.page_in_failed` to `role:lead` (waking `lead`
    //    even though `self_principal == "lead"`), clears `looking…`, and stops retrying.
    let dead_before = remote.attempts_for("r-dead");
    remote.set_fail_remaining(10);
    let dw = emit_reply_wake("r-dead", "dead-wake");
    let before_esc = st.head_seq().unwrap();
    let t_dead = epoch_now_ms();
    assert!(bridge.relay_wake_deliver(&dw).await.is_err()); // attempt 1
    assert_eq!(bridge.retry_pending_page_ins(t_dead + 1_200).await, 0); // attempt 2
    assert_eq!(bridge.retry_pending_page_ins(t_dead + 3_300).await, 0); // attempt 3 -> escalate
    assert_eq!(remote.attempts_for("r-dead"), dead_before + 3);
    let esc_events = st.events_since(before_esc, None).unwrap();
    let failed_evs: Vec<_> =
        esc_events.iter().filter(|e| e.kind == EVENT_AGENT_PAGE_IN_FAILED).collect();
    assert_eq!(failed_evs.len(), 1, "must emit exactly one escalation: {esc_events:?}");
    assert_eq!(failed_evs[0].target, "role:lead");
    assert_eq!(failed_evs[0].payload["actor_id"], json!("agent:r-dead"));
    assert_eq!(failed_evs[0].payload["attempts"], json!(3));
    assert_eq!(failed_evs[0].payload["urgent"], json!(true));
    assert_eq!(failed_evs[0].payload["pending_wake_seqs"], json!([dw.seq]));
    assert_eq!(failed_evs[0].payload["node_id"], json!("thread-retry"));
    assert!(
        esc_events.iter().any(|e| e.kind == EVENT_WAKE_DELIVER
            && e.target == "agent:lead"
            && e.payload["urgent"] == json!(true)),
        "lead hosting ActorBridge must receive urgent wake.deliver on page_in_failed: {esc_events:?}"
    );
    assert!(
        !esc_events.iter().any(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:r-dead"),
        "failed actor must never self-wake from agent.page_in_failed"
    );
    let act_dead = collect_thread_activity(&st, st.now_ms(), Default::default()).unwrap();
    assert!(
        !act_dead.get("thread-retry").is_some_and(|a| a.agents.iter().any(|h| h == "r-dead")),
        "r-dead looking status must clear after escalation: {act_dead:?}"
    );
    // No further retries or duplicate escalations on later ticks or duplicate delivery of `dw`.
    assert_eq!(bridge.retry_pending_page_ins(t_dead + 120_000).await, 0);
    assert!(!bridge.relay_wake_deliver(&dw).await.unwrap());
    assert_eq!(remote.attempts_for("r-dead"), dead_before + 3);
    // Once recovered, a strictly newer wake starts a fresh budget after cooldown.
    remote.set_fail_remaining(0);
    let dw_new = emit_reply_wake("r-dead", "dead-recover");
    assert!(!bridge.relay_wake_deliver(&dw_new).await.unwrap()); // within post-exhaustion cooldown
    assert_eq!(bridge.retry_pending_page_ins(t_dead + 10_000).await, 1);
    assert!(sh.is_running("r-dead"));

    // 5. `page_out_worker` reverts `meta.paged_out` when `tool_stop` fails.
    sh.tool_spawn(AgentSpawnArgs {
        principal: Some("r-nostop".into()),
        target: Some("flaky://r-nostop".into()),
        role: Some("worker".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    remote.fail_stop.store(true, Ordering::SeqCst);
    let stop_rep = bridge
        .apply_watchdog_report(
            impromptu_swarm::actor_bridge::CapacitySweepReport {
                paged_out_workers: vec!["r-nostop".into()],
                ..Default::default()
            },
            false,
            t0 + 120 * 60_000,
        )
        .await;
    remote.fail_stop.store(false, Ordering::SeqCst);
    assert!(stop_rep.paged_out.is_empty());
    assert!(stop_rep.skipped.iter().any(|s| s.principal == "r-nostop"
        && s.action == WatchdogActionKind::PageOut
        && s.reason == WatchdogSkipReason::StopFailed));
    let nostop_actor = actor_get(&st, "r-nostop").unwrap().unwrap();
    assert!(
        !is_paged_out_actor(&nostop_actor),
        "failed tool_stop must revert meta.paged_out: {nostop_actor:?}"
    );

    sh.shutdown_all().await;
}

#[tokio::test]
async fn agent_type_id_validation_serde_crud_and_supervisor_capabilities() {
    use impromptu_store::in_memory_store;
    use impromptu_swarm::{
        actor_create_agent, actor_update_config, collect_registered_agent_types,
        next_agent_principal, AgentCreateSpec, AgentTypeId, AgentUpdatePatch, SpawnExtension,
        SupervisorCapabilities, SupervisorConfig, DEFAULT_SUPERVISOR_CONTROL_HANDLE,
        MAX_AGENT_TYPE_DEPTH, MAX_AGENT_TYPE_ID_LEN, MAX_AGENT_TYPE_SEGMENT_LEN,
    };

    // Valid built-in, custom, and nested agent type IDs round-trip through serde.
    let seg64 = format!("a{}", "b".repeat(MAX_AGENT_TYPE_SEGMENT_LEN - 1));
    let depth8 = (0..MAX_AGENT_TYPE_DEPTH).map(|i| format!("s{i}")).collect::<Vec<_>>().join("/");
    let max_len = format!("{}/{}", "a".repeat(61), "b".repeat(61));
    assert_eq!(max_len.len(), MAX_AGENT_TYPE_ID_LEN);
    for valid in [
        "worker",
        "lead",
        "reviewer",
        "chat",
        "service",
        "cos",
        "release-steward",
        "worker_rust_2",
        "cos/workflow-auditor",
        "cos/sub/pulse-scanner",
        seg64.as_str(),
        depth8.as_str(),
        max_len.as_str(),
    ] {
        let parsed = AgentTypeId::parse(valid).unwrap_or_else(|e| panic!("{valid:?}: {e}"));
        assert_eq!(parsed.as_str(), valid);
        assert_eq!(parsed.tag(), format!("role:{valid}"));
        let ser = serde_json::to_string(&parsed).unwrap();
        assert_eq!(ser, format!("\"{valid}\""));
        let de: AgentTypeId = serde_json::from_str(&ser).unwrap();
        assert_eq!(de, parsed);
    }
    assert!(AgentTypeId::parse("cos/workflow-auditor").unwrap().is_nested());
    assert_eq!(AgentTypeId::parse("cos/workflow-auditor").unwrap().leaf(), "workflow-auditor");
    assert_eq!(
        AgentTypeId::parse("cos/workflow-auditor").unwrap().principal_prefix(),
        "cos-workflow-auditor"
    );
    assert!(!AgentTypeId::parse("cos").unwrap().is_builtin());
    assert!(AgentTypeId::parse("lead").unwrap().is_builtin());

    // Reject empty, uppercase, whitespace, traversal, malformed slashes, colons, control chars,
    // reserved RBAC roles, and over-limit segment/depth/total lengths.
    let seg65 = format!("a{}", "b".repeat(MAX_AGENT_TYPE_SEGMENT_LEN));
    let depth9 =
        (0..=MAX_AGENT_TYPE_DEPTH).map(|i| format!("s{i}")).collect::<Vec<_>>().join("/");
    let over_len = format!("{}/{}", "a".repeat(62), "b".repeat(61));
    assert_eq!(over_len.len(), MAX_AGENT_TYPE_ID_LEN + 1);
    for invalid in [
        "",
        " ",
        " cos",
        "cos ",
        "cos auditor",
        "cos\tauditor",
        "cos\n",
        "cos\0a",
        "Cos",
        "cos/Auditor",
        "1cos",
        "-cos",
        "_cos",
        "/cos",
        "cos/",
        "cos//auditor",
        ".",
        "..",
        "cos/..",
        "cos/../lead",
        "cos/./a",
        "cos.v1",
        "role:cos",
        "cos:v1",
        "owner",
        "admin",
        "editor",
        "revoked",
        seg65.as_str(),
        depth9.as_str(),
        over_len.as_str(),
    ] {
        assert!(AgentTypeId::parse(invalid).is_err(), "expected {invalid:?} to fail parse");
        assert!(
            serde_json::from_value::<AgentTypeId>(json!(invalid)).is_err(),
            "expected {invalid:?} to fail serde deserialize"
        );
    }

    // Store actor CRUD round-trip for `cos` and `cos/workflow-auditor`.
    let store = in_memory_store();
    store.seed_owner("human:owner").unwrap();
    support::configure_swarm_store(&store);
    let human = Caller::new("human:owner");
    let created = actor_create_agent(
        &store,
        &human,
        AgentCreateSpec {
            id: "cos-auditor".into(),
            role: AgentTypeId::parse("cos/workflow-auditor").unwrap(),
            model: None,
            display_name: Some("Workflow Auditor".into()),
            description: None,
            cwd: None,
            host: None,
            tags: vec!["audit".into()],
            keep_alive: true,
        },
    )
    .unwrap();
    assert!(created.has_role("cos/workflow-auditor"));
    assert_eq!(created.spec["role"], "cos/workflow-auditor");
    let next_p = next_agent_principal(
        &store,
        &AgentTypeId::parse("cos/workflow-auditor").unwrap(),
        std::iter::empty(),
    )
    .unwrap();
    assert_eq!(next_p, "agent:cos-workflow-auditor1");

    let updated = actor_update_config(
        &store,
        &human,
        "cos-auditor",
        AgentUpdatePatch {
            role: Some(AgentTypeId::parse("cos").unwrap()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(updated.has_role("cos"));
    assert!(!updated.has_role("cos/workflow-auditor"));
    assert_eq!(updated.spec["role"], "cos");

    // SupervisorConfig preserves legacy defaults when omitted and enables custom `cos` opt-in
    // without leaking top-level `[swarm.supervisor]` `can_spawn` to spawned children.
    assert_eq!(
        SupervisorConfig::resolve_for_role(None, Some("lead")).unwrap(),
        SupervisorCapabilities::legacy_lead()
    );
    assert_eq!(
        SupervisorConfig::resolve_for_role(None, Some("cos")).unwrap(),
        SupervisorCapabilities::default()
    );
    assert_eq!(
        SupervisorConfig::default_control_handle_from_path(None).unwrap(),
        DEFAULT_SUPERVISOR_CONTROL_HANDLE
    );

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.supervisor]
can_spawn = true
dispatch_tasks = false
watchdog = false
control_handle = "supervisor:role:cos"

[roles.cos]
ui_order = -5

[roles."cos/workflow-auditor"]
ui_order = 20

[roles.lead.supervisor]
dispatch_tasks = false
control_handle = ""

[agents.release-steward]
ui_order = 10
"#,
    )
    .unwrap();
    let cos_caps = SupervisorConfig::resolve_for_role(Some(&cfg_path), Some("cos")).unwrap();
    assert_eq!(
        cos_caps,
        SupervisorCapabilities {
            dispatch_tasks: false,
            watchdog: false,
            can_spawn: true,
            control_handle: Some("supervisor:role:cos".into()),
        }
    );
    // Child role must NOT inherit parent's top-level `[swarm.supervisor].can_spawn = true`.
    let child_caps =
        SupervisorConfig::resolve_for_child_role(Some(&cfg_path), Some("cos/workflow-auditor"))
            .unwrap();
    assert!(!child_caps.can_spawn);
    assert_eq!(child_caps.control_handle, None);
    // Per-role override can clear `control_handle` and disable `dispatch_tasks` on `lead`.
    let lead_caps = SupervisorConfig::resolve_for_role(Some(&cfg_path), Some("lead")).unwrap();
    assert!(!lead_caps.dispatch_tasks);
    assert_eq!(lead_caps.control_handle, None);

    // Invalid `control_handle` fails closed.
    let bad_cfg = tmp.path().join("bad.toml");
    fs::write(&bad_cfg, "[swarm.supervisor]\ncontrol_handle = \"role:cos\"\n").unwrap();
    assert!(SupervisorConfig::resolve_for_role(Some(&bad_cfg), Some("cos")).is_err());

    // Dynamic registered agent types follow `ui_order`.
    let regs = collect_registered_agent_types(Some(&cfg_path), &[]).unwrap();
    let reg_ids: Vec<&str> = regs.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(&reg_ids[..4], &["cos", "lead", "release-steward", "cos/workflow-auditor"]);
    assert!(regs[0].supervisor);

    // ActorBridge validates open-ended types (including nested & `[agents.*]`), generates
    // child-id-safe bare principals, and routes control events strictly to `control_handle`.
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "cos".into(),
        is_lead: false,
        supervisor: Some(cos_caps),
        config_path: Some(cfg_path.clone()),
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let bridge = ActorBridge::new(ActorBridgeConfig {
        store: support::wrap_test_store(store.clone()),
        store_host: Some(support::test_swarm_store_host()),
        extra_stores: Vec::new(),
        spawn: spawn.handle(),
        default_model: None,
        config_path: Some(cfg_path),
        store_socket: None,
        auth_scope: None,
        store_secret: None,
        human_sink: None,
        poll_control_events: false,
    });
    assert!(bridge.validate_role("cos").is_ok());
    assert!(bridge.validate_role("cos/workflow-auditor").is_ok());
    assert!(bridge.validate_role("release-steward").is_ok());
    assert!(bridge.validate_role("worker").is_ok());
    assert!(bridge.validate_role("undeclared-type").is_err());
    assert!(bridge.validate_role("Cos").is_err());
    assert!(bridge.validate_role("cos/../lead").is_err());
    assert_eq!(
        bridge.next_principal("cos/workflow-auditor").unwrap().as_deref(),
        Some("cos-workflow-auditor1")
    );
    assert_eq!(bridge.next_principal("worker").unwrap().as_deref(), Some("worker1"));

    let lead_ev = store
        .emit_event(
            &human,
            "agent.stop",
            "supervisor:role:lead",
            Some(json!({ "principal": "cos-auditor" })),
        )
        .unwrap();
    assert!(!bridge.handle_control_event(&lead_ev).await.unwrap());
    let cos_ev = store
        .emit_event(
            &human,
            "agent.stop",
            "supervisor:role:cos",
            Some(json!({ "principal": "cos-auditor" })),
        )
        .unwrap();
    assert!(bridge.handle_control_event(&cos_ev).await.unwrap());
}

#[test]
fn watchdog_stall_nudge_targets_active_assignee_never_creator_owner_and_skips_unassigned() {
    use impromptu_store::{Handle, NodePutReq};
    use impromptu_swarm::{Swarm, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_WORKING_ON};

    let store = impromptu_store::in_memory_store();
    store.seed_owner("human:owner").unwrap();
    store.install_hook_plugin(&Swarm::default()).unwrap();
    let admin = Caller::new("human:owner");
    let lead = Caller::new("lead");

    for (id, meta, offline, retired) in [
        ("lead", json!({ "status": "online" }), false, false),
        ("lead-f-stale", json!({ "status": "retired", "retired": true }), true, true),
        ("worker-task-42", json!({ "status": "online" }), false, false),
        ("worker-task-43", json!({ "status": "online" }), false, false),
        ("worker-task-44", json!({ "status": "online" }), false, false),
        ("worker-retired", json!({ "status": "retired", "retired": true }), true, true),
        ("worker-offline", json!({ "status": "offline" }), true, false),
        ("worker-paged", json!({ "status": "paged_out", "paged_out": true }), true, false),
    ] {
        let mut tags = Vec::new();
        if retired {
            tags.push("retired".into());
        }
        actor_upsert(
            &store,
            &admin,
            ActorUpsertReq {
                id: Some(id.into()),
                handles: vec![format!("agent:{id}")],
                tags,
                meta: Some(meta),
                ..Default::default()
            },
        )
        .unwrap();
        if offline {
            mark_actor_offline(&store, id);
        }
    }

    let put_in_progress = |id: &str, creator: &str, body_extra: serde_json::Value| {
        let mut body = json!({
            "title": format!("Task {id}"),
            "status": "in_progress",
            "owner": creator,
        });
        if let (Some(dst), Some(src)) = (body.as_object_mut(), body_extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        store
            .node_put(
                &Caller::new(creator),
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:in_progress".into()],
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };

    // 1. Creator `agent:lead` + canonical `assigned_to` edge -> nudges `worker-task-42`.
    put_in_progress("t-assigned", "agent:lead", json!({}));
    store
        .edge_put_kind(
            &Caller::new("worker-task-42"),
            "agent:worker-task-42",
            &Handle::Node("t-assigned".into()),
            EDGE_KIND_ASSIGNED_TO,
        )
        .unwrap();

    // 2. Creator retired fork `agent:lead-f-stale` + `body.dispatched_worker` -> nudges `worker-task-43`.
    put_in_progress(
        "t-dispatched",
        "agent:lead-f-stale",
        json!({ "dispatched_worker": "agent:worker-task-43" }),
    );

    // 3. Creator `agent:lead` + `working_on` edge -> nudges `worker-task-44`.
    put_in_progress("t-working", "agent:lead", json!({}));
    store
        .edge_put_kind(
            &Caller::new("worker-task-44"),
            "agent:worker-task-44",
            &Handle::Node("t-working".into()),
            EDGE_KIND_WORKING_ON,
        )
        .unwrap();

    // 4. Creator `agent:lead` + paged-out worker -> still nudges `worker-paged` so page-in wakes it.
    put_in_progress("t-paged", "agent:lead", json!({}));
    store
        .edge_put_kind(
            &Caller::new("worker-paged"),
            "agent:worker-paged",
            &Handle::Node("t-paged".into()),
            EDGE_KIND_ASSIGNED_TO,
        )
        .unwrap();

    // 5. Must emit ZERO nudges: unassigned (only creator `node.owner`/`body.owner`), retired
    //    assignee, offline non-paged-out assignee, and human assignee.
    put_in_progress("t-unassigned", "agent:lead", json!({}));
    put_in_progress("t-unassigned-fork", "agent:lead-f-stale", json!({}));
    put_in_progress("t-retired", "agent:lead", json!({}));
    store
        .edge_put_kind(
            &Caller::new("worker-retired"),
            "agent:worker-retired",
            &Handle::Node("t-retired".into()),
            EDGE_KIND_ASSIGNED_TO,
        )
        .unwrap();
    put_in_progress("t-offline", "agent:lead", json!({}));
    store
        .edge_put_kind(
            &Caller::new("worker-offline"),
            "agent:worker-offline",
            &Handle::Node("t-offline".into()),
            EDGE_KIND_ASSIGNED_TO,
        )
        .unwrap();
    put_in_progress("t-human", "agent:lead", json!({}));
    store
        .edge_put_kind(
            &Caller::new("human:owner"),
            "human:owner",
            &Handle::Node("t-human".into()),
            EDGE_KIND_ASSIGNED_TO,
        )
        .unwrap();

    let base_ms = store.node_get("t-assigned").unwrap().unwrap().updated_at;
    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        stall_checkpoint_secs: 60,
        stall_escalate_secs: 180,
        nudge_cooldown_secs: 60,
        escalation_target: "agent:lead".into(),
        ..Default::default()
    });

    // Advance past checkpoint threshold (+90s): ONLY active assigned workers receive nudges; ZERO
    // checkpoint nudges ever target creator `agent:lead` or `agent:lead-f-stale`.
    let before_ckpt = store.head_seq().unwrap();
    let r_ckpt = wd.sweep(&store, &lead, base_ms + 90_000).unwrap();
    let mut got: Vec<(String, String, String)> = r_ckpt
        .nudges
        .iter()
        .map(|n| (n.node_id.clone(), n.target.clone(), n.owner.clone()))
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            ("t-assigned".into(), "agent:worker-task-42".into(), "worker-task-42".into()),
            ("t-dispatched".into(), "agent:worker-task-43".into(), "worker-task-43".into()),
            ("t-paged".into(), "agent:worker-paged".into(), "worker-paged".into()),
            ("t-working".into(), "agent:worker-task-44".into(), "worker-task-44".into()),
        ]
    );
    let ckpt_evs: Vec<_> = store
        .events_since(before_ckpt, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "nudge.checkpoint" || e.kind == "nudge.escalate")
        .collect();
    assert_eq!(ckpt_evs.len(), 4);
    assert!(
        ckpt_evs.iter().all(|e| e.target != "agent:lead" && e.target != "agent:lead-f-stale"),
        "creator owner must never be targeted by checkpoint stall nudges: {ckpt_evs:?}"
    );

    // Advance past escalation threshold (+240s): still ONLY the 4 assigned tasks escalate;
    // unassigned/retired/offline/human tasks stay completely silent.
    let r_esc = wd.sweep(&store, &lead, base_ms + 240_000).unwrap();
    let mut esc_ids: Vec<String> = r_esc.nudges.iter().map(|n| n.node_id.clone()).collect();
    esc_ids.sort();
    assert_eq!(esc_ids, vec!["t-assigned", "t-dispatched", "t-paged", "t-working"]);
    assert!(r_esc.nudges.iter().all(|n| n.kind == NudgeKind::Escalate && n.target == "agent:lead"));
}

#[test]
fn watchdog_skips_stall_nudges_for_paused_scope_deferred_tasks_without_live_worker() {
    use impromptu_store::{Handle, NodePutReq};
    use impromptu_swarm::{
        Swarm, EDGE_KIND_ASSIGNED_TO, EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT,
    };

    let store = impromptu_store::in_memory_store();
    store.seed_owner("human:owner").unwrap();
    store.install_hook_plugin(&Swarm::default()).unwrap();
    let admin = Caller::new("human:owner");
    let lead = Caller::new("lead");

    for (id, meta, offline, retired) in [
        ("worker-live-1", json!({ "status": "online" }), false, false),
        ("worker-live-2", json!({ "status": "online" }), false, false),
        ("worker-offline", json!({ "status": "offline" }), true, false),
        ("worker-retired", json!({ "status": "retired", "retired": true }), true, true),
        ("worker-paged", json!({ "status": "paged_out", "paged_out": true }), true, false),
        ("worker-paged-meta", json!({ "status": "paged_out", "paged_out": true }), false, false),
    ] {
        let mut tags = Vec::new();
        if retired {
            tags.push("retired".into());
        }
        actor_upsert(
            &store,
            &admin,
            ActorUpsertReq {
                id: Some(id.into()),
                handles: vec![format!("agent:{id}")],
                tags,
                meta: Some(meta),
                ..Default::default()
            },
        )
        .unwrap();
        if offline {
            mark_actor_offline(&store, id);
        }
    }

    let put_in_progress = |id: &str, body_extra: serde_json::Value| {
        let mut body = json!({
            "title": format!("Task {id}"),
            "status": "in_progress",
            "owner": "agent:lead",
        });
        if let (Some(dst), Some(src)) = (body.as_object_mut(), body_extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:in_progress".into()],
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };

    let scope_reason = format!(
        "{EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT}: waiting on t-holder (in_review) for scope `src/lib.rs`"
    );

    // 1. Paused scope-deferred tasks with absent, offline, retired, or paged-out workers: 0 nudges.
    put_in_progress(
        "t-scope-absent-dispatched",
        json!({
            "dispatched_worker": "worker-absent",
            "last_dispatch_deferred": scope_reason,
        }),
    );
    put_in_progress(
        "t-scope-absent-assigned",
        json!({
            "last_dispatch_deferred": scope_reason,
        }),
    );
    store
        .edge_put_kind(
            &Caller::new("worker-absent-edge"),
            "agent:worker-absent-edge",
            &Handle::Node("t-scope-absent-assigned".into()),
            EDGE_KIND_ASSIGNED_TO,
        )
        .unwrap();
    put_in_progress(
        "t-scope-offline",
        json!({
            "dispatched_worker": "worker-offline",
            "last_dispatch_deferred": scope_reason,
        }),
    );
    put_in_progress(
        "t-scope-retired",
        json!({
            "dispatched_worker": "worker-retired",
            "last_dispatch_deferred": scope_reason,
        }),
    );
    put_in_progress(
        "t-scope-paged",
        json!({
            "last_dispatch_deferred": scope_reason,
        }),
    );
    store
        .edge_put_kind(
            &Caller::new("worker-paged"),
            "agent:worker-paged",
            &Handle::Node("t-scope-paged".into()),
            EDGE_KIND_ASSIGNED_TO,
        )
        .unwrap();
    put_in_progress(
        "t-scope-paged-meta",
        json!({
            "dispatched_worker": "worker-paged-meta",
            "last_dispatch_deferred": scope_reason,
        }),
    );

    // 2. Stale scope-conflict marker with a live online worker (both bare and `agent:`-prefixed):
    //    must still emit Checkpoint and Escalate nudges.
    put_in_progress(
        "t-scope-live-bare",
        json!({
            "dispatched_worker": "worker-live-1",
            "last_dispatch_deferred": scope_reason,
        }),
    );
    put_in_progress(
        "t-scope-live-prefixed",
        json!({
            "dispatched_worker": "agent:worker-live-2",
            "last_dispatch_deferred": scope_reason,
        }),
    );

    // 3. Non-scope-conflict deferral, malformed prefix, empty/non-string, and missing deferral
    //    (all with no Actor row): must continue to emit Checkpoint and Escalate nudges.
    put_in_progress(
        "t-defer-restart",
        json!({
            "dispatched_worker": "worker-missing-restart",
            "last_dispatch_deferred": "supervisor restart recovery; re-queued",
        }),
    );
    put_in_progress(
        "t-defer-bare-prefix",
        json!({
            "dispatched_worker": "worker-missing-bare",
            "last_dispatch_deferred": EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT,
        }),
    );
    put_in_progress(
        "t-defer-wrong-prefix",
        json!({
            "dispatched_worker": "worker-missing-other",
            "last_dispatch_deferred": format!("{EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT}_other: waiting"),
        }),
    );
    put_in_progress(
        "t-defer-empty",
        json!({
            "dispatched_worker": "worker-missing-empty",
            "last_dispatch_deferred": "",
        }),
    );
    put_in_progress(
        "t-defer-non-string",
        json!({
            "dispatched_worker": "worker-missing-int",
            "last_dispatch_deferred": 42,
        }),
    );
    put_in_progress(
        "t-no-defer",
        json!({
            "dispatched_worker": "worker-missing-none",
        }),
    );

    let base_ms = store.node_get("t-scope-absent-dispatched").unwrap().unwrap().updated_at;
    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        stall_checkpoint_secs: 60,
        stall_escalate_secs: 180,
        nudge_cooldown_secs: 60,
        escalation_target: "agent:lead".into(),
        ..Default::default()
    });

    let expected_active = vec![
        "t-defer-bare-prefix",
        "t-defer-empty",
        "t-defer-non-string",
        "t-defer-restart",
        "t-defer-wrong-prefix",
        "t-no-defer",
        "t-scope-live-bare",
        "t-scope-live-prefixed",
    ];

    // Past checkpoint threshold (+90s): only live-worker and non-scope-deferred tasks are nudged.
    let before_ckpt = store.head_seq().unwrap();
    let r_ckpt = wd.sweep(&store, &lead, base_ms + 90_000).unwrap();
    let mut ckpt_ids: Vec<&str> = r_ckpt.nudges.iter().map(|n| n.node_id.as_str()).collect();
    ckpt_ids.sort();
    assert_eq!(ckpt_ids, expected_active, "checkpoint nudges: {:?}", r_ckpt.nudges);
    assert!(r_ckpt.nudges.iter().all(|n| n.kind == NudgeKind::Checkpoint));
    let ckpt_ev_ids: Vec<String> = store
        .events_since(before_ckpt, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "nudge.checkpoint" || e.kind == "nudge.escalate")
        .filter_map(|e| e.payload.get("node_id").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert_eq!(ckpt_ev_ids.len(), expected_active.len());

    // Past escalation threshold (+240s): paused scope-deferred tasks stay completely silent.
    let r_esc = wd.sweep(&store, &lead, base_ms + 240_000).unwrap();
    let mut esc_ids: Vec<&str> = r_esc.nudges.iter().map(|n| n.node_id.as_str()).collect();
    esc_ids.sort();
    assert_eq!(esc_ids, expected_active, "escalate nudges: {:?}", r_esc.nudges);
    assert!(r_esc.nudges.iter().all(|n| n.kind == NudgeKind::Escalate && n.target == "agent:lead"));

    // 4. Clearing `last_dispatch_deferred` restores normal Checkpoint -> Escalate detection
    //    even while `worker-absent` still has no Actor row (while remaining deferred tasks stay quiet).
    let cur = store.node_get("t-scope-absent-dispatched").unwrap().unwrap();
    let mut cleared_body = cur.body.clone();
    cleared_body.as_object_mut().unwrap().remove("last_dispatch_deferred");
    let cleared = store
        .node_put(
            &lead,
            NodePutReq {
                id: Some(cur.id.clone()),
                tags: cur.tags.clone(),
                body: cleared_body,
                expected_version: Some(cur.version),
            },
        )
        .unwrap();
    let mut wd_after_clear = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        stall_checkpoint_secs: 60,
        stall_escalate_secs: 180,
        nudge_cooldown_secs: 60,
        escalation_target: "agent:lead".into(),
        ..Default::default()
    });
    let r_resumed_ckpt = wd_after_clear.sweep(&store, &lead, cleared.updated_at + 90_000).unwrap();
    assert!(
        r_resumed_ckpt.nudges.iter().any(|n| {
            n.node_id == "t-scope-absent-dispatched"
                && n.kind == NudgeKind::Checkpoint
                && n.target == "agent:worker-absent"
                && n.owner == "worker-absent"
        }),
        "expected Checkpoint after clearing deferral, got {:?}",
        r_resumed_ckpt.nudges
    );
    let r_resumed_esc = wd_after_clear.sweep(&store, &lead, cleared.updated_at + 240_000).unwrap();
    assert!(
        r_resumed_esc.nudges.iter().any(|n| {
            n.node_id == "t-scope-absent-dispatched"
                && n.kind == NudgeKind::Escalate
                && n.target == "agent:lead"
                && n.owner == "worker-absent"
        }),
        "expected Escalate after clearing deferral, got {:?}",
        r_resumed_esc.nudges
    );
    for suppressed in [
        "t-scope-absent-assigned",
        "t-scope-offline",
        "t-scope-retired",
        "t-scope-paged",
        "t-scope-paged-meta",
    ] {
        assert!(
            r_resumed_ckpt.nudges.iter().all(|n| n.node_id != suppressed)
                && r_resumed_esc.nudges.iter().all(|n| n.node_id != suppressed),
            "still-deferred task {suppressed} must remain suppressed"
        );
    }
}

#[tokio::test]
async fn peer_runtime_standing_actor_protected_from_watchdog_and_bridge() {
    use impromptu_swarm::{
        is_ephemeral_actor, is_peer_runtime_actor, is_protected_standing_actor, is_retired_actor,
        MANAGED_BY_AGENTS, META_MANUALLY_STOPPED,
    };

    let tmp = TempDir::new().unwrap();
    let store = impromptu_store::in_memory_store();
    store.seed_owner("human:owner").unwrap();
    let marker = tmp.path().join("spawned.marker");
    let bin = tmp.path().join("fake-imp.sh");
    write_exec_script(&bin, &format!("#!/bin/sh\necho \"$@\" >> \"{}\"\nsleep 30\n", marker.display()));

    let peer_caller = Caller::agent("peer-lead").unwrap();
    let t0 = store.now_ms();
    store
        .commit_with_delegated_tags(
            &peer_caller,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("agent:peer-lead".into()),
                tags: vec![
                    "actor".into(),
                    "agent".into(),
                    "standing".into(),
                    "role:lead".into(),
                    "runtime:acp".into(),
                    "spawned_by:lead".into(),
                ],
                owner: "agent:peer-lead".into(),
                body: json!({
                    "heartbeat_ms": t0,
                    "spec": {
                        "keep_alive": true,
                        "runtime": "acp",
                        "agent_id": "peer-lead-prof",
                        "role": "lead",
                    },
                    "meta": {
                        "lifecycle": "standing",
                        "managed_by": MANAGED_BY_AGENTS,
                        "last_turn_ms": t0,
                    },
                }),
            }],
            vec!["role:lead".into()],
        )
        .unwrap();

    let actor = actor_get(&store, "peer-lead").unwrap().unwrap();
    assert!(is_peer_runtime_actor(&actor));
    assert!(is_protected_standing_actor(&actor));
    assert!(!is_ephemeral_actor(&actor));
    assert!(!is_retired_actor(&actor));
    assert!(!impromptu_swarm::actor_bridge::is_paged_out_wakeable_actor(&actor));

    let sup = TestSup::new(TestSupConfig {
        store: store.clone(),
        extra_stores: Vec::new(),
        self_principal: "lead".into(),
        is_lead: true,
        depth: 0,
        max_depth: MAX_SPAWN_DEPTH as usize,
        max_children: MAX_CHILDREN_PER_PARENT,
        state_root: tmp.path().join("state"),
        default_model: None,
        child_base_args: Vec::new(),
        persistent: true,
        fast_backoff: true,
        bin_override: Some(bin),
        store_socket: None,
    });
    let sh = sup.reload_handle();
    let bridge = sup.bridge.clone();
    let mut ctx = Context::new();
    sup.register(&mut ctx);

    // Boot reconcile must never proc://-respawn or mark the peer-managed standing actor offline.
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(!marker.exists(), "ActorBridge must not proc://-respawn peer-managed actor");
    assert!(!sh.is_running("peer-lead"));
    let after_boot = actor_get(&store, "peer-lead").unwrap().unwrap();
    assert!(!after_boot.offline);

    // CapacityWatchdog must never page out, retire, or reap it even after hours idle.
    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        page_out_idle_mins: 1,
        ..Default::default()
    });
    let _ = bridge.run_watchdog_sweep_once(&mut wd, t0).await.unwrap();
    let rep = bridge
        .run_watchdog_sweep_once(&mut wd, t0 + 3_600_000)
        .await
        .unwrap();
    assert!(!rep.paged_out.iter().any(|p| p.contains("peer-lead")), "rep={rep:?}");
    let after_wd = actor_get(&store, "peer-lead").unwrap().unwrap();
    assert!(!after_wd.offline);
    assert!(!is_retired_actor(&after_wd));
    assert!(!impromptu_swarm::actor_bridge::is_paged_out_actor(&after_wd));

    // Direct native spawn is refused; agent.stop/agent.start toggle manually_stopped without spawn.
    assert!(
        sh.tool_start(impromptu_swarm::AgentStartArgs {
            principal: "peer-lead".into(),
            ..Default::default()
        })
        .await
        .is_err()
    );
    let human = Caller::human("owner").unwrap();
    let stop_ev = store
        .emit_event(&human, "agent.stop", "supervisor:lead", Some(json!({ "principal": "peer-lead" })))
        .unwrap();
    assert!(bridge.handle_control_event(&stop_ev).await.unwrap());
    assert_eq!(
        actor_get(&store, "peer-lead").unwrap().unwrap().meta.get(META_MANUALLY_STOPPED),
        Some(&json!(true))
    );
    let start_ev = store
        .emit_event(&human, "agent.start", "supervisor:lead", Some(json!({ "principal": "peer-lead" })))
        .unwrap();
    assert!(bridge.handle_control_event(&start_ev).await.unwrap());
    assert_ne!(
        actor_get(&store, "peer-lead").unwrap().unwrap().meta.get(META_MANUALLY_STOPPED),
        Some(&json!(true))
    );
    let del_ev = store
        .emit_event(&human, "agent.delete", "supervisor:lead", Some(json!({ "principal": "peer-lead" })))
        .unwrap();
    assert!(bridge.handle_control_event(&del_ev).await.is_err());
    assert!(!marker.exists(), "control events must never spawn peer-managed actor");
    sh.shutdown_all().await;
}

#[tokio::test]
async fn clean_completed_pool_child_suppresses_agent_exit_and_keeps_spawn_limits_clean() {
    use impromptu_store::{CommitOp, Handle};
    use impromptu_swarm::{
        is_retired_actor, set_working_on, AgentSpawnArgs, PoolBinding, SpawnRestartState,
        EDGE_KIND_ASSIGNED_TO, EDGE_KIND_REVIEW_BY, EVENT_SPAWN_EXITED,
    };

    let dir = TempDir::new().unwrap();
    let log_dir = dir.path().join("logs");
    let mock_bin = mock_imp_script(dir.path(), &log_dir);
    let st = impromptu_store::in_memory_store();

    let mut cfg = sup_cfg(&st, dir.path(), &mock_bin, "lead", true, 0);
    // Keep stable_uptime_secs = 60 so fast (<1s) exits exercise SpawnLimits rapid-crash tracking.
    cfg.fast_backoff = false;
    cfg.persistent = false;
    let sup = TestSup::new(cfg);
    let sh = sup.reload_handle();
    let parent_inbox = impromptu_core::EventQueue::default();
    let mut ctx = Context::new();
    sup.register(&mut ctx);
    sh.set_parent_sink(Some(parent_inbox.clone()));

    let spawn_exited = Arc::new(Mutex::new(Vec::<Value>::new()));
    let se_hook = Arc::clone(&spawn_exited);
    ctx.on("se", [EVENT_SPAWN_EXITED], move |i, _| {
        let se = Arc::clone(&se_hook);
        async move {
            se.lock().unwrap().push(i.event.payload.clone());
            Ok(Output::default())
        }
    });
    sh.sync_context(&ctx);

    let seed_task = |id: &str, status: &str| {
        st.commit_as(
            &Caller::new("lead"),
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec!["task".into(), format!("status:{status}")],
                owner: "agent:lead".into(),
                body: json!({ "title": id, "status": status }),
            }],
        )
        .unwrap();
    };

    // 1. Clean completed task_review exit on approved task: clean spawn.exited, 0 crashes, no wake.
    seed_task("t-rev-ok", "approved");
    st.commit_as(
        &Caller::new("lead"),
        &[],
        &[CommitOp::PutEdge {
            actor: "agent:lead".into(),
            src: "t-rev-ok".into(),
            dst: Handle::Agent("rev-pool-ok".into()),
            kind: Some(EDGE_KIND_REVIEW_BY.into()),
        }],
    )
    .unwrap();
    sh.tool_spawn(AgentSpawnArgs {
        principal: Some("rev-pool-ok".into()),
        role: Some("reviewer".into()),
        keep_alive: Some(false),
        tags: Some(vec!["ephemeral".into(), "ephemeral_for:t-rev-ok".into()]),
        meta: Some(json!({
            "pool_binding": PoolBinding::TaskReview.as_str(),
            "pool_role": "reviewer",
            "pool_lifecycle": "scoped",
            "task_id": "t-rev-ok",
        })),
        ..Default::default()
    })
    .await
    .unwrap();

    // 2. Clean completed task_claim exit on in_review task (with working_on + assigned_to):
    //    clean spawn.exited, 0 crashes, no wake.
    seed_task("t-claim-ok", "in_review");
    st.commit_as(
        &Caller::new("lead"),
        &[],
        &[CommitOp::PutEdge {
            actor: "agent:lead".into(),
            src: "t-claim-ok".into(),
            dst: Handle::Agent("w-pool-ok".into()),
            kind: Some(EDGE_KIND_ASSIGNED_TO.into()),
        }],
    )
    .unwrap();
    sh.tool_spawn(AgentSpawnArgs {
        principal: Some("w-pool-ok".into()),
        role: Some("worker".into()),
        keep_alive: Some(false),
        tags: Some(vec!["ephemeral".into(), "ephemeral_for:t-claim-ok".into()]),
        meta: Some(json!({
            "pool_binding": PoolBinding::TaskClaim.as_str(),
            "pool_role": "worker",
            "pool_lifecycle": "scoped",
            "task_id": "t-claim-ok",
        })),
        ..Default::default()
    })
    .await
    .unwrap();
    let _ = set_working_on(&st, &Caller::new("w-pool-ok"), Some("t-claim-ok"));

    // 3. Incomplete task_review exit on in_review task (no verdict) must stay loud.
    seed_task("t-rev-open", "in_review");
    st.commit_as(
        &Caller::new("lead"),
        &[],
        &[CommitOp::PutEdge {
            actor: "agent:lead".into(),
            src: "t-rev-open".into(),
            dst: Handle::Agent("rev-pool-open".into()),
            kind: Some(EDGE_KIND_REVIEW_BY.into()),
        }],
    )
    .unwrap();
    sh.tool_spawn(AgentSpawnArgs {
        principal: Some("rev-pool-open".into()),
        role: Some("reviewer".into()),
        keep_alive: Some(false),
        tags: Some(vec!["ephemeral".into(), "ephemeral_for:t-rev-open".into()]),
        meta: Some(json!({
            "pool_binding": PoolBinding::TaskReview.as_str(),
            "pool_role": "reviewer",
            "pool_lifecycle": "scoped",
            "task_id": "t-rev-open",
        })),
        ..Default::default()
    })
    .await
    .unwrap();

    // 4. PoolBinding::Role child must still wake parent.
    sh.tool_spawn(AgentSpawnArgs {
        principal: Some("ops-pool-role".into()),
        role: Some("ops".into()),
        keep_alive: Some(false),
        tags: Some(vec!["ephemeral".into()]),
        meta: Some(json!({
            "pool_binding": PoolBinding::Role.as_str(),
            "pool_role": "ops",
        })),
        ..Default::default()
    })
    .await
    .unwrap();

    // 5. Non-clean exit of task_review child on already-approved task must still wake parent.
    fs::create_dir_all(&log_dir).unwrap();
    fs::write(log_dir.join("rev-pool-crash.fail"), b"1").unwrap();
    sh.tool_spawn(AgentSpawnArgs {
        principal: Some("rev-pool-crash".into()),
        role: Some("reviewer".into()),
        keep_alive: Some(false),
        tags: Some(vec!["ephemeral".into(), "ephemeral_for:t-rev-ok".into()]),
        meta: Some(json!({
            "pool_binding": PoolBinding::TaskReview.as_str(),
            "pool_role": "reviewer",
            "pool_lifecycle": "scoped",
            "task_id": "t-rev-ok",
        })),
        ..Default::default()
    })
    .await
    .unwrap();

    assert!(
        wait_for(Duration::from_secs(5), || spawn_exited.lock().unwrap().len() >= 5).await,
        "expected all 5 pool children to emit spawn.exited, got {:?}",
        spawn_exited.lock().unwrap()
    );

    // Wait for the 3 expected loud `agent.exit` events (`sink.push` runs right after
    // `dispatch_lifecycle(EVENT_SPAWN_EXITED)` in `lifecycle.rs`), then give a short settle window
    // to confirm neither suppressed child pushes an `agent.exit`.
    let mut agent_exits = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while agent_exits.len() < 3 && std::time::Instant::now() < deadline {
        while let Some(ev) = parent_inbox.try_pop() {
            if ev.kind == "agent.exit" {
                agent_exits.push(ev.payload);
            }
        }
        if agent_exits.len() < 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    while let Some(ev) = parent_inbox.try_pop() {
        if ev.kind == "agent.exit" {
            agent_exits.push(ev.payload);
        }
    }

    let exited = spawn_exited.lock().unwrap().clone();
    let find_exit = |p: &str| {
        exited
            .iter()
            .find(|v| v["principal"] == p)
            .cloned()
            .unwrap_or_else(|| panic!("missing spawn.exited for {p}: {exited:?}"))
    };

    for p in ["rev-pool-ok", "w-pool-ok"] {
        let ev = find_exit(p);
        assert_eq!(ev["clean"], json!(true), "{p}: {ev:?}");
        assert_eq!(ev["active_work"], json!([]), "{p}: {ev:?}");
        let rs: SpawnRestartState = sh
            .hook_state_get(&SpawnLimits::restart_key(p))
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        assert_eq!(rs.consecutive_crashes, 0, "{p}: {rs:?}");
        assert!(!rs.circuit_open, "{p}: {rs:?}");
        assert!(
            !agent_exits.iter().any(|v| v["principal"] == p),
            "clean completed pool child {p} must not push agent.exit: {agent_exits:?}"
        );
        let actor = actor_get(&st, p).unwrap().unwrap();
        assert!(is_retired_actor(&actor), "{p} must still be retired");
    }

    let open_ev = find_exit("rev-pool-open");
    assert_eq!(open_ev["clean"], json!(false), "{open_ev:?}");
    assert_eq!(open_ev["active_work"], json!(["t-rev-open"]), "{open_ev:?}");
    for p in ["rev-pool-open", "ops-pool-role", "rev-pool-crash"] {
        assert!(
            agent_exits.iter().any(|v| v["principal"] == p && v["turn"] == true),
            "expected agent.exit (turn=true) for {p}, got {agent_exits:?}"
        );
    }

    sh.shutdown_all().await;
}

#[tokio::test]
async fn primary_peer_runtime_lead_allows_stop_start_while_native_self_stop_and_delete_stay_rejected()
{
    use impromptu_swarm::{is_peer_runtime_actor, MANAGED_BY_AGENTS, META_MANUALLY_STOPPED};

    let tmp = TempDir::new().unwrap();
    let marker = tmp.path().join("spawned.marker");
    let bin = tmp.path().join("fake-imp.sh");
    write_exec_script(
        &bin,
        &format!("#!/bin/sh\necho \"$@\" >> \"{}\"\nsleep 30\n", marker.display()),
    );

    // 1. Primary peer-runtime `agent:lead` supervised by host ActorBridge (`self_principal="lead"`).
    let store = impromptu_store::in_memory_store();
    store.seed_owner("human:owner").unwrap();
    let lead_caller = Caller::agent("lead").unwrap();
    let t0 = store.now_ms();
    store
        .commit_with_delegated_tags(
            &lead_caller,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("agent:lead".into()),
                tags: vec![
                    "actor".into(),
                    "agent".into(),
                    "standing".into(),
                    "role:lead".into(),
                    "runtime:acp".into(),
                ],
                owner: "agent:lead".into(),
                body: json!({
                    "heartbeat_ms": t0,
                    "spec": {
                        "keep_alive": true,
                        "runtime": "acp",
                        "agent_id": "peer-lead-prof",
                        "role": "lead",
                        "deploy": "lead",
                    },
                    "meta": {
                        "lifecycle": "standing",
                        "managed_by": MANAGED_BY_AGENTS,
                        "standing_deploy": "lead",
                        "last_turn_ms": t0,
                    },
                }),
            }],
            vec!["role:lead".into()],
        )
        .unwrap();
    assert!(is_peer_runtime_actor(&actor_get(&store, "lead").unwrap().unwrap()));

    let sup = TestSup::new(TestSupConfig {
        store: store.clone(),
        extra_stores: Vec::new(),
        self_principal: "lead".into(),
        is_lead: true,
        depth: 0,
        max_depth: MAX_SPAWN_DEPTH as usize,
        max_children: MAX_CHILDREN_PER_PARENT,
        state_root: tmp.path().join("state-peer"),
        default_model: None,
        child_base_args: Vec::new(),
        persistent: false,
        fast_backoff: true,
        bin_override: Some(bin.clone()),
        store_socket: None,
    });
    let sh = sup.reload_handle();
    let bridge = sup.bridge.clone();
    let mut ctx = Context::new();
    sup.register(&mut ctx);

    let human = Caller::human("owner").unwrap();
    let stop_ev = store
        .emit_event(
            &human,
            "agent.stop",
            "supervisor:role:lead",
            Some(json!({ "principal": "lead" })),
        )
        .unwrap();
    assert!(bridge.handle_control_event(&stop_ev).await.unwrap());
    assert_eq!(
        actor_get(&store, "lead").unwrap().unwrap().meta.get(META_MANUALLY_STOPPED),
        Some(&json!(true))
    );

    let start_ev = store
        .emit_event(
            &human,
            "agent.start",
            "supervisor:role:lead",
            Some(json!({ "principal": "lead" })),
        )
        .unwrap();
    assert!(bridge.handle_control_event(&start_ev).await.unwrap());
    assert!(actor_get(&store, "lead").unwrap().unwrap().meta.get(META_MANUALLY_STOPPED).is_none());

    let resume_ev = store
        .emit_event(
            &human,
            "agent.start",
            "supervisor:role:lead",
            Some(json!({ "principal": "lead", "resume": true })),
        )
        .unwrap();
    assert!(bridge.handle_control_event(&resume_ev).await.unwrap());

    let stop_del_ev = store
        .emit_event(
            &human,
            "agent.stop",
            "supervisor:role:lead",
            Some(json!({ "principal": "lead", "delete": true })),
        )
        .unwrap();
    let stop_del_err = bridge.handle_control_event(&stop_del_ev).await.unwrap_err();
    assert!(stop_del_err.contains("cannot delete peer-managed standing actor"), "{stop_del_err}");

    let del_ev = store
        .emit_event(
            &human,
            "agent.delete",
            "supervisor:role:lead",
            Some(json!({ "principal": "lead" })),
        )
        .unwrap();
    let del_err = bridge.handle_control_event(&del_ev).await.unwrap_err();
    assert!(del_err.contains("cannot delete peer-managed standing actor"), "{del_err}");
    assert!(!marker.exists(), "peer-lead control events must never proc-spawn");
    sh.shutdown_all().await;

    // 2. Non-peer native `agent:lead` still rejects self-stop and delete requests.
    let native_store = impromptu_store::in_memory_store();
    native_store.seed_owner("human:owner").unwrap();
    native_store
        .commit_with_delegated_tags(
            &lead_caller,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("agent:lead".into()),
                tags: vec!["actor".into(), "agent".into(), "standing".into(), "role:lead".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "heartbeat_ms": t0,
                    "spec": { "keep_alive": true, "role": "lead" },
                    "meta": { "lifecycle": "standing" },
                }),
            }],
            vec!["role:lead".into()],
        )
        .unwrap();
    assert!(!is_peer_runtime_actor(&actor_get(&native_store, "lead").unwrap().unwrap()));

    let native_sup = TestSup::new(TestSupConfig {
        store: native_store.clone(),
        extra_stores: Vec::new(),
        self_principal: "lead".into(),
        is_lead: true,
        depth: 0,
        max_depth: MAX_SPAWN_DEPTH as usize,
        max_children: MAX_CHILDREN_PER_PARENT,
        state_root: tmp.path().join("state-native"),
        default_model: None,
        child_base_args: Vec::new(),
        persistent: false,
        fast_backoff: true,
        bin_override: Some(bin),
        store_socket: None,
    });
    let native_sh = native_sup.reload_handle();
    let native_bridge = native_sup.bridge.clone();
    let mut native_ctx = Context::new();
    native_sup.register(&mut native_ctx);

    for (kind, target, payload) in [
        ("agent.stop", "supervisor:role:lead", json!({ "principal": "lead" })),
        ("agent.stop", "supervisor:lead", json!({ "principal": "lead" })),
        ("agent.stop", "supervisor:role:lead", json!({ "principal": "lead", "delete": true })),
        ("agent.delete", "supervisor:role:lead", json!({ "principal": "lead" })),
    ] {
        let ev = native_store.emit_event(&human, kind, target, Some(payload)).unwrap();
        let err = native_bridge.handle_control_event(&ev).await.unwrap_err();
        assert!(err.contains("cannot stop self principal 'lead'"), "{kind} -> {target}: {err}");
    }
    assert!(
        actor_get(&native_store, "lead").unwrap().unwrap().meta.get(META_MANUALLY_STOPPED).is_none(),
        "rejected native self-stop must not set manually_stopped"
    );
    native_sh.shutdown_all().await;
}

fn m1_3d1_mem_store() -> Store {
    let st = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    support::configure_swarm_store(&st);
    st
}

fn m1_3d1_attach_stores(
    ctx: &mut Context,
    entries: Vec<(&str, Store, &str, bool, impromptu_store::adapter::StoreAccessMode, bool)>,
) {
    use impromptu_store::{AttachedStore, StoreAdapter, StoreRouter, StoreSlot};
    use std::collections::BTreeMap;

    let mut attached = Vec::new();
    let mut slots = Vec::new();
    let mut modes = BTreeMap::new();
    let mut remotes = BTreeMap::new();
    let mut uids = BTreeMap::new();
    for (alias, store, principal, primary, mode, remote) in entries {
        if let Ok(meta) = store.sync_meta() {
            if !meta.store_uid.is_empty() {
                uids.insert(alias.to_string(), meta.store_uid);
            }
        }
        modes.insert(alias.to_string(), mode);
        remotes.insert(alias.to_string(), remote);
        attached.push(AttachedStore {
            alias: alias.to_string(),
            store: store.clone(),
            principal: Some(principal.to_string()),
            role: primary.then(|| "lead".to_string()),
            primary,
            watcher: None,
        });
        slots.push(StoreSlot {
            alias: alias.to_string(),
            store,
            default_caller: Caller::new(principal),
            primary,
        });
    }
    StoreAdapter::from_attached(attached)
        .unwrap()
        .with_modes(modes.clone())
        .with_remotes(remotes)
        .with_store_uids(uids)
        .register(ctx);
    let router = StoreRouter::from_stores(slots).unwrap().with_modes(modes);
    impromptu_swarm::register_agent_tools(ctx, &router);
    impromptu_swarm::register_swarm_domain_tools(ctx, &router);
}

#[tokio::test]
async fn m1_3d1_mirror_children_defaults_false_and_honors_deploy_binding_and_ro() {
    use impromptu_core::{Event, EventQueue};
    use impromptu_store::adapter::StoreAccessMode as StoreMode;
    use impromptu_swarm::{
        set_working_on, AgentSpawnArgs, AgentStopArgs, CapacitySweepReport, EVENT_AGENT_RETIRED,
    };

    let tmp = TempDir::new().unwrap();
    let personal = m1_3d1_mem_store();
    let team_default = m1_3d1_mem_store();
    let team_mirror = m1_3d1_mem_store();
    let team_ro_binding = m1_3d1_mem_store();
    let team_ro_mount = m1_3d1_mem_store();

    actor_upsert(
        &personal,
        &Caller::new("lead"),
        ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
    )
    .unwrap();
    personal
        .node_put(
            &Caller::new("lead"),
            impromptu_store::NodePutReq {
                id: Some("t-personal".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({"title": "Done personal task", "status": "done"}),
                expected_version: None,
            },
        )
        .unwrap();

    // Config opts in ONLY `team-mirror` (rw); `team-default` omits `mirror_children`,
    // `team-ro-binding` sets `mode = "ro"` + `mirror_children = true`, and `team-ro-mount`
    // is mounted `mode = "ro"` in StoreAdapter despite `mirror_children = true` in deploy.
    let cfg_path = tmp.path().join("imp.toml");
    fs::write(
        &cfg_path,
        r#"
[deploy.lead]
type = "lead"
lifecycle = "standing"

[deploy.lead.stores.team-default]
path = "team-default.db"

[deploy.lead.stores.team-mirror]
path = "team-mirror.db"
mode = "rw"
mirror_children = true

[deploy.lead.stores.team-ro-binding]
path = "team-ro-binding.db"
mode = "ro"
mirror_children = true

[deploy.lead.stores.team-ro-mount]
path = "team-ro-mount.db"
mode = "rw"
mirror_children = true
"#,
    )
    .unwrap();

    let mut ctx = Context::default();
    m1_3d1_attach_stores(
        &mut ctx,
        vec![
            ("personal", personal.clone(), "lead", true, StoreMode::Rw, false),
            ("team-default", team_default.clone(), "agent:alice--lead", false, StoreMode::Rw, false),
            ("team-mirror", team_mirror.clone(), "agent:alice--lead", false, StoreMode::Rw, false),
            ("team-ro-binding", team_ro_binding.clone(), "agent:alice--lead", false, StoreMode::Rw, false),
            ("team-ro-mount", team_ro_mount.clone(), "agent:alice--lead", false, StoreMode::Ro, false),
        ],
    );

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        config_path: Some(cfg_path.clone()),
        persistent: false,
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    ctx.install(&spawn).unwrap();
    let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(personal.clone()), sh.clone()).with_store_host(support::test_swarm_store_host());
    ab_cfg.extra_stores = vec![
        support::wrap_test_store(team_default.clone()),
        support::wrap_test_store(team_mirror.clone()),
        support::wrap_test_store(team_ro_binding.clone()),
        support::wrap_test_store(team_ro_mount.clone()),
    ];
    ab_cfg.config_path = Some(cfg_path);
    ab_cfg.poll_control_events = true;
    let bridge = ActorBridge::new(ab_cfg).with_inproc_heartbeat_interval(Duration::from_millis(25));
    ctx.install(&bridge).unwrap();

    let head_default = team_default.head_seq().unwrap();
    let head_ro_binding = team_ro_binding.head_seq().unwrap();
    let head_ro_mount = team_ro_mount.head_seq().unwrap();

    // Spawn a personal inproc child, exercise working_on, turn lifecycle, stop (offline), and
    // watchdog retirement.
    let mut personal_turn = ctx.clone();
    personal_turn.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "personal",
            "origin_profile": "personal",
            "allowed_read": ["personal", "team-default", "team-mirror"],
            "allowed_write": ["personal"],
            "provenance": "directive",
        }),
    );
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://w-priv".into()),
            role: Some("worker".into()),
            keep_alive: Some(true),
            tags: Some(vec!["ephemeral".into(), "ephemeral_for:t-personal".into()]),
            ..Default::default()
        },
        Some(&personal_turn),
    )
    .await
    .unwrap();
    set_working_on(&personal, &Caller::new("w-priv"), Some("t-personal")).unwrap();
    set_working_on(&personal, &Caller::new("w-priv"), None).unwrap();

    // Run the inproc heartbeat source briefly and wait for a real heartbeat tick on w-priv.
    let inbox = EventQueue::default();
    let stop_bg = ctx.cancel.child_token();
    let mut bg = tokio::task::JoinSet::new();
    ctx.spawn_sources(&inbox, &stop_bg, &mut bg);
    mark_actor_offline(&personal, "w-priv");
    mark_actor_offline(&team_mirror, "w-priv");
    assert!(
        wait_for(Duration::from_secs(3), || {
            actor_get(&personal, "w-priv").ok().flatten().is_some_and(|a| !a.offline)
                && actor_get(&team_mirror, "w-priv").ok().flatten().is_some_and(|a| !a.offline)
        })
        .await,
        "inproc heartbeat should refresh personal and opted-in team-mirror"
    );
    let q_for_turn = EventQueue::default();
    let cancel = tokio_util::sync::CancellationToken::new();
    let mut child_like = ctx.clone();
    child_like.set_trusted("spawn_id", json!("w-priv"));
    child_like.set_trusted("principal", json!("agent:w-priv"));
    let _ = child_like
        .dispatch_turn_event(Event::new("turn.start", json!({"turn": 1})), 1, &q_for_turn, &cancel)
        .await;
    let _ = child_like
        .dispatch_turn_event(Event::new("turn.done", json!({"turn": 1, "status": "completed"})), 1, &q_for_turn, &cancel)
        .await;

    sh.tool_stop(AgentStopArgs {
        principal: "w-priv".into(),
        delete: Some(false),
        reason: Some(impromptu_swarm::STOP_REASON_SUPERVISOR_CONTROL.into()),
    })
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(3), || !sh.is_running("w-priv")).await);

    // Watchdog retirement (delete_retired = false -> mark_actor_retired_as + agent.retired).
    let sweep = CapacitySweepReport {
        retired_workers: vec!["w-priv".into()],
        closed_card_retired: vec!["w-priv".into()],
        ..Default::default()
    };
    let wd_rep = bridge
        .apply_watchdog_report(sweep, false, impromptu_store::epoch_now_ms())
        .await;
    assert_eq!(wd_rep.retired, vec!["w-priv"], "watchdog should retire w-priv: {wd_rep:?}");

    // Also spawn and stop a standing child (offline path).
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://w-stand".into()),
            role: Some("worker".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&personal_turn),
    )
    .await
    .unwrap();
    sh.tool_stop(AgentStopArgs {
        principal: "w-stand".into(),
        delete: Some(false),
        reason: Some("stop_stand".into()),
    })
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(3), || {
        actor_get(&personal, "w-stand").ok().flatten().is_some_and(|a| a.offline)
            && actor_get(&team_mirror, "w-stand").ok().flatten().is_some_and(|a| a.offline)
    })
    .await);

    // Opted-in rw store receives mirrored actor node + offline transition.
    assert!(
        actor_get(&team_mirror, "w-priv").unwrap().is_some(),
        "team-mirror (mirror_children=true, rw) should mirror w-priv"
    );
    assert!(
        actor_get(&team_mirror, "w-stand").unwrap().is_some_and(|a| a.offline),
        "team-mirror should mirror w-stand offline"
    );

    // All non-opted-in and read-only stores MUST have zero writes, zero actor nodes, zero events.
    for (label, st, before_head) in [
        ("team-default", &team_default, head_default),
        ("team-ro-binding", &team_ro_binding, head_ro_binding),
        ("team-ro-mount", &team_ro_mount, head_ro_mount),
    ] {
        assert_eq!(
            st.head_seq().unwrap(),
            before_head,
            "{label} must receive 0 writes when mirror_children is not rw-opted-in"
        );
        assert!(actor_get(st, "w-priv").unwrap().is_none(), "{label} leaked w-priv");
        assert!(actor_get(st, "w-stand").unwrap().is_none(), "{label} leaked w-stand");
        let evs = st.events_since(before_head, Some(100)).unwrap();
        assert!(
            !evs.iter().any(|e| e.kind == EVENT_AGENT_RETIRED),
            "{label} leaked agent.retired: {evs:?}"
        );
        assert!(
            st.edge_list_kind(Some("agent:w-priv"), None, Some("working_on")).unwrap().is_empty(),
            "{label} leaked working_on"
        );
    }
    stop_bg.cancel();
    while bg.join_next().await.is_some() {}
    sh.shutdown_all().await;

    // Compile-time type identity: StoreAccessMode is unified with impromptu_store under `store`.
    let unified: StoreMode = impromptu_swarm::StoreAccessMode::Ro;
    assert_eq!(unified, StoreMode::Ro);

    // Explicit `with_store_bindings` helper works without a config file, while absent bindings
    // stay fail-closed false.
    let p2 = m1_3d1_mem_store();
    let opt_in = m1_3d1_mem_store();
    let opt_out = m1_3d1_mem_store();
    actor_upsert(&p2, &Caller::new("lead"), ActorUpsertReq { id: Some("lead".into()), ..Default::default() }).unwrap();
    let mut ctx2 = Context::default();
    m1_3d1_attach_stores(
        &mut ctx2,
        vec![
            ("personal", p2.clone(), "lead", true, StoreMode::Rw, false),
            ("opt-in", opt_in.clone(), "agent:alice--lead", false, StoreMode::Rw, false),
            ("opt-out", opt_out.clone(), "agent:alice--lead", false, StoreMode::Rw, false),
        ],
    );
    let sp2 = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let sh2 = sp2.handle();
    ctx2.install(&sp2).unwrap();
    let mut ab2 = ActorBridgeConfig::new(support::wrap_test_store(p2), sh2.clone()).with_store_host(support::test_swarm_store_host());
    ab2.extra_stores = vec![support::wrap_test_store(opt_in.clone()), support::wrap_test_store(opt_out.clone())];
    let br2 = ActorBridge::new(ab2).with_store_bindings(std::collections::BTreeMap::from([(
        "opt-in".to_string(),
        impromptu_swarm::DeployStoreBinding {
            mode: impromptu_swarm::StoreAccessMode::Rw,
            mirror_children: Some(true),
            ..Default::default()
        },
    )]));
    ctx2.install(&br2).unwrap();
    sh2.tool_spawn(AgentSpawnArgs {
        target: Some("inproc://w-opt".into()),
        keep_alive: Some(false),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(actor_get(&opt_in, "w-opt").unwrap().is_some());
    assert_eq!(opt_out.head_seq().unwrap(), 0);
    sh2.shutdown_all().await;
}

#[tokio::test]
async fn m1_3d1_rebind_inproc_child_store_personal_and_team_a_isolation() {
    use impromptu_core::EventQueue;
    use impromptu_store::adapter::{StoreAccessMode as StoreMode, StoreProfile};
    use impromptu_store::{AttachedStore, StoreAdapter, StoreHandle, StoreRouter, StoreSlot};
    use impromptu_swarm::AgentSpawnArgs;
    use impromptu_turn::{ContextToolExt, ToolCall};
    use std::collections::BTreeMap;

    let tmp = TempDir::new().unwrap();
    let personal = m1_3d1_mem_store();
    let team_a = m1_3d1_mem_store();
    let personal_uid = personal.sync_meta().unwrap().store_uid;
    let team_a_uid = team_a.sync_meta().unwrap().store_uid;

    actor_upsert(
        &personal,
        &Caller::new("lead"),
        ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
    )
    .unwrap();
    personal
        .node_put(
            &Caller::new("lead"),
            impromptu_store::NodePutReq {
                id: Some("priv-note".into()),
                tags: vec!["note".into()],
                body: json!({"secret": "PERSONAL_CANARY"}),
                expected_version: None,
            },
        )
        .unwrap();
    // Seed parent primary state for warm-fork leakage check.
    personal
        .scoped_state_put_fn("agent:lead")(BTreeMap::from([(
            "fs.read_set".into(),
            Some(json!(["/secret/personal"])),
        )]))
        .await
        .unwrap();

    actor_upsert(
        &team_a,
        &Caller::new("agent:alice--lead"),
        ActorUpsertReq { id: Some("agent:alice--lead".into()), ..Default::default() },
    )
    .unwrap();
    team_a
        .node_put(
            &Caller::new("agent:alice--lead"),
            impromptu_store::NodePutReq {
                id: Some("team-note".into()),
                tags: vec!["note".into()],
                body: json!({"text": "TEAM_HELLO"}),
                expected_version: None,
            },
        )
        .unwrap();

    let mut parent = Context::default();
    parent.set_state_io(
        personal.scoped_state_fn("agent:lead"),
        personal.scoped_state_put_fn("agent:lead"),
    );
    // Simulate a loopback personal primary (remote = true, profile = personal) plus shared team-a.
    let modes = BTreeMap::from([
        ("personal".to_string(), StoreMode::Rw),
        ("team-a".to_string(), StoreMode::Rw),
    ]);
    let remotes = BTreeMap::from([("personal".to_string(), true), ("team-a".to_string(), true)]);
    let profiles = BTreeMap::from([
        ("personal".to_string(), StoreProfile::Personal),
        ("team-a".to_string(), StoreProfile::Shared),
    ]);
    let uids = BTreeMap::from([
        ("personal".to_string(), personal_uid.clone()),
        ("team-a".to_string(), team_a_uid.clone()),
    ]);
    StoreAdapter::from_attached(vec![
        AttachedStore {
            alias: "personal".into(),
            store: personal.clone(),
            principal: Some("lead".into()),
            role: Some("lead".into()),
            primary: true,
            watcher: None,
        },
        AttachedStore {
            alias: "team-a".into(),
            store: team_a.clone(),
            principal: Some("agent:alice--lead".into()),
            role: None,
            primary: false,
            watcher: None,
        },
    ])
    .unwrap()
    .with_modes(modes.clone())
    .with_remotes(remotes)
    .with_profiles(profiles)
    .with_store_uids(uids)
    .register(&mut parent);
    // Also mark `shared_execution = true` on team-a and install a parent StoreHandle with both.
    let mut stores_val = parent.trusted()["stores"].clone();
    stores_val["team-a"]["shared_execution"] = json!(true);
    parent.set_trusted("stores", stores_val);
    parent.extensions.insert(StoreHandle {
        primary_path: Some(PathBuf::from("/tmp/personal-leak.db")),
        primary_target: Some("/tmp/personal-leak.db".into()),
        primary_principal: Some("lead".into()),
        stores: vec![
            impromptu_store::adapter::StoreAttachmentInfo {
                alias: "personal".into(),
                path: Some(PathBuf::from("/tmp/personal-leak.db")),
                principal: "agent:lead".into(),
                role: Some("lead".into()),
                primary: true,
            },
            impromptu_store::adapter::StoreAttachmentInfo {
                alias: "team-a".into(),
                path: Some(PathBuf::from("/tmp/team-a.db")),
                principal: "agent:alice--lead".into(),
                role: None,
                primary: false,
            },
        ],
    });
    let router = StoreRouter::from_stores(vec![
        StoreSlot {
            alias: "personal".into(),
            store: personal.clone(),
            default_caller: Caller::new("lead"),
            primary: true,
        },
        StoreSlot {
            alias: "team-a".into(),
            store: team_a.clone(),
            default_caller: Caller::new("agent:alice--lead"),
            primary: false,
        },
    ])
    .unwrap()
    .with_modes(modes);
    impromptu_swarm::register_agent_tools(&mut parent, &router);
    impromptu_swarm::register_swarm_domain_tools(&mut parent, &router);

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    parent.install(&spawn).unwrap();
    let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(personal.clone()), sh.clone()).with_store_host(support::test_swarm_store_host());
    ab_cfg.store_secret = Some(vec![0x42u8; 32]);
    ab_cfg.extra_stores = vec![support::wrap_test_store(team_a.clone())];
    parent.install(&ActorBridge::new(ab_cfg)).unwrap();

    let captured = Arc::new(Mutex::new(BTreeMap::<String, Value>::new()));
    let cap_c = Arc::clone(&captured);
    parent.on("inspect_child", ["agent.message"], move |inp, _| {
        let cap_c = Arc::clone(&cap_c);
        async move {
            let mut c = inp.ctx.as_ref().expect("ctx").as_ref().clone();
            let me = c.trusted()["spawn_id"].as_str().unwrap().to_string();
            let att = c.extensions.get::<AttachedStore>().unwrap();
            let r = c.extensions.get::<StoreRouter>().unwrap();
            let mut slot_aliases: Vec<String> = r.slots().iter().map(|s| s.alias.clone()).collect();
            slot_aliases.sort();
            let sh_ext = c.extensions.get::<StoreHandle>().map(|h| {
                json!({
                    "primary_target": h.primary_target,
                    "aliases": h.stores.iter().map(|s| s.alias.clone()).collect::<Vec<_>>(),
                })
            });
            let fs_seed = match c.state_fn() {
                Some(sf) => sf("fs.read_set".into()).await.ok().flatten(),
                None => None,
            };
            let q = EventQueue::default();
            let stop = tokio_util::sync::CancellationToken::new();
            let put_res = c
                .invoke_tool_checked(
                    ToolCall {
                        id: "p1".into(),
                        name: "node_put".into(),
                        args: json!({"id": format!("by-{me}"), "tags": ["note"], "body": {"ok": true}}),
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
            let cross_alias = if me.starts_with("alice--") { "personal" } else { "team-a" };
            let cross_res = c
                .invoke_tool_checked(
                    ToolCall {
                        id: "g1".into(),
                        name: "node_get".into(),
                        args: json!({"store": cross_alias, "id": "priv-note"}),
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
            cap_c.lock().unwrap().insert(
                me,
                json!({
                    "att_alias": att.alias,
                    "router_aliases": slot_aliases,
                    "store_handle": sh_ext,
                    "trusted_stores": c.trusted().get("stores"),
                    "turn_store": c.trusted().get("turn_store"),
                    "fs_seed": fs_seed,
                    "put_ok": put_res.is_ok(),
                    "put_err": put_res.err(),
                    "cross_ok": cross_res.is_ok(),
                }),
            );
            Ok(Output::default())
        }
    });

    // 1. Personal warm RPC inproc child (non-"default" primary alias, remote=true, profile=personal).
    let mut p_ctx = parent.clone();
    p_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "personal",
            "origin_uid": personal_uid,
            "origin_profile": "personal",
            "origin_remote": true,
            "allowed_read": ["personal", "team-a"],
            "allowed_write": ["personal"],
            "initiating_principal": "human:alice",
            "provenance": "directive",
        }),
    );
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://p-rpc?fork_mode=warm&state_mode=rpc".into()),
            prompt: Some("go".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&p_ctx),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || captured.lock().unwrap().contains_key("p-rpc")).await);
    let p_info = captured.lock().unwrap()["p-rpc"].clone();
    assert_eq!(p_info["att_alias"], json!("personal"), "{p_info}");
    assert_eq!(p_info["router_aliases"], json!(["personal"]), "{p_info}");
    assert_eq!(p_info["store_handle"]["aliases"], json!(["personal"]), "{p_info}");
    let p_stores = p_info["trusted_stores"].as_object().unwrap();
    assert_eq!(p_stores.len(), 1, "personal child leaked sibling trusted stores: {p_info}");
    assert_eq!(p_stores["personal"]["profile"], json!("personal"), "rpc wrapper must keep personal profile");
    assert_eq!(p_stores["personal"]["remote"], json!(true));
    assert_eq!(p_stores["personal"]["mode"], json!("rw"));
    assert_eq!(p_stores["personal"]["store_uid"], json!(personal_uid));
    assert_eq!(p_stores["personal"]["principal"], json!("agent:p-rpc"));
    assert_eq!(p_info["turn_store"]["origin_alias"], json!("personal"));
    assert_eq!(p_info["turn_store"]["allowed_read"], json!(["personal"]));
    assert_eq!(p_info["turn_store"]["allowed_write"], json!(["personal"]));
    assert_eq!(p_info["fs_seed"], json!(["/secret/personal"]), "personal warm fork keeps seed");
    assert_eq!(p_info["put_ok"], json!(true), "{p_info}");
    assert_eq!(p_info["cross_ok"], json!(false), "sibling read must fail: {p_info}");
    assert_eq!(
        personal.node_get("by-p-rpc").unwrap().unwrap().owner,
        "agent:p-rpc",
        "child must write as itself, not parent lead"
    );

    // Wait for p-rpc's async exit retirement before snapshotting personal's head_seq.
    assert!(
        wait_for(Duration::from_secs(5), || {
            !sh.is_running("p-rpc")
                && actor_get(&personal, "p-rpc").ok().flatten().is_some_and(|a| a.offline)
        })
        .await
    );

    // 2. Non-primary team-a warm inproc child (`agent:alice--sub-1`):
    //    0 writes to personal, owned_by -> human:alice in team-a, zero warm_state_seed leak.
    let personal_head_before = personal.head_seq().unwrap();
    let mut t_ctx = parent.clone();
    t_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_uid": team_a_uid,
            "origin_profile": "shared",
            "origin_remote": true,
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
            "initiating_principal": "human:bob",
            "provenance": "directive",
        }),
    );
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://alice--sub-1?fork_mode=warm".into()),
            prompt: Some("go".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&t_ctx),
    )
    .await
    .expect("team-a child agent:alice--sub-1 must spawn under agent:alice--lead");
    assert!(
        wait_for(Duration::from_secs(5), || {
            captured.lock().unwrap().contains_key("alice--sub-1")
                && !sh.is_running("alice--sub-1")
        })
        .await
    );
    let t_info = captured.lock().unwrap()["alice--sub-1"].clone();
    assert_eq!(t_info["att_alias"], json!("team-a"), "{t_info}");
    assert_eq!(t_info["router_aliases"], json!(["team-a"]), "{t_info}");
    assert_eq!(t_info["store_handle"]["aliases"], json!(["team-a"]), "{t_info}");
    assert!(
        !t_info["store_handle"].to_string().contains("personal-leak"),
        "StoreHandle leaked personal path: {t_info}"
    );
    let t_stores = t_info["trusted_stores"].as_object().unwrap();
    assert_eq!(t_stores.len(), 1, "team-a child leaked personal trusted store: {t_info}");
    assert_eq!(t_stores["team-a"]["profile"], json!("shared"));
    assert_eq!(t_stores["team-a"]["remote"], json!(true));
    assert_eq!(t_stores["team-a"]["mode"], json!("rw"));
    assert_eq!(t_stores["team-a"]["store_uid"], json!(team_a_uid));
    assert_eq!(t_stores["team-a"]["shared_execution"], json!(true));
    assert_eq!(t_stores["team-a"]["principal"], json!("agent:alice--sub-1"));
    assert_eq!(t_info["turn_store"]["origin_alias"], json!("team-a"));
    assert_eq!(t_info["turn_store"]["origin_profile"], json!("shared"));
    assert_eq!(t_info["turn_store"]["provenance"], json!("request"));
    assert_eq!(t_info["turn_store"]["allowed_read"], json!(["team-a"]));
    assert_eq!(t_info["turn_store"]["allowed_write"], json!(["team-a"]));
    assert!(t_info["fs_seed"].is_null(), "team-a warm fork must not seed parent fs.read_set: {t_info}");
    assert_eq!(t_info["put_ok"], json!(true), "{t_info}");
    assert_eq!(t_info["cross_ok"], json!(false), "team-a child must not read personal: {t_info}");
    assert_eq!(team_a.node_get("by-alice--sub-1").unwrap().unwrap().owner, "agent:alice--sub-1");
    assert!(personal.node_get("by-alice--sub-1").unwrap().is_none());
    assert!(actor_get(&personal, "alice--sub-1").unwrap().is_none());
    assert_eq!(personal.head_seq().unwrap(), personal_head_before, "0 personal writes on team-a child");
    let owned_edges = team_a
        .edge_list_kind(Some("agent:alice--sub-1"), None, Some("owned_by"))
        .unwrap();
    assert_eq!(owned_edges.len(), 1, "missing owned_by edge: {owned_edges:?}");
    assert_eq!(owned_edges[0].dst, "human:alice");

    // 3. `ActorBridge` spawning a `proc://` child on a `team-a` turn must NOT mint personal's
    //    `IMP_STORE_AUTH_TOKEN` or pass personal's `IMP_STORE_SOCKET`/`IMP_STORE_TARGET`, and
    //    must stamp `owned_by -> human:alice` in `team-a` with 0 writes to `personal`.
    let dump_path = tmp.path().join("proc_dump.txt");
    let fake_imp = tmp.path().join("fake_imp.sh");
    write_exec_script(
        &fake_imp,
        &format!(
            "#!/bin/sh\n\
             {{\n\
               printf 'ARGV:'; for a in \"$@\"; do printf ' [%s]' \"$a\"; done; printf '\\n'\n\
               printf 'AUTH_SET=%s\\n' \"${{IMP_STORE_AUTH_TOKEN+yes}}\"\n\
               printf 'SOCK_SET=%s\\n' \"${{IMP_STORE_SOCKET+yes}}\"\n\
               printf 'TARGET_SET=%s\\n' \"${{IMP_STORE_TARGET+yes}}\"\n\
               printf 'ORIGIN=%s\\n' \"${{IMP_ORIGIN_STORE_ALIAS:-}}\"\n\
               printf 'PARENT=%s\\n' \"${{IMP_PARENT_AGENT_ID:-}}\"\n\
             }} > '{}.tmp'\n\
             mv '{}.tmp' '{}'\n",
            dump_path.display(),
            dump_path.display(),
            dump_path.display(),
        ),
    );
    let team_a_db = tmp.path().join("team-a.db");
    let proc_spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        imp_binary: fake_imp,
        state_dir: Some(tmp.path().join("proc-state")),
        default_process_args: vec![
            "--state".into(),
            "postgres://u:pri_secret@127.0.0.1:5432/personal".into(),
            "--states".into(),
            format!("team-a={}", team_a_db.display()),
        ],
        ..SpawnConfig::default()
    });
    let proc_sh = proc_spawn.handle();
    let mut proc_ab = ActorBridgeConfig::new(support::wrap_test_store(personal.clone()), proc_sh.clone()).with_store_host(support::test_swarm_store_host());
    proc_ab.store_secret = Some(vec![0x77u8; 32]);
    proc_ab.store_socket = Some(tmp.path().join("personal.sock"));
    let mut proc_ctx = t_ctx.clone();
    proc_ctx.install(&proc_spawn).unwrap();
    proc_ctx.install(&ActorBridge::new(proc_ab)).unwrap();
    let p_head_proc = personal.head_seq().unwrap();
    proc_sh
        .tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("proc://alice--proc-1".into()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&proc_ctx),
        )
        .await
        .expect("spawn team-a proc child");
    assert!(
        wait_for(Duration::from_secs(5), || {
            dump_path.is_file() && !proc_sh.is_running("alice--proc-1")
        })
        .await
    );
    let pd = fs::read_to_string(&dump_path).unwrap();
    assert!(pd.contains(&format!("[--state] [{}]", team_a_db.display())), "{pd}");
    assert!(!pd.contains("pri_secret") && !pd.contains("--states"), "{pd}");
    assert!(pd.lines().any(|l| l == "AUTH_SET="), "personal token leaked: {pd}");
    assert!(pd.lines().any(|l| l == "SOCK_SET="), "personal socket leaked: {pd}");
    assert!(pd.lines().any(|l| l == "TARGET_SET="), "personal target leaked: {pd}");
    assert!(pd.lines().any(|l| l == "ORIGIN=team-a"), "{pd}");
    assert!(
        pd.lines().any(|l| l == "PARENT=alice--lead"),
        "non-primary proc child must inherit team-a parent principal: {pd}"
    );
    assert_eq!(personal.head_seq().unwrap(), p_head_proc, "0 personal writes on team-a proc child");
    assert_eq!(
        team_a.edge_list_kind(Some("agent:alice--proc-1"), None, Some("owned_by")).unwrap()[0].dst,
        "human:alice"
    );
    proc_sh.shutdown_all().await;

    // 4. Direct `attach_inproc_child` on a non-"default" `mode = "ro"` primary preserves `ro`
    //    on `trusted["stores"]`, `StoreRouter`, `state_put`, and `store://` emit.
    let ro_st = m1_3d1_mem_store();
    let ro_head = ro_st.head_seq().unwrap();
    let mut ro_child = Context::default();
    m1_3d1_attach_stores(
        &mut ro_child,
        vec![("personal", ro_st.clone(), "lead", true, StoreMode::Ro, false)],
    );
    let ro_sp = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let ro_br = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(ro_st.clone()), ro_sp.handle()).with_store_host(support::test_swarm_store_host()));
    let ro_cancel = tokio_util::sync::CancellationToken::new();
    impromptu_swarm::SpawnExtension::attach_inproc_child(
        &ro_br,
        "lead",
        &impromptu_swarm::ChildSpec {
            target: "inproc://ro-reader".into(),
            principal: "ro-reader".into(),
            ..Default::default()
        },
        &impromptu_swarm::InprocOptions::default(),
        &mut ro_child,
        &ro_cancel,
    )
    .await
    .unwrap();
    assert_eq!(ro_child.trusted()["stores"]["personal"]["mode"], json!("ro"));
    assert_eq!(
        ro_child.extensions.get::<StoreRouter>().unwrap().mode_for("personal"),
        StoreMode::Ro
    );
    let sp_err = ro_child
        .apply_state_patch(BTreeMap::from([("k".into(), Some(json!(1)))]))
        .await
        .expect_err("ro child state_put must fail closed");
    assert!(sp_err.contains("read-only"), "unexpected state_put error: {sp_err}");
    assert!(
        ro_child
            .emit(impromptu_core::Event::new("ping", json!({})), Some(&["store://note"]))
            .await
            .is_err()
    );
    assert_eq!(ro_st.head_seq().unwrap(), ro_head);
    sh.shutdown_all().await;
}

#[tokio::test]
async fn m1_3d1_actor_bridge_wake_origin_gate_and_pm_index_suppression() {
    use impromptu_core::{Event, EventQueue};
    use impromptu_store::adapter::StoreAccessMode as StoreMode;
    use impromptu_store::watcher::{stamp_wake_origin, WakeOrigin, WakeProvenance};
    use impromptu_store::{CommitOp, Handle};
    use impromptu_swarm::ACTIVE_PM_TASKS_INDEX_TAG;

    let tmp = TempDir::new().unwrap();
    let personal = m1_3d1_mem_store();
    let team_a = m1_3d1_mem_store();
    let personal_uid = personal.sync_meta().unwrap().store_uid;
    let team_a_uid = team_a.sync_meta().unwrap().store_uid;
    let human = Caller::human("alice").unwrap();
    let lead = Caller::new("lead");

    actor_upsert(&personal, &lead, ActorUpsertReq { id: Some("lead".into()), ..Default::default() })
        .unwrap();
    // Seed an active PM-shepherded task on primary personal (with 2 subtask_of children).
    personal
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("t-pm-root".into()),
                    tags: vec!["task".into(), "status:in_progress".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "PERSONAL_PM_CANARY",
                        "status": "in_progress",
                        "owner": "agent:pm-t-pm-root",
                    }),
                },
                CommitOp::PutNode {
                    id: Some("t-pm-c1".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: "agent:lead".into(),
                    body: json!({"title": "c1", "status": "todo"}),
                },
                CommitOp::PutNode {
                    id: Some("t-pm-c2".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: "agent:lead".into(),
                    body: json!({"title": "c2", "status": "todo"}),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "t-pm-c1".into(),
                    dst: Handle::Node("t-pm-root".into()),
                    kind: Some("subtask_of".into()),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "t-pm-c2".into(),
                    dst: Handle::Node("t-pm-root".into()),
                    kind: Some("subtask_of".into()),
                },
            ],
        )
        .unwrap();

    let mut ctx = Context::default();
    m1_3d1_attach_stores(
        &mut ctx,
        vec![
            ("personal", personal.clone(), "lead", true, StoreMode::Rw, false),
            ("team-a", team_a.clone(), "agent:alice--lead", false, StoreMode::Rw, true),
        ],
    );
    let human_sink = EventQueue::default();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    ctx.install(&spawn).unwrap();
    let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(personal.clone()), sh.clone()).with_store_host(support::test_swarm_store_host());
    personal.seed_owner("human:alice").unwrap();
    ab_cfg.human_sink = Some(human_sink.clone());
    ctx.install(&ActorBridge::new(ab_cfg)).unwrap();

    let q = EventQueue::default();
    team_a.seed_owner("human:alice").unwrap();
    let stop = tokio_util::sync::CancellationToken::new();
    let wake_ev = team_a
        .emit_event(&human, "wake.deliver", "human:alice", Some(json!({"target": "human:alice", "text": "hi"})))
        .unwrap();
    let ctrl_ev = team_a
        .emit_event(
            &human,
            "agent.spawn",
            "supervisor:lead",
            Some(json!({"target": "inproc://evil-spawn", "keep_alive": false})),
        )
        .unwrap();
    let mk_wo = |alias: &str, uid: &str, primary: bool| WakeOrigin {
        store_alias: alias.into(),
        store_uid: uid.into(),
        seq: 1,
        recipient_principal: "agent:lead".into(),
        initiating_principal: "human:alice".into(),
        provenance: WakeProvenance::Directive,
        channel: None,
        thread_id: None,
        partition_key: None,
        origin_remote: !primary,
        origin_profile: if primary { "personal" } else { "shared" }.into(),
        urgent: false,
        primary,
    };

    // Rejected in multi-store mode: team-a, team-a claiming primary, mismatched UID,
    // malformed wake_origin (string, null, partial object), and unstamped.
    for sev in [&wake_ev, &ctrl_ev] {
        let payload = json!({ "event": sev });
        let rejected = vec![
            Event::new("store.event", payload.clone()),
            stamp_wake_origin(Event::new("store.event", payload.clone()), &mk_wo("team-a", &team_a_uid, false)),
            stamp_wake_origin(Event::new("store.event", payload.clone()), &mk_wo("team-a", &team_a_uid, true)),
            stamp_wake_origin(Event::new("store.event", payload.clone()), &mk_wo("personal", "deadbeef", true)),
            stamp_wake_origin(Event::new("store.event", payload.clone()), &mk_wo("personal", &personal_uid, false)),
            Event::new("store.event", payload.clone()).with_meta(json!({"wake_origin": "bogus"})),
            Event::new("store.event", payload.clone()).with_meta(json!({"wake_origin": null})),
            Event::new("store.event", payload.clone()).with_meta(json!({"wake_origin": {"store_alias": "personal"}})),
        ];
        for ev in rejected {
            ctx.dispatch_turn_event(ev, 0, &q, &stop).await.unwrap();
        }
    }
    assert!(human_sink.drain_where(|_| true).is_empty(), "non-primary/malformed wake leaked");
    assert!(actor_get(&personal, "evil-spawn").unwrap().is_none(), "non-primary control event spawned child");

    // Accepted: matching primary wake_origin (and also when host store_uid is "" for unpinned remote PG).
    let ok_wake = stamp_wake_origin(
        Event::new("store.event", json!({ "event": wake_ev })),
        &mk_wo("personal", &personal_uid, true),
    );
    ctx.dispatch_turn_event(ok_wake, 0, &q, &stop).await.unwrap();
    assert_eq!(human_sink.drain_where(|_| true).len(), 1);
    let ok_ctrl_ev = personal
        .emit_event(
            &human,
            "agent.spawn",
            "supervisor:lead",
            Some(json!({"target": "inproc://ok-spawn", "keep_alive": false})),
        )
        .unwrap();
    let ok_ctrl = stamp_wake_origin(
        Event::new("store.event", json!({ "event": ok_ctrl_ev })),
        &mk_wo("personal", &personal_uid, true),
    );
    ctx.dispatch_turn_event(ok_ctrl, 0, &q, &stop).await.unwrap();
    assert!(
        actor_get(&personal, "ok-spawn").unwrap().is_some(),
        "matching primary wake_origin control event should spawn on personal"
    );

    let mut unpinned_ctx = ctx.clone();
    let mut sv = unpinned_ctx.trusted()["stores"].clone();
    sv["personal"]["store_uid"] = json!("");
    sv["personal"]["remote"] = json!(true);
    unpinned_ctx.set_trusted("stores", sv);
    let ok_unpinned = stamp_wake_origin(
        Event::new("store.event", json!({ "event": wake_ev })),
        &mk_wo("personal", &personal_uid, true),
    );
    unpinned_ctx.dispatch_turn_event(ok_unpinned, 0, &q, &stop).await.unwrap();
    assert_eq!(human_sink.drain_where(|_| true).len(), 1, "unpinned empty host store_uid must accept primary wake");

    // PM index: suppressed on team-a turn (and malformed turn_store), injected on personal turn
    // (including remote=true loopback PG), and closing notice also suppressed on team-a turn.
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "origin_remote": true,
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
        }),
    );
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 1})), 1, &q, &stop).await.unwrap();
    assert!(
        ctx.turn_state().messages.iter().all(|m| !m.content.contains(ACTIVE_PM_TASKS_INDEX_TAG) && !m.content.contains("PERSONAL_PM_CANARY")),
        "PM index leaked into team-a turn: {:?}",
        ctx.turn_state().messages
    );

    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "personal",
            "origin_profile": "personal",
            "origin_remote": true,
            "allowed_read": ["personal", "team-a"],
            "allowed_write": ["personal"],
        }),
    );
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 2})), 2, &q, &stop).await.unwrap();
    assert!(
        ctx.turn_state().messages.iter().any(|m| m.content.contains(ACTIVE_PM_TASKS_INDEX_TAG) && m.content.contains("PERSONAL_PM_CANARY")),
        "PM index must still inject on personal turn: {:?}",
        ctx.turn_state().messages
    );

    // Close the PM task, run a team-a turn -> no "closed" PM index notice and cache preserved.
    personal
        .node_put(
            &lead,
            impromptu_store::NodePutReq {
                id: Some("t-pm-root".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({"title": "PERSONAL_PM_CANARY", "status": "done", "owner": "agent:pm-t-pm-root"}),
                expected_version: None,
            },
        )
        .unwrap();
    let msg_count = ctx.turn_state().messages.len();
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
        }),
    );
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 3})), 3, &q, &stop).await.unwrap();
    assert_eq!(ctx.turn_state().messages.len(), msg_count, "PM close notice leaked into team-a turn");
    // Malformed turn_store and primary-with-shared-profile also suppress PM index.
    ctx.set_trusted("turn_store", json!("bad"));
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 4})), 4, &q, &stop).await.unwrap();
    assert_eq!(ctx.turn_state().messages.len(), msg_count);
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "personal",
            "origin_profile": "shared",
            "allowed_read": ["personal"],
            "allowed_write": ["personal"],
        }),
    );
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 5})), 5, &q, &stop).await.unwrap();
    assert_eq!(ctx.turn_state().messages.len(), msg_count);
    // Next personal turn receives the preserved closing notice.
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "personal",
            "origin_profile": "personal",
            "allowed_read": ["personal"],
            "allowed_write": ["personal"],
        }),
    );
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 6})), 6, &q, &stop).await.unwrap();
    assert!(
        ctx.turn_state().messages.last().is_some_and(|m| m.content.contains("have closed.")),
        "preserved PM close notice should arrive on next personal turn: {:?}",
        ctx.turn_state().messages
    );
    sh.shutdown_all().await;

    // Single-store compatibility: unstamped store.event still works, malformed still rejected.
    let solo = m1_3d1_mem_store();
    let solo_sink = EventQueue::default();
    let mut solo_ctx = Context::default();
    let solo_spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let solo_sh = solo_spawn.handle();
    solo_ctx.install(&solo_spawn).unwrap();
    let mut solo_cfg = ActorBridgeConfig::new(support::wrap_test_store(solo), solo_sh.clone()).with_store_host(support::test_swarm_store_host());
    solo_cfg.human_sink = Some(solo_sink.clone());
    solo_ctx.install(&ActorBridge::new(solo_cfg)).unwrap();
    solo_ctx
        .dispatch_turn_event(
            Event::new("store.event", json!({"event": wake_ev})).with_meta(json!({"wake_origin": 123})),
            0,
            &q,
            &stop,
        )
        .await
        .unwrap();
    assert!(solo_sink.drain_where(|_| true).is_empty(), "malformed wake_origin must fail in single-store");
    solo_ctx
        .dispatch_turn_event(Event::new("store.event", json!({"event": wake_ev})), 0, &q, &stop)
        .await
        .unwrap();
    assert_eq!(solo_sink.drain_where(|_| true).len(), 1, "unstamped single-store event stays compatible");
    solo_sh.shutdown_all().await;
}

#[tokio::test]
async fn m1_3d1_ro_primary_and_escalation_scoped_to_origin_alias() {
    use impromptu_core::{Event, EventQueue};
    use impromptu_store::adapter::StoreAccessMode as StoreMode;
    use impromptu_swarm::{actor_patch_meta, attach_error_escalation, AgentSpawnArgs};

    let tmp = TempDir::new().unwrap();
    let q = EventQueue::default();
    let stop = tokio_util::sync::CancellationToken::new();

    // 1. mode = "ro" primary: attach_error_escalation returns None and ActorBridge writes 0 events.
    let ro_pri = m1_3d1_mem_store();
    ro_pri.seed_owner("human:alice").unwrap();
    actor_upsert(
        &ro_pri,
        &Caller::new("lead"),
        ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
    )
    .unwrap();
    actor_upsert(
        &ro_pri,
        &Caller::new("worker1"),
        ActorUpsertReq { id: Some("worker1".into()), ..Default::default() },
    )
    .unwrap();
    actor_patch_meta(
        &ro_pri,
        &Caller::new("worker1"),
        "worker1",
        [("last_turn_error".into(), Some(json!({"error": "prior-err"})))],
        None,
    )
    .unwrap();
    let ctrl_ev = ro_pri
        .emit_event(
            &Caller::human("alice").unwrap(),
            "agent.spawn",
            "supervisor:worker1",
            Some(json!({"target": "inproc://ro-child", "keep_alive": false})),
        )
        .unwrap();
    let ro_head = ro_pri.head_seq().unwrap();

    let mut ro_ctx = Context::default();
    m1_3d1_attach_stores(
        &mut ro_ctx,
        vec![("personal", ro_pri.clone(), "worker1", true, StoreMode::Ro, false)],
    );
    let relay = attach_error_escalation(
        &mut ro_ctx,
        Some(&support::wrap_test_store(ro_pri.clone())),
        Some("worker1"),
        Some("worker"),
        Some("lead"),
    );
    assert!(relay.is_none(), "attach_error_escalation must return None on mode=ro primary");

    let ro_spawn = Spawn::new(SpawnConfig {
        self_principal: "worker1".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let ro_sh = ro_spawn.handle();
    ro_ctx.install(&ro_spawn).unwrap();
    let ro_bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(ro_pri.clone()), ro_sh.clone()).with_store_host(support::test_swarm_store_host()));
    ro_ctx.install(&ro_bridge).unwrap();

    ro_ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 1})), 1, &q, &stop).await.unwrap();
    ro_ctx
        .dispatch_turn_event(
            Event::new("turn.error", json!({"turn": 1, "status": "error", "error": "boom"})),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    ro_ctx
        .dispatch_turn_event(
            Event::new("turn.done", json!({"turn": 2, "status": "completed"})),
            2,
            &q,
            &stop,
        )
        .await
        .unwrap();
    assert!(
        ro_sh
            .tool_spawn_with_ctx(
                AgentSpawnArgs {
                    target: Some("inproc://ro-child".into()),
                    keep_alive: Some(false),
                    ..Default::default()
                },
                Some(&ro_ctx),
            )
            .await
            .is_err(),
        "spawn on ro primary must fail closed"
    );
    assert!(
        ro_bridge
            .deliver_human_event_from(Some(&ro_ctx), "alice", Event::new("ping", json!({})))
            .is_err(),
        "deliver_human_event on ro primary must fail closed"
    );
    assert!(!ro_bridge.handle_control_event(&ctrl_ev).await.unwrap());
    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig::default());
    let _ = ro_bridge
        .run_watchdog_sweep_once(&mut wd, impromptu_store::epoch_now_ms())
        .await
        .unwrap();
    assert_eq!(ro_pri.head_seq().unwrap(), ro_head, "ro primary must receive 0 writes");
    assert_eq!(
        actor_get(&ro_pri, "worker1").unwrap().unwrap().meta["last_turn_error"]["error"],
        json!("prior-err")
    );
    ro_sh.shutdown_all().await;

    // 2. Multi-store escalation: team-a (rw) turn routes error/clear strictly to team-a;
    //    team-b (ro) turn and malformed turn_store skip; personal's last_turn_error stays intact.
    let personal = m1_3d1_mem_store();
    let team_a = m1_3d1_mem_store();
    let team_b = m1_3d1_mem_store();
    actor_upsert(&personal, &Caller::new("worker1"), ActorUpsertReq { id: Some("worker1".into()), ..Default::default() }).unwrap();
    actor_upsert(&personal, &Caller::new("lead"), ActorUpsertReq { id: Some("lead".into()), ..Default::default() }).unwrap();
    actor_patch_meta(
        &personal,
        &Caller::new("worker1"),
        "worker1",
        [("last_turn_error".into(), Some(json!({"error": "personal-keep"})))],
        None,
    )
    .unwrap();
    actor_upsert(&team_a, &Caller::new("agent:alice--w1"), ActorUpsertReq { id: Some("agent:alice--w1".into()), ..Default::default() }).unwrap();
    actor_upsert(&team_b, &Caller::new("agent:alice--w1"), ActorUpsertReq { id: Some("agent:alice--w1".into()), ..Default::default() }).unwrap();

    let mut ctx = Context::default();
    m1_3d1_attach_stores(
        &mut ctx,
        vec![
            ("personal", personal.clone(), "worker1", true, StoreMode::Rw, false),
            ("team-a", team_a.clone(), "agent:alice--w1", false, StoreMode::Rw, true),
            ("team-b", team_b.clone(), "agent:alice--w1", false, StoreMode::Ro, true),
        ],
    );
    let relay = attach_error_escalation(
        &mut ctx,
        Some(&support::wrap_test_store(personal.clone())),
        Some("worker1"),
        Some("worker"),
        Some("role:lead"),
    );
    assert!(relay.is_some());

    let p_head = personal.head_seq().unwrap();
    let b_head = team_b.head_seq().unwrap();

    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
        }),
    );
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 1})), 1, &q, &stop).await.unwrap();
    ctx.dispatch_turn_event(
        Event::new("turn.error", json!({"turn": 1, "status": "error", "error": "TEAM_A_SECRET_ERR"})),
        1,
        &q,
        &stop,
    )
    .await
    .unwrap();
    assert_eq!(
        actor_get(&team_a, "alice--w1").unwrap().unwrap().meta["last_turn_error"]["error"],
        json!("TEAM_A_SECRET_ERR")
    );
    assert!(
        team_a
            .events_since(0, Some(100))
            .unwrap()
            .iter()
            .any(|e| e.kind == "worker.error" && e.payload["error"] == "TEAM_A_SECRET_ERR")
    );
    ctx.dispatch_turn_event(
        Event::new("turn.done", json!({"turn": 2, "status": "completed"})),
        2,
        &q,
        &stop,
    )
    .await
    .unwrap();
    assert!(actor_get(&team_a, "alice--w1").unwrap().unwrap().meta.get("last_turn_error").is_none());

    // team-b (ro) and malformed turn_store: 0 writes anywhere.
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-b",
            "origin_profile": "shared",
            "allowed_read": ["team-b"],
            "allowed_write": [],
        }),
    );
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 3})), 3, &q, &stop).await.unwrap();
    ctx.dispatch_turn_event(
        Event::new("turn.error", json!({"turn": 3, "status": "error", "error": "TEAM_B_ERR"})),
        3,
        &q,
        &stop,
    )
    .await
    .unwrap();
    ctx.set_trusted("turn_store", json!("malformed"));
    ctx.dispatch_turn_event(
        Event::new("turn.error", json!({"turn": 4, "status": "error", "error": "BAD_ERR"})),
        4,
        &q,
        &stop,
    )
    .await
    .unwrap();

    assert_eq!(team_b.head_seq().unwrap(), b_head, "ro team-b must receive 0 escalation writes");
    assert_eq!(personal.head_seq().unwrap(), p_head, "personal must receive 0 writes from shared turns");
    assert_eq!(
        actor_get(&personal, "worker1").unwrap().unwrap().meta["last_turn_error"]["error"],
        json!("personal-keep")
    );

    // Fatal exit after a team-a error turn (even across a subsequent non-halt preemption) routes
    // to team-a (never personal).
    let relay = relay.unwrap();
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
        }),
    );
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 5})), 5, &q, &stop).await.unwrap();
    ctx.dispatch_turn_event(
        Event::new("turn.done", json!({"turn": 5, "status": "error", "error": "TEAM_A_FATAL"})),
        5,
        &q,
        &stop,
    )
    .await
    .unwrap();
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 6})), 6, &q, &stop).await.unwrap();
    ctx.dispatch_turn_event(
        Event::new("turn.done", json!({"turn": 6, "status": "preempted", "reason": "interrupt", "force_stop": false})),
        6,
        &q,
        &stop,
    )
    .await
    .unwrap();
    relay.notify_fatal_exit("TEAM_A_FATAL");
    assert_eq!(personal.head_seq().unwrap(), p_head, "fatal_exit from team-a must not hit personal");
    assert!(
        team_a
            .events_since(0, Some(100))
            .unwrap()
            .iter()
            .any(|e| e.kind == "worker.error" && e.payload["status"] == "fatal_exit" && e.payload["error"] == "TEAM_A_FATAL")
    );

    // An unrelated host error must not be routed to team-a just because the last turn error was
    // on team-a, and a team-a pre-start denial (status=denied, no error field) must not hijack a
    // prior personal error into team-a.
    let team_a_before_host = team_a.head_seq().unwrap();
    relay.notify_fatal_exit("UNRELATED_HOST_ERR");
    assert_eq!(
        team_a.head_seq().unwrap(),
        team_a_before_host,
        "unrelated host error must not leak to team-a"
    );
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "personal",
            "origin_profile": "personal",
            "allowed_read": ["personal", "team-a"],
            "allowed_write": ["personal"],
        }),
    );
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 7})), 7, &q, &stop).await.unwrap();
    ctx.dispatch_turn_event(
        Event::new("turn.done", json!({"turn": 7, "status": "error", "error": "PERSONAL_FATAL"})),
        7,
        &q,
        &stop,
    )
    .await
    .unwrap();
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
        }),
    );
    ctx.dispatch_turn_event(
        Event::new("turn.done", json!({"turn": 8, "status": "denied", "plugin": "gate", "reason": "nope"})),
        8,
        &q,
        &stop,
    )
    .await
    .unwrap();
    let team_a_before_personal_fatal = team_a.head_seq().unwrap();
    relay.notify_fatal_exit("PERSONAL_FATAL");
    assert_eq!(
        team_a.head_seq().unwrap(),
        team_a_before_personal_fatal,
        "team-a pre-start denial must not hijack prior personal fatal_exit"
    );
    assert!(
        personal
            .events_since(p_head, Some(100))
            .unwrap()
            .iter()
            .any(|e| e.kind == "worker.error" && e.payload["status"] == "fatal_exit" && e.payload["error"] == "PERSONAL_FATAL")
    );
}

#[tokio::test]
async fn m1_3d1_exited_non_primary_child_binding_clears_while_reload_and_respawn_stay_pinned() {
    use impromptu_core::EventQueue;
    use impromptu_store::adapter::StoreAccessMode as StoreMode;
    use impromptu_swarm::{AgentSpawnArgs, AgentStopArgs, ChildSpec, EVENT_AGENT_EXIT};

    let tmp = TempDir::new().unwrap();
    let personal = m1_3d1_mem_store();
    let team_a = m1_3d1_mem_store();
    let team_b = m1_3d1_mem_store();
    let personal_db = tmp.path().join("personal.db");
    let team_a_db = tmp.path().join("team-a.db");
    let team_b_db = tmp.path().join("team-b.db");

    actor_upsert(
        &personal,
        &Caller::new("lead"),
        ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
    )
    .unwrap();
    actor_upsert(
        &personal,
        &Caller::new("paused-p"),
        ActorUpsertReq { id: Some("paused-p".into()), ..Default::default() },
    )
    .unwrap();
    mark_actor_offline(&personal, "paused-p");
    // `team-a` shares unowned principal `lead` (matching omitted `[stores.team-a].principal`).
    actor_upsert(
        &team_a,
        &Caller::new("lead"),
        ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
    )
    .unwrap();
    actor_upsert(
        &team_b,
        &Caller::new("agent:alice--lead"),
        ActorUpsertReq { id: Some("agent:alice--lead".into()), ..Default::default() },
    )
    .unwrap();

    let runs_dir = tmp.path().join("runs");
    fs::create_dir_all(&runs_dir).unwrap();
    let fake_imp = tmp.path().join("fake_imp.sh");
    let fake_imp_bak = tmp.path().join("fake_imp.sh.bak");
    write_exec_script(
        &fake_imp,
        &format!(
            "#!/bin/sh\n\
             p=\"\"\n\
             prev=\"\"\n\
             for a in \"$@\"; do\n\
               if [ \"$prev\" = \"--principal\" ]; then p=\"$a\"; fi\n\
               prev=\"$a\"\n\
             done\n\
             dir='{}'\n\
             n=1\n\
             while [ -f \"$dir/$p.$n\" ]; do n=$((n + 1)); done\n\
             {{\n\
               printf 'PID=%s\\n' \"$$\"\n\
               printf 'ARGV:'; for a in \"$@\"; do printf ' [%s]' \"$a\"; done; printf '\\n'\n\
               printf 'AUTH_SET=%s\\n' \"${{IMP_STORE_AUTH_TOKEN+yes}}\"\n\
               printf 'SOCK_SET=%s\\n' \"${{IMP_STORE_SOCKET+yes}}\"\n\
               printf 'TARGET_SET=%s\\n' \"${{IMP_STORE_TARGET+yes}}\"\n\
               printf 'ORIGIN=%s\\n' \"${{IMP_ORIGIN_STORE_ALIAS:-}}\"\n\
               printf 'PARENT=%s\\n' \"${{IMP_PARENT_AGENT_ID:-}}\"\n\
             }} > \"$dir/$p.$n.tmp\"\n\
             mv \"$dir/$p.$n.tmp\" \"$dir/$p.$n\"\n\
             if [ -f \"$dir/$p.crash_always\" ]; then exit 1; fi\n\
             if [ -f \"$dir/$p.crash_once\" ]; then rm -f \"$dir/$p.crash_once\"; exit 1; fi\n\
             if [ -f \"$dir/$p.sleep\" ]; then\n\
               trap 'exit 0' TERM INT\n\
               while :; do sleep 0.05; done\n\
             fi\n\
             exit 0\n",
            runs_dir.display(),
        ),
    );

    let exit_sink = EventQueue::default();
    let seen_exits: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let drain_has = |principal: &str, will_respawn: bool| -> bool {
        let mut g = seen_exits.lock().unwrap();
        for ev in exit_sink.drain_where(|e| e.kind == EVENT_AGENT_EXIT) {
            g.push(ev.payload);
        }
        g.iter().any(|p| {
            p["principal"] == principal && p["will_respawn"] == json!(will_respawn)
        })
    };

    let mut base_ctx = Context::default();
    m1_3d1_attach_stores(
        &mut base_ctx,
        vec![
            ("personal", personal.clone(), "lead", true, StoreMode::Rw, false),
            ("team-a", team_a.clone(), "lead", false, StoreMode::Rw, true),
            ("team-b", team_b.clone(), "agent:alice--lead", false, StoreMode::Rw, true),
        ],
    );
    let limits = SpawnLimits {
        max_children: 8,
        initial_backoff_ms: 700,
        max_backoff_ms: 700,
        max_rapid_crashes: 2,
        ..SpawnLimits::default()
    };
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        imp_binary: fake_imp.clone(),
        state_dir: Some(tmp.path().join("state")),
        parent_sink: Some(exit_sink.clone()),
        default_process_args: vec![
            "--state".into(),
            personal_db.to_string_lossy().into_owned(),
            "--states".into(),
            format!("team-a={}", team_a_db.display()),
            "--states".into(),
            format!("team-b={}", team_b_db.display()),
        ],
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    base_ctx.install(&limits).unwrap();
    base_ctx.install(&spawn).unwrap();
    let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(personal.clone()), sh.clone()).with_store_host(support::test_swarm_store_host());
    ab_cfg.store_secret = Some(vec![0x55u8; 32]);
    ab_cfg.store_socket = Some(tmp.path().join("personal.sock"));
    base_ctx.install(&ActorBridge::new(ab_cfg)).unwrap();

    let mut team_a_ctx = base_ctx.clone();
    team_a_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
        }),
    );
    let mut team_b_ctx = base_ctx.clone();
    team_b_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-b",
            "origin_profile": "shared",
            "allowed_read": ["team-b"],
            "allowed_write": ["team-b"],
        }),
    );

    // 1. Cleanly exited (delete=false) and stopped (delete=false) non-primary children clear
    //    their pinned binding so subsequent `caller_ctx = None` spawns stay strictly on personal.
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://worker1".into()),
            prompt: Some("go".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || drain_has("worker1", false)).await);
    let worker1_saved_after_exit = sh.saved_spec("worker1");

    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://worker-stop".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    sh.tool_stop(AgentStopArgs {
        principal: "worker-stop".into(),
        delete: Some(false),
        reason: Some("done".into()),
    })
    .await
    .unwrap();

    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("proc://worker-proc".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || drain_has("worker-proc", false)).await);

    let team_a_head = team_a.head_seq().unwrap();
    for (target, name) in [
        ("inproc://worker1", "worker1"),
        ("inproc://worker-stop", "worker-stop"),
        ("proc://worker-proc", "worker-proc"),
    ] {
        sh.tool_spawn(AgentSpawnArgs {
            target: Some(target.into()),
            system_prompt: Some("PERSONAL_SECRET_SYS".into()),
            prompt: Some("PERSONAL_SECRET_PROMPT".into()),
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .unwrap_or_else(|e| panic!("fresh personal spawn of {name} failed: {e}"));
        assert!(
            actor_get(&personal, name).unwrap().is_some(),
            "fresh personal spawn of {name} must write to personal, not team-a"
        );
        let settled = wait_for(Duration::from_secs(5), || {
            !sh.is_running(name)
                && actor_get(&personal, name).ok().flatten().is_some_and(|a| a.offline)
        })
        .await;
        if !settled {
            let running = sh.is_running(name);
            let actor_state = actor_get(&personal, name)
                .ok()
                .flatten()
                .map(|a| (a.offline, a.tags));
            panic!(
                "{name} should spawn and exit on personal (is_running={running}, actor={actor_state:?})"
            );
        }
    }
    assert_eq!(team_a.head_seq().unwrap(), team_a_head, "0 writes to team-a on fresh personal reuse");
    assert!(worker1_saved_after_exit.is_none(), "exited team-a saved_spec must be cleared");
    assert!(
        !team_a.node_get("agent:worker1").unwrap().unwrap().body.to_string().contains("PERSONAL_SECRET"),
        "personal prompt leaked to team-a"
    );
    let wp2 = fs::read_to_string(runs_dir.join("worker-proc.2")).unwrap();
    assert!(wp2.contains(&format!("[--state] [{}]", personal_db.display())), "{wp2}");
    assert!(wp2.lines().any(|l| l == "ORIGIN="), "{wp2}");

    // 2. Non-primary spawn colliding with an existing non-deleted (offline) primary actor fails closed.
    for existing in ["paused-p", "worker-stop"] {
        let err = sh
            .tool_spawn_with_ctx(
                AgentSpawnArgs {
                    target: Some(format!("inproc://{existing}")),
                    keep_alive: Some(false),
                    ..Default::default()
                },
                Some(&team_a_ctx),
            )
            .await
            .expect_err("non-primary spawn colliding with primary actor must fail");
        assert!(err.contains("primary"), "unexpected collision error: {err}");
    }
    assert_eq!(team_a.head_seq().unwrap(), team_a_head);
    assert!(actor_get(&team_a, "paused-p").unwrap().is_none());

    // 3. Reloading live non-primary proc and inproc children stays pinned to their origin Store
    //    and preserves non-primary IMP_PARENT_AGENT_ID with 0 writes to personal.
    let personal_head = personal.head_seq().unwrap();
    fs::write(runs_dir.join("alice--live.sleep"), b"1").unwrap();
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("proc://alice--live".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&team_b_ctx),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || runs_dir.join("alice--live.1").is_file()).await);
    let rel = sh
        .reload(AgentReloadArgs {
            principals: Some(vec!["alice--live".into()]),
            drain_timeout_secs: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(rel.ok && rel.reloaded == 1, "{rel:?}");
    assert!(wait_for(Duration::from_secs(5), || runs_dir.join("alice--live.2").is_file()).await);
    let r2 = fs::read_to_string(runs_dir.join("alice--live.2")).unwrap();
    assert!(r2.contains(&format!("[--state] [{}]", team_b_db.display())), "{r2}");
    for expected in ["ORIGIN=team-b", "PARENT=alice--lead", "AUTH_SET=", "SOCK_SET=", "TARGET_SET="] {
        assert!(r2.lines().any(|l| l == expected), "missing {expected} in:\n{r2}");
    }
    sh.tool_stop(AgentStopArgs {
        principal: "alice--live".into(),
        delete: Some(false),
        reason: Some("done".into()),
    })
    .await
    .unwrap();

    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://w-inproc-live".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    let rel_ip = sh
        .reload(AgentReloadArgs {
            principals: Some(vec!["w-inproc-live".into()]),
            drain_timeout_secs: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(rel_ip.ok && rel_ip.reloaded == 1, "{rel_ip:?}");
    sh.tool_stop(AgentStopArgs {
        principal: "w-inproc-live".into(),
        delete: Some(false),
        reason: Some("done".into()),
    })
    .await
    .unwrap();
    assert_eq!(personal.head_seq().unwrap(), personal_head, "0 personal writes on non-primary reloads");

    // 4. Auto-respawn stays pinned to team-a and rejects a fresh caller_ctx=None personal spawn
    //    while respawn is pending (even with reset_circuit=true bypassing SpawnLimits backoff).
    fs::write(runs_dir.join("w-respawn.crash_once"), b"1").unwrap();
    fs::write(runs_dir.join("w-respawn.sleep"), b"1").unwrap();
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("proc://w-respawn".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || drain_has("w-respawn", true)).await);
    let hijack = sh
        .spawn(ChildSpec {
            target: "inproc://w-respawn".into(),
            principal: "w-respawn".into(),
            system_prompt: Some("PERSONAL_HIJACK_SECRET".into()),
            keep_alive: Some(false),
            reset_circuit: true,
            ..Default::default()
        })
        .await;
    assert!(hijack.is_err(), "fresh personal spawn must fail closed during pending team-a respawn");
    assert!(wait_for(Duration::from_secs(5), || runs_dir.join("w-respawn.2").is_file()).await);
    let rs2 = fs::read_to_string(runs_dir.join("w-respawn.2")).unwrap();
    assert!(rs2.contains(&format!("[--state] [{}]", team_a_db.display())), "{rs2}");
    assert!(rs2.lines().any(|l| l == "ORIGIN=team-a"), "{rs2}");
    assert!(rs2.lines().any(|l| l == "AUTH_SET="), "{rs2}");
    assert_eq!(personal.head_seq().unwrap(), personal_head, "0 personal writes on team-a respawn");
    assert!(
        !team_a.node_get("agent:w-respawn").unwrap().unwrap().body.to_string().contains("PERSONAL_HIJACK_SECRET")
    );
    sh.tool_stop(AgentStopArgs {
        principal: "w-respawn".into(),
        delete: Some(false),
        reason: Some("done".into()),
    })
    .await
    .unwrap();

    // 5. Circuit-open (!will_respawn) and failed reload both release the pinned binding.
    fs::write(runs_dir.join("w-circuit.crash_always"), b"1").unwrap();
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("proc://w-circuit".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || drain_has("w-circuit", false)).await);
    let team_a_after_circuit = team_a.head_seq().unwrap();
    sh.spawn(ChildSpec {
        target: "inproc://w-circuit".into(),
        principal: "w-circuit".into(),
        prompt: Some("go".into()),
        keep_alive: Some(false),
        reset_circuit: true,
        ..Default::default()
    })
    .await
    .expect("fresh personal spawn after circuit-open");
    assert!(
        wait_for(Duration::from_secs(5), || {
            !sh.is_running("w-circuit")
                && actor_get(&personal, "w-circuit").ok().flatten().is_some_and(|a| a.offline)
        })
        .await
    );
    assert_eq!(team_a.head_seq().unwrap(), team_a_after_circuit);

    fs::write(runs_dir.join("w-fail-rel.sleep"), b"1").unwrap();
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("proc://w-fail-rel".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || runs_dir.join("w-fail-rel.1").is_file()).await);
    fs::rename(&fake_imp, &fake_imp_bak).unwrap();
    let failed_rel = sh
        .reload(AgentReloadArgs {
            principals: Some(vec!["w-fail-rel".into()]),
            drain_timeout_secs: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    fs::rename(&fake_imp_bak, &fake_imp).unwrap();
    assert_eq!(failed_rel.failed, 1, "{failed_rel:?}");
    let team_a_after_fail = team_a.head_seq().unwrap();
    sh.tool_spawn(AgentSpawnArgs {
        target: Some("inproc://w-fail-rel".into()),
        prompt: Some("go".into()),
        keep_alive: Some(false),
        ..Default::default()
    })
    .await
    .expect("fresh personal spawn after failed reload");
    assert!(
        wait_for(Duration::from_secs(5), || {
            !sh.is_running("w-fail-rel")
                && actor_get(&personal, "w-fail-rel").ok().flatten().is_some_and(|a| a.offline)
        })
        .await
    );
    assert_eq!(team_a.head_seq().unwrap(), team_a_after_fail);

    sh.shutdown_all().await;
}

#[tokio::test]
async fn m1_3i_non_primary_state_dir_checkpoint_isolation_and_restart_continuity() {
    use impromptu_core::EventQueue;
    use impromptu_store::adapter::StoreAccessMode as StoreMode;
    use impromptu_swarm::{
        AgentSpawnArgs, AgentStopArgs, ChildSpec, SpawnExtension, EVENT_AGENT_EXIT,
        STOP_REASON_SUPERVISOR_CONTROL,
    };

    let tmp = TempDir::new().unwrap();
    let personal = m1_3d1_mem_store();
    let team_a = m1_3d1_mem_store();
    let team_b = m1_3d1_mem_store();
    let team_a_uid = team_a.sync_meta().unwrap().store_uid;
    let team_b_uid = team_b.sync_meta().unwrap().store_uid;
    let personal_db = tmp.path().join("personal.db");
    let team_a_db = tmp.path().join("team-a.db");
    let team_b_db = tmp.path().join("team-b.db");
    let state = tmp.path().join("state");
    let runs = tmp.path().join("runs");
    fs::create_dir_all(&runs).unwrap();
    let cfg_path = tmp.path().join("config.toml");
    fs::write(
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

    for st in [&personal, &team_a, &team_b] {
        actor_upsert(st, &Caller::new("lead"), ActorUpsertReq { id: Some("lead".into()), ..Default::default() })
            .unwrap();
    }

    let fake_imp = tmp.path().join("fake_imp.sh");
    write_exec_script(
        &fake_imp,
        &format!(
            "#!/bin/sh\n\
             p=\"\"; prev=\"\"\n\
             for a in \"$@\"; do\n\
               if [ \"$prev\" = \"--principal\" ]; then p=\"$a\"; fi\n\
               prev=\"$a\"\n\
             done\n\
             dir='{0}'\n\
             n=1\n\
             while [ -f \"$dir/$p.$n\" ]; do n=$((n + 1)); done\n\
             saw=no\n\
             if [ -f \"$XDG_STATE_HOME/canary.txt\" ]; then\n\
               saw=\"$(cat \"$XDG_STATE_HOME/canary.txt\")\"\n\
             fi\n\
             mkdir -p \"$XDG_STATE_HOME\"\n\
             printf '%s' \"${{IMP_ORIGIN_STORE_ALIAS:-personal}}:$n\" > \"$XDG_STATE_HOME/canary.txt\"\n\
             printf 'ERR:%s:%s\\n' \"${{IMP_ORIGIN_STORE_ALIAS:-personal}}\" \"$n\" >&2\n\
             if [ -f \"$dir/$p.sleep\" ]; then\n\
               trap 'if [ -f \"$dir/$p.ckpt_on_term\" ]; then mkdir -p \"$XDG_STATE_HOME/impromptu\"; printf \"TERM-CKPT\" > \"$XDG_STATE_HOME/impromptu/pause_checkpoint.json\"; fi; exit 0' TERM INT\n\
             fi\n\
             {{\n\
               printf 'XDG=%s\\n' \"$XDG_STATE_HOME\"\n\
               printf 'SAW=%s\\n' \"$saw\"\n\
               printf 'ORIGIN=%s\\n' \"${{IMP_ORIGIN_STORE_ALIAS:-}}\"\n\
               printf 'ORIGIN_UID=%s\\n' \"${{IMP_ORIGIN_STORE_UID:-}}\"\n\
             }} > \"$dir/$p.$n.tmp\"\n\
             mv \"$dir/$p.$n.tmp\" \"$dir/$p.$n\"\n\
             if [ -f \"$dir/$p.crash_once\" ]; then rm -f \"$dir/$p.crash_once\"; exit 1; fi\n\
             if [ -f \"$dir/$p.sleep\" ]; then\n\
               while :; do sleep 0.05; done\n\
             fi\n\
             exit 0\n",
            runs.display(),
        ),
    );

    let plant_canaries = |csd: &Path, label: &str| {
        fs::create_dir_all(csd.join("impromptu")).unwrap();
        fs::write(csd.join("canary.txt"), format!("CANARY-{label}")).unwrap();
        fs::write(csd.join("agent.stderr.log"), format!("LOG-{label}")).unwrap();
        fs::write(csd.join("child.config.toml"), format!("CFG-{label}")).unwrap();
        fs::write(csd.join("impromptu/pause_checkpoint.json"), format!("CKPT-{label}")).unwrap();
    };
    let assert_canaries = |csd: &Path, label: &str| {
        assert_eq!(fs::read_to_string(csd.join("canary.txt")).unwrap(), format!("CANARY-{label}"));
        assert_eq!(fs::read_to_string(csd.join("agent.stderr.log")).unwrap(), format!("LOG-{label}"));
        assert_eq!(fs::read_to_string(csd.join("child.config.toml")).unwrap(), format!("CFG-{label}"));
        assert_eq!(
            fs::read_to_string(csd.join("impromptu/pause_checkpoint.json")).unwrap(),
            format!("CKPT-{label}")
        );
    };

    let exit_sink = EventQueue::default();
    let seen_exits: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let drain_has = |principal: &str, will_respawn: bool| -> bool {
        let mut g = seen_exits.lock().unwrap();
        for ev in exit_sink.drain_where(|e| e.kind == EVENT_AGENT_EXIT) {
            g.push(ev.payload);
        }
        g.iter().any(|p| p["principal"] == principal && p["will_respawn"] == json!(will_respawn))
    };

    let mut base_ctx = Context::default();
    m1_3d1_attach_stores(
        &mut base_ctx,
        vec![
            ("personal", personal.clone(), "lead", true, StoreMode::Rw, false),
            ("team-a", team_a.clone(), "lead", false, StoreMode::Rw, true),
            ("team-b", team_b.clone(), "lead", false, StoreMode::Rw, true),
        ],
    );
    // Clear team-b's host-map store_uid so only turn_store.origin_uid (and IMP_ORIGIN_STORE_UID on
    // caller_ctx = None reload/respawn) carries its pinned UID.
    let mut stores_val = base_ctx.trusted()["stores"].clone();
    stores_val["team-b"]["store_uid"] = json!("");
    base_ctx.set_trusted("stores", stores_val);

    let limits = SpawnLimits {
        max_children: 8,
        initial_backoff_ms: 600,
        max_backoff_ms: 600,
        max_rapid_crashes: 3,
        ..SpawnLimits::default()
    };
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        config_path: Some(cfg_path),
        imp_binary: fake_imp,
        state_dir: Some(state.clone()),
        parent_sink: Some(exit_sink.clone()),
        default_process_args: vec![
            "--state".into(),
            personal_db.to_string_lossy().into_owned(),
            "--states".into(),
            format!("team-a={}", team_a_db.display()),
            "--states".into(),
            format!("team-b={}", team_b_db.display()),
        ],
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    base_ctx.install(&limits).unwrap();
    base_ctx.install(&spawn).unwrap();
    base_ctx.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(personal.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()))).unwrap();

    let mut team_a_ctx = base_ctx.clone();
    team_a_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_uid": team_a_uid,
            "origin_profile": "shared",
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
        }),
    );
    let mut team_b_ctx = base_ctx.clone();
    team_b_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-b",
            "origin_uid": team_b_uid,
            "origin_profile": "shared",
            "allowed_read": ["team-b"],
            "allowed_write": ["team-b"],
        }),
    );

    // 1. personal -> team-a -> personal same-name reuse with SIGTERM checkpoint isolation.
    let p_w1 = state.join("worker1");
    let ta_w1 = state.join(format!("store/team-a/u-{team_a_uid}/worker1"));
    fs::write(runs.join("worker1.sleep"), b"1").unwrap();
    sh.tool_spawn(AgentSpawnArgs {
        target: Some("proc://worker1".into()),
        keep_alive: Some(false),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || runs.join("worker1.1").is_file()).await);
    let r1 = fs::read_to_string(runs.join("worker1.1")).unwrap();
    assert!(r1.lines().any(|l| l == format!("XDG={}", p_w1.display())), "{r1}");
    assert!(!state.join("store").exists(), "primary spawn must not create <state>/store");
    sh.tool_stop(AgentStopArgs {
        principal: "worker1".into(),
        delete: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();

    plant_canaries(&p_w1, "personal");
    fs::write(runs.join("worker1.ckpt_on_term"), b"1").unwrap();
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("proc://worker1".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || runs.join("worker1.2").is_file()).await);
    let r2 = fs::read_to_string(runs.join("worker1.2")).unwrap();
    assert!(r2.lines().any(|l| l == format!("XDG={}", ta_w1.display())), "{r2}");
    assert!(r2.lines().any(|l| l == "SAW=no"), "team-a read personal canary: {r2}");
    assert!(ta_w1.join("child.config.toml").is_file());
    assert!(fs::read_to_string(ta_w1.join("agent.stderr.log")).unwrap().contains("ERR:team-a:2"));
    sh.tool_stop(AgentStopArgs {
        principal: "worker1".into(),
        delete: Some(false),
        reason: Some("agent_stop".into()),
    })
    .await
    .unwrap();
    assert!(
        !ta_w1.join("impromptu/pause_checkpoint.json").exists(),
        "non-resumable agent_stop must remove team-a checkpoint written on SIGTERM"
    );
    assert_canaries(&p_w1, "personal");

    // Reverse: plant team-a canaries, spawn/delete worker1 on personal.
    plant_canaries(&ta_w1, "team-a");
    sh.tool_spawn(AgentSpawnArgs {
        target: Some("proc://worker1".into()),
        keep_alive: Some(false),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || runs.join("worker1.3").is_file()).await);
    sh.tool_stop(AgentStopArgs {
        principal: "worker1".into(),
        delete: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(!p_w1.join("impromptu/pause_checkpoint.json").exists());
    assert_canaries(&ta_w1, "team-a");

    // 2. Resumable stop reasons preserve team-a checkpoint; delete=true removes only team-a's.
    for (idx, (reason, delete, expect_kept)) in [
        (STOP_REASON_SUPERVISOR_CONTROL, false, true),
        ("idle_page_out", false, true),
        ("parent_shutdown", false, true),
        (STOP_REASON_SUPERVISOR_CONTROL, true, false),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("w-ckpt-{idx}");
        let p_dir = state.join(&name);
        let ta_dir = state.join(format!("store/team-a/u-{team_a_uid}/{name}"));
        plant_canaries(&p_dir, "pri-ckpt");
        fs::write(runs.join(format!("{name}.sleep")), b"1").unwrap();
        fs::write(runs.join(format!("{name}.ckpt_on_term")), b"1").unwrap();
        sh.tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some(format!("proc://{name}")),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&team_a_ctx),
        )
        .await
        .unwrap();
        assert!(wait_for(Duration::from_secs(5), || runs.join(format!("{name}.1")).is_file()).await);
        fs::create_dir_all(ta_dir.join("impromptu")).unwrap();
        fs::write(ta_dir.join("impromptu/pause_checkpoint.json"), "PRE-CKPT").unwrap();
        sh.tool_stop(AgentStopArgs {
            principal: name.clone(),
            delete: Some(delete),
            reason: Some(reason.into()),
        })
        .await
        .unwrap();
        assert_eq!(
            ta_dir.join("impromptu/pause_checkpoint.json").exists(),
            expect_kept,
            "reason={reason} delete={delete}"
        );
        assert_canaries(&p_dir, "pri-ckpt");
    }

    // 3. Live non-primary inproc stop leaves primary checkpoint intact.
    let p_ip = state.join("w-ip-ckpt");
    plant_canaries(&p_ip, "pri-ip");
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://w-ip-ckpt".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    sh.tool_stop(AgentStopArgs {
        principal: "w-ip-ckpt".into(),
        delete: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_canaries(&p_ip, "pri-ip");

    // 4. Reload and auto-respawn (caller_ctx = None) keep the exact same namespaced
    //    child_state_dir and store_uid, including when store_uid came only from turn_store.
    for (name, alias, uid, ctx) in [
        ("w-rel-a", "team-a", &team_a_uid, &team_a_ctx),
        ("w-rel-b", "team-b", &team_b_uid, &team_b_ctx),
    ] {
        let want_dir = state.join(format!("store/{alias}/u-{uid}/{name}"));
        fs::write(runs.join(format!("{name}.sleep")), b"1").unwrap();
        sh.tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some(format!("proc://{name}")),
                keep_alive: Some(true),
                ..Default::default()
            },
            Some(ctx),
        )
        .await
        .unwrap();
        assert!(wait_for(Duration::from_secs(5), || runs.join(format!("{name}.1")).is_file()).await);
        let rel = sh
            .reload(AgentReloadArgs {
                principals: Some(vec![name.into()]),
                drain_timeout_secs: Some(1),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(rel.ok && rel.reloaded == 1, "{name}: {rel:?}");
        assert!(wait_for(Duration::from_secs(5), || runs.join(format!("{name}.2")).is_file()).await);
        let out2 = fs::read_to_string(runs.join(format!("{name}.2"))).unwrap();
        assert!(out2.lines().any(|l| l == format!("XDG={}", want_dir.display())), "{name}: {out2}");
        assert!(out2.lines().any(|l| l == format!("SAW={alias}:1")), "{name}: {out2}");
        assert!(out2.lines().any(|l| l == format!("ORIGIN_UID={uid}")), "{name}: {out2}");
        sh.tool_stop(AgentStopArgs {
            principal: name.into(),
            delete: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    }

    let want_rsp = state.join(format!("store/team-b/u-{team_b_uid}/w-rsp-b"));
    fs::write(runs.join("w-rsp-b.crash_once"), b"1").unwrap();
    fs::write(runs.join("w-rsp-b.sleep"), b"1").unwrap();
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("proc://w-rsp-b".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&team_b_ctx),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || runs.join("w-rsp-b.2").is_file()).await);
    let rsp2 = fs::read_to_string(runs.join("w-rsp-b.2")).unwrap();
    assert!(rsp2.lines().any(|l| l == format!("XDG={}", want_rsp.display())), "{rsp2}");
    assert!(rsp2.lines().any(|l| l == "SAW=team-b:1"), "{rsp2}");
    assert!(rsp2.lines().any(|l| l == format!("ORIGIN_UID={team_b_uid}")), "{rsp2}");
    assert!(
        !state.join("store/team-b/unpinned").exists(),
        "reload/respawn must not drift to unpinned when IMP_ORIGIN_STORE_UID is pinned"
    );
    sh.tool_stop(AgentStopArgs {
        principal: "w-rsp-b".into(),
        delete: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();

    // 5. Unmanaged stop while pinned_child_token is Some (pending respawn) skips primary cleanup.
    let p_unm = state.join("w-unm");
    let ta_unm = state.join(format!("store/team-a/u-{team_a_uid}/w-unm"));
    plant_canaries(&p_unm, "pri-unm");
    fs::write(runs.join("w-unm.crash_once"), b"1").unwrap();
    fs::write(runs.join("w-unm.sleep"), b"1").unwrap();
    sh.spawn_with_ctx(
        ChildSpec {
            target: "proc://w-unm".into(),
            principal: "w-unm".into(),
            keep_alive: Some(true),
            ..Default::default()
        },
        &team_a_ctx,
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || drain_has("w-unm", true)).await);
    assert!(!sh.is_running("w-unm"));
    assert!(sh.config().extension.as_ref().unwrap().pinned_child_token("w-unm").is_some());
    fs::create_dir_all(ta_unm.join("impromptu")).unwrap();
    fs::write(ta_unm.join("impromptu/pause_checkpoint.json"), "TA-UNM-CKPT").unwrap();
    sh.tool_stop(AgentStopArgs {
        principal: "w-unm".into(),
        delete: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_canaries(&p_unm, "pri-unm");
    assert!(!ta_unm.join("impromptu/pause_checkpoint.json").exists());
    assert!(sh.config().extension.as_ref().unwrap().pinned_child_token("w-unm").is_none());
    assert!(sh.saved_spec("w-unm").is_none());

    // 6. shutdown_all preserves a live team-a child's checkpoint.
    let ta_sd = state.join(format!("store/team-a/u-{team_a_uid}/w-sd"));
    fs::write(runs.join("w-sd.sleep"), b"1").unwrap();
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("proc://w-sd".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || runs.join("w-sd.1").is_file()).await);
    fs::create_dir_all(ta_sd.join("impromptu")).unwrap();
    fs::write(ta_sd.join("impromptu/pause_checkpoint.json"), "SD-CKPT").unwrap();
    sh.shutdown_all().await;
    assert_eq!(fs::read_to_string(ta_sd.join("impromptu/pause_checkpoint.json")).unwrap(), "SD-CKPT");

    // 7. Unmanaged stop with no active/saved entry: pinned_child_token=Some skips primary;
    //    pinned_child_token=None still removes primary checkpoint.
    struct PinnedOnlyExt;
    #[async_trait::async_trait]
    impl SpawnExtension for PinnedOnlyExt {
        fn pinned_child_token(&self, principal: &str) -> Option<u64> {
            (principal == "w-ext-pin").then_some(999)
        }
    }
    sh.set_extension(Some(Arc::new(PinnedOnlyExt)));
    let p_ext_pin = state.join("w-ext-pin");
    let p_ext_pri = state.join("w-ext-pri");
    plant_canaries(&p_ext_pin, "ext-pin");
    plant_canaries(&p_ext_pri, "ext-pri");
    sh.tool_stop(AgentStopArgs {
        principal: "w-ext-pin".into(),
        delete: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    sh.tool_stop(AgentStopArgs {
        principal: "w-ext-pri".into(),
        delete: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_canaries(&p_ext_pin, "ext-pin");
    assert!(!p_ext_pri.join("impromptu/pause_checkpoint.json").exists());
}

#[tokio::test]
async fn m1_3i_saved_specs_dropped_before_release_and_reload_token_captured_before_remove() {
    use impromptu_core::EventQueue;
    use impromptu_store::adapter::StoreAccessMode as StoreMode;
    use impromptu_swarm::{
        AfterExitReport, AgentSpawnArgs, AgentStartArgs, AgentStopArgs, BeforeSpawnPatch,
        ChildExitInfo, ChildSpec, InprocOptions, SpawnExtension, SpawnWorkspace, EVENT_AGENT_EXIT,
        EVENT_SPAWN_EXITED,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio_util::sync::CancellationToken;

    struct ObservingExt {
        inner: Arc<dyn SpawnExtension>,
        handle: SpawnHandle,
        saved_on_after_exit: Mutex<Vec<(String, bool)>>,
        saved_on_release: Mutex<Vec<(String, bool)>>,
        saved_on_rollback: Mutex<Vec<(String, bool)>>,
        rewrite_external: Mutex<Option<String>>,
        drop_when_removed: Mutex<Option<String>>,
    }

    #[async_trait::async_trait]
    impl SpawnExtension for ObservingExt {
        fn load_saved_spec(&self, principal: &str) -> Result<Option<ChildSpec>, String> {
            self.inner.load_saved_spec(principal)
        }
        fn validate_role(&self, role: &str) -> Result<(), String> {
            self.inner.validate_role(role)
        }
        fn resolve_role_in_scope(
            &self,
            caller_role: Option<&str>,
            role: &str,
        ) -> Result<String, String> {
            self.inner.resolve_role_in_scope(caller_role, role)
        }
        async fn before_spawn_with_ctx(
            &self,
            parent: &str,
            spec: &ChildSpec,
            child_depth: u32,
            is_reload: bool,
            caller_ctx: Option<&Context>,
        ) -> Result<BeforeSpawnPatch, String> {
            let mut patch = self
                .inner
                .before_spawn_with_ctx(parent, spec, child_depth, is_reload, caller_ctx)
                .await?;
            let should_rewrite = self.rewrite_external.lock().unwrap().as_deref() == Some(&spec.principal);
            if should_rewrite {
                let mut rs = patch.resolved_spec.unwrap_or_else(|| spec.clone());
                rs.target = "https://example.invalid/ext".into();
                patch.resolved_spec = Some(rs);
            }
            Ok(patch)
        }
        async fn before_restart(
            &self,
            parent: &str,
            spec: &ChildSpec,
            child_depth: u32,
            is_reload: bool,
            binding_token: Option<u64>,
        ) -> Result<BeforeSpawnPatch, String> {
            self.inner
                .before_restart(parent, spec, child_depth, is_reload, binding_token)
                .await
        }
        fn pinned_child_token(&self, principal: &str) -> Option<u64> {
            let armed = self.drop_when_removed.lock().unwrap().as_deref() == Some(principal);
            if armed && !self.handle.is_running(principal) {
                self.inner.release_child_binding(principal, None);
                return None;
            }
            self.inner.pinned_child_token(principal)
        }
        fn release_child_binding(&self, principal: &str, token: Option<u64>) {
            let had = self.handle.saved_spec(principal).is_some();
            self.saved_on_release.lock().unwrap().push((principal.to_string(), had));
            self.inner.release_child_binding(principal, token);
        }
        async fn attach_inproc_child(
            &self,
            parent: &str,
            spec: &ChildSpec,
            options: &InprocOptions,
            child_ctx: &mut Context,
            child_cancel: &CancellationToken,
        ) -> Result<(), String> {
            self.inner
                .attach_inproc_child(parent, spec, options, child_ctx, child_cancel)
                .await
        }
        async fn after_started(
            &self,
            parent: &str,
            spec: &ChildSpec,
            pid: Option<u32>,
            endpoint: &str,
            child_depth: u32,
            is_reload: bool,
        ) -> Result<(), String> {
            self.inner
                .after_started(parent, spec, pid, endpoint, child_depth, is_reload)
                .await
        }
        async fn rollback_failed_spawn(&self, parent: &str, spec: &ChildSpec, error: &str) {
            let had = self.handle.saved_spec(&spec.principal).is_some();
            self.saved_on_rollback.lock().unwrap().push((spec.principal.clone(), had));
            self.inner.rollback_failed_spawn(parent, spec, error).await;
        }
        async fn after_exit(&self, parent: &str, info: &ChildExitInfo) -> AfterExitReport {
            let had = self.handle.saved_spec(&info.principal).is_some();
            self.saved_on_after_exit.lock().unwrap().push((info.principal.clone(), had));
            self.inner.after_exit(parent, info).await
        }
        async fn request_graceful_stop(
            &self,
            parent: &str,
            principal: &str,
            reason: &str,
        ) -> Result<bool, String> {
            self.inner.request_graceful_stop(parent, principal, reason).await
        }
        fn reload_candidates(
            &self,
            parent: &str,
        ) -> Result<Vec<(String, Option<String>, bool)>, String> {
            self.inner.reload_candidates(parent)
        }
    }

    let tmp = TempDir::new().unwrap();
    let personal = m1_3d1_mem_store();
    let team_a = m1_3d1_mem_store();
    let personal_db = tmp.path().join("personal.db");
    let team_a_db = tmp.path().join("team-a.db");
    let runs = tmp.path().join("runs");
    fs::create_dir_all(&runs).unwrap();
    for st in [&personal, &team_a] {
        actor_upsert(st, &Caller::new("lead"), ActorUpsertReq { id: Some("lead".into()), ..Default::default() })
            .unwrap();
    }
    let fake_imp = tmp.path().join("fake_imp.sh");
    write_exec_script(
        &fake_imp,
        &format!(
            "#!/bin/sh\n\
             p=\"\"; prev=\"\"\n\
             for a in \"$@\"; do\n\
               if [ \"$prev\" = \"--principal\" ]; then p=\"$a\"; fi\n\
               prev=\"$a\"\n\
             done\n\
             while [ -f '{0}'/\"$p.hold\" ]; do sleep 0.02; done\n\
             if [ -f '{0}'/\"$p.crash\" ]; then exit 1; fi\n\
             exit 0\n",
            runs.display(),
        ),
    );

    let exit_sink = EventQueue::default();
    let seen_exits: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let drain_has = |principal: &str, will_respawn: bool| -> bool {
        let mut g = seen_exits.lock().unwrap();
        for ev in exit_sink.drain_where(|e| e.kind == EVENT_AGENT_EXIT) {
            g.push(ev.payload);
        }
        g.iter().any(|p| p["principal"] == principal && p["will_respawn"] == json!(will_respawn))
    };

    let mut base_ctx = Context::default();
    m1_3d1_attach_stores(
        &mut base_ctx,
        vec![
            ("personal", personal.clone(), "lead", true, StoreMode::Rw, false),
            ("team-a", team_a.clone(), "lead", false, StoreMode::Rw, true),
        ],
    );
    let limits = SpawnLimits {
        max_children: 8,
        initial_backoff_ms: 800,
        max_backoff_ms: 800,
        max_rapid_crashes: 2,
        ..SpawnLimits::default()
    };
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        imp_binary: fake_imp,
        state_dir: Some(tmp.path().join("state")),
        parent_sink: Some(exit_sink.clone()),
        default_process_args: vec![
            "--state".into(),
            personal_db.to_string_lossy().into_owned(),
            "--states".into(),
            format!("team-a={}", team_a_db.display()),
        ],
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();

    let hook_checked = Arc::new(AtomicBool::new(false));
    let hook_obs: Arc<Mutex<Option<(bool, bool)>>> = Arc::new(Mutex::new(None));
    {
        let sh_h = sh.clone();
        let checked = Arc::clone(&hook_checked);
        let obs = Arc::clone(&hook_obs);
        base_ctx.on("probe_exit_saved_spec", [EVENT_SPAWN_EXITED], move |inp, _| {
            let sh_h = sh_h.clone();
            let checked = Arc::clone(&checked);
            let obs = Arc::clone(&obs);
            async move {
                if inp.event.payload["principal"] == "w-term"
                    && !checked.swap(true, Ordering::AcqRel)
                {
                    let had_saved = sh_h.saved_spec("w-term").is_some();
                    let start_ok = sh_h
                        .tool_start(AgentStartArgs {
                            principal: "w-term".into(),
                            ..Default::default()
                        })
                        .await
                        .is_ok();
                    *obs.lock().unwrap() = Some((had_saved, start_ok));
                }
                Ok(Output::default())
            }
        });
    }

    base_ctx.install(&limits).unwrap();
    base_ctx.install(&spawn).unwrap();
    base_ctx.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(personal.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()))).unwrap();
    let inner_ext = sh.config().extension.expect("ActorBridge extension");
    let obs_ext = Arc::new(ObservingExt {
        inner: inner_ext,
        handle: sh.clone(),
        saved_on_after_exit: Mutex::new(Vec::new()),
        saved_on_release: Mutex::new(Vec::new()),
        saved_on_rollback: Mutex::new(Vec::new()),
        rewrite_external: Mutex::new(None),
        drop_when_removed: Mutex::new(None),
    });
    sh.set_extension(Some(obs_ext.clone()));

    let mut team_a_ctx = base_ctx.clone();
    team_a_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
        }),
    );

    // 1. Terminal exit drops pinned saved_spec before after_exit and EVENT_SPAWN_EXITED so a
    //    concurrent agent_start cannot revive the non-primary spec onto personal.
    fs::write(runs.join("w-term.hold"), b"1").unwrap();
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("proc://w-term".into()),
            role: Some("worker".into()),
            system_prompt: Some("TEAM_A_SECRET_SPEC".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    assert!(sh.saved_spec("w-term").is_some());
    fs::remove_file(runs.join("w-term.hold")).unwrap();
    assert!(wait_for(Duration::from_secs(5), || drain_has("w-term", false)).await);
    assert_eq!(
        *hook_obs.lock().unwrap(),
        Some((false, false)),
        "w-term saved_spec must be absent and unstartable during EVENT_SPAWN_EXITED"
    );
    assert!(
        obs_ext
            .saved_on_after_exit
            .lock()
            .unwrap()
            .iter()
            .any(|(p, had)| p == "w-term" && !had),
        "w-term saved_spec must be dropped before after_exit releases child_stores"
    );
    assert!(actor_get(&personal, "w-term").unwrap().is_none());

    // 2. Respawnable exit preserves saved_spec; subsequent circuit-open exit drops it before
    //    release_child_binding.
    fs::write(runs.join("w-circ.crash"), b"1").unwrap();
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("proc://w-circ".into()),
            role: Some("worker".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || drain_has("w-circ", true)).await);
    assert!(sh.saved_spec("w-circ").is_some(), "respawnable exit must preserve saved_spec");
    assert!(wait_for(Duration::from_secs(5), || drain_has("w-circ", false)).await);
    let circ_releases: Vec<bool> = obs_ext
        .saved_on_release
        .lock()
        .unwrap()
        .iter()
        .filter(|(p, _)| p == "w-circ")
        .map(|(_, had)| *had)
        .collect();
    assert!(
        !circ_releases.is_empty() && circ_releases.iter().all(|had| !had),
        "w-circ saved_spec must be dropped before release_child_binding: {circ_releases:?}"
    );
    assert!(sh.saved_spec("w-circ").is_none());

    // 3. Failed rollback of a same-store spawn that replaced a pending-respawn token drops
    //    saved_spec before rollback_failed_spawn across all 3 rollback paths in launch.rs.
    let missing_cwd = tmp.path().join("does-not-exist");
    for (name, kind) in [("w-rb-launch", "launch"), ("w-rb-ws", "ws"), ("w-rb-patch", "patch")] {
        fs::write(runs.join(format!("{name}.crash")), b"1").unwrap();
        sh.tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some(format!("proc://{name}")),
                role: Some("worker".into()),
                system_prompt: Some("TEAM_A_RB_SECRET".into()),
                keep_alive: Some(true),
                ..Default::default()
            },
            Some(&team_a_ctx),
        )
        .await
        .unwrap();
        assert!(wait_for(Duration::from_secs(5), || drain_has(name, true)).await);
        assert!(sh.saved_spec(name).is_some());
        if kind == "patch" {
            *obs_ext.rewrite_external.lock().unwrap() = Some(name.into());
        }
        let mut bad = ChildSpec {
            target: format!("proc://{name}"),
            principal: name.into(),
            role: Some("worker".into()),
            keep_alive: Some(true),
            reset_circuit: true,
            ..Default::default()
        };
        match kind {
            "launch" => bad.cwd = Some(missing_cwd.clone()),
            "ws" => bad.workspace = Some(SpawnWorkspace::default()),
            "patch" => {}
            _ => unreachable!(),
        }
        let err = sh.spawn_with_ctx(bad, &team_a_ctx).await;
        *obs_ext.rewrite_external.lock().unwrap() = None;
        assert!(err.is_err(), "{name} overlapping spawn must fail");
        assert!(
            obs_ext
                .saved_on_rollback
                .lock()
                .unwrap()
                .iter()
                .any(|(p, had)| p == name && !had),
            "{name} saved_spec must be dropped before rollback_failed_spawn"
        );
        assert!(sh.saved_spec(name).is_none(), "{name} saved_spec must stay cleared after rollback");
        assert!(
            sh.tool_start(AgentStartArgs {
                principal: name.into(),
                reset_circuit: Some(true),
                ..Default::default()
            })
            .await
            .is_err(),
            "agent_start must not revive stale non-primary saved_spec for {name}"
        );
        assert!(actor_get(&personal, name).unwrap().is_none());
    }

    // 4. Primary failed rollback keeps the primary saved_spec intact.
    sh.tool_spawn(AgentSpawnArgs {
        target: Some("proc://w-pri-rb".into()),
        role: Some("worker".into()),
        keep_alive: Some(false),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(wait_for(Duration::from_secs(5), || drain_has("w-pri-rb", false)).await);
    assert!(
        sh.spawn(ChildSpec {
            target: "proc://w-pri-rb".into(),
            principal: "w-pri-rb".into(),
            role: Some("worker".into()),
            cwd: Some(missing_cwd),
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .is_err()
    );
    assert!(sh.saved_spec("w-pri-rb").is_some(), "primary saved_spec must survive failed rollback");

    // 5. reload_single captures reload_token before active.remove so a binding dropped right after
    //    removal fails closed instead of reloading onto personal; valid reload keeps saved_spec.
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://w-rel-race".into()),
            role: Some("worker".into()),
            system_prompt: Some("TEAM_A_RELOAD_SECRET".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    *obs_ext.drop_when_removed.lock().unwrap() = Some("w-rel-race".into());
    let rel_race = sh
        .reload(AgentReloadArgs {
            principals: Some(vec!["w-rel-race".into()]),
            drain_timeout_secs: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    *obs_ext.drop_when_removed.lock().unwrap() = None;
    assert_eq!(rel_race.failed, 1, "reload must fail closed when token drops after remove: {rel_race:?}");
    assert_eq!(rel_race.reloaded, 0, "{rel_race:?}");
    assert!(actor_get(&personal, "w-rel-race").unwrap().is_none(), "must not reload onto personal");
    assert!(sh.saved_spec("w-rel-race").is_none());

    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://w-rel-ok".into()),
            role: Some("worker".into()),
            keep_alive: Some(true),
            ..Default::default()
        },
        Some(&team_a_ctx),
    )
    .await
    .unwrap();
    let rel_ok = sh
        .reload(AgentReloadArgs {
            principals: Some(vec!["w-rel-ok".into()]),
            drain_timeout_secs: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(rel_ok.ok && rel_ok.reloaded == 1, "{rel_ok:?}");
    assert!(sh.saved_spec("w-rel-ok").is_some(), "valid reload must preserve saved_spec");
    sh.tool_stop(AgentStopArgs {
        principal: "w-rel-ok".into(),
        delete: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();

    sh.shutdown_all().await;
}

#[tokio::test]
async fn fast_exit_behind_delayed_actor_bridge_after_started_marks_actor_offline() {
    use impromptu_core::{EventQueue, Input, Output};
    use impromptu_store::adapter::StoreAccessMode as StoreMode;
    use impromptu_swarm::{
        AfterExitReport, AgentSpawnArgs, AgentStopArgs, BeforeSpawnPatch, ChildExitInfo, ChildSpec,
        InprocOptions, SpawnExtension, EVENT_AGENT_EXIT, EVENT_SPAWN_EXITED, EVENT_SPAWN_STARTED,
        STATE_SPAWN_COUNTS,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;
    use tokio_util::sync::CancellationToken;

    struct DelayedBridgeExt {
        inner: Arc<dyn SpawnExtension>,
        delay_enabled: Arc<AtomicBool>,
        entered: Arc<Notify>,
        release: Arc<Notify>,
        events: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl SpawnExtension for DelayedBridgeExt {
        fn load_saved_spec(&self, principal: &str) -> Result<Option<ChildSpec>, String> {
            self.inner.load_saved_spec(principal)
        }
        fn validate_role(&self, role: &str) -> Result<(), String> {
            self.inner.validate_role(role)
        }
        fn resolve_role_in_scope(
            &self,
            caller_role: Option<&str>,
            role: &str,
        ) -> Result<String, String> {
            self.inner.resolve_role_in_scope(caller_role, role)
        }
        async fn before_spawn_with_ctx(
            &self,
            parent: &str,
            spec: &ChildSpec,
            child_depth: u32,
            is_reload: bool,
            caller_ctx: Option<&Context>,
        ) -> Result<BeforeSpawnPatch, String> {
            self.inner
                .before_spawn_with_ctx(parent, spec, child_depth, is_reload, caller_ctx)
                .await
        }
        async fn before_restart(
            &self,
            parent: &str,
            spec: &ChildSpec,
            child_depth: u32,
            is_reload: bool,
            binding_token: Option<u64>,
        ) -> Result<BeforeSpawnPatch, String> {
            self.inner
                .before_restart(parent, spec, child_depth, is_reload, binding_token)
                .await
        }
        fn pinned_child_token(&self, principal: &str) -> Option<u64> {
            self.inner.pinned_child_token(principal)
        }
        fn release_child_binding(&self, principal: &str, token: Option<u64>) {
            self.inner.release_child_binding(principal, token);
        }
        async fn attach_inproc_child(
            &self,
            parent: &str,
            spec: &ChildSpec,
            options: &InprocOptions,
            child_ctx: &mut Context,
            child_cancel: &CancellationToken,
        ) -> Result<(), String> {
            self.inner
                .attach_inproc_child(parent, spec, options, child_ctx, child_cancel)
                .await
        }
        async fn after_started(
            &self,
            parent: &str,
            spec: &ChildSpec,
            pid: Option<u32>,
            endpoint: &str,
            child_depth: u32,
            is_reload: bool,
        ) -> Result<(), String> {
            if self.delay_enabled.load(Ordering::Acquire) {
                let wait_release = self.release.notified();
                self.entered.notify_one();
                wait_release.await;
            }
            let res = self
                .inner
                .after_started(parent, spec, pid, endpoint, child_depth, is_reload)
                .await;
            self.events.lock().unwrap().push(format!("after_started:{}", spec.principal));
            res
        }
        async fn rollback_failed_spawn(&self, parent: &str, spec: &ChildSpec, error: &str) {
            self.inner.rollback_failed_spawn(parent, spec, error).await;
        }
        async fn after_exit(&self, parent: &str, info: &ChildExitInfo) -> AfterExitReport {
            self.events.lock().unwrap().push(format!("after_exit:{}", info.principal));
            self.inner.after_exit(parent, info).await
        }
        async fn request_graceful_stop(
            &self,
            parent: &str,
            principal: &str,
            reason: &str,
        ) -> Result<bool, String> {
            self.inner.request_graceful_stop(parent, principal, reason).await
        }
        fn reload_candidates(
            &self,
            parent: &str,
        ) -> Result<Vec<(String, Option<String>, bool)>, String> {
            self.inner.reload_candidates(parent)
        }
    }

    let tmp = TempDir::new().unwrap();
    let personal = m1_3d1_mem_store();
    let team_a = m1_3d1_mem_store();
    let personal_db = tmp.path().join("personal.db");
    let team_a_db = tmp.path().join("team-a.db");
    let runs = tmp.path().join("runs");
    fs::create_dir_all(&runs).unwrap();
    for st in [&personal, &team_a] {
        actor_upsert(
            st,
            &Caller::new("lead"),
            ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
        )
        .unwrap();
    }

    let fake_imp = tmp.path().join("fake_imp.sh");
    write_exec_script(
        &fake_imp,
        &format!(
            "#!/bin/sh\n\
             p=\"\"; prev=\"\"\n\
             for a in \"$@\"; do\n\
               if [ \"$prev\" = \"--principal\" ]; then p=\"$a\"; fi\n\
               prev=\"$a\"\n\
             done\n\
             n=1\n\
             while [ -f '{0}'/\"$p.$n\" ]; do n=$((n + 1)); done\n\
             printf 'ok\\n' > '{0}'/\"$p.$n\"\n\
             if [ -f '{0}'/\"$p.crash_once\" ]; then rm -f '{0}'/\"$p.crash_once\"; exit 1; fi\n\
             if [ -f '{0}'/\"$p.sleep\" ]; then\n\
               trap 'exit 0' TERM INT\n\
               while :; do sleep 0.05; done\n\
             fi\n\
             exit 0\n",
            runs.display(),
        ),
    );

    let exit_sink = EventQueue::default();
    let seen_exits: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let drain_has = |principal: &str, will_respawn: bool| -> bool {
        let mut g = seen_exits.lock().unwrap();
        for ev in exit_sink.drain_where(|e| e.kind == EVENT_AGENT_EXIT) {
            g.push(ev.payload);
        }
        g.iter().any(|p| p["principal"] == principal && p["will_respawn"] == json!(will_respawn))
    };

    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mut base_ctx = Context::default();
    m1_3d1_attach_stores(
        &mut base_ctx,
        vec![
            ("personal", personal.clone(), "lead", true, StoreMode::Rw, false),
            ("team-a", team_a.clone(), "lead", false, StoreMode::Rw, true),
        ],
    );
    let ev_s = Arc::clone(&events);
    base_ctx.on("obs_started", [EVENT_SPAWN_STARTED], move |inp: Input, _| {
        let ev_s = Arc::clone(&ev_s);
        async move {
            if let Some(p) = inp.event.payload["principal"].as_str() {
                ev_s.lock().unwrap().push(format!("spawn.started:{p}"));
            }
            Ok(Output::default())
        }
    });
    let ev_e = Arc::clone(&events);
    base_ctx.on("obs_exited", [EVENT_SPAWN_EXITED], move |inp: Input, _| {
        let ev_e = Arc::clone(&ev_e);
        async move {
            if let Some(p) = inp.event.payload["principal"].as_str() {
                ev_e.lock().unwrap().push(format!("spawn.exited:{p}"));
            }
            Ok(Output::default())
        }
    });

    let limits = SpawnLimits {
        max_children: 8,
        initial_backoff_ms: 80,
        max_backoff_ms: 80,
        max_rapid_crashes: 3,
        ..SpawnLimits::default()
    };
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        imp_binary: fake_imp,
        state_dir: Some(tmp.path().join("state")),
        parent_sink: Some(exit_sink.clone()),
        default_process_args: vec![
            "--state".into(),
            personal_db.to_string_lossy().into_owned(),
            "--states".into(),
            format!("team-a={}", team_a_db.display()),
        ],
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    base_ctx.install(&limits).unwrap();
    base_ctx.install(&spawn).unwrap();
    base_ctx
        .install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(personal.clone()), sh.clone()).with_store_host(support::test_swarm_store_host())))
        .unwrap();

    let inner_ext = sh.config().extension.expect("ActorBridge extension");
    let delay_enabled = Arc::new(AtomicBool::new(true));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    sh.set_extension(Some(Arc::new(DelayedBridgeExt {
        inner: inner_ext,
        delay_enabled: Arc::clone(&delay_enabled),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        events: Arc::clone(&events),
    })));

    // 1. Primary fast-exiting proc:// behind delayed ActorBridge::after_started must end
    //    !is_running && actor.offline == true (never wiped back to online by after_started).
    {
        let on_enter = entered.notified();
        let sh_c = sh.clone();
        let sp = tokio::spawn(async move {
            sh_c.tool_spawn(AgentSpawnArgs {
                target: Some("proc://w-pri-fast".into()),
                keep_alive: Some(false),
                ..Default::default()
            })
            .await
        });
        on_enter.await;
        assert!(wait_for(Duration::from_secs(3), || runs.join("w-pri-fast.1").is_file()).await);
        tokio::time::sleep(Duration::from_millis(90)).await;
        release.notify_one();
        sp.await.unwrap().expect("w-pri-fast spawn");

        assert!(
            wait_for(Duration::from_secs(5), || {
                !sh.is_running("w-pri-fast")
                    && actor_get(&personal, "w-pri-fast")
                        .ok()
                        .flatten()
                        .is_some_and(|a| a.offline)
            })
            .await,
            "w-pri-fast must end !is_running && actor.offline (actor={:?}, events={:?})",
            actor_get(&personal, "w-pri-fast").ok().flatten().map(|a| (a.offline, a.tags)),
            *events.lock().unwrap()
        );
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                "after_started:w-pri-fast",
                "spawn.started:w-pri-fast",
                "after_exit:w-pri-fast",
                "spawn.exited:w-pri-fast",
            ]
        );
        let counts = sh.hook_state_get(STATE_SPAWN_COUNTS).unwrap_or_default();
        assert_eq!(
            counts["active"].as_array().map(|a| a.len()).unwrap_or(0),
            0,
            "SpawnLimits active set must be empty after ordered exit: {counts}"
        );
    }

    // 2. Pinned non-primary fast-exiting proc:// on team-a behind delayed after_started marks
    //    team-a actor offline, clears saved_specs, and releases the pinned binding.
    let mut team_a_ctx = base_ctx.clone();
    team_a_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
        }),
    );
    events.lock().unwrap().clear();
    {
        let on_enter = entered.notified();
        let sh_c = sh.clone();
        let ta_ctx = team_a_ctx.clone();
        let sp = tokio::spawn(async move {
            sh_c.tool_spawn_with_ctx(
                AgentSpawnArgs {
                    target: Some("proc://w-team-fast".into()),
                    keep_alive: Some(false),
                    ..Default::default()
                },
                Some(&ta_ctx),
            )
            .await
        });
        on_enter.await;
        assert!(wait_for(Duration::from_secs(3), || runs.join("w-team-fast.1").is_file()).await);
        tokio::time::sleep(Duration::from_millis(90)).await;
        release.notify_one();
        sp.await.unwrap().expect("w-team-fast spawn");
        assert!(wait_for(Duration::from_secs(5), || drain_has("w-team-fast", false)).await);
        assert!(!sh.is_running("w-team-fast"));
        assert!(
            actor_get(&team_a, "w-team-fast").unwrap().is_some_and(|a| a.offline),
            "team-a actor must be offline after delayed after_started"
        );
        assert!(sh.saved_spec("w-team-fast").is_none(), "non-primary saved_spec must clear");
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                "after_started:w-team-fast",
                "spawn.started:w-team-fast",
                "after_exit:w-team-fast",
                "spawn.exited:w-team-fast",
            ]
        );

        // Fresh personal reuse writes 0 events to team-a and ends offline on personal.
        let team_a_head = team_a.head_seq().unwrap();
        delay_enabled.store(false, Ordering::Release);
        sh.tool_spawn(AgentSpawnArgs {
            target: Some("proc://w-team-fast".into()),
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .expect("fresh personal reuse after pinned exit");
        assert!(
            wait_for(Duration::from_secs(5), || {
                !sh.is_running("w-team-fast")
                    && actor_get(&personal, "w-team-fast")
                        .ok()
                        .flatten()
                        .is_some_and(|a| a.offline)
            })
            .await
        );
        assert_eq!(team_a.head_seq().unwrap(), team_a_head);
    }

    // 3. Fast-crashing keep_alive=true proc:// child behind delayed after_started still sees
    //    saved_specs, orders started before exited, and auto-respawns cleanly.
    events.lock().unwrap().clear();
    delay_enabled.store(true, Ordering::Release);
    fs::write(runs.join("w-crash-fast.crash_once"), b"1").unwrap();
    fs::write(runs.join("w-crash-fast.sleep"), b"1").unwrap();
    {
        let on_enter = entered.notified();
        let sh_c = sh.clone();
        let sp = tokio::spawn(async move {
            sh_c.tool_spawn(AgentSpawnArgs {
                target: Some("proc://w-crash-fast".into()),
                keep_alive: Some(true),
                ..Default::default()
            })
            .await
        });
        on_enter.await;
        assert!(wait_for(Duration::from_secs(3), || runs.join("w-crash-fast.1").is_file()).await);
        tokio::time::sleep(Duration::from_millis(90)).await;
        // Disable delay for the automatic respawn so it proceeds directly.
        delay_enabled.store(false, Ordering::Release);
        release.notify_one();
        sp.await.unwrap().expect("w-crash-fast initial spawn");
        assert!(wait_for(Duration::from_secs(5), || drain_has("w-crash-fast", true)).await);
        assert!(
            wait_for(Duration::from_secs(5), || runs.join("w-crash-fast.2").is_file()).await,
            "keep_alive=true fast crash must respawn"
        );
        let evs = events.lock().unwrap().clone();
        assert!(
            evs.len() >= 4
                && evs[0] == "after_started:w-crash-fast"
                && evs[1] == "spawn.started:w-crash-fast"
                && evs[2] == "after_exit:w-crash-fast"
                && evs[3] == "spawn.exited:w-crash-fast",
            "unexpected event order for crash respawn: {evs:?}"
        );
        sh.tool_stop(AgentStopArgs {
            principal: "w-crash-fast".into(),
            delete: Some(true),
            reason: Some("done".into()),
        })
        .await
        .unwrap();
    }

    sh.shutdown_all().await;
}

#[tokio::test]
async fn superseded_meta_pid_skips_shutdown_offline_and_fatal_exit() {
    use impromptu_core::{CancellationToken, Event, EventQueue};
    use impromptu_store::adapter::StoreAccessMode as StoreMode;
    use impromptu_store::NodePutReq;
    use impromptu_swarm::{
        actor_delete, actor_patch_meta, attach_error_escalation, set_working_on,
    };

    let self_pid = u64::from(std::process::id());
    let other_pid = self_pid.saturating_add(100_000);
    let q = EventQueue::default();
    let stop = CancellationToken::new();

    // 1. Edge Case 1 (superseded non-zero meta.pid != self_pid) and
    //    Edge Case 2 (matching meta.pid == self_pid) on app.shutdown, force_stop, and
    //    ErrorRelay::notify_fatal_exit.
    {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("superseded.db");
        let mut ctx = Context::default();
        let wired = wire_store_agent_lifecycle(
            &mut ctx,
            StoreWiringOpts {
                store_override: Some(&db),
                principal: Some("pm-superseded"),
                role: Some("pm"),
                register_spec: Some(impromptu_swarm::StoreAgentSpec::default()),
                host_shared_store: false,
                auto_shared_store: false,
                ..Default::default()
            },
        )
        .expect("wire lifecycle");
        let store = wired.store.expect("primary store");
        actor_upsert(
            store.as_ref(),
            &Caller::new("lead"),
            ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
        )
        .unwrap();
        let task_id = store
            .node_put(
                &Caller::new("pm-superseded"),
                NodePutReq {
                    id: Some("task:t-superseded".into()),
                    tags: vec!["status:in_progress".into()],
                    body: json!({ "title": "superseded task" }),
                    ..Default::default()
                },
            )
            .unwrap()
            .id;
        set_working_on(store.as_ref(), &Caller::new("pm-superseded"), Some(&task_id)).unwrap();
        let relay = attach_error_escalation(
            &mut ctx,
            Some(&store),
            Some("pm-superseded"),
            Some("pm"),
            Some("lead"),
        )
        .expect("error relay");

        // Simulate a live successor process owning `agent:pm-superseded`.
        actor_patch_meta(
            store.as_ref(),
            &Caller::new("pm-superseded"),
            "pm-superseded",
            [
                ("pid".into(), Some(json!(other_pid))),
                ("active_turn".into(), Some(json!(true))),
                ("active_node".into(), Some(json!(task_id))),
            ],
            None,
        )
        .unwrap();
        let head_before = store.head_seq().unwrap();

        // force_stop while superseded must not clobber the live successor.
        ctx.dispatch_event(
            Event::new(
                "turn.done",
                json!({ "turn": 1, "status": "preempted", "force_stop": true }),
            ),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
        // app.shutdown while superseded must not mark offline or clear active_turn/working_on.
        ctx.dispatch_event(Event::new("app.shutdown", json!({})), 0, &q, &stop)
            .await
            .unwrap();
        // notify_fatal_exit while superseded must not clear working_on/active_turn or emit worker.error.
        relay.notify_fatal_exit("force shutdown");

        let after_superseded = actor_get(store.as_ref(), "pm-superseded").unwrap().unwrap();
        assert!(
            !after_superseded.offline,
            "superseded process must not add TAG_OFFLINE to live successor"
        );
        assert_eq!(after_superseded.meta["pid"], json!(other_pid));
        assert_eq!(after_superseded.meta["active_turn"], json!(true));
        assert_eq!(after_superseded.working_on.as_deref(), Some("task:t-superseded"));
        let err_events: Vec<_> = store
            .events_since(head_before, Some(100))
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "worker.error")
            .collect();
        assert!(
            err_events.is_empty(),
            "superseded notify_fatal_exit must emit 0 worker.error events: {err_events:?}"
        );

        // Edge Case 2: matching meta.pid == self_pid still performs normal fatal_exit & shutdown.
        actor_patch_meta(
            store.as_ref(),
            &Caller::new("pm-superseded"),
            "pm-superseded",
            [
                ("pid".into(), Some(json!(self_pid))),
                ("active_turn".into(), Some(json!(true))),
            ],
            None,
        )
        .unwrap();
        let head_owned = store.head_seq().unwrap();
        relay.notify_fatal_exit("owned fatal exit");
        let after_fatal = actor_get(store.as_ref(), "pm-superseded").unwrap().unwrap();
        assert!(after_fatal.working_on.is_none(), "matching pid must clear working_on on fatal_exit");
        assert!(
            after_fatal.meta.get("active_turn").is_none(),
            "matching pid must clear active_turn on fatal_exit"
        );
        assert!(
            store
                .events_since(head_owned, Some(100))
                .unwrap()
                .iter()
                .any(|e| {
                    e.kind == "worker.error"
                        && e.payload["status"] == "fatal_exit"
                        && e.payload["error"] == "owned fatal exit"
                }),
            "matching pid must emit fatal_exit worker.error"
        );

        set_working_on(store.as_ref(), &Caller::new("pm-superseded"), Some(&task_id)).unwrap();
        actor_patch_meta(
            store.as_ref(),
            &Caller::new("pm-superseded"),
            "pm-superseded",
            [("active_turn".into(), Some(json!(true)))],
            None,
        )
        .unwrap();
        ctx.dispatch_event(Event::new("app.shutdown", json!({})), 0, &q, &stop)
            .await
            .unwrap();
        let after_shutdown = actor_get(store.as_ref(), "pm-superseded").unwrap().unwrap();
        assert!(after_shutdown.offline, "matching pid must mark actor offline on app.shutdown");
        assert!(after_shutdown.working_on.is_none(), "matching pid must clear working_on on shutdown");
        assert!(
            after_shutdown.meta.get("active_turn").is_none(),
            "matching pid must clear active_turn on shutdown"
        );
    }

    // 2. Edge Case 3: absent / null / 0 / non-integer meta.pid and missing actor node are treated
    //    as NOT superseded.
    for (label, pid_patch) in [
        ("absent", None),
        ("null", Some(json!(null))),
        ("zero", Some(json!(0))),
        ("string", Some(json!(other_pid.to_string()))),
        ("negative", Some(json!(-1))),
        ("float", Some(json!(12.5))),
        ("bool", Some(json!(true))),
    ] {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join(format!("pid-{label}.db"));
        let mut ctx = Context::default();
        let wired = wire_store_agent_lifecycle(
            &mut ctx,
            StoreWiringOpts {
                store_override: Some(&db),
                principal: Some("legacy-w"),
                role: Some("worker"),
                register_spec: Some(impromptu_swarm::StoreAgentSpec::default()),
                host_shared_store: false,
                auto_shared_store: false,
                ..Default::default()
            },
        )
        .expect("wire legacy lifecycle");
        let store = wired.store.expect("legacy store");
        actor_upsert(
            store.as_ref(),
            &Caller::new("lead"),
            ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
        )
        .unwrap();
        let task_id = store
            .node_put(
                &Caller::new("legacy-w"),
                NodePutReq {
                    id: Some("task:t-legacy".into()),
                    tags: vec!["status:in_progress".into()],
                    body: json!({ "title": "legacy task" }),
                    ..Default::default()
                },
            )
            .unwrap()
            .id;
        let relay = attach_error_escalation(
            &mut ctx,
            Some(&store),
            Some("legacy-w"),
            Some("worker"),
            Some("lead"),
        )
        .expect("legacy relay");

        set_working_on(store.as_ref(), &Caller::new("legacy-w"), Some(&task_id)).unwrap();
        actor_patch_meta(
            store.as_ref(),
            &Caller::new("legacy-w"),
            "legacy-w",
            [
                ("pid".into(), pid_patch.clone()),
                ("active_turn".into(), Some(json!(true))),
            ],
            None,
        )
        .unwrap();
        let head = store.head_seq().unwrap();
        relay.notify_fatal_exit(&format!("fatal-{label}"));
        let a_fatal = actor_get(store.as_ref(), "legacy-w").unwrap().unwrap();
        assert!(a_fatal.working_on.is_none(), "{label}: notify_fatal_exit must clear working_on");
        assert!(
            a_fatal.meta.get("active_turn").is_none(),
            "{label}: notify_fatal_exit must clear active_turn"
        );
        assert!(
            store
                .events_since(head, Some(100))
                .unwrap()
                .iter()
                .any(|e| {
                    e.kind == "worker.error"
                        && e.payload["status"] == "fatal_exit"
                        && e.payload["error"] == format!("fatal-{label}")
                }),
            "{label}: notify_fatal_exit must emit worker.error"
        );

        set_working_on(store.as_ref(), &Caller::new("legacy-w"), Some(&task_id)).unwrap();
        actor_patch_meta(
            store.as_ref(),
            &Caller::new("legacy-w"),
            "legacy-w",
            [("active_turn".into(), Some(json!(true)))],
            None,
        )
        .unwrap();
        ctx.dispatch_event(Event::new("app.shutdown", json!({})), 0, &q, &stop)
            .await
            .unwrap();
        let a_down = actor_get(store.as_ref(), "legacy-w").unwrap().unwrap();
        assert!(a_down.offline, "{label}: app.shutdown must mark actor offline");
        assert!(a_down.working_on.is_none(), "{label}: app.shutdown must clear working_on");
        assert!(
            a_down.meta.get("active_turn").is_none(),
            "{label}: app.shutdown must clear active_turn"
        );
    }

    // Missing actor node: app.shutdown is a clean no-op, notify_fatal_exit still emits worker.error.
    {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("missing-actor.db");
        let mut ctx = Context::default();
        let wired = wire_store_agent_lifecycle(
            &mut ctx,
            StoreWiringOpts {
                store_override: Some(&db),
                principal: Some("ghost-w"),
                role: Some("worker"),
                register_spec: Some(impromptu_swarm::StoreAgentSpec::default()),
                host_shared_store: false,
                auto_shared_store: false,
                ..Default::default()
            },
        )
        .expect("wire ghost lifecycle");
        let store = wired.store.expect("ghost store");
        actor_upsert(
            store.as_ref(),
            &Caller::new("lead"),
            ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
        )
        .unwrap();
        let relay = attach_error_escalation(
            &mut ctx,
            Some(&store),
            Some("ghost-w"),
            Some("worker"),
            Some("lead"),
        )
        .expect("ghost relay");
        assert!(actor_delete(store.as_ref(), &Caller::new("ghost-w"), "ghost-w").unwrap());
        assert!(actor_get(store.as_ref(), "ghost-w").unwrap().is_none());

        let head = store.head_seq().unwrap();
        ctx.dispatch_event(Event::new("app.shutdown", json!({})), 0, &q, &stop)
            .await
            .unwrap();
        assert!(actor_get(store.as_ref(), "ghost-w").unwrap().is_none());

        relay.notify_fatal_exit("ghost fatal");
        assert!(
            store
                .events_since(head, Some(100))
                .unwrap()
                .iter()
                .any(|e| {
                    e.kind == "worker.error"
                        && e.payload["status"] == "fatal_exit"
                        && e.payload["error"] == "ghost fatal"
                }),
            "missing actor node must preserve notify_fatal_exit worker.error emission"
        );
    }

    // 3. Edge Case 4: multi-store isolation in ErrorRelay::notify_fatal_exit.
    {
        let personal = m1_3d1_mem_store();
        let team_a = m1_3d1_mem_store();
        actor_upsert(
            &personal,
            &Caller::new("lead"),
            ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
        )
        .unwrap();
        actor_upsert(
            &team_a,
            &Caller::new("lead"),
            ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
        )
        .unwrap();
        actor_upsert(
            &personal,
            &Caller::new("worker1"),
            ActorUpsertReq {
                id: Some("worker1".into()),
                meta: Some(json!({ "pid": other_pid, "active_turn": true })),
                ..Default::default()
            },
        )
        .unwrap();
        actor_upsert(
            &team_a,
            &Caller::new("agent:alice--w1"),
            ActorUpsertReq {
                id: Some("agent:alice--w1".into()),
                meta: Some(json!({ "pid": self_pid, "active_turn": true })),
                ..Default::default()
            },
        )
        .unwrap();
        let p_task = personal
            .node_put(
                &Caller::new("worker1"),
                NodePutReq {
                    id: Some("task:p-multi".into()),
                    tags: vec!["status:in_progress".into()],
                    body: json!({ "title": "personal task" }),
                    ..Default::default()
                },
            )
            .unwrap()
            .id;
        let t_task = team_a
            .node_put(
                &Caller::new("agent:alice--w1"),
                NodePutReq {
                    id: Some("task:t-multi".into()),
                    tags: vec!["status:in_progress".into()],
                    body: json!({ "title": "team task" }),
                    ..Default::default()
                },
            )
            .unwrap()
            .id;
        set_working_on(&personal, &Caller::new("worker1"), Some(&p_task)).unwrap();
        set_working_on(&team_a, &Caller::new("agent:alice--w1"), Some(&t_task)).unwrap();

        let mut ctx = Context::default();
        m1_3d1_attach_stores(
            &mut ctx,
            vec![
                ("personal", personal.clone(), "worker1", true, StoreMode::Rw, false),
                ("team-a", team_a.clone(), "agent:alice--w1", false, StoreMode::Rw, true),
            ],
        );
        let relay = attach_error_escalation(
            &mut ctx,
            Some(&support::wrap_test_store(personal.clone())),
            Some("worker1"),
            Some("worker"),
            Some("lead"),
        )
        .expect("multi-store relay");

        // Superseded on `personal`, owned on `team-a`: team-a fatal exit still reports while
        // personal fatal exit is skipped.
        let p_head = personal.head_seq().unwrap();
        let t_head = team_a.head_seq().unwrap();
        ctx.set_trusted(
            "turn_store",
            json!({
                "origin_alias": "team-a",
                "origin_profile": "shared",
                "allowed_read": ["team-a"],
                "allowed_write": ["team-a"],
            }),
        );
        ctx.dispatch_turn_event(Event::new("turn.start", json!({ "turn": 1 })), 1, &q, &stop)
            .await
            .unwrap();
        ctx.dispatch_turn_event(
            Event::new("turn.done", json!({ "turn": 1, "status": "error", "error": "TEAM_FATAL" })),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
        // Re-mark active_turn after turn.done cleared it so we verify notify_fatal_exit clears it.
        actor_patch_meta(
            &team_a,
            &Caller::new("agent:alice--w1"),
            "agent:alice--w1",
            [("active_turn".into(), Some(json!(true)))],
            None,
        )
        .unwrap();
        relay.notify_fatal_exit("TEAM_FATAL");
        assert!(
            team_a
                .events_since(t_head, Some(100))
                .unwrap()
                .iter()
                .any(|e| {
                    e.kind == "worker.error"
                        && e.payload["status"] == "fatal_exit"
                        && e.payload["error"] == "TEAM_FATAL"
                }),
            "owned team-a must still emit fatal_exit even when personal is superseded"
        );
        let team_after = actor_get(&team_a, "agent:alice--w1").unwrap().unwrap();
        assert!(team_after.working_on.is_none());
        assert!(team_after.meta.get("active_turn").is_none());
        assert_eq!(personal.head_seq().unwrap(), p_head);

        relay.notify_fatal_exit("PERSONAL_SUPERSEDED_FATAL");
        assert_eq!(
            personal.head_seq().unwrap(),
            p_head,
            "superseded personal must receive 0 writes on notify_fatal_exit"
        );
        let pers_after = actor_get(&personal, "worker1").unwrap().unwrap();
        assert_eq!(pers_after.working_on.as_deref(), Some("task:p-multi"));
        assert_eq!(pers_after.meta["active_turn"], json!(true));

        // Flip ownership: superseded on `team-a`, owned on `personal`.
        set_working_on(&team_a, &Caller::new("agent:alice--w1"), Some(&t_task)).unwrap();
        actor_patch_meta(
            &team_a,
            &Caller::new("agent:alice--w1"),
            "agent:alice--w1",
            [
                ("pid".into(), Some(json!(other_pid))),
                ("active_turn".into(), Some(json!(true))),
            ],
            None,
        )
        .unwrap();
        actor_patch_meta(
            &personal,
            &Caller::new("worker1"),
            "worker1",
            [("pid".into(), Some(json!(self_pid)))],
            None,
        )
        .unwrap();
        let t_head2 = team_a.head_seq().unwrap();
        ctx.dispatch_turn_event(Event::new("turn.start", json!({ "turn": 2 })), 2, &q, &stop)
            .await
            .unwrap();
        ctx.dispatch_turn_event(
            Event::new(
                "turn.done",
                json!({ "turn": 2, "status": "error", "error": "TEAM_SUPERSEDED_FATAL" }),
            ),
            2,
            &q,
            &stop,
        )
        .await
        .unwrap();
        actor_patch_meta(
            &team_a,
            &Caller::new("agent:alice--w1"),
            "agent:alice--w1",
            [("active_turn".into(), Some(json!(true)))],
            None,
        )
        .unwrap();
        let t_head_before_fatal = team_a.head_seq().unwrap();
        relay.notify_fatal_exit("TEAM_SUPERSEDED_FATAL");
        assert!(
            !team_a
                .events_since(t_head2, Some(100))
                .unwrap()
                .iter()
                .any(|e| {
                    e.kind == "worker.error"
                        && e.payload["status"] == "fatal_exit"
                        && e.payload["error"] == "TEAM_SUPERSEDED_FATAL"
                }),
            "superseded team-a must skip fatal_exit emission"
        );
        assert_eq!(team_a.head_seq().unwrap(), t_head_before_fatal);
        let team_kept = actor_get(&team_a, "agent:alice--w1").unwrap().unwrap();
        assert_eq!(team_kept.working_on.as_deref(), Some("task:t-multi"));
        assert_eq!(team_kept.meta["active_turn"], json!(true));

        let p_head2 = personal.head_seq().unwrap();
        relay.notify_fatal_exit("PERSONAL_OWNED_FATAL");
        assert!(
            personal
                .events_since(p_head2, Some(100))
                .unwrap()
                .iter()
                .any(|e| {
                    e.kind == "worker.error"
                        && e.payload["status"] == "fatal_exit"
                        && e.payload["error"] == "PERSONAL_OWNED_FATAL"
                }),
            "owned personal must still emit fatal_exit when team-a is superseded"
        );
        let pers_cleared = actor_get(&personal, "worker1").unwrap().unwrap();
        assert!(pers_cleared.working_on.is_none());
        assert!(pers_cleared.meta.get("active_turn").is_none());
    }
}

#[tokio::test]
async fn m4_3e_rebind_inproc_child_store_preserves_client_only_and_quota_meta() {
    use impromptu_store::adapter::StoreAccessMode as StoreMode;
    use impromptu_swarm::{AgentSpawnArgs, ChildSpec, InprocOptions, SpawnExtension};
    use std::collections::BTreeMap;

    const QUOTA_KEYS: [&str; 5] = [
        "quota_scope",
        "has_team_key",
        "is_team_runner",
        "controller_principal",
        "billing_scope",
    ];

    let tmp = TempDir::new().unwrap();
    let personal = m1_3d1_mem_store();
    let team_a = m1_3d1_mem_store();
    let personal_uid = personal.sync_meta().unwrap().store_uid;
    let team_a_uid = team_a.sync_meta().unwrap().store_uid;
    actor_upsert(
        &personal,
        &Caller::new("lead"),
        ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
    )
    .unwrap();
    actor_upsert(
        &team_a,
        &Caller::new("agent:alice--lead"),
        ActorUpsertReq { id: Some("agent:alice--lead".into()), ..Default::default() },
    )
    .unwrap();

    let mut parent = Context::default();
    m1_3d1_attach_stores(
        &mut parent,
        vec![
            ("personal", personal.clone(), "lead", true, StoreMode::Rw, false),
            ("team-a", team_a.clone(), "agent:alice--lead", false, StoreMode::Rw, true),
        ],
    );
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    parent.install(&spawn).unwrap();
    let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(personal.clone()), sh.clone()).with_store_host(support::test_swarm_store_host());
    ab_cfg.extra_stores = vec![support::wrap_test_store(team_a.clone())];
    parent.install(&ActorBridge::new(ab_cfg)).unwrap();

    let captured = Arc::new(Mutex::new(BTreeMap::<String, Value>::new()));
    let cap_c = Arc::clone(&captured);
    parent.on("inspect_quota", ["agent.message"], move |inp, _| {
        let cap_c = Arc::clone(&cap_c);
        async move {
            let c = inp.ctx.as_ref().expect("ctx");
            let me = c.trusted()["spawn_id"].as_str().unwrap().to_string();
            cap_c.lock().unwrap().insert(
                me,
                json!({
                    "stores": c.trusted().get("stores"),
                    "turn_store": c.trusted().get("turn_store"),
                }),
            );
            Ok(Output::default())
        }
    });

    let spawn_and_capture = |id: &str, caller: Context| {
        let sh = sh.clone();
        let captured = Arc::clone(&captured);
        let id = id.to_string();
        async move {
            sh.tool_spawn_with_ctx(
                AgentSpawnArgs {
                    target: Some(format!("inproc://{id}")),
                    prompt: Some("go".into()),
                    keep_alive: Some(false),
                    ..Default::default()
                },
                Some(&caller),
            )
            .await
            .unwrap_or_else(|e| panic!("spawn {id} failed: {e}"));
            assert!(
                wait_for(Duration::from_secs(5), || {
                    captured.lock().unwrap().contains_key(&id) && !sh.is_running(&id)
                })
                .await,
                "timed out waiting for {id}"
            );
            captured.lock().unwrap()[&id].clone()
        }
    };

    let team_scope = |extra: Value| {
        let mut sc = json!({
            "origin_alias": "team-a",
            "origin_uid": team_a_uid,
            "origin_profile": "shared",
            "origin_remote": true,
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
            "initiating_principal": "human:bob",
            "provenance": "request",
        });
        for (k, v) in extra.as_object().unwrap() {
            sc[k] = v.clone();
        }
        sc
    };

    // 1. team-a with omitted client_only resolves to true despite child primary=true, and
    //    preserves all 4 quota keys + derived billing_scope="team" on turn_store only.
    let mut c1 = parent.clone();
    let mut s1 = c1.trusted()["stores"].clone();
    let e1 = s1["team-a"].as_object_mut().unwrap();
    e1.remove("client_only");
    e1.insert("quota_scope".into(), json!("personal_capped"));
    e1.insert("has_team_key".into(), json!(true));
    e1.insert("is_team_runner".into(), json!(true));
    e1.insert("controller_principal".into(), json!(" human:alice "));
    c1.set_trusted("stores", s1);
    c1.set_trusted("turn_store", team_scope(json!({})));
    let r1 = spawn_and_capture("alice--q1", c1).await;
    assert_eq!(r1["stores"]["team-a"]["primary"], json!(true));
    assert_eq!(r1["stores"]["team-a"]["client_only"], json!(true));
    assert_eq!(r1["stores"]["team-a"]["quota_scope"], json!("personal_capped"));
    assert_eq!(r1["stores"]["team-a"]["has_team_key"], json!(true));
    assert_eq!(r1["stores"]["team-a"]["is_team_runner"], json!(true));
    assert_eq!(r1["stores"]["team-a"]["controller_principal"], json!("human:alice"));
    assert!(r1["stores"]["team-a"].get("billing_scope").is_none());
    assert_eq!(r1["turn_store"]["quota_scope"], json!("personal_capped"));
    assert_eq!(r1["turn_store"]["has_team_key"], json!(true));
    assert_eq!(r1["turn_store"]["is_team_runner"], json!(true));
    assert_eq!(r1["turn_store"]["controller_principal"], json!("human:alice"));
    assert_eq!(r1["turn_store"]["billing_scope"], json!("team"));

    // 2. team-a with explicit client_only=false, "personal" alias, has_team_key=false, and
    //    is_team_runner=true keeps client_only=false and derives billing_scope="team".
    let mut c2 = parent.clone();
    let mut s2 = c2.trusted()["stores"].clone();
    let e2 = s2["team-a"].as_object_mut().unwrap();
    e2.insert("client_only".into(), json!(false));
    e2.insert("quota_scope".into(), json!("personal"));
    e2.insert("has_team_key".into(), json!(false));
    e2.insert("is_team_runner".into(), json!(true));
    c2.set_trusted("stores", s2);
    c2.set_trusted("turn_store", team_scope(json!({})));
    let r2 = spawn_and_capture("alice--q2", c2).await;
    assert_eq!(r2["stores"]["team-a"]["client_only"], json!(false));
    assert_eq!(r2["stores"]["team-a"]["quota_scope"], json!("personal_unlimited"));
    assert_eq!(r2["stores"]["team-a"]["has_team_key"], json!(false));
    assert_eq!(r2["stores"]["team-a"]["is_team_runner"], json!(true));
    assert_eq!(r2["turn_store"]["billing_scope"], json!("team"));

    // 3. team-a with client_only=true and controller_principal only -> billing_scope="personal".
    let mut c3 = parent.clone();
    let mut s3 = c3.trusted()["stores"].clone();
    let e3 = s3["team-a"].as_object_mut().unwrap();
    e3.insert("client_only".into(), json!(true));
    e3.insert("controller_principal".into(), json!("human:alice"));
    c3.set_trusted("stores", s3);
    c3.set_trusted("turn_store", team_scope(json!({})));
    let r3 = spawn_and_capture("alice--q3", c3).await;
    assert_eq!(r3["stores"]["team-a"]["client_only"], json!(true));
    assert_eq!(r3["turn_store"]["controller_principal"], json!("human:alice"));
    assert_eq!(r3["turn_store"]["billing_scope"], json!("personal"));
    for k in ["quota_scope", "has_team_key", "is_team_runner"] {
        assert!(r3["stores"]["team-a"].get(k).is_none());
        assert!(r3["turn_store"].get(k).is_none());
    }

    // 4. Malformed non-null host values clamp fail-closed and ignore stale prior turn_store keys.
    let mut c4 = parent.clone();
    let mut s4 = c4.trusted()["stores"].clone();
    let e4 = s4["team-a"].as_object_mut().unwrap();
    e4.insert("client_only".into(), json!("false"));
    e4.insert("quota_scope".into(), json!("enterprise"));
    e4.insert("has_team_key".into(), json!("true"));
    e4.insert("is_team_runner".into(), json!("true"));
    e4.insert("controller_principal".into(), json!("agent:alice"));
    c4.set_trusted("stores", s4);
    c4.set_trusted(
        "turn_store",
        team_scope(json!({
            "quota_scope": "personal_unlimited",
            "has_team_key": true,
            "is_team_runner": true,
            "controller_principal": "human:eve",
            "billing_scope": "team",
        })),
    );
    let r4 = spawn_and_capture("alice--q4", c4).await;
    assert_eq!(r4["stores"]["team-a"]["client_only"], json!(true));
    for view in [&r4["stores"]["team-a"], &r4["turn_store"]] {
        assert_eq!(view["quota_scope"], json!("team_or_deny"));
        assert_eq!(view["has_team_key"], json!(false));
        assert!(view.get("is_team_runner").is_none());
        assert!(view.get("controller_principal").is_none());
    }
    assert_eq!(r4["turn_store"]["billing_scope"], json!("personal"));

    // 5. Null/false/empty-only quota fields omit all 5 keys (including billing_scope).
    let mut c5 = parent.clone();
    let mut s5 = c5.trusted()["stores"].clone();
    let e5 = s5["team-a"].as_object_mut().unwrap();
    e5.insert("quota_scope".into(), Value::Null);
    e5.insert("has_team_key".into(), Value::Null);
    e5.insert("is_team_runner".into(), json!(false));
    e5.insert("controller_principal".into(), json!(""));
    c5.set_trusted("stores", s5);
    c5.set_trusted("turn_store", team_scope(json!({})));
    let r5 = spawn_and_capture("alice--q5", c5).await;
    for k in QUOTA_KEYS {
        assert!(r5["stores"]["team-a"].get(k).is_none(), "stores leaked {k}: {r5}");
        assert!(r5["turn_store"].get(k).is_none(), "turn_store leaked {k}: {r5}");
    }

    // 6. Personal primary with client_only=true, has_team_key=true, is_team_runner=true:
    //    scoped drops is_team_runner and emits billing_scope="personal"; unscoped keeps None.
    let mut c6 = parent.clone();
    let mut s6 = c6.trusted()["stores"].clone();
    let e6 = s6["personal"].as_object_mut().unwrap();
    e6.insert("client_only".into(), json!(true));
    e6.insert("has_team_key".into(), json!(true));
    e6.insert("is_team_runner".into(), json!(true));
    e6.insert("controller_principal".into(), json!("human:alice"));
    c6.set_trusted("stores", s6);
    let c6_unscoped = c6.clone();
    c6.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "personal",
            "origin_uid": personal_uid,
            "origin_profile": "personal",
            "origin_remote": false,
            "allowed_read": ["personal", "team-a"],
            "allowed_write": ["personal"],
            "initiating_principal": "human:alice",
            "provenance": "directive",
        }),
    );
    let r6 = spawn_and_capture("p-q-scoped", c6).await;
    assert_eq!(r6["stores"]["personal"]["client_only"], json!(true));
    assert_eq!(r6["stores"]["personal"]["has_team_key"], json!(true));
    assert_eq!(r6["stores"]["personal"]["controller_principal"], json!("human:alice"));
    assert!(r6["stores"]["personal"].get("is_team_runner").is_none());
    assert_eq!(r6["turn_store"]["has_team_key"], json!(true));
    assert_eq!(r6["turn_store"]["controller_principal"], json!("human:alice"));
    assert!(r6["turn_store"].get("is_team_runner").is_none());
    assert_eq!(r6["turn_store"]["billing_scope"], json!("personal"));

    let r6_u = spawn_and_capture("p-q-unscoped", c6_unscoped).await;
    assert_eq!(r6_u["stores"]["personal"]["client_only"], json!(true));
    assert_eq!(r6_u["stores"]["personal"]["has_team_key"], json!(true));
    assert!(r6_u["stores"]["personal"].get("is_team_runner").is_none());
    assert!(r6_u["turn_store"].is_null(), "unscoped personal primary must keep turn_store None");

    // 7. Plain unscoped personal primary (client_only omitted) -> false, 0 quota keys, None;
    //    malformed non-bool client_only on personal primary fails closed to true.
    let mut c7 = parent.clone();
    let mut s7 = c7.trusted()["stores"].clone();
    s7["personal"].as_object_mut().unwrap().remove("client_only");
    c7.set_trusted("stores", s7);
    let r7 = spawn_and_capture("p-q-plain", c7).await;
    assert_eq!(r7["stores"]["personal"]["client_only"], json!(false));
    for k in QUOTA_KEYS {
        assert!(r7["stores"]["personal"].get(k).is_none(), "plain personal leaked {k}: {r7}");
    }
    assert!(r7["turn_store"].is_null());

    let mut c7_bad = parent.clone();
    let mut s7_bad = c7_bad.trusted()["stores"].clone();
    s7_bad["personal"]["client_only"] = json!("false");
    c7_bad.set_trusted("stores", s7_bad);
    let r7_bad = spawn_and_capture("p-q-bad-co", c7_bad).await;
    assert_eq!(r7_bad["stores"]["personal"]["client_only"], json!(true));
    assert!(r7_bad["turn_store"].is_null());

    // 8. Read-only personal primary forces client_only=true even if entry says false.
    let ro_st = m1_3d1_mem_store();
    let mut ro_child = Context::default();
    m1_3d1_attach_stores(
        &mut ro_child,
        vec![("personal", ro_st.clone(), "lead", true, StoreMode::Ro, false)],
    );
    let mut ro_stores = ro_child.trusted()["stores"].clone();
    ro_stores["personal"]["client_only"] = json!(false);
    ro_child.set_trusted("stores", ro_stores);
    let ro_sp = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        cwd: tmp.path().to_path_buf(),
        ..SpawnConfig::default()
    });
    let ro_br = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(ro_st), ro_sp.handle()).with_store_host(support::test_swarm_store_host()));
    let ro_cancel = tokio_util::sync::CancellationToken::new();
    SpawnExtension::attach_inproc_child(
        &ro_br,
        "lead",
        &ChildSpec {
            target: "inproc://ro-q".into(),
            principal: "ro-q".into(),
            ..Default::default()
        },
        &InprocOptions::default(),
        &mut ro_child,
        &ro_cancel,
    )
    .await
    .unwrap();
    assert_eq!(ro_child.trusted()["stores"]["personal"]["client_only"], json!(true));
    assert!(!ro_child.trusted().contains_key("turn_store"));

    sh.shutdown_all().await;
}
