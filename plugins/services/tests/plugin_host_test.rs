use impromptu_core::plugin::PluginSpec;
use impromptu_core::Event;
use impromptu_services::plugin_host::{
    DesiredPluginEntry,
    DesiredPluginSource,
    EmitSink,
    PluginHost,
    PluginHostConfig,
    PluginRunState,
    PluginRuntimeStatus,
};
use impromptu_services::plugin_bridge::{
    emit_plugin_event, emit_plugin_status_event, ensure_plugin_tables, list_plugins,
    plugin_host_lock_path, set_plugin_enabled, spawn_plugins_table_watcher, upsert_plugin_spec,
    StorePluginBridge, PLUGIN_STATUS_EVENT_KIND,
};
use impromptu_store::{Caller, Store};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct StoreDesiredSource {
    store: Store,
    require_table_cap: bool,
}

impl DesiredPluginSource for StoreDesiredSource {
    fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
        Ok(list_plugins(&self.store)?
            .into_iter()
            .map(|row| DesiredPluginEntry {
                name: row.name.clone(),
                path: PathBuf::from(&row.path),
                enabled: row.enabled,
                removed: row.removed,
                source: row.source.clone(),
            })
            .collect())
    }

    fn ensure_tables(&self, spec: &PluginSpec) -> Result<(), String> {
        ensure_plugin_tables(&self.store, std::slice::from_ref(spec), self.require_table_cap)
    }
}

struct StoreEmitSink {
    store: Store,
}

impl EmitSink for StoreEmitSink {
    fn emit_plugin_event(&self, plugin: &str, event: Event) -> Result<(), String> {
        emit_plugin_event(&self.store, plugin, &event.kind, "human", event.payload).map(|_| ())
    }

    fn emit_status(&self, status: &PluginRuntimeStatus) -> Result<(), String> {
        let payload = serde_json::to_value(status).map_err(|e| e.to_string())?;
        emit_plugin_status_event(&self.store, payload).map(|_| ())
    }
}

fn write_executable(path: &Path, body: &str) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(path, body.as_bytes()).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

fn write_file(path: &Path, body: &str) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(path, body.as_bytes()).unwrap();
}

fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success())
}

async fn wait_until<F>(timeout: Duration, mut pred: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if pred() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn build_store_host(
    store: &Store,
    cfg: PluginHostConfig,
) -> (Arc<PluginHost>, Arc<StorePluginBridge>) {
    let bridge = Arc::new(StorePluginBridge::default());
    bridge.attach(store, "plugin-host", &[], &[], &[]).unwrap();
    let desired = Arc::new(StoreDesiredSource { store: store.clone(), require_table_cap: false });
    let sink = Arc::new(StoreEmitSink { store: store.clone() });
    let host = Arc::new(PluginHost::new(cfg, desired, sink, Some(bridge.clone())));
    (host, bridge)
}

#[tokio::test]
async fn reconciler_enable_emit_disable_sigterm_and_pgid_cleanup() {
    let dir = TempDir::new().unwrap();
    let store_path = dir.path().join("store.db");
    let store = impromptu_store::open_store_path(&store_path).unwrap();
    let pdir = dir.path().join("plugs/demo");
    let pid_file = dir.path().join("demo.pid");
    let bg_pid_file = dir.path().join("bg.pid");
    let sigterm_file = dir.path().join("got.sigterm");
    let env_file = dir.path().join("child.env");

    write_executable(
        &pdir.join("run.sh"),
        &format!(
            r#"#!/bin/sh
echo "$$" > "{pid_file}"
sleep 60 &
echo "$!" > "{bg_pid_file}"
printf 'IMP_STORE_PATH=%s\nOPENAI_API_KEY=%s\n' "$IMP_STORE_PATH" "$OPENAI_API_KEY" > "{env_file}"
trap 'touch "{sigterm_file}"; exit 0' TERM
# Ignore stdin Shutdown frame so host escalates to SIGTERM on disable.
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"demo","events":[],"tools":[]}}}}\n' "$id"
      printf '{{"jsonrpc":"2.0","method":"event/emit","params":{{"kind":"plugin.ping","payload":{{"msg":"live-emit"}}}}}}\n'
      ;;
  esac
done
"#,
            pid_file = pid_file.display(),
            bg_pid_file = bg_pid_file.display(),
            env_file = env_file.display(),
            sigterm_file = sigterm_file.display(),
        ),
    );
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"demo\"\ncmd = [\"/bin/sh\", \"run.sh\"]\nhandshake = true\n",
    );

    let cfg = dir.path().join("config.toml");
    write_file(
        &cfg,
        &format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.demo]\nallow = [\"events.emit\"]\n",
            pdir.display()
        ),
    );

    // Seed plugin disabled first.
    let spec = impromptu_core::plugin::load_spec_from_path(&pdir, Some(&cfg)).unwrap();
    let caller = Caller::new("human:owner");
    upsert_plugin_spec(&store, &caller, &spec, "ui").unwrap();
    set_plugin_enabled(&store, &caller, "demo", Some(false)).unwrap();

    // Set a sensitive var in parent env to prove scrub_child_env strips it.
    std::env::set_var("OPENAI_API_KEY", "sk-test-secret");

    let mut host_cfg = PluginHostConfig {
        cfg_path: Some(cfg.clone()),
        lock_path: plugin_host_lock_path(&store),
        shutdown_grace: Duration::from_millis(80),
        term_grace: Duration::from_millis(500),
        tick_interval: Duration::from_millis(500),
        ..Default::default()
    };
    host_cfg.extra_env.insert("IMP_STORE_PATH".into(), store_path.display().to_string());

    let (host, _) = build_store_host(&store, host_cfg);
    let mut status_rx = host.subscribe_status();
    let stop = CancellationToken::new();
    let _watcher = spawn_plugins_table_watcher(&store, host.wake_handle(), stop.clone()).unwrap();
    let loop_task = host.spawn_loop(stop.clone());

    assert!(
        wait_until(Duration::from_secs(2), || {
            host.statuses().get("demo").is_some_and(|s| s.state == PluginRunState::Stopped)
        })
        .await
    );
    assert!(!pid_file.exists());
    let gen_before_enable = *status_rx.borrow();

    // Enable plugin -> Store watcher triggers live spawn + EmitInbox drain into Store.events.
    set_plugin_enabled(&store, &caller, "demo", Some(true)).unwrap();
    assert!(
        wait_until(Duration::from_secs(3), || {
            host.status("demo")
                .is_some_and(|s| s.state == PluginRunState::Running && s.pid.is_some())
        })
        .await
    );
    assert!(status_rx.has_changed().unwrap_or(false));
    assert!(*status_rx.borrow_and_update() > gen_before_enable);

    let st = host.status("demo").unwrap();
    assert_eq!(st.state, PluginRunState::Running);
    assert!(st.pid.is_some());
    assert!(st.pgid.is_some());

    // Wait for both emitted plugin.ping event and plugin.status events in Store.
    assert!(
        wait_until(Duration::from_secs(3), || {
            store.events_since(0, None).is_ok_and(|evs| {
                evs.iter().any(|e| e.kind == "plugin.ping" && e.payload["msg"] == "live-emit")
                    && evs.iter().any(|e| {
                        e.kind == PLUGIN_STATUS_EVENT_KIND
                            && e.payload["name"] == "demo"
                            && e.payload["state"] == "running"
                    })
            })
        })
        .await
    );

    assert!(wait_until(Duration::from_secs(2), || env_file.exists() && bg_pid_file.exists()).await);
    let env_txt = fs::read_to_string(&env_file).unwrap();
    assert!(env_txt.contains(&format!("IMP_STORE_PATH={}", store_path.display())));
    assert!(env_txt.contains("OPENAI_API_KEY=\n"));

    let bg_pid: u32 = fs::read_to_string(&bg_pid_file).unwrap().trim().parse().unwrap();
    let main_pid = st.pid.unwrap();
    assert!(pid_alive(main_pid));

    // Disable -> Shutdown grace -> SIGTERM -> exits cleanly.
    set_plugin_enabled(&store, &caller, "demo", Some(false)).unwrap();
    assert!(
        wait_until(Duration::from_secs(3), || {
            host.status("demo").is_some_and(|s| s.state == PluginRunState::Stopped)
        })
        .await
    );
    assert!(sigterm_file.exists());
    assert!(
        wait_until(Duration::from_secs(2), || !pid_alive(main_pid) && !pid_alive(bg_pid)).await
    );
    stop.cancel();
    let _ = loop_task.await;
}

