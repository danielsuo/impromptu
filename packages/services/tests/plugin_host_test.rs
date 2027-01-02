#[path = "support/spec.rs"]
mod test_spec;

use impromptu_core::plugin::PluginSpec;

fn load_spec_from_path(
    path: &std::path::Path,
    cfg_path: Option<&std::path::Path>,
) -> Result<PluginSpec, String> {
    test_spec::load_spec_with_grant(path, cfg_path, false)
}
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

struct TestBridgeRpcHost(Store);

impl impromptu_services::plugin_bridge::PluginBridgeRpcHost for TestBridgeRpcHost {
    fn exec_bridge_rpc(
        &self,
        plugin: &str,
        resolver: Option<&dyn impromptu_core::state::TurnStoreResolver>,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, impromptu_core::rpc::RpcError> {
        impromptu_store::plugin_bridge::exec_store_bridge_rpc(
            &self.0, plugin, resolver, method, params,
        )
    }

    fn extract_table_and_write(
        &self,
        method: &str,
        params: &serde_json::Value,
    ) -> Result<(String, bool), impromptu_core::rpc::RpcError> {
        impromptu_store::plugin_bridge::extract_store_table_and_write(method, params)
    }

    fn exec_table_rpc(
        &self,
        actor: &str,
        decl: Option<&impromptu_core::plugin::TableDecl>,
        access: Option<&impromptu_core::plugin::TableAccessDecl>,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, impromptu_core::rpc::RpcError> {
        impromptu_store::plugin_bridge::exec_store_table_rpc(
            &self.0,
            actor,
            decl,
            access,
            method,
            params,
            impromptu_store::plugin_bridge::RowFormat::Nested,
        )
    }
}

#[derive(Default)]
struct TestServicesStoreHost {
    opener: std::sync::Mutex<Option<Arc<impromptu_store::RpcStoreOpener>>>,
}

impl impromptu_services::services::ServicesStoreHost for TestServicesStoreHost {
    fn ensure_daemon(
        &self,
        cfg_path: Option<&Path>,
        sock: &Path,
        db_path: &Path,
        store_plugin_roots: &[PathBuf],
    ) -> Result<(), String> {
        impromptu_store::ensure_store_daemon_for_target(
            None,
            cfg_path,
            sock,
            Some(db_path),
            store_plugin_roots,
        )
        .map(|_| ())
    }

    fn build_opener(
        &self,
        cfg_path: Option<&Path>,
        store_plugin_roots: &[PathBuf],
        store_socket: Option<&Path>,
    ) -> Result<Arc<dyn impromptu_core::state::StoreBackendOpener>, String> {
        let rpc = Arc::new(
            impromptu_store::RpcStoreOpener::from_config_path(cfg_path)?
                .with_store_plugin_roots(store_plugin_roots.to_vec())
                .with_optional_store_socket(store_socket),
        );
        *self.opener.lock().unwrap() = Some(Arc::clone(&rpc));
        Ok(rpc)
    }

    fn open_store(
        &self,
        _opener: &dyn impromptu_core::state::StoreBackendOpener,
        req: &impromptu_services::services::ServiceStoreOpenReq<'_>,
    ) -> Result<Arc<dyn impromptu_core::state::StoreBackend>, String> {
        use impromptu_core::state::{redact_uri_passwords_in_text, StoreTarget};
        use impromptu_services::services::is_local_sqlite_target;
        let op = self.opener.lock().unwrap().clone().expect("opener built");
        let mut st = match req.target {
            StoreTarget::Sqlite(p) if req.read_only && is_local_sqlite_target(req.target) => {
                if let Some(sock) = req.sqlite_socket {
                    let be = impromptu_store::RpcStoreBackend::connect_unix(
                        sock,
                        impromptu_store::rpc::StoreOpenParams {
                            target: p.to_string_lossy().into_owned(),
                            read_only: true,
                            ..Default::default()
                        },
                    )
                    .map_err(|e| redact_uri_passwords_in_text(&e))?;
                    Store::from_backend(Arc::new(be))
                } else {
                    op.open_read_only_sqlite(p)?
                }
            }
            _ => impromptu_store::StoreOpener::open(
                op.as_ref(),
                &impromptu_store::StoreTarget::from(req.target.clone()),
            )?,
        };
        if req.disable_protected_writes {
            st = st.without_protected_writes();
        }
        if st.hooks().is_some() {
            st.mutate_hook_context(|ctx| impromptu_core::Plugin::register(req.store_rbac, ctx))?;
        }
        Ok(st.as_hooked_backend())
    }
}

fn test_services_store_host() -> Arc<dyn impromptu_services::services::ServicesStoreHost> {
    Arc::new(TestServicesStoreHost::default())
}

struct TestServicesTurnHost;

impl impromptu_services::services::ServicesTurnHost for TestServicesTurnHost {
    fn attached_backend(
        &self,
        ctx: &impromptu_core::Context,
    ) -> Option<impromptu_core::state::AttachedBackend> {
        let att = ctx.extensions.get::<impromptu_store::AttachedStore>()?;
        Some(impromptu_core::state::AttachedBackend {
            alias: att.alias.clone(),
            backend: att.store.as_hooked_backend(),
            principal: att.principal.clone(),
            role: att.role.clone(),
            primary: att.primary,
            watcher: None,
        })
    }

    fn has_router(&self, ctx: &impromptu_core::Context) -> bool {
        ctx.extensions.contains::<impromptu_store::StoreRouter>()
    }

    fn resolve_router(
        &self,
        ctx: &impromptu_core::Context,
        store_arg: Option<&str>,
        trusted: Option<&std::collections::BTreeMap<String, serde_json::Value>>,
        access: impromptu_core::state::StoreAccessKind,
    ) -> Option<Result<impromptu_services::services::ServicesRouterHit, String>> {
        let router = ctx.extensions.get::<impromptu_store::StoreRouter>()?;
        Some(
            impromptu_core::state::TurnStoreResolver::resolve_turn_store(
                &*router, store_arg, trusted, access,
            )
            .map(|resolved| {
                let read_only = router.mode_for(&resolved.alias).is_read_only();
                impromptu_services::services::ServicesRouterHit { resolved, read_only }
            }),
        )
    }

    fn open_trusted_alias(
        &self,
        alias: &str,
        entry: &impromptu_core::state::TrustedStoreEntry,
        open_ro: bool,
        fallback_caller: &impromptu_core::state::Caller,
        cfg_path: Option<&Path>,
    ) -> Result<Arc<dyn impromptu_core::state::StoreBackend>, String> {
        let raw_target = entry.path.as_deref().ok_or_else(|| {
            format!("permission denied: store '{alias}' has no configured target path")
        })?;
        let opts = impromptu_store::tools::TurnRouteOpts {
            label: "services",
            cfg_path,
            primary_target: None,
            primary_socket: None,
            cfg_store_id: None,
            preconfigured: false,
            fallback_caller,
            has_ambient_auth: impromptu_store::tools::has_ambient_store_auth(),
        };
        let st = impromptu_store::tools::open_alias_store(
            impromptu_store::tools::AliasOpenSpec {
                alias,
                raw_target,
                socket: entry.socket.as_deref(),
                auth_token: entry.auth_token.clone(),
                scope_param: entry.scope.clone(),
                pinned_uid: entry.store_uid.as_deref(),
                is_primary: entry.primary,
                open_ro,
                strict_env_socket: true,
            },
            &opts,
        )
        .map_err(|e| impromptu_core::state::redact_uri_passwords_in_text(&e))?;
        Ok(st.as_hooked_backend())
    }
}

fn test_services_turn_host() -> Arc<dyn impromptu_services::services::ServicesTurnHost> {
    Arc::new(TestServicesTurnHost)
}

fn build_store_host(
    store: &Store,
    cfg: PluginHostConfig,
) -> (Arc<PluginHost>, Arc<StorePluginBridge>) {
    let bridge = Arc::new(StorePluginBridge::with_rpc_host(Arc::new(TestBridgeRpcHost(
        store.clone(),
    ))));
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
    impromptu_store::seed_store_owner_path(&store_path, "human:owner").unwrap();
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
    let spec = load_spec_from_path(&pdir, Some(&cfg)).unwrap();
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
    store.seed_owner("human:owner").unwrap();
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

    let spec = load_spec_from_path(&pdir, None).unwrap();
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
    store.seed_owner("human:owner").unwrap();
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

    let spec = load_spec_from_path(&pdir, None).unwrap();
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
    store.seed_owner("human:owner").unwrap();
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

    let spec = load_spec_from_path(&pdir, None).unwrap();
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
    impromptu_store::seed_store_owner_path(&store_path, "human:owner").unwrap();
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
    let spec = load_spec_from_path(&pdir, None).unwrap();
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
    store.seed_owner("human:owner").unwrap();
    let pdir = dir.path().join("plugs/static_ui");
    write_file(&pdir.join("widget.js"), "export default {};\n");
    write_file(
        &pdir.join("plugin.toml"),
        "name = \"static_ui\"\n[[widgets]]\nkind = \"panel\"\ntitle = \"Panel\"\nentry = \"widget.js\"\n",
    );

    let spec = load_spec_from_path(&pdir, None).unwrap();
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
    store.seed_owner("human:owner").unwrap();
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

    let spec = load_spec_from_path(&pdir, None).unwrap();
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
    store.seed_owner("human:owner").unwrap();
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

    let spec = load_spec_from_path(&pdir, None).unwrap();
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
    store.seed_owner("human:owner").unwrap();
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

    let spec = load_spec_from_path(&pdir, None).unwrap();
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
    store.seed_owner("human:owner").unwrap();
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
    let spec = load_spec_from_path(&pdir, None).unwrap();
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
    store.seed_owner("human:owner").unwrap();
    let caller = Caller::new("human:owner");

    // 1. default_enabled = false in plugin.toml seeds enabled=false from both config and roots.
    let p_off = dir.path().join("plugs/opt_off");
    write_file(
        &p_off.join("plugin.toml"),
        "name = \"opt_off\"\ndefault_enabled = false\n",
    );
    let disc_report = impromptu_services::discover_config_and_root_plugins_with_contracts(
        None,
        std::slice::from_ref(&p_off),
    );
    assert!(disc_report.issues.is_empty(), "{:?}", disc_report.issues);
    let discovered = disc_report.plugins;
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
    let spec = load_spec_from_path(&p_act, None).unwrap();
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
    store.seed_owner("human:owner").unwrap();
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
    let spec = load_spec_from_path(&p_tel, None).unwrap();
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
    let dup_spec = load_spec_from_path(&p_dup, None).unwrap();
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
    let bridge =
        RpcPluginStoreBridge::with_rpc_host(Arc::new(TestBridgeRpcHost(Store::noop())));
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
            Store::noop(),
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
        store_host: Some(test_services_store_host()),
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
    let bridge = Arc::new(StorePluginBridge::with_rpc_host(Arc::new(TestBridgeRpcHost(
        store.clone(),
    ))));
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
        store_host: Some(test_services_store_host()),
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
    impromptu_store::seed_store_owner_path(dir.path().join("store.db"), "human:owner").unwrap();
    let store = impromptu_store::open_store_path(dir.path().join("store.db")).unwrap();
    let pdir = dir.path().join(NAME);
    write_file(&pdir.join("plugin.toml"), MANIFEST);
    let spec = load_spec_from_path(&pdir, None).unwrap();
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

#[tokio::test]
async fn plugin_host_enforces_turn_store_and_agent_services_init_skips_ro_writes() {
    use impromptu_core::plugin::{
        register_builtin_plugin, BuiltinEntry, HelloReply, CORE_PLUGIN_RPC_VERSION,
        METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_services::services::{AgentServices, AgentServicesInitOpts};
    use impromptu_store::NodePutReq;
    use serde_json::{json, Value};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use tokio::io::BufReader;

    // 1. AgentServices::init with open_store: true skips cleanup_legacy_nodes, table_initializers,
    //    and plugin seeding/pruning on a mode = "ro" primary and secondary store.
    static RO_INIT_CALLS: AtomicUsize = AtomicUsize::new(0);
    use impromptu_core::state::StoreBackendExt as _;
    fn record_ro_init(_s: &dyn impromptu_core::state::StoreBackend) -> Result<(), String> {
        RO_INIT_CALLS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    static RW_INIT_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn record_rw_init(_s: &dyn impromptu_core::state::StoreBackend) -> Result<(), String> {
        RW_INIT_CALLS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    let dir = TempDir::new().unwrap();
    let ro_db = dir.path().join("ro.db");
    let rw_db = dir.path().join("rw.db");
    let ro_head_before = {
        let s = impromptu_store::open_store_path(&ro_db).unwrap();
        s.node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("model:legacy-ro".into()),
                tags: vec!["model".into()],
                body: json!({ "keep": true }),
                expected_version: None,
            },
        )
        .unwrap();
        s.head_seq().unwrap()
    };
    {
        let s = impromptu_store::open_store_path(&rw_db).unwrap();
        s.node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("model:legacy-rw".into()),
                tags: vec!["model".into()],
                body: json!({ "drop": true }),
                expected_version: None,
            },
        )
        .unwrap();
    }
    let dummy_plug = dir.path().join("plugs/dummy");
    write_file(&dummy_plug.join("plugin.toml"), "name = \"dummy\"\ncmd = [\"/bin/true\"]\n");
    let ro_cfg = dir.path().join("ro.toml");
    write_file(
        &ro_cfg,
        &format!(
            "[stores.archive]\npath = \"{}\"\nprimary = true\nmode = \"ro\"\n\n[plugins]\npaths = [\"{}\"]\n",
            ro_db.display(),
            dummy_plug.display(),
        ),
    );
    RO_INIT_CALLS.store(0, Ordering::SeqCst);
    let ro_svc = AgentServices::init(AgentServicesInitOpts {
        store_host: Some(test_services_store_host()),
        cfg_path: Some(ro_cfg),
        open_store: true,
        open_default_store: false,
        ensure_daemon: false,
        table_initializers: vec![record_ro_init],
        ..Default::default()
    })
    .expect("AgentServices::init on mode=ro primary");
    assert_eq!(RO_INIT_CALLS.load(Ordering::SeqCst), 0, "table_initializers must skip mode=ro");
    assert!(ro_svc.store_read_only);
    let ro_st = ro_svc.store.as_deref().expect("ro primary opened");
    assert_eq!(ro_st.head_seq().unwrap(), ro_head_before, "zero commits on mode=ro primary");
    assert!(
        ro_st.node_get("model:legacy-ro").unwrap().is_some_and(|n| !n.deleted),
        "cleanup_legacy_nodes must skip mode=ro"
    );
    assert!(
        ro_st
            .try_table_query::<impromptu_services::plugin_bridge::PluginRecord>(
                impromptu_store::TableQuery::new()
            )
            .unwrap()
            .is_empty(),
        "seed_plugins_into_store must skip mode=ro primary"
    );
    drop(ro_svc);

    // Mixed rw primary + ro secondary: initializer & cleanup run strictly on rw primary.
    let mixed_cfg = dir.path().join("mixed.toml");
    write_file(
        &mixed_cfg,
        &format!(
            "[stores.personal]\npath = \"{}\"\nprimary = true\nmode = \"rw\"\n\n[stores.archive]\npath = \"{}\"\nmode = \"ro\"\n",
            rw_db.display(),
            ro_db.display(),
        ),
    );
    RW_INIT_CALLS.store(0, Ordering::SeqCst);
    let mixed_svc = AgentServices::init(AgentServicesInitOpts {
        store_host: Some(test_services_store_host()),
        cfg_path: Some(mixed_cfg),
        open_store: true,
        open_default_store: false,
        ensure_daemon: false,
        table_initializers: vec![record_rw_init],
        ..Default::default()
    })
    .expect("AgentServices::init mixed rw+ro");
    assert_eq!(RW_INIT_CALLS.load(Ordering::SeqCst), 1, "initializer runs only on rw store");
    assert!(
        mixed_svc
            .store
            .as_deref()
            .unwrap()
            .node_get("model:legacy-rw")
            .unwrap()
            .is_none_or(|n| n.deleted),
        "rw primary still cleans up legacy model nodes"
    );
    assert!(!mixed_svc.store_read_only);
    assert!(!mixed_svc.stores.iter().any(|(a, _, _)| a == "archive"));
    let (_, _, ro_sec) =
        mixed_svc.read_only_stores.iter().find(|(a, _, _)| a == "archive").unwrap();
    assert_eq!(ro_sec.as_ref().head_seq().unwrap(), ro_head_before);
    assert!(ro_sec.as_ref().node_get("model:legacy-ro").unwrap().is_some_and(|n| !n.deleted));
    drop(mixed_svc);

    // 2. PluginHost::call_rpc enforces TurnStoreScope, preserves args verbatim, scopes
    //    trusted["stores"] to allowed_read U allowed_write, and rejects raw paths/URIs/memory.
    const NAME: &str = "inproc_turn_store_host_probe";
    const MANIFEST: &str = r#"
name = "inproc_turn_store_host_probe"
version = "0.1.0"
rpc_version = 1
cmd = ["inproc-turn-store-host-probe"]
handshake = true

[[tools]]
name = "probe_read"
description = "read"
door = "read"

[[tools]]
name = "probe_write"
description = "write"
door = "two_way"
"#;
    let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    register_builtin_plugin(BuiltinEntry::new(
        NAME,
        "inproc-turn-store-host-probe",
        Some(MANIFEST),
        move |_, r, w| {
            let seen_in = Arc::clone(&seen_cb);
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
                reg.register_rpc(METHOD_TOOLS_CALL, move |params: Value| {
                    seen_in.lock().unwrap().push(params);
                    async move { Ok(json!({ "text": "ok" })) }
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
    let reg_store = impromptu_store::in_memory_store();
    reg_store.seed_owner("human:owner").unwrap();
    let pdir = dir.path().join(NAME);
    write_file(&pdir.join("plugin.toml"), MANIFEST);
    let spec = load_spec_from_path(&pdir, None).unwrap();
    upsert_plugin_spec(&reg_store, &Caller::new("human:owner"), &spec, "builtin").unwrap();
    let host_target_path = dir.path().join("host-primary.db");
    write_file(&host_target_path, "");
    let host_target = host_target_path.to_string_lossy().into_owned();
    let host_symlink_path = dir.path().join("host-primary-link.db");
    std::os::unix::fs::symlink(&host_target_path, &host_symlink_path).unwrap();
    let host_symlink = host_symlink_path.to_string_lossy().into_owned();
    let mut extra_env = BTreeMap::new();
    extra_env.insert("IMP_STORE_PATH".into(), host_target.clone());
    let (host, _) = build_store_host(
        &reg_store,
        PluginHostConfig { extra_env: extra_env.clone(), ..Default::default() },
    );
    host.reconcile_once().await.unwrap();

    let stores = json!({
        "personal": { "primary": true, "mode": "rw", "path": "/tmp/p.db", "auth_token": "tok-p", "principal": "agent:lead" },
        "team-a": { "primary": false, "mode": "rw", "path": "/tmp/a.db", "auth_token": "tok-a", "principal": "agent:alice--lead" },
        "team-b": { "primary": false, "mode": "ro", "path": "/tmp/b.db", "auth_token": "tok-b", "principal": "agent:alice--lead" },
    });
    let team_a_scope = json!({
        "origin_alias": "team-a",
        "allowed_read": ["team-a"],
        "allowed_write": ["team-a"],
    });
    let args = json!({ "k": 1, "turn_store": { "origin_alias": "personal", "allowed_read": ["personal"] } });
    host.call_rpc(
        NAME,
        METHOD_TOOLS_CALL,
        json!({
            "name": "probe_read",
            "args": args,
            "turn": 1,
            "trusted": { "principal": "agent:lead", "turn_store": team_a_scope, "stores": stores }
        }),
        Some(Duration::from_secs(2)),
    )
    .await
    .expect("allowed team-a call");
    {
        let g = seen.lock().unwrap();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0]["args"], args);
        assert!(g[0]["args"].get("store").is_none());
        let fwd_stores = g[0]["trusted"]["stores"].as_object().unwrap();
        assert!(fwd_stores.contains_key("team-a"));
        assert!(!fwd_stores.contains_key("personal"), "personal binding/token must not leak to team-a turn");
        assert!(!fwd_stores.contains_key("team-b"));
    }

    for bad in ["personal", "/tmp/evil.db", "sqlite:///tmp/x", "postgres://u:s3cr3t_pw@h/db"] {
        let err = host
            .call_rpc(
                NAME,
                METHOD_TOOLS_CALL,
                json!({
                    "name": "probe_read",
                    "args": { "store": bad, "turn_store": { "origin_alias": "personal", "allowed_read": ["personal"] } },
                    "turn": 1,
                    "trusted": { "principal": "agent:lead", "turn_store": team_a_scope, "stores": stores }
                }),
                Some(Duration::from_secs(2)),
            )
            .await
            .unwrap_err();
        assert!(err.contains("permission denied") && !err.contains("s3cr3t_pw"), "{bad}: {err}");
    }
    for bad_scope in [
        json!("postgres://u:s3cr3t_pw@h/db"),
        json!({ "origin_alias": "ghost", "allowed_read": ["ghost"] }),
    ] {
        let err = host
            .call_rpc(
                NAME,
                METHOD_TOOLS_CALL,
                json!({
                    "name": "probe_read",
                    "args": {},
                    "turn": 1,
                    "trusted": { "principal": "agent:lead", "turn_store": bad_scope, "stores": stores }
                }),
                Some(Duration::from_secs(2)),
            )
            .await
            .unwrap_err();
        assert!(err.contains("permission denied") && !err.contains("s3cr3t_pw"), "{err}");
    }
    // Unscoped tools/call (no turn_store, no trusted["stores"], no set_store_bindings) rejects
    // raw paths, matching host targets, symlinks, memory targets, and URIs for both human and
    // agent callers (including config.principal fallback) without forwarding to the child plugin.
    let (human_host, _) = build_store_host(
        &reg_store,
        PluginHostConfig {
            principal: Some("human:alice".into()),
            extra_env,
            ..Default::default()
        },
    );
    human_host.reconcile_once().await.unwrap();
    let seen_before_unscoped = seen.lock().unwrap().len();
    let human_bad = [
        "/tmp/ui-selected.db",
        host_target.as_str(),
        host_symlink.as_str(),
        "memory",
        ":memory:",
        "store:memory",
        "postgres://user:s3cr3t@host/db",
    ];
    for bad in human_bad {
        let explicit_err = host
            .call_rpc(
                NAME,
                METHOD_TOOLS_CALL,
                json!({
                    "name": "probe_read",
                    "args": { "store": bad },
                    "turn": 0,
                    "trusted": { "caller": "human:alice", "principal": "human:alice" }
                }),
                Some(Duration::from_secs(2)),
            )
            .await
            .expect_err(&format!("explicit human:alice must reject {bad}"));
        assert!(
            explicit_err.contains("permission denied") && !explicit_err.contains("s3cr3t"),
            "explicit human {bad}: {explicit_err}"
        );
        let fallback_err = human_host
            .call_rpc(
                NAME,
                METHOD_TOOLS_CALL,
                json!({
                    "name": "probe_read",
                    "args": { "store": bad },
                    "turn": 0
                }),
                Some(Duration::from_secs(2)),
            )
            .await
            .expect_err(&format!("config.principal human:alice must reject {bad}"));
        assert!(
            fallback_err.contains("permission denied") && !fallback_err.contains("s3cr3t"),
            "fallback human {bad}: {fallback_err}"
        );
    }
    for bad in [
        host_target.as_str(),
        host_symlink.as_str(),
        "/tmp/evil.db",
        "memory",
        "postgres://user:s3cr3t@host/db",
    ] {
        let agent_err = host
            .call_rpc(
                NAME,
                METHOD_TOOLS_CALL,
                json!({
                    "name": "probe_read",
                    "args": { "store": bad },
                    "turn": 0,
                    "trusted": { "caller": "agent:worker", "principal": "agent:worker" }
                }),
                Some(Duration::from_secs(2)),
            )
            .await
            .expect_err(&format!("agent:worker must reject {bad}"));
        assert!(
            agent_err.contains("permission denied") && !agent_err.contains("s3cr3t"),
            "agent {bad}: {agent_err}"
        );
    }
    assert_eq!(
        seen.lock().unwrap().len(),
        seen_before_unscoped,
        "rejected unscoped raw-target calls must forward 0 RPCs to the child plugin"
    );

    // Unscoped omitted args.store and valid canonical alias still pass through without injecting
    // trusted["stores"].
    for (label, target_host, payload) in [
        (
            "human omitted store",
            &host,
            json!({
                "name": "probe_read",
                "args": {},
                "turn": 0,
                "trusted": { "caller": "human:alice", "principal": "human:alice" }
            }),
        ),
        (
            "human default alias",
            &host,
            json!({
                "name": "probe_read",
                "args": { "store": "default" },
                "turn": 0,
                "trusted": { "caller": "human:alice", "principal": "human:alice" }
            }),
        ),
        (
            "fallback human default alias",
            &human_host,
            json!({
                "name": "probe_read",
                "args": { "store": "default" },
                "turn": 0
            }),
        ),
        (
            "agent default alias",
            &host,
            json!({
                "name": "probe_read",
                "args": { "store": "default" },
                "turn": 0,
                "trusted": { "caller": "agent:worker", "principal": "agent:worker" }
            }),
        ),
    ] {
        target_host
            .call_rpc(NAME, METHOD_TOOLS_CALL, payload.clone(), Some(Duration::from_secs(2)))
            .await
            .unwrap_or_else(|e| panic!("{label} should pass through: {e}"));
        let g = seen.lock().unwrap();
        let last = g.last().unwrap();
        assert_eq!(last, &payload, "{label} must stay untouched");
        assert!(last.pointer("/trusted/stores").is_none(), "{label}: {last}");
    }
    human_host.shutdown().await;

    // 3. Authoritative host-bound per-alias bindings (set_store_bindings) override caller stores,
    //    redact Debug secrets, scope to allowed_read U allowed_write, and enforce write/ro gates.
    use impromptu_services::plugin_host::PluginHostStoreBinding;
    use impromptu_services::services::resolve_turn_store;
    use impromptu_store::adapter::{StoreAccessMode, TRUSTED_TURN_STORE};
    use impromptu_store::tools::StoreAccessKind;
    use impromptu_turn::ContextTurnExt;

    let mut bindings = BTreeMap::new();
    bindings.insert(
        "personal".into(),
        PluginHostStoreBinding {
            target: "postgres://u:host_pw@127.0.0.1:5432/p".into(),
            auth_token: Some("host-tok-p".into()),
            principal: Some("agent:lead".into()),
            primary: true,
            ..Default::default()
        },
    );
    bindings.insert(
        "team-a".into(),
        PluginHostStoreBinding {
            target: "/tmp/host-a.db".into(),
            auth_token: Some("host-tok-a".into()),
            principal: Some("agent:alice--lead".into()),
            ..Default::default()
        },
    );
    bindings.insert(
        "team-b".into(),
        PluginHostStoreBinding {
            target: "/tmp/host-b.db".into(),
            auth_token: Some("host-tok-b".into()),
            principal: Some("agent:alice--lead".into()),
            mode: StoreAccessMode::Ro,
            ..Default::default()
        },
    );
    let dbg = format!("{bindings:?}");
    assert!(!dbg.contains("host_pw") && !dbg.contains("host-tok-p"), "{dbg}");
    host.set_store_bindings(bindings).unwrap();
    host.call_rpc(
        NAME,
        METHOD_TOOLS_CALL,
        json!({
            "name": "probe_write",
            "args": { "store": "team-a" },
            "turn": 2,
            "trusted": { "principal": "agent:lead", "turn_store": team_a_scope, "stores": stores }
        }),
        Some(Duration::from_secs(2)),
    )
    .await
    .expect("host-bound team-a write");
    {
        let g = seen.lock().unwrap();
        let last = g.last().unwrap();
        let fwd = last["trusted"]["stores"].as_object().unwrap();
        assert_eq!(fwd.len(), 1);
        assert_eq!(fwd["team-a"]["path"], "/tmp/host-a.db");
        assert_eq!(fwd["team-a"]["auth_token"], "host-tok-a");
        assert_eq!(fwd["team-a"]["principal"], "agent:alice--lead");
    }
    let cross_w = host
        .call_rpc(
            NAME,
            METHOD_TOOLS_CALL,
            json!({
                "name": "probe_write",
                "args": { "store": "team-a" },
                "turn": 3,
                "trusted": {
                    "principal": "agent:lead",
                    "turn_store": {
                        "origin_alias": "personal",
                        "allowed_read": ["personal", "team-a"],
                        "allowed_write": ["personal"]
                    }
                }
            }),
            Some(Duration::from_secs(2)),
        )
        .await
        .unwrap_err();
    assert!(cross_w.contains("permission denied") && cross_w.contains("allowed_write"), "{cross_w}");
    let ro_w = host
        .call_rpc(
            NAME,
            METHOD_TOOLS_CALL,
            json!({
                "name": "probe_write",
                "args": { "store": "team-b" },
                "turn": 4,
                "trusted": {
                    "principal": "agent:lead",
                    "turn_store": {
                        "origin_alias": "team-b",
                        "allowed_read": ["team-b"],
                        "allowed_write": ["team-b"]
                    }
                }
            }),
            Some(Duration::from_secs(2)),
        )
        .await
        .unwrap_err();
    assert!(ro_w.contains("permission denied") && ro_w.contains("read-only"), "{ro_w}");
    let unknown_alias = host
        .call_rpc(
            NAME,
            METHOD_TOOLS_CALL,
            json!({
                "name": "probe_read",
                "args": { "store": "ghost" },
                "turn": 5,
                "trusted": { "caller": "human:alice", "principal": "human:alice" }
            }),
            Some(Duration::from_secs(2)),
        )
        .await
        .unwrap_err();
    assert!(
        unknown_alias.contains("permission denied") && unknown_alias.contains("unknown store"),
        "{unknown_alias}"
    );

    // 4. resolve_turn_store opens host-configured trusted["stores"] targets without StoreRouter,
    //    preserves per-alias caller/mode, and rejects auth_token without socket & UID mismatch.
    let mut tctx = impromptu_core::Context::new();
    tctx.extensions.insert(test_services_turn_host());
    tctx.set_trusted(
        "stores",
        json!({
            "personal": { "primary": true, "mode": "rw", "path": rw_db.to_string_lossy(), "principal": "agent:lead" },
            "archive": { "primary": false, "mode": "ro", "path": ro_db.to_string_lossy(), "principal": "agent:alice--ro", "store_uid": "" },
            "tok-only": { "primary": false, "mode": "rw", "path": rw_db.to_string_lossy(), "auth_token": "tok-x" },
            "bad-uid": { "primary": false, "mode": "ro", "path": ro_db.to_string_lossy(), "store_uid": "00000000000000000000000000000000" },
        }),
    );
    tctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({
            "origin_alias": "archive",
            "allowed_read": ["archive", "tok-only", "bad-uid"],
            "allowed_write": ["archive"],
        }),
    );
    let fb_caller = Caller::new("agent:lead");
    let opened = resolve_turn_store(Some(&tctx), None, None, &fb_caller, StoreAccessKind::Read)
        .expect("resolve trusted[stores] archive");
    assert_eq!(opened.alias, "archive");
    assert_eq!(opened.caller.principal, "agent:alice--ro");
    assert!(opened.read_only);
    assert!(opened.store.as_ref().node_get("model:legacy-ro").unwrap().is_some());
    assert!(resolve_turn_store(Some(&tctx), None, None, &fb_caller, StoreAccessKind::Write)
        .err()
        .unwrap()
        .contains("read-only"));
    assert!(resolve_turn_store(Some(&tctx), Some("tok-only"), None, &fb_caller, StoreAccessKind::Read)
        .err()
        .unwrap()
        .contains("auth_token without a unix socket"));
    assert!(resolve_turn_store(Some(&tctx), Some("bad-uid"), None, &fb_caller, StoreAccessKind::Read)
        .is_err());

    host.shutdown().await;
}

#[tokio::test]
async fn plugin_host_blocks_unscoped_binding_injection_and_active_scope_override() {
    use impromptu_core::plugin::{
        register_builtin_plugin, BuiltinEntry, HelloReply, CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_services::plugin_host::PluginHostStoreBinding;
    use impromptu_store::adapter::{StoreAccessMode, TRUSTED_TURN_STORE};
    use impromptu_turn::{scope_tool_auth_context, ContextTurnExt};
    use serde_json::{json, Value};
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use tokio::io::BufReader;

    const NAME: &str = "inproc_turn_store_binding_guard_probe";
    const CUSTOM_METHOD: &str = "agent_runtime/ping";
    const MANIFEST: &str = r#"
name = "inproc_turn_store_binding_guard_probe"
version = "0.1.0"
rpc_version = 1
cmd = ["inproc-turn-store-binding-guard-probe"]
handshake = true

[[tools]]
name = "probe_read"
description = "read"
door = "read"
"#;
    let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    register_builtin_plugin(BuiltinEntry::new(
        NAME,
        "inproc-turn-store-binding-guard-probe",
        Some(MANIFEST),
        move |_, r, w| {
            let seen_in = Arc::clone(&seen_cb);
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
                for method in [METHOD_TOOLS_CALL, METHOD_EVENT_HANDLE, CUSTOM_METHOD] {
                    let sink = Arc::clone(&seen_in);
                    reg.register_rpc(method, move |params: Value| {
                        sink.lock().unwrap().push((method.to_string(), params));
                        async move { Ok(json!({ "ok": true })) }
                    })
                    .unwrap();
                }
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
    let reg_store = impromptu_store::in_memory_store();
    reg_store.seed_owner("human:owner").unwrap();
    let pdir = dir.path().join(NAME);
    write_file(&pdir.join("plugin.toml"), MANIFEST);
    let spec = load_spec_from_path(&pdir, None).unwrap();
    upsert_plugin_spec(&reg_store, &Caller::new("human:owner"), &spec, "builtin").unwrap();
    let (host, _) = build_store_host(&reg_store, PluginHostConfig::default());
    Box::pin(host.reconcile_once()).await.unwrap();

    let mut bindings = BTreeMap::new();
    bindings.insert(
        "personal".into(),
        PluginHostStoreBinding {
            target: "postgres://u:host_pw@127.0.0.1:5432/personal_secret".into(),
            auth_token: Some("host-tok-p".into()),
            principal: Some("agent:lead".into()),
            primary: true,
            ..Default::default()
        },
    );
    bindings.insert(
        "team-a".into(),
        PluginHostStoreBinding {
            target: "/tmp/host-secret-a.db".into(),
            auth_token: Some("host-tok-a".into()),
            principal: Some("agent:alice--lead".into()),
            ..Default::default()
        },
    );
    bindings.insert(
        "team-b".into(),
        PluginHostStoreBinding {
            target: "/tmp/host-secret-b.db".into(),
            auth_token: Some("host-tok-b".into()),
            principal: Some("agent:alice--lead".into()),
            mode: StoreAccessMode::Ro,
            ..Default::default()
        },
    );
    host.set_store_bindings(bindings).unwrap();

    let assert_no_host_secrets = |label: &str, v: &Value| {
        let raw = v.to_string();
        for needle in [
            "host_pw",
            "personal_secret",
            "host-tok-p",
            "host-secret-a.db",
            "host-tok-a",
            "host-secret-b.db",
            "host-tok-b",
        ] {
            assert!(!raw.contains(needle), "{label} leaked '{needle}': {raw}");
        }
    };
    let take_last = || seen.lock().unwrap().pop().expect("recorded rpc");
    let to = Some(Duration::from_secs(2));

    let team_a_scope = json!({
        "origin_alias": "team-a",
        "allowed_read": ["team-a"],
        "allowed_write": ["team-a"],
    });
    let personal_scope = json!({
        "origin_alias": "personal",
        "allowed_read": ["personal", "team-a", "team-b"],
        "allowed_write": ["personal"],
    });

    // Non-envelope RPCs pass through verbatim with zero injected tokens/targets, ignore
    // `args.store`, and accept non-object `trusted` fields such as `true`.
    for (label, payload) in [
        ("custom turn_store", json!({ "trusted": { "turn_store": personal_scope } })),
        ("custom stores null", json!({ "trusted": { "stores": null } })),
        ("custom trusted bool", json!({ "trusted": true, "msg": "hi" })),
        ("custom raw args.store", json!({ "args": { "store": "/tmp/raw-custom.db" } })),
    ] {
        Box::pin(host.call_rpc(NAME, CUSTOM_METHOD, payload.clone(), to))
            .await
            .unwrap_or_else(|e| panic!("{label} should pass through: {e}"));
        let (m, got) = take_last();
        assert_eq!(m, CUSTOM_METHOD);
        assert_no_host_secrets(label, &got);
        assert_eq!(got, payload, "{label} must stay untouched");
    }

    // Bare `probe_rpc` envelopes and unrelated `tools/call` without turn_store/stores/args.store
    // (or with args.store but no trusted envelope) never receive host-bound store credentials.
    for (label, method, payload) in [
        ("bare tools/call", METHOD_TOOLS_CALL, json!({})),
        ("blank-name tools/call", METHOD_TOOLS_CALL, json!({ "name": "  ", "trusted": { "turn_store": team_a_scope } })),
        ("bare event/handle", METHOD_EVENT_HANDLE, json!({})),
        ("blank-kind event/handle", METHOD_EVENT_HANDLE, json!({ "kind": "", "trusted": { "stores": null } })),
        (
            "event/handle raw args.store",
            METHOD_EVENT_HANDLE,
            json!({
                "kind": "turn.start",
                "turn": 0,
                "args": { "store": "/tmp/raw-event.db" },
                "trusted": { "caller": "human:alice", "principal": "human:alice" }
            }),
        ),
        (
            "caller-only tools/call",
            METHOD_TOOLS_CALL,
            json!({
                "name": "probe_read",
                "args": {},
                "turn": 0,
                "trusted": { "caller": "human:alice", "principal": "human:alice" }
            }),
        ),
        (
            "untrusted args.store tools/call",
            METHOD_TOOLS_CALL,
            json!({ "name": "probe_read", "args": { "store": "team-a" }, "turn": 0 }),
        ),
    ] {
        Box::pin(host.call_rpc(NAME, method, payload.clone(), to))
            .await
            .unwrap_or_else(|e| panic!("{label} failed: {e}"));
        let (m, got) = take_last();
        assert_eq!(m, method);
        assert_no_host_secrets(label, &got);
        assert!(
            got.pointer("/trusted/stores").is_none(),
            "{label} must not carry injected stores: {got}"
        );
    }

    // Malformed envelope with spoofed caller `stores` neither injects host bindings nor forwards
    // the spoofed caller `stores`.
    Box::pin(host.call_rpc(
        NAME,
        METHOD_TOOLS_CALL,
        json!({ "trusted": { "stores": { "team-a": { "path": "/tmp/spoof.db" } } } }),
        to,
    ))
    .await
    .expect("malformed envelope stripped");
    let (_, stripped) = take_last();
    assert_no_host_secrets("malformed spoofed stores", &stripped);
    assert!(stripped.pointer("/trusted/stores").is_none(), "{stripped}");

    // Well-formed envelopes with explicit `trusted` + `args.store` or `trusted.stores` receive
    // only the targeted (or primary) binding; well-formed `event/handle` with `turn_store` scopes
    // to allowed_read U allowed_write.
    Box::pin(host.call_rpc(
        NAME,
        METHOD_TOOLS_CALL,
        json!({
            "name": "probe_read",
            "args": { "store": "team-a" },
            "turn": 0,
            "trusted": { "caller": "human:alice", "principal": "human:alice" }
        }),
        to,
    ))
    .await
    .expect("trusted explicit alias");
    let (_, got_alias) = take_last();
    let alias_stores = got_alias["trusted"]["stores"].as_object().unwrap();
    assert_eq!(alias_stores.len(), 1);
    assert_eq!(alias_stores["team-a"]["auth_token"], "host-tok-a");

    Box::pin(host.call_rpc(
        NAME,
        METHOD_TOOLS_CALL,
        json!({
            "name": "probe_read",
            "args": {},
            "turn": 0,
            "trusted": { "caller": "human:alice", "stores": null }
        }),
        to,
    ))
    .await
    .expect("trusted requested stores");
    let (_, got_req) = take_last();
    let req_stores = got_req["trusted"]["stores"].as_object().unwrap();
    assert_eq!(req_stores.len(), 1);
    assert_eq!(req_stores["personal"]["auth_token"], "host-tok-p");

    Box::pin(host.call_rpc(
        NAME,
        METHOD_EVENT_HANDLE,
        json!({
            "kind": "turn.start",
            "turn": 1,
            "payload": {},
            "trusted": { "turn_store": team_a_scope }
        }),
        to,
    ))
    .await
    .expect("scoped event/handle");
    let (_, got_ev) = take_last();
    let ev_stores = got_ev["trusted"]["stores"].as_object().unwrap();
    assert_eq!(ev_stores.len(), 1);
    assert_eq!(ev_stores["team-a"]["auth_token"], "host-tok-a");

    // Active task-local `turn_store` cannot be overridden by `params["trusted"]["turn_store"]`.
    let mut active_ctx = impromptu_core::Context::new();
    active_ctx.set_trusted(TRUSTED_TURN_STORE, team_a_scope.clone());
    let active_ctx = Arc::new(active_ctx);
    for bad_override in [personal_scope.clone(), json!("postgres://u:s3cr3t_pw@h/db")] {
        let mismatch_err = scope_tool_auth_context(
            Arc::clone(&active_ctx),
            Box::pin(host.call_rpc(
                NAME,
                METHOD_TOOLS_CALL,
                json!({
                    "name": "probe_read",
                    "args": {},
                    "turn": 1,
                    "trusted": { "principal": "agent:lead", "turn_store": bad_override }
                }),
                to,
            )),
        )
        .await
        .unwrap_err();
        assert!(
            mismatch_err.contains("permission denied") && !mismatch_err.contains("s3cr3t_pw"),
            "{mismatch_err}"
        );
    }
    assert!(seen.lock().unwrap().is_empty(), "mismatched scope must not reach plugin");

    // Matching and omitted `turn_store` inside `scope_tool_auth_context` succeed, scoped to team-a;
    // bare `json!({})` inside `scope_tool_auth_context` still gets zero host bindings.
    for payload in [
        json!({ "name": "probe_read", "args": {}, "turn": 1, "trusted": { "turn_store": team_a_scope } }),
        json!({ "name": "probe_read", "args": {}, "turn": 1 }),
    ] {
        scope_tool_auth_context(
            Arc::clone(&active_ctx),
            Box::pin(host.call_rpc(NAME, METHOD_TOOLS_CALL, payload, to)),
        )
        .await
        .expect("matching/inherited active turn_store");
        let (_, got) = take_last();
        assert_eq!(got["trusted"]["turn_store"], team_a_scope);
        let fwd = got["trusted"]["stores"].as_object().unwrap();
        assert_eq!(fwd.len(), 1);
        assert_eq!(fwd["team-a"]["auth_token"], "host-tok-a");
    }
    scope_tool_auth_context(
        active_ctx,
        Box::pin(host.call_rpc(NAME, METHOD_TOOLS_CALL, json!({}), to)),
    )
    .await
    .expect("bare tools/call under active scope");
    let (_, got_bare_scoped) = take_last();
    assert_no_host_secrets("bare tools/call under active scope", &got_bare_scoped);
    assert!(got_bare_scoped.pointer("/trusted/stores").is_none(), "{got_bare_scoped}");

    host.shutdown().await;
}

#[test]
fn agent_services_init_keeps_ro_sqlite_read_only_with_daemon_and_sockets() {
    use impromptu_services::services::{AgentServices, AgentServicesInitOpts};
    use impromptu_store::{
        resolve_shared_store_lock_path, resolve_shared_store_pid_path,
        resolve_shared_store_socket_path, socket_admin_token_path, NodePutReq, SharedStoreServer,
        STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV, STORE_BIN_ENV, STORE_SOCKET_BACKEND_ENV,
        STORE_SOCKET_ENV,
    };
    use serde_json::json;

    const ENV_MODE: &str = "IMP_TEST_RO_INIT_MODE";
    const ENV_DIR: &str = "IMP_TEST_RO_INIT_DIR";
    const ENV_HEAD: &str = "IMP_TEST_RO_INIT_HEAD";
    const TEST_NAME: &str = "agent_services_init_keeps_ro_sqlite_read_only_with_daemon_and_sockets";

    let assert_ro_write_rejected =
        |label: &str, st: &Arc<dyn impromptu_core::state::StoreBackend>, expected_head: u64| {
            use impromptu_core::state::StoreBackendExt as _;
            let st = st.as_ref();
        let err = st
            .node_put(
                &Caller::new("human:owner"),
                NodePutReq {
                    id: Some("note:must-fail".into()),
                    tags: vec!["note".into()],
                    body: json!({ "mutated": true }),
                    expected_version: None,
                },
            )
            .expect_err(&format!("{label}: node_put must be rejected on mode=ro SQLite"));
        assert!(
            err.to_ascii_lowercase().contains("read-only")
                || err.to_ascii_lowercase().contains("readonly"),
            "{label}: unexpected error: {err}"
        );
        assert_eq!(st.head_seq().unwrap(), expected_head, "{label}: head_seq changed");
        assert!(st.node_get("model:legacy-ro").unwrap().is_some_and(|n| !n.deleted));
    };

    if let Ok(mode) = std::env::var(ENV_MODE) {
        let root = PathBuf::from(std::env::var(ENV_DIR).unwrap());
        let ro_head: u64 = std::env::var(ENV_HEAD).unwrap().parse().unwrap();
        let ro_db = root.join("ro.db");
        let rw_db = root.join("rw.db");
        let ro_cfg = root.join("ro.toml");
        let mixed_cfg = root.join("mixed.toml");
        let ro_sock = resolve_shared_store_socket_path(&ro_db);
        let ro_lock = resolve_shared_store_lock_path(&ro_sock);
        let ro_tok = socket_admin_token_path(&ro_sock);
        match mode.as_str() {
            "daemon" => {
                // 1. ro primary + ensure_daemon: true, required: false -> no daemon/sidecars, ro open.
                let ro_svc = AgentServices::init(AgentServicesInitOpts {
        store_host: Some(test_services_store_host()),
                    cfg_path: Some(ro_cfg.clone()),
                    open_store: true,
                    open_default_store: false,
                    ensure_daemon: true,
                    ensure_daemon_required: false,
                    ..Default::default()
                })
                .expect("ro primary ensure_daemon best-effort");
                assert!(ro_svc.store_socket.is_none(), "must not spawn daemon on ro primary");
                assert!(ro_svc.store_read_only);
                assert!(!ro_sock.exists() && !ro_lock.exists() && !ro_tok.exists());
                assert!(ro_svc.tools.store_tools_ready);
                assert_ro_write_rejected("ro primary ensure_daemon", ro_svc.store.as_ref().unwrap(), ro_head);
                drop(ro_svc);

                let ro_closed = AgentServices::init(AgentServicesInitOpts {
        store_host: Some(test_services_store_host()),
                    cfg_path: Some(ro_cfg.clone()),
                    open_store: false,
                    open_default_store: false,
                    ensure_daemon: true,
                    ensure_daemon_required: false,
                    ..Default::default()
                })
                .expect("ro primary open_store=false");
                assert!(ro_closed.store_read_only && ro_closed.store_socket.is_none());

                // 2. ro primary + ensure_daemon: true, required: true -> fail closed, no sidecars.
                let err = AgentServices::init(AgentServicesInitOpts {
        store_host: Some(test_services_store_host()),
                    cfg_path: Some(ro_cfg.clone()),
                    open_store: true,
                    open_default_store: false,
                    ensure_daemon: true,
                    ensure_daemon_required: true,
                    ..Default::default()
                })
                .err()
                .expect("ro primary ensure_daemon_required must fail closed");
                assert!(err.contains("read-only"), "unexpected error: {err}");
                assert!(!ro_sock.exists() && !ro_lock.exists() && !ro_tok.exists());

                // 3. rw primary + ro secondary (listed first) + ensure_daemon: true -> daemon on rw,
                //    archive excluded from `stores`, and ro primary over that active SQLite socket stays ro.
                let mixed_svc = AgentServices::init(AgentServicesInitOpts {
        store_host: Some(test_services_store_host()),
                    cfg_path: Some(mixed_cfg),
                    open_store: true,
                    open_default_store: false,
                    ensure_daemon: true,
                    ensure_daemon_required: true,
                    ..Default::default()
                })
                .expect("mixed rw+ro ensure_daemon");
                let active_sock = mixed_svc.store_socket.clone().expect("rw daemon socket");
                assert_eq!(active_sock, resolve_shared_store_socket_path(&rw_db));
                assert!(!ro_sock.exists() && !ro_lock.exists() && !ro_tok.exists());
                assert!(!mixed_svc.store_read_only);
                assert!(mixed_svc.stores.iter().any(|(a, _, _)| a == "personal"));
                assert!(
                    !mixed_svc.stores.iter().any(|(a, _, _)| a == "archive"),
                    "ro secondary must not appear in AgentServices.stores"
                );
                let (_, _, ro_sec) = mixed_svc
                    .read_only_stores
                    .iter()
                    .find(|(a, _, _)| a == "archive")
                    .expect("ro secondary must appear in AgentServices.read_only_stores");
                assert_ro_write_rejected("ro secondary ensure_daemon", ro_sec, ro_head);
                let ro_via_sock = AgentServices::init(AgentServicesInitOpts {
        store_host: Some(test_services_store_host()),
                    cfg_path: Some(ro_cfg),
                    open_store: true,
                    open_default_store: false,
                    ensure_daemon: false,
                    store_socket: Some(active_sock),
                    ..Default::default()
                })
                .expect("ro primary over active SQLite socket");
                assert!(ro_via_sock.store_read_only);
                assert_ro_write_rejected(
                    "ro primary active socket",
                    ro_via_sock.store.as_ref().unwrap(),
                    ro_head,
                );
                drop(ro_via_sock);
                drop(mixed_svc);
            }
            "pg_env_sock" => {
                let env_sock = PathBuf::from(std::env::var(STORE_SOCKET_ENV).unwrap());
                assert!(!env_sock.exists());
                let svc = AgentServices::init(AgentServicesInitOpts {
        store_host: Some(test_services_store_host()),
                    cfg_path: Some(ro_cfg),
                    open_store: true,
                    open_default_store: false,
                    ensure_daemon: false,
                    store_socket: Some(env_sock),
                    ..Default::default()
                })
                .expect("ro SQLite bypasses postgres env socket and opens read-only");
                assert_ro_write_rejected("pg_env_sock", svc.store.as_ref().unwrap(), ro_head);
            }
            "store_env_sock" => {
                let env_sock = PathBuf::from(std::env::var(STORE_SOCKET_ENV).unwrap());
                let svc = AgentServices::init(AgentServicesInitOpts {
        store_host: Some(test_services_store_host()),
                    cfg_path: Some(ro_cfg),
                    open_store: true,
                    open_default_store: false,
                    ensure_daemon: false,
                    store_socket: Some(env_sock.clone()),
                    ..Default::default()
                })
                .expect("ro SQLite routes through backend=store env socket read-only");
                assert!(svc.store_read_only);
                assert_ro_write_rejected("store_env_sock", svc.store.as_ref().unwrap(), ro_head);
                let mixed = AgentServices::init(AgentServicesInitOpts {
        store_host: Some(test_services_store_host()),
                    cfg_path: Some(mixed_cfg),
                    open_store: true,
                    open_default_store: false,
                    ensure_daemon: false,
                    store_socket: Some(env_sock),
                    ..Default::default()
                })
                .expect("mixed rw+ro routes through backend=store env socket");
                assert!(!mixed.store_read_only);
                assert!(!mixed.stores.iter().any(|(a, _, _)| a == "archive"));
                let (_, _, ro_sec) = mixed
                    .read_only_stores
                    .iter()
                    .find(|(a, _, _)| a == "archive")
                    .expect("archive in read_only_stores");
                assert_ro_write_rejected("store_env_sock secondary", ro_sec, ro_head);
            }
            other => panic!("unknown {ENV_MODE}: {other}"),
        }
        return;
    }

    // Isolate IMP_STORE_* env vars in child processes so parallel tests never race on globals.
    let dir = TempDir::new().unwrap();
    let ro_db = dir.path().join("ro.db");
    let rw_db = dir.path().join("rw.db");
    let ro_head = {
        let s = impromptu_store::open_store_path(&ro_db).unwrap();
        s.node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("model:legacy-ro".into()),
                tags: vec!["model".into()],
                body: json!({ "keep": true }),
                expected_version: None,
            },
        )
        .unwrap();
        s.head_seq().unwrap()
    };
    let _ = impromptu_store::open_store_path(&rw_db).unwrap();
    write_file(
        &dir.path().join("ro.toml"),
        &format!("[stores.archive]\npath = \"{}\"\nprimary = true\nmode = \"ro\"\n", ro_db.display()),
    );
    write_file(
        &dir.path().join("mixed.toml"),
        &format!(
            "[stores.archive]\npath = \"{}\"\nmode = \"ro\"\n\n[stores.personal]\npath = \"{}\"\nprimary = true\nmode = \"rw\"\n",
            ro_db.display(),
            rw_db.display(),
        ),
    );

    let exe = std::env::current_exe().expect("current test binary");
    let run_mode = |mode: &str, extra: &[(&str, &str)]| {
        let mut cmd = std::process::Command::new(&exe);
        cmd.env(ENV_MODE, mode)
            .env(ENV_DIR, dir.path())
            .env(ENV_HEAD, ro_head.to_string())
            .env_remove(STORE_SOCKET_ENV)
            .env_remove(STORE_SOCKET_BACKEND_ENV)
            .env_remove(STORE_AUTH_TOKEN_ENV)
            .env_remove(STORE_ADMIN_TOKEN_ENV)
            .env_remove("IMP_STORE_TARGET")
            .env_remove("IMP_STORE_PATH")
            .env_remove("XML_OUTPUT_FILE")
            .env_remove("TESTBRIDGE_TEST_ONLY")
            .env_remove("TEST_SHARD_INDEX")
            .env_remove("TEST_TOTAL_SHARDS")
            .args(["--exact", TEST_NAME, "--test-threads=1", "--nocapture"]);
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("spawn ro init child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        if out.status.success() && stdout.contains("1 passed") {
            None
        } else {
            Some(format!(
                "mode={mode} failed ({:?}):\nstdout:\n{stdout}\nstderr:\n{}",
                out.status,
                String::from_utf8_lossy(&out.stderr),
            ))
        }
    };

    let mut failures = Vec::new();
    if let Some(msg) = run_mode("daemon", &[]) {
        failures.push(msg);
    }
    for db in [&rw_db, &ro_db] {
        let sock = resolve_shared_store_socket_path(db);
        for p in [
            sock.clone(),
            resolve_shared_store_lock_path(&sock),
            resolve_shared_store_pid_path(&sock),
            socket_admin_token_path(&sock),
        ] {
            let _ = fs::remove_file(p);
        }
    }

    let missing_pg_sock = dir.path().join("missing-pg.sock");
    let missing_pg_str = missing_pg_sock.to_string_lossy().into_owned();
    if let Some(msg) = run_mode(
        "pg_env_sock",
        &[
            (STORE_SOCKET_ENV, &missing_pg_str),
            (STORE_SOCKET_BACKEND_ENV, "postgres"),
        ],
    ) {
        failures.push(msg);
    }

    let shared_sock = resolve_shared_store_socket_path(&dir.path().join("shared.db"));
    let _server = SharedStoreServer::spawn(None, None, &shared_sock).expect("spawn shared store");
    let shared_str = shared_sock.to_string_lossy().into_owned();
    let missing_bin = dir.path().join("missing-impromptu-store").to_string_lossy().into_owned();
    if let Some(msg) = run_mode(
        "store_env_sock",
        &[
            (STORE_SOCKET_ENV, &shared_str),
            (STORE_SOCKET_BACKEND_ENV, "store"),
            (STORE_BIN_ENV, &missing_bin),
        ],
    ) {
        failures.push(msg);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n---\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolve_turn_store_gates_uds_read_only_to_sqlite_and_memory() {
    use impromptu_core::rpc::{RpcError, RpcErrorCode};
    use impromptu_services::services::resolve_turn_store;
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::tools::StoreAccessKind;
    use impromptu_store::{
        in_memory_store, redact_store_uri, resolve_shared_store_pid_path,
        resolve_shared_store_socket_path, resolve_unix_client_auth_token, run_unix_store_server,
        socket_admin_token_path, OpenedStore, StoreOpenParams, StoreServerOpener,
    };
    use impromptu_turn::ContextTurnExt;
    use serde_json::json;
    use std::sync::Mutex;

    struct RecordingOpener {
        seen: Arc<Mutex<Vec<(String, bool)>>>,
        backing: Store,
    }
    impl StoreServerOpener for RecordingOpener {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            self.seen.lock().unwrap().push((params.target.clone(), params.read_only));
            if params.target.starts_with("postgres://") && params.read_only {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams,
                    "postgres store does not support read_only store/open mode",
                ));
            }
            Ok(OpenedStore {
                backend: Arc::clone(self.backing.backend()),
                backend_name: if params.target.starts_with("postgres://") {
                    "postgres".into()
                } else {
                    "memory".into()
                },
                path: Some(redact_store_uri(&params.target)),
                shared_hooks: None,
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let sock = resolve_shared_store_socket_path(&dir.path().join("uds-ro-gate.db"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let opener = Arc::new(RecordingOpener {
        seen: Arc::clone(&seen),
        backing: in_memory_store(),
    });
    let sock_srv = sock.clone();
    let srv = tokio::spawn(async move {
        let _ = run_unix_store_server("postgres_store", Some("0.1.0"), opener, &sock_srv).await;
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !sock.exists() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {}", sock.display());
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let tok = fs::read_to_string(socket_admin_token_path(&sock))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| resolve_unix_client_auth_token(&sock))
        .expect("unix socket auth token");

    let mut ctx = impromptu_core::Context::new();
    let pg_uri = "postgres://u:pw@127.0.0.1:5432/team";
    ctx.set_trusted(
        "stores",
        json!({
            "pg-ro": {
                "primary": false,
                "mode": "ro",
                "path": pg_uri,
                "socket": sock.to_string_lossy(),
                "auth_token": tok,
                "principal": "agent:alice--ro",
            },
            "mem-ro": {
                "primary": false,
                "mode": "ro",
                "path": "memory",
                "socket": sock.to_string_lossy(),
                "auth_token": tok,
                "principal": "agent:alice--ro",
            },
        }),
    );
    ctx.extensions.insert(test_services_turn_host());
    ctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({
            "origin_alias": "pg-ro",
            "allowed_read": ["pg-ro", "mem-ro"],
            "allowed_write": ["pg-ro"],
        }),
    );
    let fb = Caller::new("agent:lead");
    let (pg_res, pg_write_err, mem_res) = tokio::task::spawn_blocking(move || {
        let pg = resolve_turn_store(Some(&ctx), None, None, &fb, StoreAccessKind::Read);
        let pw = resolve_turn_store(Some(&ctx), None, None, &fb, StoreAccessKind::Write).err();
        let mem = resolve_turn_store(Some(&ctx), Some("mem-ro"), None, &fb, StoreAccessKind::Read);
        (pg, pw, mem)
    })
    .await
    .unwrap();

    srv.abort();
    for p in [
        sock.clone(),
        socket_admin_token_path(&sock),
        resolve_shared_store_pid_path(&sock),
    ] {
        let _ = fs::remove_file(p);
    }

    let pg = pg_res.expect("mode=ro postgres alias must open over UDS without read_only=true");
    assert!(pg.read_only);
    assert_eq!(pg.caller.principal, "agent:alice--ro");
    assert!(pg_write_err.unwrap().contains("read-only"));
    let mem = mem_res.expect("mode=ro memory alias opens over UDS");
    assert!(mem.read_only);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![(pg_uri.to_string(), false), ("memory".to_string(), true)]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_services_multi_user_startup_seeding_and_cleanup_over_local_and_rpc() {
    use impromptu_core::rpc::RpcError;
    use impromptu_services::plugin_bridge::PluginRecord;
    use impromptu_services::rbac::STORE_MEMBERS_TABLE;
    use impromptu_services::services::{AgentServices, AgentServicesInitOpts, DiagnosticSeverity};
    use impromptu_services::{
        ensure_store_members_table, upsert_store_member, Rbac, StoreMember, StoreMemberRole,
        StoreMemberStatus, StoreRoster, TrustedContext,
    };
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{
        generate_store_secret, in_memory_store, mint_store_auth_token, redact_store_uri,
        resolve_shared_store_pid_path, resolve_shared_store_socket_path,
        run_unix_store_server_with_auth, socket_admin_token_path, write_admin_token_file,
        CommitError, CommitMeta, CommitOp, CommitResult, Handle, NodePutReq, OpenedStore,
        Precondition, StoreBackend, StoreOpenParams, StoreRead, StoreReadResult, StoreServerAuth,
        StoreServerOpener, StoreSessionAuth, StoreSubscription, TableSchema, TableSpec,
        STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV, STORE_PRINCIPAL,
        STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const TEST_NAME: &str =
        "agent_services_multi_user_startup_seeding_and_cleanup_over_local_and_rpc";
    const ENV_MODE: &str = "IMP_TEST_MU_SEED_MODE";
    const ENV_CFG: &str = "IMP_TEST_MU_SEED_CFG";
    const ENV_BUILTIN: &str = "IMP_TEST_MU_SEED_BUILTIN";
    const ENV_OUT: &str = "IMP_TEST_MU_SEED_OUT";
    const SECRET_PW: &str = "s3cr3t_pg_pw";
    const PG_URI: &str = "postgres://svc:s3cr3t_pg_pw@127.0.0.1:5432/workspace";

    if let Ok(mode) = std::env::var(ENV_MODE) {
        let cfg = PathBuf::from(std::env::var(ENV_CFG).expect("cfg env"));
        let builtin = PathBuf::from(std::env::var(ENV_BUILTIN).expect("builtin env"));
        let out_path = PathBuf::from(std::env::var(ENV_OUT).expect("out env"));
        let report = match mode.as_str() {
            "init" => {
                let res = AgentServices::init(AgentServicesInitOpts {
        store_host: Some(test_services_store_host()),
                    cfg_path: Some(cfg),
                    open_store: true,
                    open_default_store: false,
                    ensure_daemon: false,
                    builtin_plugin_roots: vec![builtin],
                    ..Default::default()
                });
                match res {
                    Ok(svc) => json!({
                        "ok": true,
                        "is_remote_rpc": svc.store.as_ref().map(|s| s.is_remote_rpc()),
                        "read_only": svc.store_read_only,
                        "diagnostics": svc.diagnostics,
                    }),
                    Err(err) => json!({ "ok": false, "err": err }),
                }
            }
            "init_and_catalog" => {
                let svc = AgentServices::init(AgentServicesInitOpts {
        store_host: Some(test_services_store_host()),
                    cfg_path: Some(cfg.clone()),
                    open_store: true,
                    open_default_store: false,
                    ensure_daemon: false,
                    builtin_plugin_roots: vec![builtin.clone()],
                    ..Default::default()
                });
                match svc {
                    Ok(svc) => {
                        let (_, cat_diags) = AgentServices::collect_catalog_diagnostics(
                            svc.store.as_deref(),
                            None,
                            Some(&cfg),
                            &[builtin],
                        );
                        json!({
                            "ok": true,
                            "is_remote_rpc": svc.store.as_ref().map(|s| s.is_remote_rpc()),
                            "diagnostics": svc.diagnostics,
                            "catalog_diagnostics": cat_diags,
                        })
                    }
                    Err(err) => json!({ "ok": false, "err": err }),
                }
            }
            "sqlite_mu" => {
                let db = cfg.parent().unwrap().join("local_mu.db");
                let head = {
                    impromptu_store::seed_store_owner_path(&db, "human:owner").unwrap();
                    let s = impromptu_store::open_store_path(&db).expect("open sqlite db");
                    ensure_store_members_table(&s).unwrap();
                    let ctx = TrustedContext::for_turn(
                        "human:owner",
                        "human:owner",
                        None,
                        false,
                        StoreRoster::solo("human:owner"),
                    );
                    upsert_store_member(
                        &s,
                        &ctx,
                        StoreMember::new(
                            "human:alice",
                            StoreMemberRole::Owner,
                            StoreMemberStatus::Active,
                            1,
                        ),
                        None,
                        1,
                    )
                    .unwrap();
                    s.commit_as(
                        &Caller::new("human:alice"),
                        &[],
                        &[CommitOp::PutNode {
                            id: Some(STORE_META_NODE_ID.into()),
                            tags: vec!["kind:policy".into()],
                            owner: "human:alice".into(),
                            body: json!({ "profile": "shared" }),
                        }],
                    )
                    .unwrap();
                    s.head_seq().unwrap()
                };
                match AgentServices::init(AgentServicesInitOpts {
        store_host: Some(test_services_store_host()),
                    cfg_path: Some(cfg),
                    open_store: true,
                    open_default_store: false,
                    ensure_daemon: false,
                    builtin_plugin_roots: vec![builtin],
                    ..Default::default()
                }) {
                    Ok(svc) => {
                        use impromptu_core::state::StoreBackendExt as _;
                        let st = svc.store.as_deref().expect("opened sqlite store");
                        let rows = st
                            .try_table_query::<PluginRecord>(impromptu_store::TableQuery::new())
                            .unwrap();
                        json!({
                            "ok": true,
                            "is_remote_rpc": st.is_remote_rpc(),
                            "head_before": head,
                            "head_after": st.head_seq().unwrap(),
                            "plugin_count": rows.len(),
                            "diagnostics": svc.diagnostics,
                        })
                    }
                    Err(err) => json!({ "ok": false, "err": err }),
                }
            }
            other => panic!("unexpected mode {other}"),
        };
        fs::write(&out_path, serde_json::to_vec(&report).unwrap()).unwrap();
        return;
    }

    #[derive(Default)]
    struct Counts {
        meta_reads: AtomicUsize,
        members_reads: AtomicUsize,
        plugins_ddl: AtomicUsize,
        commits: AtomicUsize,
        fail_meta: Mutex<Option<String>>,
        fail_members: Mutex<Option<String>>,
    }

    impl Counts {
        fn reset(&self) {
            self.meta_reads.store(0, Ordering::SeqCst);
            self.members_reads.store(0, Ordering::SeqCst);
            self.plugins_ddl.store(0, Ordering::SeqCst);
            self.commits.store(0, Ordering::SeqCst);
        }
    }

    struct CountingBackend {
        inner: Arc<dyn StoreBackend>,
        counts: Arc<Counts>,
    }

    impl StoreBackend for CountingBackend {
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if matches!(&req, StoreRead::Node { id } if id == STORE_META_NODE_ID) {
                self.counts.meta_reads.fetch_add(1, Ordering::SeqCst);
                if let Some(err) = self.counts.fail_meta.lock().unwrap().take() {
                    return Err(err);
                }
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if spec.name == STORE_MEMBERS_TABLE {
                self.counts.members_reads.fetch_add(1, Ordering::SeqCst);
                if let Some(err) = self.counts.fail_members.lock().unwrap().take() {
                    return Err(err);
                }
            }
            self.inner.try_read_table_spec(spec, req)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.counts.commits.fetch_add(1, Ordering::SeqCst);
            self.inner.commit(pre, ops)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.counts.commits.fetch_add(1, Ordering::SeqCst);
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            if schema.name == "plugins" {
                self.counts.plugins_ddl.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            if spec.name == "plugins" {
                self.counts.plugins_ddl.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.ensure_table_spec(spec)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
    }

    struct SwapOpener {
        current: Arc<Mutex<Store>>,
    }

    impl StoreServerOpener for SwapOpener {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            let st = self.current.lock().unwrap().clone();
            Ok(OpenedStore {
                backend: Arc::clone(st.backend()),
                backend_name: "postgres".into(),
                path: Some(redact_store_uri(&params.target)),
                shared_hooks: st.hooks().cloned(),
            })
        }
    }

    struct ServerGuard {
        task: tokio::task::JoinHandle<()>,
        sock: PathBuf,
    }

    impl Drop for ServerGuard {
        fn drop(&mut self) {
            self.task.abort();
            for p in [
                self.sock.clone(),
                socket_admin_token_path(&self.sock),
                resolve_shared_store_pid_path(&self.sock),
            ] {
                let _ = fs::remove_file(p);
            }
        }
    }

    let seed_owner = |store: &Store| {
        store.seed_owner("human:alice").unwrap();
        ensure_store_members_table(store).unwrap();
        let ctx = TrustedContext::for_turn(
            "human:alice",
            "human:alice",
            None,
            false,
            StoreRoster::solo("human:alice"),
        );
        upsert_store_member(
            store,
            &ctx,
            StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, 1),
            None,
            1,
        )
        .unwrap();
    };
    let make_hooked = || -> (Store, Store, Arc<Counts>) {
        let base = in_memory_store();
        let counts = Arc::new(Counts::default());
        let wrapped = Store::from_backend(Arc::new(CountingBackend {
            inner: Arc::clone(base.backend()),
            counts: Arc::clone(&counts),
        }));
        let rbac = Rbac::default();
        wrapped
            .mutate_hook_context(|ctx| impromptu_core::Plugin::register(&rbac, ctx))
            .unwrap();
        (base, wrapped, counts)
    };
    let actors_since = |store: &Store, since_seq: u64| -> Vec<String> {
        match store
            .backend()
            .read(StoreRead::EventsSince { since_seq, limit: Some(200) })
            .unwrap()
        {
            StoreReadResult::Events(evs) => evs.into_iter().map(|e| e.actor).collect(),
            other => panic!("unexpected events result: {other:?}"),
        }
    };
    let retired_record = |path: &Path| PluginRecord {
        name: "retired_builtin_ops".into(),
        path: path.display().to_string(),
        enabled: true,
        removed: false,
        source: "builtin".into(),
        plugin_version: None,
        description: String::new(),
        capabilities: json!([]),
        widgets_count: 0,
        layouts_count: 0,
        tools_count: 0,
        skills_count: 0,
        manifest_error: None,
    };

    let dir = TempDir::new().unwrap();
    let builtin_dir = dir.path().join("builtins/active_ops");
    write_file(&builtin_dir.join("plugin.toml"), "name = \"active_ops\"\n");
    let retired_dir = dir.path().join("retired/retired_builtin_ops");
    let empty_cfg = dir.path().join("empty.toml");
    write_file(&empty_cfg, "[plugins]\npaths = []\n");
    let rw_cfg = dir.path().join("pg_rw.toml");
    write_file(
        &rw_cfg,
        &format!("[stores.main]\npath = \"{PG_URI}\"\nprimary = true\nmode = \"rw\"\n\n[plugins]\npaths = []\n"),
    );
    let ro_cfg = dir.path().join("pg_ro.toml");
    write_file(
        &ro_cfg,
        &format!("[stores.main]\npath = \"{PG_URI}\"\nprimary = true\nmode = \"ro\"\n\n[plugins]\npaths = []\n"),
    );

    // 1. Local authoritative MultiUser (ProtectedWrites + Rbac): seeds as Caller::store().
    for use_meta in [true, false] {
        let (base, local, counts) = make_hooked();
        if use_meta {
        } else {
            seed_owner(&base);
        }
        let head = base.head_seq().unwrap();
        counts.reset();
        let (_, diags) = AgentServices::collect_catalog_diagnostics(
            Some(&local),
            None,
            Some(&empty_cfg),
            std::slice::from_ref(&builtin_dir),
        );
        assert!(diags.is_empty(), "use_meta={use_meta}: {diags:?}");
        assert_eq!(list_plugins(&local).unwrap().len(), 1);
        let actors = actors_since(&base, head);
        assert_eq!(actors, vec![STORE_PRINCIPAL.to_string()], "use_meta={use_meta}");
    }

    // 2. Principal-bound SessionScopedBackend on local MultiUser skips without DDL/writes for
    //    listed members, and fails closed without leaking store_members rows for unlisted callers.
    for (principal, want_code, want_sev) in [
        ("human:alice", "plugins_seed_skipped", DiagnosticSeverity::Info),
        ("human:bob", "plugins_seed_skipped", DiagnosticSeverity::Info),
    ] {
        let (base, local, counts) = make_hooked();
        seed_owner(&base);
        let sess = StoreSessionAuth::for_principal(
            StoreServerAuth::unarmed(),
            principal,
        )
        .unwrap();
        let scoped = sess.scoped_store(local);
        let head = base.head_seq().unwrap();
        counts.reset();
        let (_, diags) = AgentServices::collect_catalog_diagnostics(
            Some(&scoped),
            None,
            Some(&empty_cfg),
            std::slice::from_ref(&builtin_dir),
        );
        assert_eq!(counts.plugins_ddl.load(Ordering::SeqCst), 0, "{principal}");
        assert_eq!(counts.commits.load(Ordering::SeqCst), 0, "{principal}");
        assert_eq!(base.head_seq().unwrap(), head, "{principal}");
        assert_eq!(diags.len(), 1, "{principal}: {diags:?}");
        assert_eq!(diags[0].code, want_code, "{principal}: {diags:?}");
        assert_eq!(diags[0].severity, want_sev, "{principal}: {diags:?}");
        if principal == "human:bob" {
            assert!(!diags[0].message.contains("human:alice"), "{diags:?}");
        }
    }

    // 3. Real UDS RPC server (anchored loopback PG primary with ProtectedWrites + Rbac).
    let sock = resolve_shared_store_socket_path(&dir.path().join("mu-seed-uds.db"));
    if let Some(parent) = sock.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let secret = generate_store_secret().unwrap();
    write_admin_token_file(&socket_admin_token_path(&sock), &secret).unwrap();
    let agent_tok = mint_store_auth_token(&secret, None, "agent:w1").unwrap();
    let current = Arc::new(Mutex::new(in_memory_store()));
    let opener = Arc::new(SwapOpener { current: Arc::clone(&current) });
    let sock_srv = sock.clone();
    let _guard = ServerGuard {
        task: tokio::spawn(async move {
            let _ = run_unix_store_server_with_auth(
                "postgres_store",
                Some("0.1.0"),
                opener,
                &sock_srv,
                move |_| StoreServerAuth::with_secret(secret, None).with_primary_target(PG_URI),
            )
            .await;
        }),
        sock: sock.clone(),
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !sock.exists() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {}", sock.display());
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let exe = std::env::current_exe().unwrap();
    let run_child = |label: &str, mode: &str, cfg: &Path, auth_tok: Option<&str>, use_sock: bool| {
        let exe = exe.clone();
        let label = label.to_string();
        let mode = mode.to_string();
        let cfg = cfg.to_path_buf();
        let builtin = builtin_dir.clone();
        let out_path = dir.path().join(format!("out-{label}.json"));
        let sock_str = sock.to_string_lossy().into_owned();
        let auth_tok = auth_tok.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            let mut cmd = std::process::Command::new(&exe);
            cmd.env(ENV_MODE, &mode)
                .env(ENV_CFG, &cfg)
                .env(ENV_BUILTIN, &builtin)
                .env(ENV_OUT, &out_path)
                .env_remove(STORE_SOCKET_ENV)
                .env_remove(STORE_SOCKET_BACKEND_ENV)
                .env_remove(STORE_AUTH_TOKEN_ENV)
                .env_remove(STORE_ADMIN_TOKEN_ENV)
                .env_remove("IMP_STORE_TARGET")
                .env_remove("IMP_STORE_PATH")
                .env_remove("XML_OUTPUT_FILE")
                .env_remove("TESTBRIDGE_TEST_ONLY")
                .env_remove("TEST_SHARD_INDEX")
                .env_remove("TEST_TOTAL_SHARDS")
                .args(["--exact", TEST_NAME, "--test-threads=1", "--nocapture"]);
            if use_sock {
                cmd.env(STORE_SOCKET_ENV, &sock_str)
                    .env(STORE_SOCKET_BACKEND_ENV, "postgres");
            }
            if let Some(tok) = auth_tok {
                cmd.env(STORE_AUTH_TOKEN_ENV, tok);
            }
            let out = cmd.output().expect("spawn child");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("1 passed"),
                "{label} child crashed ({:?}):\n{stdout}\n{}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
            let raw = fs::read_to_string(&out_path).expect("read child report");
            serde_json::from_str::<serde_json::Value>(&raw).expect("parse child report")
        })
    };
    let assert_skipped_info = |label: &str, diags: &serde_json::Value| {
        let arr = diags.as_array().expect("diagnostics array");
        assert_eq!(arr.len(), 1, "{label}: {diags}");
        assert_eq!(arr[0]["code"], "plugins_seed_skipped", "{label}: {diags}");
        assert_eq!(arr[0]["severity"], "info", "{label}: {diags}");
        assert!(!diags.to_string().contains(SECRET_PW), "{label}: {diags}");
    };

    // 3a. Remote RPC MultiUser (store:meta & store_members-only, with/without STORE_AUTH_TOKEN_ENV),
    // including a store-owned legacy model node rejected by auth.rs/ProtectedWrites.
    for (label, use_meta, tok, with_legacy) in [
        ("mu-meta-admin", true, None, true),
        ("mu-meta-agent", true, Some(agent_tok.as_str()), true),
        ("mu-members-admin", false, None, true),
        ("mu-members-agent", false, Some(agent_tok.as_str()), false),
    ] {
        let (base, wrapped, counts) = make_hooked();
        if use_meta {
        } else {
            seed_owner(&base);
        }
        if with_legacy {
            base.node_put(
                &Caller::store(),
                NodePutReq {
                    id: Some("model:legacy".into()),
                    tags: vec!["model".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
        } else {
            base.table_put(&Caller::store(), &retired_record(&retired_dir), Some(0), false)
                .unwrap();
        }
        let head = base.head_seq().unwrap();
        counts.reset();
        *current.lock().unwrap() = wrapped;
        let rep = run_child(label, "init_and_catalog", &rw_cfg, tok, true).await.unwrap();
        assert_eq!(rep["ok"], true, "{label}: {rep}");
        assert_eq!(rep["is_remote_rpc"], true, "{label}: {rep}");
        assert_skipped_info(label, &rep["diagnostics"]);
        assert_skipped_info(label, &rep["catalog_diagnostics"]);
        assert_eq!(counts.plugins_ddl.load(Ordering::SeqCst), 0, "{label}");
        assert_eq!(counts.commits.load(Ordering::SeqCst), 0, "{label}");
        assert_eq!(base.head_seq().unwrap(), head, "{label}");
        assert!(actors_since(&base, head).is_empty(), "{label}");
    }

    // 3b. SingleUser loopback PG RPC parity: seeds + prunes retired builtins as human:owner,
    // and suppresses permission denied for a scoped STORE_AUTH_TOKEN_ENV child.
    for (label, empty_members) in [("su-absent", false), ("su-empty", true)] {
        let (base, wrapped, counts) = make_hooked();
        if empty_members {
            ensure_store_members_table(&base).unwrap();
        }
        base.table_put(&Caller::store(), &retired_record(&retired_dir), Some(0), false)
            .unwrap();
        let head = base.head_seq().unwrap();
        counts.reset();
        *current.lock().unwrap() = wrapped;
        let rep = run_child(label, "init", &rw_cfg, None, true).await.unwrap();
        assert_eq!(rep["ok"], true, "{label}: {rep}");
        assert_eq!(rep["diagnostics"][0]["code"], "plugins_seed_skipped", "{label}: {rep}");
        assert_eq!(base.head_seq().unwrap(), head, "{label}");
        assert!(actors_since(&base, head).is_empty(), "{label}");
    }
    {
        let (base, wrapped, counts) = make_hooked();
        let head = base.head_seq().unwrap();
        counts.reset();
        *current.lock().unwrap() = wrapped;
        let rep = run_child("su-agent", "init", &rw_cfg, Some(&agent_tok), true).await.unwrap();
        assert_eq!(rep["ok"], true, "su-agent: {rep}");
        assert_eq!(rep["diagnostics"][0]["code"], "plugins_seed_skipped", "su-agent: {rep}");
        assert_eq!(base.head_seq().unwrap(), head);
    }

    // 3c. mode = "ro" primary skips seeding and cleanup completely (0 probe/DDL/write RPCs).
    {
        let (base, wrapped, counts) = make_hooked();
        let head = base.head_seq().unwrap();
        counts.reset();
        *current.lock().unwrap() = wrapped;
        let rep = run_child("ro-primary", "init", &ro_cfg, None, true).await.unwrap();
        assert_eq!(rep["ok"], true, "ro-primary: {rep}");
        assert_eq!(rep["read_only"], true, "ro-primary: {rep}");
        assert_eq!(rep["diagnostics"], json!([]), "ro-primary: {rep}");
        assert_eq!(counts.meta_reads.load(Ordering::SeqCst), 0);
        assert_eq!(counts.members_reads.load(Ordering::SeqCst), 0);
        assert_eq!(counts.plugins_ddl.load(Ordering::SeqCst), 0);
        assert_eq!(counts.commits.load(Ordering::SeqCst), 0);
        assert_eq!(base.head_seq().unwrap(), head);
    }

    // 3d. Remote RPC AgentServices::init skips startup plugin seeding without leaking URIs
    //     or issuing any DDL/writes (even when store_members/store:meta reads are faulted).
    for (label, fail_meta) in [("fail-meta", true), ("fail-members", false)] {
        let (base, wrapped, counts) = make_hooked();
        let err_msg = format!("backend read failed for {PG_URI}");
        if fail_meta {
            *counts.fail_meta.lock().unwrap() = Some(err_msg);
        } else {
            *counts.fail_members.lock().unwrap() = Some(err_msg);
        }
        let head = base.head_seq().unwrap();
        counts.reset();
        *current.lock().unwrap() = wrapped;
        let rep = run_child(label, "init", &rw_cfg, None, true).await.unwrap();
        if rep["ok"] == false {
            let err = rep["err"].as_str().expect("error string");
            assert!(err.contains("backend read failed") && err.contains("<redacted>"), "{label}: {err}");
            assert!(!err.contains(SECRET_PW), "{label}: {err}");
        } else {
            assert_skipped_info(label, &rep["diagnostics"]);
            assert!(!rep.to_string().contains(SECRET_PW), "{label}: {rep}");
        }
        assert_eq!(counts.plugins_ddl.load(Ordering::SeqCst), 0, "{label}");
        assert_eq!(counts.commits.load(Ordering::SeqCst), 0, "{label}");
        assert_eq!(base.head_seq().unwrap(), head, "{label}");
    }

    // 3e. AgentServices::init on a local SQLite MultiUser DB (opened via RpcStoreOpener, so
    // is_remote_rpc() == true) succeeds without writing plugins or advancing head_seq.
    {
        let sqlite_db = dir.path().join("local_mu.db");
        let sqlite_cfg = dir.path().join("sqlite_mu.toml");
        write_file(
            &sqlite_cfg,
            &format!(
                "[stores.main]\npath = \"{}\"\nprimary = true\nmode = \"rw\"\n\n[plugins]\npaths = []\n",
                sqlite_db.display()
            ),
        );
        let rep = run_child("sqlite-mu", "sqlite_mu", &sqlite_cfg, None, false).await.unwrap();
        assert_eq!(rep["ok"], true, "sqlite-mu: {rep}");
        assert_eq!(rep["is_remote_rpc"], true, "sqlite-mu: {rep}");
        assert_eq!(rep["head_after"], rep["head_before"], "sqlite-mu: {rep}");
        assert_eq!(rep["plugin_count"], 0, "sqlite-mu: {rep}");
        assert_skipped_info("sqlite-mu", &rep["diagnostics"]);
    }
}

#[tokio::test]
async fn setup_error_reconcile_deduplicates_unchanged_and_emits_on_real_transitions() {
    use impromptu_core::plugin::{SetupAuthDecl, SetupBinaryDecl};
    use impromptu_services::plugin_host::PluginHostSetup;
    use impromptu_services::plugin_setup::{
        AuthProbeOutcome, BinaryProbeOutcome, HostRecipeExecutor, SetupProbe,
    };
    use impromptu_services::secrets::SecretStore;
    use std::sync::Mutex;

    struct DynamicSource {
        entries: Mutex<Vec<DesiredPluginEntry>>,
    }

    impl DesiredPluginSource for DynamicSource {
        fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
            Ok(self.entries.lock().unwrap().clone())
        }

        fn ensure_tables(&self, _spec: &PluginSpec) -> Result<(), String> {
            Ok(())
        }
    }

    #[derive(Default)]
    struct RecordingStatusSink {
        statuses: Mutex<Vec<PluginRuntimeStatus>>,
    }

    impl RecordingStatusSink {
        fn for_plugin(&self, name: &str) -> Vec<PluginRuntimeStatus> {
            self.statuses
                .lock()
                .unwrap()
                .iter()
                .filter(|s| s.name == name)
                .cloned()
                .collect()
        }
    }

    impl EmitSink for RecordingStatusSink {
        fn emit_plugin_event(&self, _plugin: &str, _event: Event) -> Result<(), String> {
            Ok(())
        }

        fn emit_status(&self, status: &PluginRuntimeStatus) -> Result<(), String> {
            self.statuses.lock().unwrap().push(status.clone());
            Ok(())
        }
    }

    struct ScriptedSetupProbe {
        auth_outcome: Mutex<AuthProbeOutcome>,
        panic_msg: Mutex<Option<String>>,
    }

    impl SetupProbe for ScriptedSetupProbe {
        fn has_binary(&self, _binary: &str) -> bool {
            true
        }

        fn probe_binary(
            &self,
            decl: &SetupBinaryDecl,
            _override_path: Option<&str>,
        ) -> BinaryProbeOutcome {
            let bin = decl.effective_binary();
            if bin == "panic-cli" {
                let maybe_panic = self
                    .panic_msg
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Some(msg) = maybe_panic {
                    panic!("{msg}");
                }
            }
            BinaryProbeOutcome::Found {
                path: format!("/usr/bin/{bin}"),
                version_output: format!("{bin} 1.0.0"),
            }
        }

        fn probe_auth(&self, _plugin: &str, _decl: &SetupAuthDecl) -> AuthProbeOutcome {
            self.auth_outcome.lock().unwrap().clone()
        }
    }

    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");
    write_file(&cfg_path, "[plugins]\n");

    let auth_dir = dir.path().join("plugs/auth_plug");
    write_file(
        &auth_dir.join("plugin.toml"),
        "name = \"auth_plug\"\nversion = \"0.1.0\"\n[setup.auth]\nlabel = \"Auth\"\nprobe_cmd = [\"auth-cli\", \"status\"]\n",
    );
    let panic_dir = dir.path().join("plugs/panic_plug");
    write_file(
        &panic_dir.join("plugin.toml"),
        "name = \"panic_plug\"\nversion = \"0.1.0\"\n[setup]\n[[setup.requires_binaries]]\nname = \"Panic\"\nbinary = \"panic-cli\"\n",
    );

    let source = Arc::new(DynamicSource {
        entries: Mutex::new(vec![
            DesiredPluginEntry {
                name: "auth_plug".into(),
                path: auth_dir.clone(),
                enabled: true,
                removed: false,
                source: "builtin".into(),
            },
            DesiredPluginEntry {
                name: "panic_plug".into(),
                path: panic_dir.clone(),
                enabled: true,
                removed: false,
                source: "builtin".into(),
            },
        ]),
    });
    let sink = Arc::new(RecordingStatusSink::default());
    let probe = Arc::new(ScriptedSetupProbe {
        auth_outcome: Mutex::new(AuthProbeOutcome::Unauthenticated {
            detail: Some("sign in required".into()),
        }),
        panic_msg: Mutex::new(Some("simulated setup check failure".into())),
    });

    let host = PluginHost::new(
        PluginHostConfig {
            cfg_path: Some(cfg_path.clone()),
            ..Default::default()
        },
        Arc::clone(&source) as Arc<dyn DesiredPluginSource>,
        Arc::clone(&sink) as Arc<dyn EmitSink>,
        None,
    );
    host.attach_setup(PluginHostSetup {
        secret_store: Arc::new(
            SecretStore::vault_only(dir.path().join("secrets")).with_env_fallback(false),
        ),
        probe: Arc::clone(&probe) as Arc<dyn SetupProbe>,
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: None,
    });
    let mut status_rx = host.subscribe_status();

    // Tick 1: initial setup errors emit once each with populated last_heartbeat_ms.
    host.reconcile_once().await.unwrap();
    let gen_after_tick1 = *status_rx.borrow_and_update();
    let auth_events = sink.for_plugin("auth_plug");
    assert_eq!(auth_events.len(), 1, "expected 1 initial auth_plug status: {auth_events:?}");
    assert_eq!(auth_events[0].state, PluginRunState::Error);
    assert!(
        auth_events[0]
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("[setup:needs_auth]")),
        "unexpected auth_plug error: {:?}",
        auth_events[0].last_error
    );
    let auth_ts1 = auth_events[0]
        .last_heartbeat_ms
        .expect("initial [setup:needs_auth] status must carry Some(last_heartbeat_ms)");

    let panic_events = sink.for_plugin("panic_plug");
    assert_eq!(panic_events.len(), 1, "expected 1 initial panic_plug status: {panic_events:?}");
    assert_eq!(panic_events[0].state, PluginRunState::Error);
    assert!(
        panic_events[0]
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("[setup:error]") && e.contains("simulated setup check failure")),
        "unexpected panic_plug error: {:?}",
        panic_events[0].last_error
    );
    let panic_ts1 = panic_events[0]
        .last_heartbeat_ms
        .expect("initial [setup:error] status must carry Some(last_heartbeat_ms)");

    // Ticks 2 & 3 across advancing wall-clock ms: unchanged setup errors emit 0 duplicates
    // and keep status_tx + last_heartbeat_ms unchanged.
    for _ in 0..2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
        host.reconcile_once().await.unwrap();
    }
    assert_eq!(
        sink.for_plugin("auth_plug").len(),
        1,
        "unchanged [setup:needs_auth] must not re-emit across reconcile ticks"
    );
    assert_eq!(
        sink.for_plugin("panic_plug").len(),
        1,
        "unchanged [setup:error] must not re-emit across reconcile ticks"
    );
    assert_eq!(
        *status_rx.borrow(),
        gen_after_tick1,
        "unchanged setup errors must not bump status_tx"
    );
    assert_eq!(host.status("auth_plug").unwrap().last_heartbeat_ms, Some(auth_ts1));
    assert_eq!(host.status("panic_plug").unwrap().last_heartbeat_ms, Some(panic_ts1));

    // Real transition 1a: changing setup state/summary on auth_plug emits immediately with fresh ts.
    *probe.auth_outcome.lock().unwrap() = AuthProbeOutcome::Error("auth endpoint down".into());
    tokio::time::sleep(Duration::from_millis(5)).await;
    host.reconcile_once().await.unwrap();
    let gen_after_auth_change = *status_rx.borrow_and_update();
    assert!(gen_after_auth_change > gen_after_tick1);
    let auth_events = sink.for_plugin("auth_plug");
    assert_eq!(auth_events.len(), 2);
    assert!(
        auth_events[1]
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("[setup:error]") && e.contains("auth endpoint down")),
        "unexpected updated auth_plug error: {:?}",
        auth_events[1].last_error
    );
    let auth_ts2 = auth_events[1].last_heartbeat_ms.unwrap();
    assert!(auth_ts2 > auth_ts1, "expected fresh heartbeat ts2 ({auth_ts2}) > ts1 ({auth_ts1})");

    // Unchanged follow-up tick on the new [setup:error] state stays deduplicated.
    tokio::time::sleep(Duration::from_millis(5)).await;
    host.reconcile_once().await.unwrap();
    assert_eq!(sink.for_plugin("auth_plug").len(), 2);
    assert_eq!(*status_rx.borrow(), gen_after_auth_change);

    // Real transition 1b: changing JoinError panic message emits immediately with fresh ts.
    *probe.panic_msg.lock().unwrap() = Some("different setup check failure".into());
    tokio::time::sleep(Duration::from_millis(5)).await;
    host.reconcile_once().await.unwrap();
    let panic_events = sink.for_plugin("panic_plug");
    assert_eq!(panic_events.len(), 2);
    assert!(
        panic_events[1]
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("different setup check failure")),
        "unexpected updated panic_plug error: {:?}",
        panic_events[1].last_error
    );
    let panic_ts2 = panic_events[1].last_heartbeat_ms.unwrap();
    assert!(
        panic_ts2 > panic_ts1,
        "expected fresh panic heartbeat ts2 ({panic_ts2}) > ts1 ({panic_ts1})"
    );

    // Real transition 2: changing spec_hash (via plugin config) emits even with identical last_error.
    let spec_hash_before = auth_events[1].spec_hash;
    write_file(&cfg_path, "[plugins]\n\n[auth_plug]\nmode = \"v2\"\n");
    tokio::time::sleep(Duration::from_millis(5)).await;
    host.reconcile_once().await.unwrap();
    let auth_events = sink.for_plugin("auth_plug");
    assert_eq!(auth_events.len(), 3, "spec_hash change must emit a fresh status");
    assert_ne!(auth_events[2].spec_hash, spec_hash_before);
    assert_eq!(auth_events[2].last_error, auth_events[1].last_error);
    let auth_ts3 = auth_events[2].last_heartbeat_ms.unwrap();
    assert!(auth_ts3 > auth_ts2, "expected fresh heartbeat ts3 ({auth_ts3}) > ts2 ({auth_ts2})");

    // Real transition 3: error -> running -> stopped -> error emits fresh setup error status.
    *probe.auth_outcome.lock().unwrap() = AuthProbeOutcome::Authenticated { detail: None };
    tokio::time::sleep(Duration::from_millis(5)).await;
    host.reconcile_once().await.unwrap();
    assert_eq!(host.status("auth_plug").unwrap().state, PluginRunState::Running);

    source.entries.lock().unwrap()[0].enabled = false;
    host.reconcile_once().await.unwrap();
    assert_eq!(host.status("auth_plug").unwrap().state, PluginRunState::Stopped);

    *probe.auth_outcome.lock().unwrap() = AuthProbeOutcome::Unauthenticated {
        detail: Some("sign in required".into()),
    };
    source.entries.lock().unwrap()[0].enabled = true;
    tokio::time::sleep(Duration::from_millis(5)).await;
    host.reconcile_once().await.unwrap();
    let after_reenter = host.status("auth_plug").unwrap();
    assert_eq!(after_reenter.state, PluginRunState::Error);
    let auth_ts4 = after_reenter.last_heartbeat_ms.unwrap();
    assert!(auth_ts4 > auth_ts3, "expected fresh heartbeat ts4 ({auth_ts4}) > ts3 ({auth_ts3})");
}

#[tokio::test]
async fn running_plugin_live_reload_updates_heartbeat() {
    use impromptu_core::plugin::{
        register_builtin_plugin, BuiltinEntry, ConfigReloadParams, ConfigReloadResult, HelloParams,
        HelloReply, ShutdownParams, CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD,
        METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{MethodSpec, RpcPeer, RpcRegistry};
    use serde_json::{json, Value};
    use std::sync::Mutex;
    use tokio::io::BufReader;

    const NAME: &str = "inproc_reload_heartbeat";
    const MANIFEST: &str = r#"
name = "inproc_reload_heartbeat"
version = "0.1.0"
rpc_version = 1
cmd = ["inproc-reload-heartbeat"]
handshake = true
"#;
    register_builtin_plugin(BuiltinEntry::new(
        NAME,
        "inproc-reload-heartbeat",
        Some(MANIFEST),
        move |_launch, r, w| async move {
            let mut reg = RpcRegistry::new();
            reg.register_rpc(METHOD_PLUGIN_HELLO, |_: Value| async move {
                Ok(HelloReply {
                    name: Some(NAME.into()),
                    version: Some("0.1.0".into()),
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    methods: vec![
                        MethodSpec::rpc::<HelloParams, HelloReply>(METHOD_PLUGIN_HELLO),
                        MethodSpec::notify::<ShutdownParams>(METHOD_PLUGIN_SHUTDOWN),
                        MethodSpec::rpc::<ConfigReloadParams, ConfigReloadResult>(
                            METHOD_CONFIG_RELOAD,
                        ),
                    ],
                    ..Default::default()
                })
            })
            .unwrap();
            reg.register_rpc(METHOD_CONFIG_RELOAD, |_: ConfigReloadParams| async move {
                Ok(ConfigReloadResult { ok: true, ..Default::default() })
            })
            .unwrap();
            reg.register_rpc(METHOD_PLUGIN_SHUTDOWN, |_: Value| async move {
                Ok(json!({ "ok": true }))
            })
            .unwrap();
            let peer = RpcPeer::spawn(BufReader::new(r), w, reg);
            peer.wait_closed().await;
            Ok(())
        },
    ));

    #[derive(Default)]
    struct RecordingSink {
        statuses: Mutex<Vec<PluginRuntimeStatus>>,
    }

    impl EmitSink for RecordingSink {
        fn emit_plugin_event(&self, _plugin: &str, _event: Event) -> Result<(), String> {
            Ok(())
        }

        fn emit_status(&self, status: &PluginRuntimeStatus) -> Result<(), String> {
            self.statuses.lock().unwrap().push(status.clone());
            Ok(())
        }
    }

    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");
    write_file(&cfg_path, "[plugins]\n\n[inproc_reload_heartbeat]\nstep = 1\n");
    let pdir = dir.path().join(NAME);
    write_file(&pdir.join("plugin.toml"), MANIFEST);

    let store = impromptu_store::in_memory_store();
    store.seed_owner("human:owner").unwrap();
    let spec = load_spec_from_path(&pdir, Some(&cfg_path)).unwrap();
    let caller = Caller::new("human:owner");
    upsert_plugin_spec(&store, &caller, &spec, "builtin").unwrap();
    set_plugin_enabled(&store, &caller, NAME, Some(true)).unwrap();

    let desired = Arc::new(StoreDesiredSource { store: store.clone(), require_table_cap: false });
    let sink = Arc::new(RecordingSink::default());
    let host = PluginHost::new(
        PluginHostConfig {
            cfg_path: Some(cfg_path.clone()),
            ..Default::default()
        },
        desired,
        Arc::clone(&sink) as Arc<dyn EmitSink>,
        None,
    );

    host.reconcile_once().await.unwrap();
    let st1 = host.status(NAME).unwrap();
    assert_eq!(st1.state, PluginRunState::Running);
    let hb1 = st1.last_heartbeat_ms.expect("running plugin must carry last_heartbeat_ms");

    tokio::time::sleep(Duration::from_millis(5)).await;
    write_file(&cfg_path, "[plugins]\n\n[inproc_reload_heartbeat]\nstep = 2\n");
    host.reconcile_once().await.unwrap();

    let st2 = host.status(NAME).unwrap();
    assert_eq!(st2.state, PluginRunState::Running);
    assert_ne!(st2.spec_hash, st1.spec_hash);
    let hb2 = st2.last_heartbeat_ms.expect("reloaded running plugin must carry last_heartbeat_ms");
    assert!(hb2 > hb1, "live-reload heartbeat hb2 ({hb2}) must advance past hb1 ({hb1})");
    let running_emissions: Vec<_> = sink
        .statuses
        .lock()
        .unwrap()
        .iter()
        .filter(|s| s.name == NAME && s.state == PluginRunState::Running)
        .cloned()
        .collect();
    assert_eq!(running_emissions.len(), 2, "expected initial + reloaded Running status emissions");
    assert_eq!(running_emissions[1].last_heartbeat_ms, Some(hb2));

    host.shutdown().await;
}

#[tokio::test]
async fn setup_probe_cancellation_kills_slow_child_promptly_and_skips_inbox_sync() {
    use impromptu_services::plugin_host::PluginHostSetup;
    use impromptu_services::plugin_setup::{
        setup_inbox_node_id, HostRecipeExecutor, HostSetupProbe,
    };
    use impromptu_services::secrets::SecretStore;

    let dir = TempDir::new().unwrap();
    let probe_pid_file = dir.path().join("probe.pid");
    let auth_marker_file = dir.path().join("auth.ran");
    let slow_bin = dir.path().join("slow-probe-bin");
    let slow_auth = dir.path().join("slow-auth-bin");

    // Slow binary probe records its PID and sleeps for 30s (longer than the 3s probe timeout).
    write_executable(
        &slow_bin,
        &format!(
            "#!/bin/sh\necho $$ > \"{}\"\nexec sleep 30\n",
            probe_pid_file.display()
        ),
    );
    write_executable(
        &slow_auth,
        &format!(
            "#!/bin/sh\necho ran > \"{}\"\nexit 0\n",
            auth_marker_file.display()
        ),
    );

    const NAME: &str = "slow_setup_cancel_plugin";
    let manifest = format!(
        r#"
name = "{NAME}"
version = "0.1.0"
rpc_version = 1
cmd = ["/bin/true"]

[setup]
[[setup.requires_binaries]]
name = "slow-bin"
binary = "slow-probe-bin"
config_key = "binary_path"
version_args = ["--version"]

[setup.auth]
label = "Slow auth"
probe_cmd = ["{auth_path}"]
"#,
        auth_path = slow_auth.display(),
    );

    let cfg_path = dir.path().join("config.toml");
    write_file(
        &cfg_path,
        &format!(
            "[plugins.{NAME}]\nbinary_path = \"{}\"\n",
            slow_bin.display()
        ),
    );
    let pdir = dir.path().join(NAME);
    write_file(&pdir.join("plugin.toml"), &manifest);
    let spec = load_spec_from_path(&pdir, Some(&cfg_path)).unwrap();

    let store = impromptu_store::in_memory_store();
    store.seed_owner("human:owner").unwrap();
    let caller = Caller::new("human:owner");
    upsert_plugin_spec(&store, &caller, &spec, "builtin").unwrap();
    set_plugin_enabled(&store, &caller, NAME, Some(true)).unwrap();

    let secrets =
        Arc::new(SecretStore::vault_only(dir.path().join("secrets")).with_env_fallback(false));
    let desired = Arc::new(StoreDesiredSource { store: store.clone(), require_table_cap: false });
    let sink = Arc::new(StoreEmitSink { store: store.clone() });
    let host = PluginHost::new(
        PluginHostConfig { cfg_path: Some(cfg_path), ..Default::default() },
        desired,
        sink,
        None,
    );
    host.attach_setup(PluginHostSetup {
        secret_store: secrets,
        probe: Arc::new(HostSetupProbe::default()),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: Some(Arc::new(store.clone())),
    });

    let cancel = CancellationToken::new();
    let cancel_for_reconcile = cancel.clone();
    let host_for_reconcile = host.clone();
    let reconcile_handle = tokio::spawn(async move {
        host_for_reconcile
            .reconcile_once_with_cancel(Some(&cancel_for_reconcile))
            .await
    });

    // Wait until the slow binary probe subprocess has actually started.
    assert!(
        wait_until(Duration::from_secs(3), || {
            fs::read_to_string(&probe_pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .is_some()
        })
        .await,
        "slow binary probe never spawned"
    );
    let probe_pid: u32 = fs::read_to_string(&probe_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pid_alive(probe_pid), "expected probe pid {probe_pid} to be alive before cancel");

    let cancel_started = std::time::Instant::now();
    cancel.cancel();

    reconcile_handle.await.unwrap().unwrap();
    assert!(
        wait_until(Duration::from_millis(500), || !pid_alive(probe_pid)).await,
        "cancelled probe child {probe_pid} was not killed and reaped within 500ms (elapsed {:?})",
        cancel_started.elapsed()
    );
    assert!(
        cancel_started.elapsed() < Duration::from_millis(500),
        "probe cancellation took {:?} (>= 500ms)",
        cancel_started.elapsed()
    );
    assert!(
        !auth_marker_file.exists(),
        "subsequent auth probe must not run after cancellation"
    );
    // Give any stray blocking thread a moment if it hadn't exited yet, then verify no stale
    // setup_required inbox card was written.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let card_id = setup_inbox_node_id(NAME);
    assert!(
        store.node_get(&card_id).unwrap().is_none(),
        "cancelled setup probe must not persist a stale setup inbox card"
    );

    host.shutdown().await;
}

fn bridge_test_table_decl(name: &str, file: Option<&str>) -> impromptu_core::plugin::TableDecl {
    use impromptu_core::plugin::{TableColDecl, TableDecl};
    TableDecl {
        name: name.into(),
        primary_key: "id".into(),
        versioned: true,
        columns: vec![TableColDecl {
            name: "id".into(),
            ty: "text".into(),
            nullable: false,
        }],
        indexes: Vec::new(),
        file: file.map(str::to_string),
    }
}

fn bridge_test_store_members_decl() -> impromptu_core::plugin::TableDecl {
    use impromptu_core::plugin::{TableColDecl, TableDecl};
    TableDecl {
        name: impromptu_core::state::STORE_MEMBERS_TABLE.into(),
        primary_key: "principal".into(),
        versioned: true,
        columns: vec![
            TableColDecl { name: "principal".into(), ty: "text".into(), nullable: false },
            TableColDecl { name: "role".into(), ty: "text".into(), nullable: false },
            TableColDecl { name: "status".into(), ty: "text".into(), nullable: false },
        ],
        indexes: Vec::new(),
        file: None,
    }
}

fn revoke_test_plugin_principal(store: &Store, principal: &str) {
    use impromptu_core::state::{CommitOp, STORE_PRINCIPAL};
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(principal.into()),
                tags: vec!["actor".into(), "disabled".into()],
                owner: STORE_PRINCIPAL.into(),
                body: serde_json::json!({}),
            }],
        )
        .unwrap();
}

#[test]
fn store_plugin_bridge_state_get_enforces_session_read_policy() {
    use impromptu_core::plugin::{PluginStoreBridge, METHOD_STATE_GET};
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_core::state::{
        CommitMeta, CommitOp, PolicyRbacDoc, PolicyRole, RbacNodeRule, POLICY_RBAC,
        STORE_PRINCIPAL,
    };
    use serde_json::{json, Value};

    let store = impromptu_store::in_memory_store();
    store
        .backend()
        .commit_with_meta(
            "human:alice",
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:lead".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: "human:alice".into(),
                    body: json!({ "model": "test-model", "spec": { "token_job": "job-1" } }),
                },
                CommitOp::PutNode {
                    id: Some("note:deleted".into()),
                    tags: vec!["note".into()],
                    owner: "human:alice".into(),
                    body: json!({ "text": "bye" }),
                },
                CommitOp::PutNode {
                    id: Some("note:owner_only".into()),
                    tags: vec!["note".into(), "visibility:owner_only".into()],
                    owner: "human:alice".into(),
                    body: json!({ "secret": "no" }),
                },
                CommitOp::PutNode {
                    id: Some("classified:doc".into()),
                    tags: vec!["note".into()],
                    owner: "human:alice".into(),
                    body: json!({ "secret": "rbac" }),
                },
                CommitOp::PutNode {
                    id: Some("inbox:swarm:other".into()),
                    tags: vec!["inbox".into()],
                    owner: "agent:other".into(),
                    body: json!({ "secret": "inbox" }),
                },
                CommitOp::PutNode {
                    id: Some("state:x".into()),
                    tags: vec!["state".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "secret": "state" }),
                },
            ],
            &CommitMeta::default(),
        )
        .unwrap();
    store
        .backend()
        .commit_with_meta(
            "human:alice",
            &[],
            &[CommitOp::DeleteNode {
                id: "note:deleted".into(),
                actor: "human:alice".into(),
            }],
            &CommitMeta::default(),
        )
        .unwrap();

    let mut rbac = PolicyRbacDoc { enabled: true, ..Default::default() };
    rbac.node_id_prefix_rules.insert(
        "classified:".into(),
        RbacNodeRule { min_read_role: Some(PolicyRole::Owner), ..Default::default() },
    );
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: STORE_PRINCIPAL.into(),
                body: serde_json::to_value(&rbac).unwrap(),
            }],
        )
        .unwrap();

    let bridge = StorePluginBridge::with_rpc_host(Arc::new(TestBridgeRpcHost(store.clone())));
    bridge.attach(&store, "lead", &[], &[], &[]).unwrap();

    let lead = bridge
        .call_rpc("telemetry", METHOD_STATE_GET, json!({ "key": "node:agent:lead" }))
        .unwrap();
    assert_eq!(lead["id"], json!("agent:lead"));
    assert_eq!(lead["body"]["model"], json!("test-model"));
    assert_eq!(lead["body"]["spec"]["token_job"], json!("job-1"));

    for absent in ["node:missing:1", "node:note:deleted"] {
        let got = bridge
            .call_rpc("telemetry", METHOD_STATE_GET, json!({ "key": absent }))
            .unwrap();
        assert_eq!(got, Value::Null, "key={absent}");
    }

    // SessionReadPolicy returns Forbidden (OPAQUE_PERMISSION_DENIED) for restricted inbox targets,
    // visibility:owner_only, and declarative-RBAC-hidden single-node reads; propagate verbatim.
    for denied in [
        "node:note:owner_only",
        "node:classified:doc",
        "node:inbox:swarm:other",
    ] {
        let err = bridge
            .call_rpc("telemetry", METHOD_STATE_GET, json!({ "key": denied }))
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "key={denied}: {err:?}");
    }

    for invalid in ["", "plain", "node:", "node:state:x", "node: state:x"] {
        let err = bridge
            .call_rpc("telemetry", METHOD_STATE_GET, json!({ "key": invalid }))
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::InvalidParams.code(), "key={invalid}: {err:?}");
    }
}

#[test]
fn store_plugin_bridge_ensure_tables_enforces_policy_tenancy_and_siblings() {
    use impromptu_core::plugin::PluginStoreBridge;
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_core::state::{CommitMeta, CommitOp, SqlVal, STORE_MEMBERS_TABLE};
    use impromptu_store::rpc::{METHOD_STORE_ENSURE_TABLES, METHOD_STORE_TABLE_QUERY};
    use serde_json::json;
    use std::collections::BTreeMap;

    let restricted = [
        "devices",
        "pairings",
        "device_auth",
        "sessions",
        "access_tokens",
        "op_dedupe",
    ];
    let sm_decl = bridge_test_store_members_decl();

    for multi_user in [false, true] {
        let store = impromptu_store::in_memory_store();
        let bridge = StorePluginBridge::with_rpc_host(Arc::new(TestBridgeRpcHost(store.clone())));
        bridge.attach(&store, "lead", &[], &[], &[]).unwrap();

        for tbl in restricted {
            let decl = bridge_test_table_decl(tbl, None);
            assert!(
                bridge.ensure_tables("telemetry", std::slice::from_ref(&decl)).is_err(),
                "multi_user={multi_user} tbl={tbl}"
            );
            let err = bridge
                .call_rpc("telemetry", METHOD_STORE_ENSURE_TABLES, json!({ "tables": [decl] }))
                .unwrap_err();
            assert_eq!(
                err.code,
                RpcErrorCode::Forbidden.code(),
                "multi_user={multi_user} tbl={tbl}: {err:?}"
            );
        }

        // Disallowed sibling file is rejected in attach, ensure_tables, and call_rpc.
        let evil = bridge_test_table_decl("evil_items", Some("evil.db"));
        let attach_bridge =
            StorePluginBridge::with_rpc_host(Arc::new(TestBridgeRpcHost(store.clone())));
        assert!(attach_bridge
            .attach(&store, "lead", &[("telemetry".into(), vec![evil.clone()])], &[], &[])
            .is_err());
        assert!(bridge.ensure_tables("telemetry", std::slice::from_ref(&evil)).is_err());
        let evil_rpc = bridge
            .call_rpc("telemetry", METHOD_STORE_ENSURE_TABLES, json!({ "tables": [evil] }))
            .unwrap_err();
        assert_eq!(evil_rpc.code, RpcErrorCode::Forbidden.code());

        if multi_user {
            assert!(bridge.ensure_tables("telemetry", std::slice::from_ref(&sm_decl)).is_err());
            let err = bridge
                .call_rpc(
                    "telemetry",
                    METHOD_STORE_ENSURE_TABLES,
                    json!({ "tables": [sm_decl.clone()] }),
                )
                .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err:?}");

            // In-process local backend (is_remote_rpc() == false) propagates MultiUser tenancy
            // directly onto an opened telemetry.db sibling via exec_store_bridge_rpc.
            let tel_decl = bridge_test_table_decl("usage_local", Some("telemetry.db"));
            bridge.ensure_tables("telemetry", std::slice::from_ref(&tel_decl)).unwrap();
            let _sib = store.open_sibling("telemetry.db").unwrap().expect("memory sibling");
        } else {
            // SingleUser parity allows store_members, then flipping to MultiUser fails closed
            // immediately on call_rpc(METHOD_STORE_ENSURE_TABLES) (bypassing cache).
            assert!(bridge.ensure_tables("telemetry", std::slice::from_ref(&sm_decl)).is_err());
            let tel_decl = bridge_test_table_decl("usage_flip", Some("telemetry.db"));
            let _ = bridge.ensure_tables("alice--bot", std::slice::from_ref(&tel_decl));
            bridge.ensure_tables("revokable", std::slice::from_ref(&tel_decl)).unwrap();

            let sm_err = bridge
                .call_rpc(
                    "telemetry",
                    METHOD_STORE_ENSURE_TABLES,
                    json!({ "tables": [sm_decl.clone()] }),
                )
                .unwrap_err();
            assert_eq!(sm_err.code, RpcErrorCode::Forbidden.code(), "{sm_err:?}");

            let owned_err = bridge
                .call_rpc(
                    "alice--bot",
                    METHOD_STORE_ENSURE_TABLES,
                    json!({ "tables": [tel_decl.clone()] }),
                )
                .unwrap_err();
            assert_eq!(owned_err.code, RpcErrorCode::Forbidden.code(), "{owned_err:?}");
            assert!(owned_err.message.contains("telemetry.db"), "{owned_err:?}");

            revoke_test_plugin_principal(&store, "agent:plugin.revokable");
            let rev_err = bridge
                .call_rpc(
                    "revokable",
                    METHOD_STORE_ENSURE_TABLES,
                    json!({ "tables": [tel_decl] }),
                )
                .unwrap_err();
            assert_eq!(rev_err.code, RpcErrorCode::Forbidden.code(), "{rev_err:?}");
            assert!(rev_err.message.contains("disabled/revoked"), "{rev_err:?}");

            // Evicted sibling schema must not leak into subsequent exec_table_rpc.
            let leak_err = bridge
                .call_rpc(
                    "revokable",
                    METHOD_STORE_TABLE_QUERY,
                    json!({ "table": "usage_flip", "file": "telemetry.db" }),
                )
                .unwrap_err();
            assert_eq!(leak_err.code, RpcErrorCode::Forbidden.code(), "{leak_err:?}");
        }
    }

