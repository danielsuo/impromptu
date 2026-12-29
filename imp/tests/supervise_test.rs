//! Integration and failure-mode tests for `U1` (`imp up` triad supervisor,
//! zero-config bootstrap, `supervise.sock` same-UID IPC, LKG slots/WAL, and
//! `imp setup service` unit generation).

use agent_test_common as common;
use clap::Parser;
use impromptu::cli::setup::{render_launchd_plist, render_systemd_unit};
use impromptu::supervise::{
    atomic_symlink_replace, bind_supervise_socket, bootstrap_zero_config, promote_slot_with_wal,
    read_slot_symlink, recover_update_journal_on_boot, resolve_active_imp_binary, rollback_to_lkg,
    send_supervise_request, serve_supervise_socket, validate_slot_id, verify_peer_uid,
    write_update_journal, JournalRecoveryOutcome, SuperviseLayout, SuperviseRequest,
    SupervisorStatusState, UpdateJournal, UpdateJournalPhase,
};
use impromptu::{AgentCli, EngineCommand, UpArgs};
use reqwest::{redirect::Policy, Client, StatusCode};
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::net::UnixStream;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

fn test_layout(root: &Path) -> SuperviseLayout {
    let cfg_dir = root.join("config/impromptu");
    let state_dir = root.join("state/impromptu");
    let store_path = state_dir.join("store.db");
    SuperviseLayout::from_dirs(cfg_dir, None, state_dir, store_path, "127.0.0.1".into(), 0)
}

fn create_slot_with_exe(layout: &SuperviseLayout, dir_name: &str) -> PathBuf {
    let dir = layout.slots_dir.join(dir_name);
    let bin_dir = dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("create slot bin dir");
    let imp_bin = bin_dir.join("imp");
    fs::write(&imp_bin, "#!/bin/sh\nexit 0\n").expect("write dummy imp");
    fs::set_permissions(&imp_bin, fs::Permissions::from_mode(0o755)).expect("chmod dummy imp");
    dir
}

fn http_client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .expect("build reqwest client")
}

#[test]
fn cli_up_parses_supervised_detach_port_and_data_dir() {
    let parsed = AgentCli::try_parse_from([
        "imp",
        "up",
        "--supervised",
        "--port",
        "8899",
        "--data-dir",
        "/tmp/imp-state",
    ])
    .expect("parse imp up --supervised");
    assert_eq!(
        parsed.command,
        Some(EngineCommand::Up(UpArgs {
            supervised: true,
            detach: false,
            port: Some(8899),
            data_dir: Some(PathBuf::from("/tmp/imp-state")),
        }))
    );

    let detached =
        AgentCli::try_parse_from(["imp", "up", "--detach", "--port", "0"]).expect("parse --detach");
    assert_eq!(
        detached.command,
        Some(EngineCommand::Up(UpArgs {
            supervised: false,
            detach: true,
            port: Some(0),
            data_dir: None,
        }))
    );

    assert!(
        AgentCli::try_parse_from(["imp", "up", "--supervised", "--detach"]).is_err(),
        "--supervised and --detach must conflict"
    );
}

#[tokio::test]
async fn zero_config_bootstrap_creates_private_dirs_secrets_and_is_idempotent() {
    let tmp = TempDir::new().expect("tempdir");
    let layout = test_layout(tmp.path());

    // 1. First run: zero config.toml needed; creates 0700 dirs, 0600 secrets, hashed store_auth.toml, seeded store.db.
    let first = bootstrap_zero_config(&layout).await.expect("first bootstrap");
    assert!(!layout.config_dir.join("config.toml").exists(), "must not require config.toml");
    assert!(first.report.local_auth_secret_created);
    assert!(first.report.agent_auth_secret_created);
    assert!(first.report.store_seeded_created >= 8, "expected OSS policy seed: {:?}", first.report);
    assert!(layout.store_path.is_file());

    for dir in [
        &layout.config_dir,
        &layout.state_dir,
        &layout.slots_dir,
        &layout.run_dir,
        &layout.backups_dir,
        &layout.logs_dir,
    ] {
        let mode = fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "dir {} must be 0700, got {:o}", dir.display(), mode);
    }
    for secret_file in [
        &layout.local_auth_secret_path,
        &layout.agent_auth_secret_path,
        &layout.store_auth_config_path,
    ] {
        let mode = fs::metadata(secret_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "file {} must be 0600, got {:o}", secret_file.display(), mode);
    }

    let auth_toml = fs::read_to_string(&layout.store_auth_config_path).unwrap();
    assert!(!auth_toml.contains(first.owner_token.as_str()), "store_auth.toml must store digests only");
    assert!(!auth_toml.contains(first.agent_token.as_str()), "store_auth.toml must store digests only");
    assert!(auth_toml.contains("human:owner"));
    assert!(auth_toml.contains("agent:lead"));

    // 2. Second run: 100% idempotent, preserves exact secrets & existing files.
    let second = bootstrap_zero_config(&layout).await.expect("second bootstrap");
    assert!(!second.report.local_auth_secret_created);
    assert!(!second.report.agent_auth_secret_created);
    assert_eq!(second.owner_token.as_str(), first.owner_token.as_str());
    assert_eq!(second.agent_token.as_str(), first.agent_token.as_str());
    assert_eq!(second.report.store_seeded_created, 0);
}