#[tokio::test]
async fn reconciler_sigterm_to_sigkill_escalation_reaps_pgid() {
    let dir = TempDir::new().unwrap();
    let store = impromptu_store::in_memory_store();
    let pdir = dir.path().join("plugs/stubborn");
    let bg_pid_file = dir.path().join("stubborn_bg.pid");

    write_executable(
        &pdir.join("stubborn.sh"),
        &format!(
            r#"#!/bin/sh
trap '' TERM
sleep 60 &
echo "$!" > "{}"
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"stubborn"}}}}\n' "$id"
      ;;
  esac
done
"#,
            bg_pid_file.display()
        ),
    );
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"stubborn\"\ncmd = [\"/bin/sh\", \"stubborn.sh\"]\nhandshake = true\n",
    );

    let spec = impromptu_core::plugin::load_spec_from_path(&pdir, None).unwrap();
    let caller = Caller::new("human:owner");
    upsert_plugin_spec(&store, &caller, &spec, "ui").unwrap();

    let host_cfg = PluginHostConfig {
        shutdown_grace: Duration::from_millis(50),
        term_grace: Duration::from_millis(80),
        tick_interval: Duration::from_millis(500),
        ..Default::default()
    };
    let (host, _) = build_store_host(&store, host_cfg);
    host.reconcile_once().await.unwrap();

    let st = host.status("stubborn").unwrap();
    assert_eq!(st.state, PluginRunState::Running);
    let main_pid = st.pid.unwrap();
    assert!(wait_until(Duration::from_secs(2), || bg_pid_file.exists()).await);
    let bg_pid: u32 = fs::read_to_string(&bg_pid_file).unwrap().trim().parse().unwrap();
    assert!(pid_alive(main_pid));
    assert!(pid_alive(bg_pid));

    // Disable -> Shutdown -> SIGTERM (ignored) -> SIGKILL on -pgid kills both main + grandchild!
    set_plugin_enabled(&store, &caller, "stubborn", Some(false)).unwrap();
    host.reconcile_once().await.unwrap();

    assert_eq!(host.status("stubborn").unwrap().state, PluginRunState::Stopped);
    assert!(
        wait_until(Duration::from_secs(2), || !pid_alive(main_pid) && !pid_alive(bg_pid)).await
    );
}

#[tokio::test]
async fn reconciler_crash_stderr_capture_exponential_backoff_and_latch() {
    let dir = TempDir::new().unwrap();
    let store = impromptu_store::in_memory_store();
    let pdir = dir.path().join("plugs/crasher");
    let count_file = dir.path().join("starts.txt");

    write_executable(
        &pdir.join("crash.sh"),
        &format!(
            r#"#!/bin/sh
echo x >> "{}"
echo "preflight line 1" >&2
echo "missing required space configuration" >&2
exit 42
"#,
            count_file.display()
        ),
    );
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"crasher\"\ncmd = [\"/bin/sh\", \"crash.sh\"]\nhandshake = true\n",
    );

    let spec = impromptu_core::plugin::load_spec_from_path(&pdir, None).unwrap();
    upsert_plugin_spec(&store, &Caller::new("human:owner"), &spec, "ui").unwrap();

    let host_cfg = PluginHostConfig {
        backoff_base: Duration::from_millis(20),
        backoff_cap: Duration::from_millis(60),
        max_rapid_crashes: 5,
        tick_interval: Duration::from_millis(30),
        ..Default::default()
    };
    let (host, _) = build_store_host(&store, host_cfg);
    let stop = CancellationToken::new();
    let loop_task = host.spawn_loop(stop.clone());

    assert!(
        wait_until(Duration::from_secs(5), || {
            host.status("crasher").is_some_and(|s| {
                s.state == PluginRunState::Error
                    && s.restarts == 6
                    && s.last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("auto-restart paused after 5 rapid crashes"))
            })
        })
        .await
    );

    let st = host.status("crasher").unwrap();
    let err_msg = st.last_error.as_deref().unwrap();
    assert!(err_msg.contains("missing required space configuration"), "err: {err_msg}");
    assert!(!err_msg.contains("OOP"), "must avoid OOP wording: {err_msg}");

    let count_after_latch = fs::read_to_string(&count_file).unwrap().lines().count();
    assert_eq!(count_after_latch, 6);
    // Ensure latched state stays paused across additional ticks.
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 6);

    // Explicit restart_plugin clears the latch and retries once more.
    host.restart_plugin("crasher");
    assert!(
        wait_until(Duration::from_secs(2), || {
            fs::read_to_string(&count_file).unwrap().lines().count() > 6
        })
        .await
    );

    stop.cancel();
    let _ = loop_task.await;
}

