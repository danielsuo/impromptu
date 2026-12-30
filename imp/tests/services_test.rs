use clap::Parser;
use impromptu::{Agent, AgentCli, AgentServices, AgentServicesInitOpts, DiagnosticSeverity};
use std::path::{Path, PathBuf};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvRestore(&'static str, Option<std::ffi::OsString>);
impl EnvRestore {
    fn capture(key: &'static str) -> Self {
        Self(key, std::env::var_os(key))
    }
}
impl Drop for EnvRestore {
    fn drop(&mut self) {
        if let Some(v) = &self.1 {
            std::env::set_var(self.0, v);
        } else {
            std::env::remove_var(self.0);
        }
    }
}

fn write_file(path: &Path, body: &str) -> PathBuf {
    std::fs::write(path, body).unwrap();
    path.to_path_buf()
}

/// Stamps `mtime` on `db` and any existing SQLite `-wal`/`-shm` sidecars without unlinking them
/// (deleting an uncheckpointed WAL sidecar corrupts the database on reopen).
fn set_mtime_with_wal_sidecars(db: &Path, mtime: std::time::SystemTime) {
    std::fs::OpenOptions::new().write(true).open(db).unwrap().set_modified(mtime).unwrap();
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = db.as_os_str().to_os_string();
        sidecar.push(suffix);
        match std::fs::OpenOptions::new().write(true).open(&sidecar) {
            Ok(file) => file.set_modified(mtime).unwrap(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => panic!("open sidecar {}: {e}", Path::new(&sidecar).display()),
        }
    }
}

#[test]
fn agent_services_init_opens_canonical_store_db_and_collects_non_fatal_diagnostics() {
    let _g = ENV_LOCK.blocking_lock();
    let _prev_state = EnvRestore::capture("XDG_STATE_HOME");
    let _prev_cfg = EnvRestore::capture("IMP_CONFIG");
    let tmp = tempfile::tempdir().unwrap();
    let state_home = tmp.path().join("state");
    let state_dir = state_home.join("impromptu");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::env::set_var("XDG_STATE_HOME", &state_home);
    std::env::remove_var("IMP_CONFIG");

    // Seed stale store.db and newer legacy swarm.db on disk (simulating live deploy split-brain).
    let canonical_db = state_dir.join("store.db");
    let legacy_swarm = state_dir.join("swarm.db");
    let t_old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let t_new = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_200);
    {
        let _stale = impromptu_store::open_store_path(&canonical_db).unwrap();
        let _live = impromptu_store::open_store_path(&legacy_swarm).unwrap();
    }
    set_mtime_with_wal_sidecars(&canonical_db, t_old);
    set_mtime_with_wal_sidecars(&legacy_swarm, t_new);

    // One valid plugin + one invalid plugin.toml + missing skill path + invalid [gemini] + missing bashrc.
    let valid_plug = tmp.path().join("valid_ops");
    std::fs::create_dir_all(&valid_plug).unwrap();
    write_file(&valid_plug.join("plugin.toml"), "name = \"valid_ops\"\n");

    let broken_plug = tmp.path().join("broken_ops");
    std::fs::create_dir_all(&broken_plug).unwrap();
    write_file(&broken_plug.join("plugin.toml"), "name = \"nodes\"\n[[tables]]\nname = \"nodes\"\n[[tables.columns]]\nname = \"id\"\ntype = \"TEXT\"\nprimary_key = true\n");

    let missing_skills = tmp.path().join("no_such_skills");
    let missing_rc = tmp.path().join("missing_bashrc");
    let cfg = write_file(
        &tmp.path().join("config.toml"),
        &format!(
            "[skills]\npaths = [\"{}\"]\n\n[plugins]\npaths = [\"{}\", \"{}\"]\n\n[models]\nretry = \"not_a_number\"\n",
            missing_skills.display(),
            valid_plug.display(),
            broken_plug.display(),
        ),
    );

    let services = AgentServices::init(AgentServicesInitOpts {
        cfg_path: Some(cfg.clone()),
        bashrc_path: Some(missing_rc),
        open_store: true,
        open_default_store: true,
        strict_plugins: false,
        store_host: Some(impromptu::default_services_store_host()),
        ..Default::default()
    })
    .expect("tolerant AgentServices::init should succeed despite non-fatal diagnostics");

    // Canonical store.db is always selected by default (no silent swarm.db fallback or legacy shim).
    assert_eq!(services.store_path.as_deref(), Some(canonical_db.as_path()));
    assert!(services.store.is_some());
    assert!(services.tools.store_tools_ready);
    assert_eq!(services.oop_plugins.active_specs.len(), 1);
    assert_eq!(services.oop_plugins.active_specs[0].name, "valid_ops");

    let codes: Vec<(&str, &str, DiagnosticSeverity)> = services
        .diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.source.as_str(), d.severity))
        .collect();
    assert!(
        codes.contains(&("plugin_manifest_invalid", "oop_plugins", DiagnosticSeverity::Warning)),
        "missing plugin_manifest_invalid diagnostic: {codes:?}"
    );
    assert!(
        codes.contains(&("skill_path_missing", "skills", DiagnosticSeverity::Warning)),
        "missing skill_path_missing diagnostic: {codes:?}"
    );
    assert!(
        codes.contains(&("models_config_invalid", "models", DiagnosticSeverity::Warning)),
        "missing models_config_invalid diagnostic: {codes:?}"
    );
    assert!(
        codes.contains(&("bashrc_missing", "shell", DiagnosticSeverity::Warning)),
        "missing bashrc_missing diagnostic: {codes:?}"
    );

    // Explicit store_override still opens the requested database path cleanly.
    drop(services);
    let explicit_legacy = AgentServices::init(AgentServicesInitOpts {
        cfg_path: Some(cfg.clone()),
        store_override: Some(legacy_swarm.clone()),
        open_store: true,
        open_default_store: true,
        strict_plugins: false,
        store_host: Some(impromptu::default_services_store_host()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(explicit_legacy.store_path.as_deref(), Some(legacy_swarm.as_path()));

    // Single-pass table_initializers run cleanly for every opened store inside AgentServices::init.
    static INIT_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn count_init(_s: &dyn impromptu_store::StoreBackend) -> Result<(), String> {
        INIT_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
    let with_inits = AgentServices::init(AgentServicesInitOpts {
        cfg_path: Some(cfg.clone()),
        open_store: true,
        open_default_store: true,
        table_initializers: vec![count_init],
        strict_plugins: false,
        store_host: Some(impromptu::default_services_store_host()),
        ..Default::default()
    })
    .unwrap();
    assert!(with_inits.store.is_some());
    assert_eq!(INIT_CALLS.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Strict CLI plugin mode rejects invalid [plugins].paths cleanly.
    let err = AgentServices::init(AgentServicesInitOpts {
        cfg_path: Some(cfg),
        open_store: false,
        strict_plugins: true,
        ..Default::default()
    })
    .err()
    .expect("strict_plugins=true must fail on broken plugin.toml");
    assert!(err.contains("reserved Store table"), "unexpected err: {err}");
}

#[tokio::test]
async fn agent_without_ui_backend_errors_cleanly_on_ui_command() {
    let _g = ENV_LOCK.lock().await;
    let cli = AgentCli::try_parse_from(["agent", "serve", "ui", "--port", "0"]).unwrap();
    let err = Agent::new().with_cli(cli).run().await.unwrap_err();
    assert!(err.contains("UI backend is not attached"), "unexpected err: {err}");
}

#[tokio::test]
async fn agent_wiring_passes_imp_config_and_store_path_to_oop_plugins() {
    let _g = ENV_LOCK.lock().await;

    let tmp = tempfile::tempdir().unwrap();
    let pdir = tmp.path().join("env_probe");
    std::fs::create_dir_all(&pdir).unwrap();
    let seen = tmp.path().join("oop_env.txt");
    let seen_hello = tmp.path().join("oop_hello.json");
    let script = agent_test_common::write_executable(
        &pdir.join("probe.sh"),
        &format!(
            "#!/usr/bin/env sh\nset -eu\nprintf 'IMP_CONFIG_PATH=%s\\nIMP_STORE_PATH=%s\\nIMP_TAPE_SESSION=%s\\n' \"${{IMP_CONFIG_PATH:-}}\" \"${{IMP_STORE_PATH:-}}\" \"${{IMP_TAPE_SESSION:-}}\" > \"{}\"\nwhile IFS= read -r line; do\n  case \"$line\" in\n    *'\"method\":\"plugin/hello\"'*) printf '%s\\n' \"$line\" > \"{}\" ; id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p') ; printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"rpc_version\":1,\"name\":\"env_probe\"}}}}\\n' \"${{id:-1}}\" ;;\n    *'\"method\":\"plugin/shutdown\"'*) exit 0 ;;\n  esac\ndone\n",
            seen.display(),
            seen_hello.display()
        ),
    );
    std::fs::write(
        pdir.join("plugin.toml"),
        format!(
            "name = \"env_probe\"\nhandshake = true\ncmd = [\"sh\", \"{}\"]\n",
            script.display()
        ),
    )
    .unwrap();

    let store_path = tmp.path().join("agent_store.db");
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!("[plugins]\npaths = [\"{}\"]\n\n[env_probe]\nprobe_flag = true\n", pdir.display()),
    )
    .unwrap();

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
    let _ = Agent::new().with_cli(cli).run().await;

    let txt = std::fs::read_to_string(&seen).unwrap();
    assert!(txt.contains(&format!("IMP_CONFIG_PATH={}", cfg.display())), "txt={txt}");
    assert!(
        !txt.contains(store_path.to_string_lossy().as_ref()),
        "store path must travel via HelloParams.host.store_target, not IMP_STORE_PATH env: {txt}"
    );
    let hello_raw = std::fs::read_to_string(&seen_hello).unwrap();
    assert!(
        hello_raw.contains(&format!("\"config_path\":\"{}\"", cfg.display())),
        "hello_raw={hello_raw}"
    );
    assert!(
        hello_raw.contains(&format!("\"store_target\":\"{}\"", store_path.display())),
        "hello_raw={hello_raw}"
    );
    assert!(hello_raw.contains("\"probe_flag\":true"), "hello_raw={hello_raw}");
}

#[tokio::test]
async fn auto_mode_telemetry_persists_usage_record_queryable_by_usage_window() {
    use impromptu_services::policy::{
        AutoModeConfig, AutoModeJudgeOutput, AutoModeJudgeUsage, PolicyAuditRecord, ToolPolicy,
    };
    use impromptu_services::tool_access::ToolAccessRuntime;
    use impromptu_telemetry::{query_usage_events_filtered, UsageEventQuery};
    use impromptu_turn::{DoorClass, ToolCall, TurnState};
    use serde_json::json;
    use std::sync::Arc;

    let store = impromptu_store::in_memory_store();
    let telemetry_fn = impromptu::builtins::auto_mode_telemetry_sink(Some(&store))
        .expect("telemetry sink should attach when Store is present");
    let policy = ToolPolicy::default()
        .with_auto_mode(AutoModeConfig { enabled: true, ..Default::default() })
        .with_auto_mode_telemetry(telemetry_fn)
        .with_auto_mode_judge(Arc::new(|_| {
            Box::pin(async {
                Ok(AutoModeJudgeOutput {
                    text: r#"{"decision":"allow","confidence":0.95,"reason":"safe test"}"#.into(),
                    usage: AutoModeJudgeUsage {
                        model_id: "judge-flash".into(),
                        provider: Some("gemini".into()),
                        tokens_in: 120,
                        tokens_cached: 30,
                        tokens_cache_write: 10,
                        tokens_out: 24,
                        tokens_thought: 8,
                        latency_ms: 42,
                        http_status: Some(200),
                        is_429: false,
                    },
                })
            })
        }));
    let mut runtime = ToolAccessRuntime::with_store(store.clone(), "worker1");
    runtime.role = Some("worker".into());
    impromptu_services::policy::evaluate_auto_mode(
        &policy,
        &TurnState::default(),
        &ToolCall {
            id: "c-tel-1".into(),
            name: "run_shell_command".into(),
            args: json!({"command": "cargo check"}),
            signature: None,
        },
        DoorClass::OneWay,
        Some(&runtime),
    )
    .await
    .unwrap();

    let rows = query_usage_events_filtered(&store, &UsageEventQuery::default()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].provenance.source_id, "auto_mode_judge");
    assert_eq!(rows[0].target.endpoint, "auto_mode.judge");
    assert_eq!(rows[0].target.provider, "gemini");
    assert_eq!(rows[0].target.model, "judge-flash");
    assert_eq!(rows[0].provenance.agent_id, "worker1");
    let tok = rows[0].tokens.as_ref().expect("tokens");
    assert_eq!(tok.total_input(), Some(120));
    assert_eq!(tok.cache_read, Some(30));
    assert_eq!(tok.cache_write_other, Some(10));
    assert_eq!(tok.output_visible, Some(24));
    assert_eq!(tok.output_thought, Some(8));

    let audits = store
        .table_query::<PolicyAuditRecord>(impromptu_store::TableQuery::new().limit(10))
        .unwrap();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].decision, "allow");
}