#[test]
fn slots_atomic_flip_lkg_preservation_and_wal_crash_recovery() {
    let tmp = TempDir::new().expect("tempdir");
    let layout = test_layout(tmp.path());
    fs::create_dir_all(&layout.slots_dir).unwrap();
    fs::create_dir_all(&layout.run_dir).unwrap();

    for bad in ["", ".", "..", "current", "lkg", "lkg.prev", "staging-123", "a/b", "a\\b", "x..y"] {
        assert!(validate_slot_id(bad).is_err(), "expected invalid slot id '{bad}'");
    }

    // Seed v1 as current.
    let _v1 = create_slot_with_exe(&layout, "v1");
    atomic_symlink_replace(Path::new("v1"), &layout.current_slot_link()).expect("set v1 current");

    // Promote staging -> v2, then staging -> v3: verifies dual LKG rotation (lkg=v2, lkg.prev=v1).
    let st2 = create_slot_with_exe(&layout, "staging-run2");
    let p2 = promote_slot_with_wal(&layout, "run2", &st2, "v2").expect("promote v2");
    assert_eq!(p2.new_slot, "v2");
    assert_eq!(p2.lkg_slot.as_deref(), Some("v1"));
    assert_eq!(read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(), Some("v2"));
    assert_eq!(read_slot_symlink(&layout.lkg_slot_link()).unwrap().as_deref(), Some("v1"));

    let st3 = create_slot_with_exe(&layout, "staging-run3");
    let p3 = promote_slot_with_wal(&layout, "run3", &st3, "v3").expect("promote v3");
    assert_eq!(p3.new_slot, "v3");
    assert_eq!(p3.lkg_slot.as_deref(), Some("v2"));
    assert_eq!(p3.lkg_prev_slot.as_deref(), Some("v1"));
    assert_eq!(read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(), Some("v3"));
    assert_eq!(read_slot_symlink(&layout.lkg_slot_link()).unwrap().as_deref(), Some("v2"));
    assert_eq!(read_slot_symlink(&layout.lkg_prev_slot_link()).unwrap().as_deref(), Some("v1"));

    // Simulate crash during Restarting phase + orphaned staging-orphan dir.
    let orphan = create_slot_with_exe(&layout, "staging-orphan");
    assert!(orphan.is_dir());
    let rec = recover_update_journal_on_boot(&layout).expect("recover crashed restart");
    assert_eq!(
        rec,
        JournalRecoveryOutcome::RolledBack {
            from_slot: "v3".into(),
            restored_slot: "v2".into(),
            interrupted_phase: UpdateJournalPhase::Restarting,
        }
    );
    assert!(!orphan.exists(), "orphaned staging-* dir must be cleaned on boot");
    assert!(!layout.update_journal_path.exists(), "update_journal.json must be cleared after recovery");
    assert_eq!(read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(), Some("v2"));
    assert_eq!(read_slot_symlink(&layout.lkg_slot_link()).unwrap().as_deref(), Some("v2"));
    assert_eq!(read_slot_symlink(&layout.lkg_prev_slot_link()).unwrap().as_deref(), Some("v1"));
    assert!(layout.slots_dir.join("v3/.failed").is_file(), "failed v3 slot must be quarantined");

    // Pre-swap interrupted journal (`Staging`) must leave current untouched.
    write_update_journal(
        &layout.update_journal_path,
        &UpdateJournal {
            schema_version: 1,
            run_id: "run4".into(),
            prev_slot: Some("v2".into()),
            lkg_prev_slot: Some("v1".into()),
            target_slot: "v4".into(),
            phase: UpdateJournalPhase::Staging,
            started_at_ms: 1,
            updated_at_ms: 1,
            error: None,
        },
    )
    .unwrap();
    let rec2 = recover_update_journal_on_boot(&layout).expect("recover pre-swap journal");
    assert_eq!(
        rec2,
        JournalRecoveryOutcome::AbortedPreSwap { interrupted_phase: UpdateJournalPhase::Staging }
    );
    assert_eq!(read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(), Some("v2"));

    // Quarantined `current` falls back cleanly to `lkg` in `resolve_active_imp_binary`.
    atomic_symlink_replace(Path::new("v3"), &layout.current_slot_link()).unwrap();
    let resolved = resolve_active_imp_binary(&layout).expect("fallback to lkg");
    assert_eq!(resolved, layout.slots_dir.join("v2/bin/imp"));

    // Manual `rollback_to_lkg` preserves both `lkg` and `lkg.prev`.
    let rb = rollback_to_lkg(&layout, Some("v3"), "manual check").expect("manual rollback");
    assert_eq!(rb.restored_slot, "v2");
    assert_eq!(read_slot_symlink(&layout.lkg_slot_link()).unwrap().as_deref(), Some("v2"));
    assert_eq!(read_slot_symlink(&layout.lkg_prev_slot_link()).unwrap().as_deref(), Some("v1"));
}