#[tokio::test]
async fn reconciler_spec_change_restarts_with_new_spec_hash() {
    let dir = TempDir::new().unwrap();
    let store = impromptu_store::in_memory_store();
    let pdir = dir.path().join("plugs/reconf");
    let marker_file = dir.path().join("val.txt");

    write_executable(
        &pdir.join("run.sh"),
        &format!(
            r#"#!/bin/sh
echo "$MY_VAL" > "{}"
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*) id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'); printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"reconf"}}}}\n' "$id" ;;
    *'"method":"plugin/shutdown"'*) exit 0 ;;
  esac
done
"#,
            marker_file.display()
        ),
    );
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"reconf\"\ncmd = [\"/bin/sh\", \"run.sh\"]\nhandshake = true\n[env]\nMY_VAL = \"v1\"\n",
    );

    let spec = impromptu_core::plugin::load_spec_from_path(&pdir, None).unwrap();
    upsert_plugin_spec(&store, &Caller::new("human:owner"), &spec, "ui").unwrap();

    let host_cfg =
        PluginHostConfig { tick_interval: Duration::from_secs(30), ..Default::default() };
    let (host, _) = build_store_host(&store, host_cfg);
    let stop = CancellationToken::new();
    let loop_task = host.spawn_loop(stop.clone());
    assert!(
        wait_until(Duration::from_secs(2), || {
            host.status("reconf").is_some_and(|s| s.state == PluginRunState::Running)
                && fs::read_to_string(&marker_file).is_ok_and(|s| s.trim() == "v1")
        })
        .await
    );
    let st1 = host.status("reconf").unwrap();

    // Modify plugin.toml env -> spec_hash changes -> notify_reconcile wakes loop immediately.
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"reconf\"\ncmd = [\"/bin/sh\", \"run.sh\"]\nhandshake = true\n[env]\nMY_VAL = \"v2\"\n",
    );
    host.notify_reconcile();
    assert!(
        wait_until(Duration::from_secs(2), || {
            host.status("reconf")
                .is_some_and(|s| s.state == PluginRunState::Running && s.spec_hash != st1.spec_hash)
                && fs::read_to_string(&marker_file).is_ok_and(|s| s.trim() == "v2")
        })
        .await
    );
    let st2 = host.status("reconf").unwrap();
    assert_ne!(st1.pid, st2.pid);

    stop.cancel();
    let _ = loop_task.await;
}

#[tokio::test]
async fn advisory_lock_prevents_double_spawn_and_exposes_lock_held() {
    let dir = TempDir::new().unwrap();
    let store_path = dir.path().join("shared.db");
    let store = impromptu_store::open_store_path(&store_path).unwrap();
    let pdir = dir.path().join("plugs/singleton");
    let starts_file = dir.path().join("singleton_starts.txt");

    write_executable(
        &pdir.join("run.sh"),
        &format!(
            r#"#!/bin/sh
echo start >> "{}"
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*) id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'); printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"singleton"}}}}\n' "$id" ;;
    *'"method":"plugin/shutdown"'*) exit 0 ;;
  esac
done
"#,
            starts_file.display()
        ),
    );
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"singleton\"\ncmd = [\"/bin/sh\", \"run.sh\"]\nhandshake = true\n",
    );
    let spec = impromptu_core::plugin::load_spec_from_path(&pdir, None).unwrap();
    upsert_plugin_spec(&store, &Caller::new("human:owner"), &spec, "ui").unwrap();

    let lock_path = plugin_host_lock_path(&store).unwrap();
    let cfg1 = PluginHostConfig { lock_path: Some(lock_path.clone()), ..Default::default() };
    let cfg2 = PluginHostConfig { lock_path: Some(lock_path), ..Default::default() };

    let (host1, _) = build_store_host(&store, cfg1);
    let (host2, _) = build_store_host(&store, cfg2);

    host1.reconcile_once().await.unwrap();
    assert!(host1.owns_lock());
    assert!(!host1.lock_held());
    assert_eq!(host1.status("singleton").unwrap().state, PluginRunState::Running);

    host2.reconcile_once().await.unwrap();
    assert!(!host2.owns_lock());
    assert!(host2.lock_held());
    let st2 = host2.status("singleton").unwrap();
    assert_eq!(st2.state, PluginRunState::Stopped);
    assert!(st2.lock_held);
    assert_eq!(fs::read_to_string(&starts_file).unwrap().lines().count(), 1);

    // Once host1 shuts down and drops its flock, host2 acquires ownership on reconcile.
    host1.shutdown().await;
    host2.reconcile_once().await.unwrap();
    assert!(host2.owns_lock());
    assert!(!host2.lock_held());
    assert_eq!(host2.status("singleton").unwrap().state, PluginRunState::Running);
    assert_eq!(fs::read_to_string(&starts_file).unwrap().lines().count(), 2);

    host2.shutdown().await;
}

#[tokio::test]
async fn static_only_plugin_without_cmd_marks_running_and_stopped() {
    let dir = TempDir::new().unwrap();
    let store = impromptu_store::in_memory_store();
    let pdir = dir.path().join("plugs/static_ui");
    write_file(&pdir.join("widget.js"), "export default {};\n");
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"static_ui\"\n[[widgets]]\nkind = \"panel\"\ntitle = \"Panel\"\nentry = \"widget.js\"\n",
    );

    let spec = impromptu_core::plugin::load_spec_from_path(&pdir, None).unwrap();
    let caller = Caller::new("human:owner");
    upsert_plugin_spec(&store, &caller, &spec, "ui").unwrap();

    let (host, _) = build_store_host(&store, PluginHostConfig::default());
    host.reconcile_once().await.unwrap();
    let st = host.status("static_ui").unwrap();
    assert_eq!(st.state, PluginRunState::Running);
    assert_eq!(st.pid, None);

    set_plugin_enabled(&store, &caller, "static_ui", Some(false)).unwrap();
    host.reconcile_once().await.unwrap();
    assert_eq!(host.status("static_ui").unwrap().state, PluginRunState::Stopped);
}