    // Populated store_members without store:meta also blocks store_members, revoked, and
    // alice--bot on telemetry.db while allowing an un-owned team plugin.
    let pop = impromptu_store::in_memory_store();
    let sm_spec = impromptu_services::plugin_bridge::table_decl_to_spec(&sm_decl).unwrap();
    pop.ensure_table_spec(&sm_spec).unwrap();
    pop.backend()
        .commit_with_meta(
            "human:alice",
            &[],
            &[CommitOp::TablePut {
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text("human:alice".into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:alice".into())),
                    ("role".into(), SqlVal::Text("owner".into())),
                    ("status".into(), SqlVal::Text("active".into())),
                ]),
                actor: "human:alice".into(),
                silent: false,
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    revoke_test_plugin_principal(&pop, "agent:plugin.revoked");
    let pop_bridge = StorePluginBridge::with_rpc_host(Arc::new(TestBridgeRpcHost(pop.clone())));
    pop_bridge.attach(&pop, "lead", &[], &[], &[]).unwrap();
    let tel_decl = bridge_test_table_decl("usage_pop", Some("telemetry.db"));
    assert!(pop_bridge.ensure_tables("revoked", std::slice::from_ref(&tel_decl)).is_err());
    assert!(pop_bridge.ensure_tables("alice--bot", std::slice::from_ref(&tel_decl)).is_err());
    pop_bridge.ensure_tables("telemetry", std::slice::from_ref(&tel_decl)).unwrap();
    let pop_sm_err = pop_bridge
        .call_rpc("telemetry", METHOD_STORE_ENSURE_TABLES, json!({ "tables": [sm_decl] }))
        .unwrap_err();
    assert_eq!(pop_sm_err.code, RpcErrorCode::Forbidden.code(), "{pop_sm_err:?}");

    // Filesystem SQLite store: disallowed/denied sibling calls never create files on disk,
    // and an allowed team plugin opens telemetry.db with MultiUser tenancy propagated.
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("store.db");
    impromptu_store::seed_store_owner_path(&db_path, "human:alice").unwrap();
    let sqlite_store = impromptu_store::open_store_path(&db_path).unwrap();
    sqlite_store
        .commit_as(
            &Caller::new("human:alice"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:plugin.revoked".into()),
                    tags: vec!["actor".into(), "disabled".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some(impromptu_core::state::STORE_META_NODE_ID.into()),
                    tags: vec!["kind:policy".into()],
                    owner: "human:alice".into(),
                    body: json!({ "profile": "shared" }),
                },
            ],
        )
        .unwrap();
    let sq_bridge =
        StorePluginBridge::with_rpc_host(Arc::new(TestBridgeRpcHost(sqlite_store.clone())));
    sq_bridge.attach(&sqlite_store, "lead", &[], &[], &[]).unwrap();

    let evil_decl = bridge_test_table_decl("evil_sq", Some("evil.db"));
    assert!(sq_bridge.ensure_tables("telemetry", &[evil_decl]).is_err());
    assert!(!dir.path().join("evil.db").exists());

    let sq_tel_decl = bridge_test_table_decl("usage_sq", Some("telemetry.db"));
    let tel_path = dir.path().join("telemetry.db");
    assert!(sq_bridge.ensure_tables("revoked", std::slice::from_ref(&sq_tel_decl)).is_err());
    assert!(sq_bridge.ensure_tables("alice--bot", std::slice::from_ref(&sq_tel_decl)).is_err());
    assert!(!tel_path.exists(), "denied plugins must not create telemetry.db");

    sq_bridge.ensure_tables("telemetry", std::slice::from_ref(&sq_tel_decl)).unwrap();
    assert!(tel_path.exists(), "allowed team plugin should open telemetry.db");
    let _reopened_tel = impromptu_store::open_store_path(&tel_path).unwrap();
}