#[tokio::test]
async fn supervise_socket_enforces_modes_uid_check_and_fails_closed_on_bad_requests() {
    assert!(verify_peer_uid(1000, 1000).is_ok());
    assert!(verify_peer_uid(1001, 1000).is_err());

    let tmp = TempDir::new().expect("tempdir");
    let layout = test_layout(tmp.path());
    let (listener, uid) = bind_supervise_socket(&layout.supervise_sock).await.expect("bind sock");

    let dir_mode = fs::metadata(&layout.run_dir).unwrap().permissions().mode() & 0o777;
    let sock_mode = fs::metadata(&layout.supervise_sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert_eq!(sock_mode, 0o600);

    let st = Arc::new(Mutex::new(SupervisorStatusState::new(Some("v1".into()))));
    {
        let mut g = st.lock().unwrap();
        g.phase = "running".into();
        g.ui_url = Some("http://127.0.0.1:7700".into());
        g.store_url = Some("http://127.0.0.1:7701".into());
    }
    let notify = Arc::new(Notify::new());
    let stop = CancellationToken::new();
    let srv = tokio::spawn(serve_supervise_socket(
        listener,
        uid,
        Arc::clone(&st),
        Arc::clone(&notify),
        stop.clone(),
    ));

    // Valid requests succeed.
    let status = send_supervise_request(&layout.supervise_sock, &SuperviseRequest::Status)
        .await
        .expect("status");
    assert!(status.ok);
    assert_eq!(status.phase.as_deref(), Some("running"));
    assert_eq!(status.active_slot.as_deref(), Some("v1"));

    let ps = send_supervise_request(&layout.supervise_sock, &SuperviseRequest::Ps).await.expect("ps");
    assert!(ps.ok);

    let rr = send_supervise_request(&layout.supervise_sock, &SuperviseRequest::ReloadReady)
        .await
        .expect("reload_ready");
    assert!(rr.ok);
    assert_eq!(rr.ready, Some(false)); // 0 procs populated in mock state

    // Malformed / unknown requests fail closed cleanly without stopping server.
    for bad in [b"{not json\n".as_slice(), b"{\"op\":\"evil\",\"extra\":1}\n".as_slice()] {
        let mut s = UnixStream::connect(&layout.supervise_sock).await.unwrap();
        s.write_all(bad).await.unwrap();
        s.flush().await.unwrap();
        let mut line = String::new();
        let mut br = TokioBufReader::new(s);
        br.read_line(&mut line).await.unwrap();
        let resp: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(resp["ok"], false, "bad payload must return ok=false: {resp}");
    }

    // Shutdown sets flag and wakes notify.
    let sd = send_supervise_request(&layout.supervise_sock, &SuperviseRequest::Shutdown)
        .await
        .expect("shutdown");
    assert!(sd.ok);
    assert_eq!(sd.shutting_down, Some(true));
    assert!(st.lock().unwrap().shutting_down);

    stop.cancel();
    let _ = srv.await;
}

#[test]
fn setup_service_units_invoke_imp_up_supervised() {
    let unit = render_systemd_unit(
        Path::new("/usr/local/bin/imp"),
        Path::new("/srv/acct/.config/impromptu/config.toml"),
        Path::new("/srv/acct/.local/state/impromptu/store.db"),
        Path::new("/srv/acct/.local/state/impromptu"),
        Path::new("/srv/acct"),
        7742,
    )
    .expect("render systemd");
    assert!(unit.contains("ExecStart=/usr/local/bin/imp up --supervised "));
    assert!(unit.contains("--data-dir /srv/acct/.local/state/impromptu --port 7742"));

    let plist = render_launchd_plist(
        Path::new("/usr/local/bin/imp"),
        Path::new("/srv/acct/Library/Application Support/impromptu/config.toml"),
        Path::new("/srv/acct/.local/state/impromptu/store.db"),
        Path::new("/srv/acct/.local/state/impromptu"),
        Path::new("/srv/acct"),
        7742,
    )
    .expect("render launchd");
    assert!(plist.contains("<string>up</string>"));
    assert!(plist.contains("<string>--supervised</string>"));
    assert!(plist.contains("<string>--data-dir</string>"));
    assert!(plist.contains("<string>7742</string>"));
}

#[tokio::test]
async fn imp_up_boots_zero_config_triad_serves_ipc_and_shuts_down_cleanly() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_dir = tmp.path().join("triad_data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_home).unwrap();
    fs::create_dir_all(&state_home).unwrap();

    let imp_bin = common::find_imp_binary();
    let stderr_log = tmp.path().join("imp_up.stderr.log");
    let stderr_file = fs::File::create(&stderr_log).unwrap();

    let mut cmd = Command::new(&imp_bin);
    cmd.env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .args([
            "--output-format",
            "jsonl",
            "up",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--port",
            "0",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(stderr_file));
    for key in [
        "IMP_CONFIG_PATH",
        "IMP_STORE_PATH",
        "IMP_STORE_TARGET",
        "IMP_STORE_SOCKET",
        "IMP_UI_TOKEN",
        "IMP_UI_AUTH_TOKEN",
    ] {
        cmd.env_remove(key);
    }

    let mut child = cmd.spawn().expect("spawn imp up");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                let _ = tx.send(v);
            }
        }
    });

    let deadline = Instant::now() + Duration::from_secs(45);
    let ready = loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "timed out waiting for imp up triad_ready; stderr={}",
                fs::read_to_string(&stderr_log).unwrap_or_default()
            );
        }
        match rx.recv_timeout(rem) {
            Ok(v) if v["event"] == "triad_ready" => break v,
            Ok(_) => continue,
            Err(e) => {
                let status = child.try_wait();
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "imp up closed before triad_ready ({e}, status={status:?}); stderr={}",
                    fs::read_to_string(&stderr_log).unwrap_or_default()
                );
            }
        }
    };

    assert!(!cfg_home.join("impromptu/config.toml").exists(), "zero-config must not require config.toml");
    let ui_url = ready["ui_url"].as_str().expect("ui_url").to_string();
    let store_url = ready["store_url"].as_str().expect("store_url").to_string();
    let sock_path = PathBuf::from(ready["supervise_sock"].as_str().expect("supervise_sock"));
    assert!(sock_path.exists());

    // Probe Store + UI + proxy HTTP health.
    let client = http_client();
    assert_eq!(client.get(format!("{store_url}/readyz")).send().await.unwrap().status(), StatusCode::OK);
    assert_eq!(client.get(format!("{ui_url}/readyz")).send().await.unwrap().status(), StatusCode::OK);
    let proxied = client.get(format!("{ui_url}/stores/primary/api/hello")).send().await.unwrap();
    assert_eq!(proxied.status(), StatusCode::OK);
    let hello: Value = proxied.json().await.unwrap();
    assert_eq!(hello["role"], "store");

    // Verify supervise.sock `status`, `ps`, and `reload_ready` report all 3 live ready processes.
    let status = send_supervise_request(&sock_path, &SuperviseRequest::Status).await.unwrap();
    assert!(status.ok);
    assert_eq!(status.ready, Some(true));
    let procs = status.processes.expect("processes");
    assert_eq!(procs.len(), 3, "expected state, ui, agent: {procs:?}");
    assert_eq!(procs[0].name, "state");
    assert_eq!(procs[1].name, "ui");
    assert_eq!(procs[2].name, "agent");
    assert_eq!(procs[2].role, "lead");
    assert!(procs.iter().all(|p| p.running && p.ready && p.pid.is_some()));

    let ps = send_supervise_request(&sock_path, &SuperviseRequest::Ps).await.unwrap();
    assert!(ps.ok);
    assert_eq!(ps.processes.as_ref().map(Vec::len), Some(3));

    let rr = send_supervise_request(&sock_path, &SuperviseRequest::ReloadReady).await.unwrap();
    assert!(rr.ok);
    assert_eq!(rr.ready, Some(true));

    // Verify clean shutdown via `supervise.sock` `Shutdown`.
    let sd = send_supervise_request(&sock_path, &SuperviseRequest::Shutdown).await.unwrap();
    assert!(sd.ok);
    assert_eq!(sd.shutting_down, Some(true));

    let exit_deadline = Instant::now() + Duration::from_secs(15);
    let exit_status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if Instant::now() >= exit_deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("imp up did not exit cleanly after supervise.sock shutdown");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(exit_status.success(), "expected clean exit 0, got {exit_status}");
    assert!(!sock_path.exists(), "supervise.sock should be removed on clean shutdown");
    for p in procs {
        if let Some(pid) = p.pid {
            assert!(!common::is_pid_alive(pid as i32), "child {} pid {pid} leaked after shutdown", p.name);
        }
    }
}