#[tokio::test]
async fn reconciler_mid_run_crash_captures_exit_status_and_stderr() {
    let dir = TempDir::new().unwrap();
    let store = impromptu_store::in_memory_store();
    let pdir = dir.path().join("plugs/midcrash");

    write_executable(
        &pdir.join("run.sh"),
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"midcrash"}}\n' "$id"
      echo "runtime panic: upstream token revoked" >&2
      exit 7
      ;;
  esac
done
"#,
    );
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"midcrash\"\ncmd = [\"/bin/sh\", \"run.sh\"]\nhandshake = true\n",
    );

    let spec = impromptu_core::plugin::load_spec_from_path(&pdir, None).unwrap();
    upsert_plugin_spec(&store, &Caller::new("human:owner"), &spec, "ui").unwrap();

    let host_cfg = PluginHostConfig {
        backoff_base: Duration::from_secs(10),
        backoff_cap: Duration::from_secs(16),
        tick_interval: Duration::from_millis(200),
        ..Default::default()
    };
    let (host, _) = build_store_host(&store, host_cfg);
    let stop = CancellationToken::new();
    let loop_task = host.spawn_loop(stop.clone());

    assert!(
        wait_until(Duration::from_secs(3), || {
            host.status("midcrash").is_some_and(|s| {
                s.state == PluginRunState::Error
                    && s.restarts == 1
                    && s.last_error.as_deref().is_some_and(|e| {
                        e.contains("exited with status 7")
                            && e.contains("runtime panic: upstream token revoked")
                    })
            })
        })
        .await
    );

    stop.cancel();
    let _ = loop_task.await;
}

#[tokio::test]
async fn restart_plugin_replaces_running_pid() {
    let dir = TempDir::new().unwrap();
    let store = impromptu_store::in_memory_store();
    let pdir = dir.path().join("plugs/restarter");

    write_executable(
        &pdir.join("run.sh"),
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*) id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'); printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"restarter"}}\n' "$id" ;;
    *'"method":"plugin/shutdown"'*) exit 0 ;;
  esac
done
"#,
    );
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"restarter\"\ncmd = [\"/bin/sh\", \"run.sh\"]\nhandshake = true\n",
    );

    let spec = impromptu_core::plugin::load_spec_from_path(&pdir, None).unwrap();
    upsert_plugin_spec(&store, &Caller::new("human:owner"), &spec, "ui").unwrap();

    let host_cfg =
        PluginHostConfig { tick_interval: Duration::from_secs(30), ..Default::default() };
    let (host, _) = build_store_host(&store, host_cfg);
    let stop = CancellationToken::new();
    let loop_task = host.spawn_loop(stop.clone());

    assert!(
        wait_until(Duration::from_secs(2), || {
            host.status("restarter")
                .is_some_and(|s| s.state == PluginRunState::Running && s.pid.is_some())
        })
        .await
    );
    let pid1 = host.status("restarter").unwrap().pid.unwrap();
    assert!(pid_alive(pid1));

    // Calling restart_plugin on a Running plugin replaces its process with a new PID.
    host.restart_plugin("restarter");
    assert!(
        wait_until(Duration::from_secs(3), || {
            host.status("restarter").is_some_and(|s| {
                s.state == PluginRunState::Running && s.pid.is_some_and(|p| p != pid1)
            })
        })
        .await
    );
    assert!(wait_until(Duration::from_secs(2), || !pid_alive(pid1)).await);

    stop.cancel();
    let _ = loop_task.await;
}

#[tokio::test]
async fn graceful_shutdown_kills_detached_stdio_grandchild_in_pgid() {
    let dir = TempDir::new().unwrap();
    let store = impromptu_store::in_memory_store();
    let pdir = dir.path().join("plugs/graceful_bg");
    let bg_pid_file = dir.path().join("graceful_bg.pid");

    write_executable(
        &pdir.join("run.sh"),
        &format!(
            r#"#!/bin/sh
# Redirect stdio to /dev/null so stdout/stderr reach EOF as soon as main exits.
sleep 60 </dev/null >/dev/null 2>&1 &
echo "$!" > "{}"
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*) id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'); printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"graceful_bg"}}}}\n' "$id" ;;
    *'"method":"plugin/shutdown"'*) exit 0 ;;
  esac
done
"#,
            bg_pid_file.display()
        ),
    );
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"graceful_bg\"\ncmd = [\"/bin/sh\", \"run.sh\"]\nhandshake = true\n",
    );

    let spec = impromptu_core::plugin::load_spec_from_path(&pdir, None).unwrap();
    let caller = Caller::new("human:owner");
    upsert_plugin_spec(&store, &caller, &spec, "ui").unwrap();

    let host_cfg = PluginHostConfig {
        shutdown_grace: Duration::from_millis(200),
        term_grace: Duration::from_millis(300),
        ..Default::default()
    };
    let (host, _) = build_store_host(&store, host_cfg);
    host.reconcile_once().await.unwrap();
    let main_pid = host.status("graceful_bg").unwrap().pid.unwrap();
    assert!(wait_until(Duration::from_secs(2), || bg_pid_file.exists()).await);
    let bg_pid: u32 = fs::read_to_string(&bg_pid_file).unwrap().trim().parse().unwrap();
    assert!(pid_alive(bg_pid));

    // Main exits 0 immediately on Shutdown (closing stdout/stderr); host must still kill bg_pid.
    set_plugin_enabled(&store, &caller, "graceful_bg", Some(false)).unwrap();
    host.reconcile_once().await.unwrap();
    assert_eq!(host.status("graceful_bg").unwrap().state, PluginRunState::Stopped);
    assert!(
        wait_until(Duration::from_secs(2), || !pid_alive(main_pid) && !pid_alive(bg_pid)).await
    );
}

#[tokio::test]
async fn spec_name_mismatch_errors_and_relative_cwd_exe_validated() {
    let dir = TempDir::new().unwrap();
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("human:owner");

    // 1. Manifest inside subdir cwd with relative exe path `./bin/run.sh` succeeds.
    let pdir = dir.path().join("plugs/relcwd");
    write_executable(
        &pdir.join("sub/bin/run.sh"),
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*) id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'); printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"relcwd"}}\n' "$id" ;;
    *'"method":"plugin/shutdown"'*) exit 0 ;;
  esac
done
"#,
    );
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"relcwd\"\ncwd = \"sub\"\ncmd = [\"./bin/run.sh\"]\nhandshake = true\n",
    );
    let spec = impromptu_core::plugin::load_spec_from_path(&pdir, None).unwrap();
    upsert_plugin_spec(&store, &caller, &spec, "ui").unwrap();

    let (host, _) = build_store_host(&store, PluginHostConfig::default());
    host.reconcile_once().await.unwrap();
    assert_eq!(host.status("relcwd").unwrap().state, PluginRunState::Running);

    // 2. Parent-relative exe `../top.sh` from `cwd = "sub"` inside `root_dir` succeeds.
    write_executable(
        &pdir.join("top.sh"),
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*) id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'); printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"relcwd"}}\n' "$id" ;;
    *'"method":"plugin/shutdown"'*) exit 0 ;;
  esac
done
"#,
    );
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"relcwd\"\ncwd = \"sub\"\ncmd = [\"../top.sh\"]\nhandshake = true\n",
    );
    host.reconcile_once().await.unwrap();
    assert_eq!(host.status("relcwd").unwrap().state, PluginRunState::Running);

    // 3. Symlink under `cwd = "sub"` escaping `root_dir` is rejected cleanly.
    std::os::unix::fs::symlink("/bin/sh", pdir.join("sub/bin/evil.sh")).unwrap();
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"relcwd\"\ncwd = \"sub\"\ncmd = [\"./bin/evil.sh\"]\nhandshake = true\n",
    );
    host.reconcile_once().await.unwrap();
    let st_sym = host.status("relcwd").unwrap();
    assert_eq!(st_sym.state, PluginRunState::Error);
    assert!(st_sym.last_error.as_deref().is_some_and(|e| e.contains("escapes root")));

    // 4. Relative exe escaping root_dir via `..` from cwd is rejected cleanly.
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"relcwd\"\ncwd = \"sub\"\ncmd = [\"../../outside.sh\"]\nhandshake = true\n",
    );
    host.reconcile_once().await.unwrap();
    let st_esc = host.status("relcwd").unwrap();
    assert_eq!(st_esc.state, PluginRunState::Error);
    assert!(st_esc.last_error.as_deref().is_some_and(|e| e.contains("escapes root")));

    // 5. Manifest name edited to mismatch registry entry.name surfaces Error without spawn loop.
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"renamed_on_disk\"\ncwd = \"sub\"\ncmd = [\"./bin/run.sh\"]\nhandshake = true\n",
    );
    host.reconcile_once().await.unwrap();
    let st_mis = host.status("relcwd").unwrap();
    assert_eq!(st_mis.state, PluginRunState::Error);
    assert!(st_mis
        .last_error
        .as_deref()
        .is_some_and(|e| e.contains("does not match registry name 'relcwd'")));
    assert!(host.status("renamed_on_disk").is_none());

    host.shutdown().await;
}

#[tokio::test]
async fn default_enabled_false_seeds_disabled_and_dispatch_widget_action_reuses_host_child() {
    let dir = TempDir::new().unwrap();
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("human:owner");

    // 1. default_enabled = false in plugin.toml seeds enabled=false from both config and roots.
    let p_off = dir.path().join("plugs/opt_off");
    write_file(
        &p_off.join("plugin.toml"),
        "name = \"opt_off\"\ndefault_enabled = false\n",
    );
    let discovered =
        impromptu_core::plugin::discover_config_and_root_plugins(None, std::slice::from_ref(&p_off))
            .unwrap();
    assert_eq!(discovered.len(), 1);
    assert!(!discovered[0].1);

    // 2. PluginHost::dispatch_widget_action dispatches to the live host-managed child.
    let p_act = dir.path().join("plugs/wact");
    let pid_log = dir.path().join("wact_pids.txt");
    write_executable(
        &p_act.join("run.sh"),
        &format!(
            r#"#!/bin/sh
echo $$ >> "{}"
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"wact","widgets":[{{"kind":"panel","title":"Panel"}}]}}}}\n' "$id"
      ;;
    *'"method":"widget/action"'*)
      id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true,"state":{{"pid":%s}}}}}}\n' "$id" "$$"
      ;;
    *'"method":"plugin/shutdown"'*)
      exit 0
      ;;
  esac
done
"#,
            pid_log.display()
        ),
    );
    write_file(
        &p_act.join("plugin.toml"),
        "name = \"wact\"\ncmd = [\"/bin/sh\", \"run.sh\"]\nhandshake = true\n[[widgets]]\nkind = \"panel\"\ntitle = \"Panel\"\n",
    );
    let spec = impromptu_core::plugin::load_spec_from_path(&p_act, None).unwrap();
    upsert_plugin_spec(&store, &caller, &spec, "ui").unwrap();

    let (host, _) = build_store_host(&store, PluginHostConfig::default());
    host.reconcile_once().await.unwrap();
    let st = host.status("wact").unwrap();
    assert_eq!(st.state, PluginRunState::Running);
    let res = host.dispatch_widget_action("wact", "panel", "ping", serde_json::json!({"k": 1}))
        .await
        .unwrap();
    assert!(res.ok);
    assert_eq!(res.state.unwrap()["pid"], serde_json::json!(st.pid.unwrap()));
    assert_eq!(fs::read_to_string(&pid_log).unwrap().lines().count(), 1);

    host.shutdown().await;
}

#[tokio::test]
async fn plugin_host_attach_store_auto_migrates_declared_tables() {
    let dir = TempDir::new().unwrap();
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("human:owner");

    let p_tel = dir.path().join("plugs/telemetry");
    write_file(
        &p_tel.join("plugin.toml"),
        r#"name = "telemetry"
cmd = ["/bin/true"]
[capabilities]
allow = ["tables"]
[[tables]]
name = "usage"
primary_key = "id"
versioned = false
[[tables.columns]]
name = "id"
type = "text"
[[tables.columns]]
name = "ts_ms"
type = "int"
[[tables.indexes]]
name = "idx_usage_ts"
columns = ["ts_ms", "id"]
"#,
    );
    let spec = impromptu_core::plugin::load_spec_from_path(&p_tel, None).unwrap();
    upsert_plugin_spec(&store, &caller, &spec, "ui").unwrap();

    let (host, bridge) = build_store_host(&store, PluginHostConfig::default());
    host.attach_store(bridge.as_ref()).unwrap();

    use impromptu_core::plugin::PluginStoreBridge as _;
    let put = bridge
        .call_rpc(
            "telemetry",
            "store/table_put",
            serde_json::json!({
                "table": "usage",
                "row": {"id": "u1", "ts_ms": 12345}
            }),
        )
        .unwrap();
    assert_eq!(put["row"]["columns"]["id"], "u1");
    assert_eq!(put["row"]["columns"]["ts_ms"], 12345);

    // Duplicate table ownership across two active plugins is rejected by attach_store.
    let p_dup = dir.path().join("plugs/dup");
    write_file(
        &p_dup.join("plugin.toml"),
        "name = \"dup\"\ncmd = [\"/bin/true\"]\n[capabilities]\nallow = [\"tables\"]\n[[tables]]\nname = \"usage\"\nprimary_key = \"id\"\n[[tables.columns]]\nname = \"id\"\ntype = \"text\"\n",
    );
    let dup_spec = impromptu_core::plugin::load_spec_from_path(&p_dup, None).unwrap();
    upsert_plugin_spec(&store, &caller, &dup_spec, "ui").unwrap();
    assert!(host.attach_store(bridge.as_ref()).is_err());
}