#[tokio::test]
async fn imp_up_detach_exits_after_ready_and_honors_existing_config_without_clobber() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_dir = tmp.path().join("detached_data");
    fs::create_dir_all(cfg_home.join("impromptu")).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state_home).unwrap();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let cfg_port = listener.local_addr().unwrap().port();
    drop(listener);

    let cfg_path = cfg_home.join("impromptu/config.toml");
    let orig_cfg = format!("# custom operator config\n[ui]\nport = {cfg_port}\n");
    fs::write(&cfg_path, &orig_cfg).unwrap();

    let imp_bin = common::find_imp_binary();
    let mut cmd = Command::new(&imp_bin);
    cmd.env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .args([
            "--output-format",
            "jsonl",
            "up",
            "--detach",
            "--data-dir",
            data_dir.to_str().unwrap(),
        ])
        .stdin(Stdio::null());
    for key in [
        "IMP_CONFIG_PATH",
        "IMP_STORE_PATH",
        "IMP_STORE_TARGET",
        "IMP_STORE_SOCKET",
        "IMP_UI_TOKEN",
        "IMP_UI_AUTH_TOKEN",
    ] {
        cmd.env_remove(key);
    }

    let out = cmd.output().expect("run imp up --detach");
    assert!(
        out.status.success(),
        "imp up --detach failed: status={} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let ready: Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).expect("triad_ready json");
    assert_eq!(ready["event"], "triad_ready");
    let ui_url = ready["ui_url"].as_str().expect("ui_url");
    assert_eq!(ui_url, format!("http://127.0.0.1:{cfg_port}"));
    let sock_path = PathBuf::from(ready["supervise_sock"].as_str().expect("supervise_sock"));
    let sup_pid = ready["supervisor_pid"].as_u64().expect("supervisor_pid") as i32;
    assert!(common::is_pid_alive(sup_pid), "detached supervisor must stay alive after parent exit");

    // Existing config.toml must be preserved untouched.
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), orig_cfg);

    // Detached triad serves /readyz and shuts down cleanly via supervise.sock.
    let client = http_client();
    assert_eq!(client.get(format!("{ui_url}/readyz")).send().await.unwrap().status(), StatusCode::OK);

    let sd = send_supervise_request(&sock_path, &SuperviseRequest::Shutdown).await.unwrap();
    assert!(sd.ok);

    let deadline = Instant::now() + Duration::from_secs(15);
    while common::is_pid_alive(sup_pid) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!common::is_pid_alive(sup_pid), "detached supervisor did not exit on shutdown");
}

#[test]
fn supervise_runner_rejects_non_loopback_bind() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "[ui]\nbind = \"0.0.0.0\"\n").unwrap();
    let err = impromptu::supervise::SuperviseRunner::from_args(
        &UpArgs::default(),
        Some(&cfg_path),
        None,
        impromptu::OutputFormat::Text,
    )
    .err()
    .expect("non-loopback bind must be rejected");
    assert!(err.contains("non-loopback"), "unexpected err: {err}");
}