#[test]
fn rpc_plugin_store_bridge_enforces_reserved_tables_and_routes_rpc() {
    use impromptu_core::plugin::{PluginStoreBridge, TableColDecl, TableDecl};
    use impromptu_store::rpc::{METHOD_STORE_ENSURE_TABLES, METHOD_STORE_TABLE_GET};
    use impromptu_services::plugin_bridge::RpcPluginStoreBridge;
    use impromptu_store::Store;
    use serde_json::json;
    let bridge = RpcPluginStoreBridge::default();
    let reserved = TableDecl {
        name: "nodes".into(),
        primary_key: "id".into(),
        columns: vec![TableColDecl {
            name: "id".into(),
            ty: "text".into(),
            nullable: false,
        }],
        indexes: Vec::new(),
        versioned: true,
        file: None,
    };
    let decl = TableDecl {
        name: "proto_items".into(),
        primary_key: "id".into(),
        columns: vec![TableColDecl {
            name: "id".into(),
            ty: "text".into(),
            nullable: false,
        }],
        indexes: Vec::new(),
        versioned: true,
        file: None,
    };
    bridge
        .attach(
            &Store::noop(),
            "tester",
            &[("demo".into(), vec![decl.clone()])],
            &[],
            &[],
        )
        .unwrap();
    assert!(bridge.ensure_tables("demo", &[reserved]).is_err());

    let ok = bridge
        .call_rpc(
            "demo",
            METHOD_STORE_ENSURE_TABLES,
            json!({ "tables": [decl] }),
        )
        .unwrap();
    assert_eq!(ok["ok"], json!(true));
    let got = bridge
        .call_rpc(
            "demo",
            METHOD_STORE_TABLE_GET,
            json!({ "table": "proto_items", "pk": "k1", "format": "flat" }),
        )
        .unwrap();
    assert!(got.is_null());
}

#[test]
fn plugin_status_event_does_not_wildcard_wake_handle_subscribers() {
    use impromptu_services::plugin_bridge::emit_plugin_status_event;
    use impromptu_store::{event_matches_handles, in_memory_store, Handle};
    use serde_json::json;

    let st = in_memory_store();
    let mut chat_sub = st.subscribe(&[Handle::Role("chat".into())]).unwrap();
    let mut all_sub = st.subscribe_all().unwrap();
    let ev = emit_plugin_status_event(&st, json!({"name": "tape", "state": "running"})).unwrap();
    assert_ne!(ev.target, "*");
    assert!(!event_matches_handles(&ev, &[Handle::Role("chat".into())]));
    assert!(chat_sub.try_recv().is_none());
    assert!(all_sub.try_recv().is_some());
}

#[tokio::test]
async fn agent_services_and_plugin_host_never_spawn_store_only_plugins_while_dual_scope_runs_in_both() {
    use impromptu_services::plugin_host::{
        DesiredPluginEntry,
        DesiredPluginSource,
        PluginHostConfig,
    };
    use impromptu_turn::plugin::ExecPlugins;
    use impromptu_services::services::{AgentServices, AgentServicesInitOpts};
    use std::sync::Arc;

    let tmp = TempDir::new().unwrap();
    let markers = tmp.path().join("markers");
    std::fs::create_dir_all(&markers).unwrap();

    let mk_plugin = |name: &str, extra_toml: &str| {
        let pdir = tmp.path().join(format!("plugs/{name}"));
        let mark = markers.join(format!("{name}.spawned"));
        write_executable(
            &pdir.join("run.sh"),
            &format!(
                r#"#!/bin/sh
touch "{mark}"
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*) id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'); printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"{name}"}}}}\n' "$id" ;;
    *'"method":"event/handle"'*) id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'); printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id" ;;
    *'"method":"plugin/shutdown"'*) exit 0 ;;
  esac
done
"#,
                mark = mark.display(),
                name = name,
            ),
        );
        write_file(
            &pdir.join("plugin.toml"),
            &format!("name = \"{name}\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/sh\", \"run.sh\"]\nhandshake = true\n{extra_toml}"),
        );
        (pdir, mark)
    };

    let (store_dir, store_mark) = mk_plugin(
        "store_guard",
        "scope = \"store\"\n[capabilities]\nallow = [\"events.blocking\"]\n[[callbacks]]\npattern = \"store.commit.before\"\nmode = \"blocking\"\n",
    );
    let (agent_dir, agent_mark) = mk_plugin(
        "agent_tool",
        "scope = \"agent\"\n[capabilities]\nallow = [\"tools\"]\n[[tools]]\nname = \"ag_ping\"\ndescription = \"ping\"\nparameters = { type = \"object\" }\n",
    );
    let (dual_dir, dual_mark) = mk_plugin(
        "dual_plug",
        "scope = \"agent\"\n[capabilities]\nallow = [\"tools\", \"events.blocking\"]\n[[groups]]\nname = \"dual_plug\"\nkind = \"capability\"\n[[groups.callbacks]]\npattern = \"turn.start\"\nmode = \"blocking\"\n[[groups]]\nname = \"dual_flywheel\"\nkind = \"policy\"\nscope = \"store\"\non = [\"store.commit.after\"]\n[[groups.callbacks]]\npattern = \"store.commit.after\"\nmode = \"async\"\n",
    );

    let cfg_path = tmp.path().join("impromptu.toml");
    let db_path = tmp.path().join("agent.db");
    write_file(
        &cfg_path,
        &format!(
            "[store]\npath = \"{}\"\n\n[plugins]\npaths = [\"{}\", \"{}\", \"{}\"]\n\n[plugins.store_guard]\nenabled = true\ngrant_manifest = true\n\n[plugins.agent_tool]\nenabled = true\ngrant_manifest = true\n\n[plugins.dual_plug]\nenabled = true\ngrant_manifest = true\n",
            db_path.display(),
            store_dir.display(),
            agent_dir.display(),
            dual_dir.display(),
        ),
    );

    // 1. AgentServices::init + ExecPlugins never spawns `store_guard` (scope="store"),
    //    while spawning both `agent_tool` and `dual_plug`.
    let svc = AgentServices::init(AgentServicesInitOpts {
        cfg_path: Some(cfg_path.clone()),
        open_store: false,
        open_default_store: false,
        ensure_daemon: false,
        ..Default::default()
    })
    .unwrap();
    let active_names: Vec<&str> =
        svc.oop_plugins.active_specs.iter().map(|s| s.name.as_str()).collect();
    assert!(!active_names.contains(&"store_guard"), "{active_names:?}");
    assert!(active_names.contains(&"agent_tool"), "{active_names:?}");
    assert!(active_names.contains(&"dual_plug"), "{active_names:?}");

    let mut agent_exec = ExecPlugins::from_specs(svc.oop_plugins.active_specs.clone());
    agent_exec.prepare().await.unwrap();
    assert!(!store_mark.exists(), "Agent host must never spawn store-only plugin");
    assert!(agent_mark.exists());
    assert!(dual_mark.exists());
    agent_exec.shutdown().await;

    // 2. PluginHost::reconcile_once never spawns `store_guard` even if listed in DesiredPluginSource.
    let _ = std::fs::remove_file(&agent_mark);
    let _ = std::fs::remove_file(&dual_mark);
    struct AllDesired(Vec<DesiredPluginEntry>);
    impl DesiredPluginSource for AllDesired {
        fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
            Ok(self.0.clone())
        }
        fn ensure_tables(&self, _spec: &PluginSpec) -> Result<(), String> {
            Ok(())
        }
    }
    let desired = Arc::new(AllDesired(vec![
        DesiredPluginEntry {
            name: "store_guard".into(),
            path: store_dir.clone(),
            enabled: true,
            removed: false,
            source: "config".into(),
        },
        DesiredPluginEntry {
            name: "agent_tool".into(),
            path: agent_dir.clone(),
            enabled: true,
            removed: false,
            source: "config".into(),
        },
    ]));
    let store = impromptu_store::in_memory_store();
    let bridge = Arc::new(StorePluginBridge::default());
    bridge.attach(&store, "plugin-host", &[], &[], &[]).unwrap();
    let sink = Arc::new(StoreEmitSink { store: store.clone() });
    let host = Arc::new(PluginHost::new(
        PluginHostConfig {
            cfg_path: Some(cfg_path.clone()),
            tick_interval: Duration::from_secs(30),
            ..Default::default()
        },
        desired,
        sink,
        Some(bridge),
    ));
    let stop = CancellationToken::new();
    let loop_task = host.clone().spawn_loop(stop.clone());
    assert!(
        wait_until(Duration::from_secs(3), || {
            host.status("agent_tool").is_some_and(|s| s.state == PluginRunState::Running)
        })
        .await
    );
    assert!(!store_mark.exists(), "PluginHost must never spawn store-only plugin");
    assert!(agent_mark.exists());
    stop.cancel();
    let _ = loop_task.await;

    // 3. Store host (`from_store_config_with_roots`) spawns `store_guard` + `dual_plug`,
    //    never `agent_tool`.
    let _ = std::fs::remove_file(&agent_mark);
    let _ = std::fs::remove_file(&dual_mark);
    let mut store_exec = ExecPlugins::from_store_config_with_roots(Some(&cfg_path), &[]).unwrap();
    store_exec.prepare().await.unwrap();
    assert!(store_mark.exists());
    assert!(dual_mark.exists());
    assert!(!agent_mark.exists(), "Store host must never spawn agent-only plugin");
    store_exec.shutdown().await;
}

#[test]
fn agent_services_preserves_builtin_plugin_roots_when_plugins_paths_is_non_empty() {
    use impromptu_services::services::{AgentServices, AgentServicesInitOpts};

    let tmp = TempDir::new().unwrap();
    let mk_plugin = |dir_name: &str, plugin_name: &str, tool_name: &str| -> PathBuf {
        let dir = tmp.path().join(dir_name);
        let bin = dir.join("plug.sh");
        write_executable(&bin, "#!/bin/sh\nexit 0\n");
        write_file(
            &dir.join("plugin.toml"),
            &format!(
                r#"name = "{plugin_name}"
version = "0.1.0"
cmd = ["{}"]
allow_in_subagent = true
[[tools]]
name = "{tool_name}"
description = "d"
door = "read"
parameters = {{ type = "object", properties = {{}} }}
"#,
                bin.display()
            ),
        );
        dir
    };

    let builtin_fs = mk_plugin("builtin_fs", "fs", "read_file");
    let builtin_shell = mk_plugin("builtin_shell", "shell", "run_shell_command");
    let builtin_feedback = mk_plugin("builtin_feedback", "feedback", "feedback_list");
    let builtin_disabled = mk_plugin("builtin_disabled", "opt_off", "off_tool");
    let extra_custom = mk_plugin("extra_custom", "custom_ext", "custom_tool");

    // Mirrors a swarm config with a single explicit `[plugins].paths` entry (plus a custom plugin
    // and an explicit `[plugins.opt_off].enabled = false` opt-out): built-in `fs` and `shell`
    // must remain active and `feedback` must be deduplicated cleanly rather than dropping all
    // builtin roots.
    let cfg_path = tmp.path().join("live_swarm.toml");
    write_file(
        &cfg_path,
        &format!(
            r#"[plugins]
paths = ["{}", "{}"]

[plugins.feedback]
enabled = true
grant_manifest = true

[plugins.custom_ext]
enabled = true
grant_manifest = true

[plugins.opt_off]
enabled = false
"#,
            builtin_feedback.join("plugin.toml").display(),
            extra_custom.join("plugin.toml").display(),
        ),
    );

    let svc = AgentServices::init(AgentServicesInitOpts {
        cfg_path: Some(cfg_path),
        builtin_plugin_roots: vec![
            builtin_fs.join("plugin.toml"),
            builtin_shell.join("plugin.toml"),
            builtin_feedback.join("plugin.toml"),
            builtin_disabled.join("plugin.toml"),
        ],
        open_store: false,
        open_default_store: false,
        ensure_daemon: false,
        ..Default::default()
    })
    .unwrap();

    let active_names: Vec<&str> =
        svc.oop_plugins.active_specs.iter().map(|s| s.name.as_str()).collect();
    assert!(active_names.contains(&"fs"), "builtin fs dropped: {active_names:?}");
    assert!(active_names.contains(&"shell"), "builtin shell dropped: {active_names:?}");
    assert!(active_names.contains(&"feedback"), "feedback missing: {active_names:?}");
    assert!(active_names.contains(&"custom_ext"), "custom_ext missing: {active_names:?}");
    assert!(!active_names.contains(&"opt_off"), "disabled builtin stayed active: {active_names:?}");
    assert_eq!(
        active_names.iter().filter(|&&n| n == "feedback").count(),
        1,
        "feedback duplicated across [plugins].paths and builtin_plugin_roots: {active_names:?}"
    );
}

#[tokio::test]
async fn config_watch_detects_secret_store_meta_changes_and_hot_rotates_inproc_plugin() {
    use impromptu_core::plugin::{
        register_builtin_plugin, BuiltinEntry, HelloReply, CORE_PLUGIN_RPC_VERSION,
        METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_services::plugin_host::PluginHostSetup;
    use impromptu_services::plugin_setup::{HostRecipeExecutor, HostSetupProbe};
    use impromptu_services::secrets::{SecretScope, SecretStore, SetSecretOptions};
    use serde_json::{json, Value};
    use std::sync::Mutex;
    use tokio::io::BufReader;

    const NAME: &str = "inproc_meta_watch_hot_rotate";
    const MANIFEST: &str = r#"
name = "inproc_meta_watch_hot_rotate"
version = "0.1.0"
rpc_version = 1
cmd = ["inproc-meta-watch-hot-rotate"]
handshake = true

[setup]
[[setup.secrets]]
key = "HOT_ROTATE_API_KEY"
env_var = "HOT_ROTATE_API_KEY"
optional = true
"#;
    let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    register_builtin_plugin(BuiltinEntry::new(
        NAME,
        "inproc-meta-watch-hot-rotate",
        Some(MANIFEST),
        move |launch, r, w| {
            let val = launch
                .spec
                .scoped_secrets
                .first()
                .map(|s| s.expose_secret().to_string());
            seen_cb.lock().unwrap().push(val);
            async move {
                let mut reg = RpcRegistry::new();
                reg.register_rpc(METHOD_PLUGIN_HELLO, |_: Value| async move {
                    Ok(HelloReply {
                        name: Some(NAME.into()),
                        version: Some("0.1.0".into()),
                        rpc_version: CORE_PLUGIN_RPC_VERSION,
                        ..Default::default()
                    })
                })
                .unwrap();
                reg.register_rpc(METHOD_PLUGIN_SHUTDOWN, |_: Value| async move {
                    Ok(json!({ "ok": true }))
                })
                .unwrap();
                let peer = RpcPeer::spawn(BufReader::new(r), w, reg);
                peer.wait_closed().await;
                Ok(())
            }
        },
    ));

    let dir = TempDir::new().unwrap();
    let store = impromptu_store::open_store_path(dir.path().join("store.db")).unwrap();
    let pdir = dir.path().join(NAME);
    write_file(&pdir.join("plugin.toml"), MANIFEST);
    let spec = impromptu_core::plugin::discovery::load_spec_from_path(&pdir, None).unwrap();
    let caller = Caller::new("human:owner");
    upsert_plugin_spec(&store, &caller, &spec, "builtin").unwrap();
    set_plugin_enabled(&store, &caller, NAME, Some(true)).unwrap();

    let secrets =
        Arc::new(SecretStore::vault_only(dir.path().join("secrets")).with_env_fallback(false));
    let (host, _) = build_store_host(
        &store,
        PluginHostConfig {
            lock_path: plugin_host_lock_path(&store),
            // 60s fallback tick guarantees only `spawn_config_watch` on `meta_path()` can wake us.
            tick_interval: Duration::from_secs(60),
            ..Default::default()
        },
    );
    host.attach_setup(PluginHostSetup {
        secret_store: Arc::clone(&secrets),
        probe: Arc::new(HostSetupProbe::default()),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: None,
    });

    let stop = CancellationToken::new();
    let run_task = tokio::spawn({
        let h = Arc::clone(&host);
        let s = stop.clone();
        async move { h.run(s).await }
    });
    let watch_task = host.spawn_config_watch(Duration::from_millis(25), stop.clone());

    assert!(
        wait_until(Duration::from_secs(5), || {
            seen.lock().unwrap().len() == 1
                && host.status(NAME).is_some_and(|s| s.state == PluginRunState::Running)
        })
        .await
    );

    // Save K1, rotate to K2, and delete — without calling notify_reconcile() or restart_plugin().
    secrets
        .set_secret("HOT_ROTATE_API_KEY", "opaque-hot-k1-11111", SetSecretOptions::for_plugin(NAME))
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || {
            seen.lock().unwrap().len() == 2
                && host.status(NAME).is_some_and(|s| s.state == PluginRunState::Running)
        })
        .await,
        "watcher did not trigger on secret create"
    );

    // Advance mtime/stat cleanly in case both writes fall in the same filesystem tick.
    tokio::time::sleep(Duration::from_millis(40)).await;
    secrets
        .set_secret("HOT_ROTATE_API_KEY", "opaque-hot-k2-2222222", SetSecretOptions::for_plugin(NAME))
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || {
            seen.lock().unwrap().len() == 3
                && host.status(NAME).is_some_and(|s| s.state == PluginRunState::Running)
        })
        .await,
        "watcher did not trigger on secret rotate"
    );

    tokio::time::sleep(Duration::from_millis(40)).await;
    secrets
        .delete_secret("HOT_ROTATE_API_KEY", &SecretScope::Plugin(NAME.into()))
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || {
            seen.lock().unwrap().len() == 4
                && host.status(NAME).is_some_and(|s| s.state == PluginRunState::Running)
        })
        .await,
        "watcher did not trigger on secret delete"
    );

    stop.cancel();
    let _ = watch_task.await;
    let _ = run_task.await;

    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            None,
            Some("opaque-hot-k1-11111".into()),
            Some("opaque-hot-k2-2222222".into()),
            None,
        ]
    );
}

