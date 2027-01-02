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
use std::os::unix::fs::{MetadataExt, PermissionsExt};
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
            ..Default::default()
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
            ..Default::default()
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
    assert!(auth_toml.contains("instance_id = \"inst_"), "store_auth.toml must persist instance_id: {auth_toml}");
    assert!(auth_toml.contains("human:owner"));
    assert!(auth_toml.contains("agent:lead"));
    let auth_meta_before = fs::metadata(&layout.store_auth_config_path).unwrap();
    std::thread::sleep(Duration::from_millis(20));

    // 2. Second run: 100% idempotent, preserves exact secrets & store_auth.toml bytes/inode/mtime.
    let second = bootstrap_zero_config(&layout).await.expect("second bootstrap");
    assert!(!second.report.local_auth_secret_created);
    assert!(!second.report.agent_auth_secret_created);
    assert_eq!(second.owner_token.as_str(), first.owner_token.as_str());
    assert_eq!(second.agent_token.as_str(), first.agent_token.as_str());
    assert_eq!(second.report.store_seeded_created, 0);
    assert_eq!(fs::read_to_string(&layout.store_auth_config_path).unwrap(), auth_toml);
    let auth_meta_after = fs::metadata(&layout.store_auth_config_path).unwrap();
    assert_eq!(auth_meta_after.ino(), auth_meta_before.ino(), "store_auth.toml must not be rewritten when unchanged");
    assert_eq!(auth_meta_after.modified().unwrap(), auth_meta_before.modified().unwrap());
}

#[tokio::test]
async fn store_auth_toml_preserves_extra_entries_upgrades_legacy_and_fails_closed() {
    let tmp = TempDir::new().expect("tempdir");
    let layout = test_layout(tmp.path());
    let _first = bootstrap_zero_config(&layout).await.expect("first bootstrap");

    // Simulate a pre-fix store_auth.toml (no instance_id) plus an extra operator token.
    let orig = fs::read_to_string(&layout.store_auth_config_path).unwrap();
    let mut legacy: String = orig
        .lines()
        .filter(|l| !l.starts_with("instance_id"))
        .map(|l| format!("{l}\n"))
        .collect();
    let extra_digest = "b".repeat(64);
    legacy.push_str(&format!(
        "\n[[tokens]]\nprincipal = \"human:alice\"\nscope = \"peer\"\ndigest_sha256 = \"{extra_digest}\"\n"
    ));
    fs::write(&layout.store_auth_config_path, &legacy).unwrap();

    let _upgraded = bootstrap_zero_config(&layout).await.expect("upgrade legacy store_auth.toml");
    let after_upgrade = fs::read_to_string(&layout.store_auth_config_path).unwrap();
    assert!(after_upgrade.contains("instance_id = \"inst_"), "missing instance_id: {after_upgrade}");
    assert!(after_upgrade.contains("human:alice"), "extra token clobbered: {after_upgrade}");
    assert!(after_upgrade.contains(&extra_digest), "extra digest clobbered: {after_upgrade}");
    let meta1 = fs::metadata(&layout.store_auth_config_path).unwrap();
    std::thread::sleep(Duration::from_millis(20));

    // Re-running leaves the upgraded file completely untouched (same bytes, inode, mtime).
    let _again = bootstrap_zero_config(&layout).await.expect("re-run after upgrade");
    assert_eq!(fs::read_to_string(&layout.store_auth_config_path).unwrap(), after_upgrade);
    let meta2 = fs::metadata(&layout.store_auth_config_path).unwrap();
    assert_eq!(meta2.ino(), meta1.ino());
    assert_eq!(meta2.modified().unwrap(), meta1.modified().unwrap());

    // Corrupt TOML fails closed instead of silently overwriting.
    fs::write(&layout.store_auth_config_path, "not = [valid toml").unwrap();
    let err = bootstrap_zero_config(&layout).await.expect_err("corrupt store_auth.toml must fail");
    assert!(err.contains("invalid store auth config"), "unexpected err: {err}");

    // Symlink store_auth.toml fails closed.
    fs::remove_file(&layout.store_auth_config_path).unwrap();
    let target = tmp.path().join("outside_auth.toml");
    fs::write(&target, &after_upgrade).unwrap();
    std::os::unix::fs::symlink(&target, &layout.store_auth_config_path).unwrap();
    let sym_err = bootstrap_zero_config(&layout).await.expect_err("symlink store_auth.toml must fail");
    assert!(sym_err.contains("non-symlink"), "unexpected err: {sym_err}");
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

    // Supervisor launches top-level `imp {state,ui,agent}` (not the hidden `serve` wrapper).
    #[cfg(target_os = "linux")]
    for proc_snap in &procs {
        let pid = proc_snap.pid.expect("pid");
        let raw = fs::read(format!("/proc/{pid}/cmdline"))
            .unwrap_or_else(|e| panic!("read /proc/{pid}/cmdline for {}: {e}", proc_snap.name));
        let argv: Vec<String> = raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        assert!(
            argv.iter().skip(1).any(|a| a == &proc_snap.name),
            "expected top-level `{}` in supervised child argv: {argv:?}",
            proc_snap.name
        );
        assert!(
            !argv.iter().skip(1).any(|a| a == "serve"),
            "supervised `{}` child must not invoke hidden `serve` wrapper: {argv:?}",
            proc_snap.name
        );
    }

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
fn supervise_runner_rejects_non_loopback_bind_without_device_auth() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.toml");
    for body in [
        "[ui]\nbind = \"0.0.0.0\"\ndevice_auth = false\n",
        "[ui]\nbind = \"0.0.0.0\"\nallow_unauthenticated = true\n",
    ] {
        fs::write(&cfg_path, body).unwrap();
        let err = impromptu::supervise::SuperviseRunner::from_args(
            &UpArgs::default(),
            Some(&cfg_path),
            None,
            impromptu::OutputFormat::Text,
        )
        .err()
        .expect("non-loopback bind without device_auth must be rejected");
        assert!(err.contains("non-loopback"), "unexpected err: {err}");
        assert!(err.contains("device_auth"), "unexpected err: {err}");
    }
    // With default `device_auth = true`, `0.0.0.0` is allowed, and `--localhost-only` overrides to `127.0.0.1`.
    fs::write(&cfg_path, "[ui]\nbind = \"0.0.0.0\"\n").unwrap();
    let ok = impromptu::supervise::SuperviseRunner::from_args(
        &UpArgs::default(),
        Some(&cfg_path),
        None,
        impromptu::OutputFormat::Text,
    )
    .expect("device-auth-gated 0.0.0.0 bind allowed");
    assert_eq!(ok.layout.ui_bind, "0.0.0.0");
    let lo = impromptu::supervise::SuperviseRunner::from_args(
        &UpArgs { localhost_only: true, ..Default::default() },
        Some(&cfg_path),
        None,
        impromptu::OutputFormat::Text,
    )
    .expect("--localhost-only allowed");
    assert_eq!(lo.layout.ui_bind, "127.0.0.1");
}

fn spawn_imp_up_ready(
    imp_bin: &Path,
    home: &Path,
    cfg_home: &Path,
    state_home: &Path,
    data_dir: &Path,
    port: u16,
    stderr_log: &Path,
) -> (std::process::Child, Value) {
    let stderr_file = fs::File::create(stderr_log).unwrap();
    let mut cmd = Command::new(imp_bin);
    cmd.env("HOME", home)
        .env("XDG_CONFIG_HOME", cfg_home)
        .env("XDG_STATE_HOME", state_home)
        .args([
            "--output-format",
            "jsonl",
            "up",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--port",
            &port.to_string(),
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
        "IMP_MULTI_USER",
        "IMP_SUPERVISOR_OWNER_TOKEN",
        "IMP_SUPERVISOR_LOOPBACK_PROXY",
        "IMP_SUPERVISOR_DEVICE_AUTH_DIR",
    ] {
        cmd.env_remove(key);
    }
    let mut child = cmd.spawn().expect("spawn imp up");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                    let _ = tx.send(v);
                }
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(45);
    let ready = loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(
            !rem.is_zero(),
            "timed out waiting for imp up triad_ready; stderr={}",
            fs::read_to_string(stderr_log).unwrap_or_default()
        );
        match rx.recv_timeout(rem) {
            Ok(v) if v["event"] == "triad_ready" => break v,
            Ok(_) => continue,
            Err(e) => {
                let status = child.try_wait();
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "imp up closed before triad_ready ({e}, status={status:?}); stderr={}",
                    fs::read_to_string(stderr_log).unwrap_or_default()
                );
            }
        }
    };
    (child, ready)
}

async fn shutdown_imp_up(mut child: std::process::Child, sock_path: &Path) {
    let sd = send_supervise_request(sock_path, &SuperviseRequest::Shutdown).await.unwrap();
    assert!(sd.ok);
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("imp up did not exit cleanly after shutdown");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(status.success(), "expected clean exit 0, got {status}");
}

async fn assert_loopback_primary_authed(client: &Client, ui_url: &str, port: u16) {
    for host in [format!("127.0.0.1:{port}"), format!("localhost:{port}")] {
        let origin = format!("http://{host}");
        let status_res = client
            .get(format!("{ui_url}/stores/primary/api/auth/status"))
            .header("host", &host)
            .header("sec-fetch-site", "same-origin")
            .send()
            .await
            .unwrap();
        assert_eq!(status_res.status(), StatusCode::OK, "auth/status for {host}");
        let status_json: Value = status_res.json().await.unwrap();
        assert_eq!(status_json["authenticated"], true);
        assert_eq!(status_json["principal"], "human:owner");

        let read_res = client
            .post(format!("{ui_url}/stores/primary/api/v1/read"))
            .header("host", &host)
            .header("origin", &origin)
            .header("sec-fetch-site", "same-origin")
            .json(&serde_json::json!({ "op": "read", "read": "SyncMeta" }))
            .send()
            .await
            .unwrap();
        assert_eq!(read_res.status(), StatusCode::OK, "v1/read for {host}");

        let query_res = client
            .post(format!("{ui_url}/stores/primary/api/v1/query"))
            .header("host", &host)
            .header("origin", &origin)
            .header("sec-fetch-site", "same-origin")
            .json(&serde_json::json!({ "op": "tagged_page", "query": { "tag": "message", "limit": 10 } }))
            .send()
            .await
            .unwrap();
        assert_eq!(query_res.status(), StatusCode::OK, "v1/query for {host}");

        let sse_res = client
            .get(format!("{ui_url}/stores/primary/api/v1/events?schema_version=1"))
            .header("host", &host)
            .header("sec-fetch-site", "same-origin")
            .header("accept", "text/event-stream")
            .send()
            .await
            .unwrap();
        assert_eq!(sse_res.status(), StatusCode::OK, "v1/events for {host}");
        drop(sse_res);
    }
}

#[tokio::test]
async fn imp_up_restart_preserves_store_auth_and_loopback_proxy_auth() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_home).unwrap();
    fs::create_dir_all(&state_home).unwrap();
    let imp_bin = common::find_imp_binary();
    let client = http_client();

    let (child1, ready1) = spawn_imp_up_ready(
        &imp_bin,
        &home,
        &cfg_home,
        &state_home,
        &data_dir,
        0,
        &tmp.path().join("up1.stderr.log"),
    );
    let ui_url1 = ready1["ui_url"].as_str().unwrap().to_string();
    let store_url1 = ready1["store_url"].as_str().unwrap().to_string();
    let sock1 = PathBuf::from(ready1["supervise_sock"].as_str().unwrap());
    let port: u16 = ui_url1.rsplit(':').next().unwrap().parse().unwrap();

    // Direct store remains fail-closed without bearer.
    assert_eq!(
        client.get(format!("{store_url1}/api/auth/status")).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    // Owner secret is never passed in `imp ui` argv.
    let owner_secret = fs::read_to_string(data_dir.join("run/local_auth_secret")).unwrap();
    let owner_secret = owner_secret.trim();
    let ps = send_supervise_request(&sock1, &SuperviseRequest::Ps).await.unwrap();
    let ui_pid = ps.processes.unwrap().into_iter().find(|p| p.name == "ui").unwrap().pid.unwrap();
    if let Ok(cmdline) = fs::read(format!("/proc/{ui_pid}/cmdline")) {
        assert!(
            !String::from_utf8_lossy(&cmdline).contains(owner_secret),
            "owner token must never appear in imp ui argv"
        );
    }

    // Both 127.0.0.1 and localhost succeed across auth/status, read, query, and SSE events.
    assert_loopback_primary_authed(&client, &ui_url1, port).await;

    // Cross-origin POST and Funnel ingress are rejected 403; stale auth cookie
    // never gets auto_bearer (401); same-origin POST /api/auth/logout clears it with Max-Age=0.
    assert_eq!(
        client
            .post(format!("{ui_url1}/stores/primary/api/v1/read"))
            .header("host", format!("localhost:{port}"))
            .header("origin", "https://evil.example")
            .json(&serde_json::json!({ "op": "read", "read": "SyncMeta" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .get(format!("{ui_url1}/stores/primary/api/auth/status"))
            .header("host", format!("localhost:{port}"))
            .header("tailscale-funnel-request", "1")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .get(format!("{ui_url1}/stores/primary/api/auth/status"))
            .header("host", format!("localhost:{port}"))
            .header("cookie", "imp_ui_device=stale-cookie-value")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let logout_res = client
        .post(format!("{ui_url1}/stores/primary/api/auth/logout"))
        .header("host", format!("localhost:{port}"))
        .header("origin", format!("http://localhost:{port}"))
        .header("cookie", "imp_ui_device=stale-cookie-value")
        .send()
        .await
        .unwrap();
    assert_eq!(logout_res.status(), StatusCode::OK);
    assert!(
        logout_res
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|s| s.contains("imp_ui_device=") && s.contains("Max-Age=0")),
        "logout must expire stale imp_ui_device cookie"
    );

    let hello1: Value =
        client.get(format!("{ui_url1}/stores/primary/api/hello")).send().await.unwrap().json().await.unwrap();
    let iid1 = hello1["instance_id"].as_str().expect("instance_id").to_string();
    let auth_path = data_dir.join("run/store_auth.toml");
    let auth_bytes1 = fs::read_to_string(&auth_path).unwrap();
    let auth_meta1 = fs::metadata(&auth_path).unwrap();

    shutdown_imp_up(child1, &sock1).await;
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Restart on the same data_dir & port: store_auth.toml & instance_id stay identical, 0 401s.
    let (child2, ready2) = spawn_imp_up_ready(
        &imp_bin,
        &home,
        &cfg_home,
        &state_home,
        &data_dir,
        port,
        &tmp.path().join("up2.stderr.log"),
    );
    let ui_url2 = ready2["ui_url"].as_str().unwrap().to_string();
    let sock2 = PathBuf::from(ready2["supervise_sock"].as_str().unwrap());
    assert_eq!(fs::read_to_string(&auth_path).unwrap(), auth_bytes1);
    let auth_meta2 = fs::metadata(&auth_path).unwrap();
    assert_eq!(auth_meta2.ino(), auth_meta1.ino(), "restart must not rewrite store_auth.toml");
    assert_eq!(auth_meta2.modified().unwrap(), auth_meta1.modified().unwrap());

    let hello2: Value =
        client.get(format!("{ui_url2}/stores/primary/api/hello")).send().await.unwrap().json().await.unwrap();
    assert_eq!(hello2["instance_id"].as_str(), Some(iid1.as_str()), "instance_id must survive restart");
    assert_loopback_primary_authed(&client, &ui_url2, port).await;

    shutdown_imp_up(child2, &sock2).await;
}

#[tokio::test]
async fn imp_up_device_auth_fails_closed_and_persists_paired_cookie_across_restart() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_dir = tmp.path().join("data");
    let auth_dir = tmp.path().join("auth");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(cfg_home.join("impromptu")).unwrap();
    fs::create_dir_all(&state_home).unwrap();
    // Full Tailscale-hardened `[ui]` config (matching what `imp up` / `imp up --tailscale` writes).
    fs::write(
        cfg_home.join("impromptu/config.toml"),
        format!(
            "[ui]\ndevice_auth = true\nauth_dir = {:?}\ntrusted_proxies = [\"127.0.0.1/32\", \"::1/128\"]\npublic_url = \"https://box.tail1234.ts.net\"\nauth_token = \"{}\"\n",
            auth_dir.display().to_string(),
            "c".repeat(64),
        ),
    )
    .unwrap();
    let imp_bin = common::find_imp_binary();
    let client = http_client();

    let (child1, ready1) = spawn_imp_up_ready(
        &imp_bin,
        &home,
        &cfg_home,
        &state_home,
        &data_dir,
        0,
        &tmp.path().join("dev1.stderr.log"),
    );
    let ui_url1 = ready1["ui_url"].as_str().unwrap().to_string();
    let sock1 = PathBuf::from(ready1["supervise_sock"].as_str().unwrap());
    let port: u16 = ui_url1.rsplit(':').next().unwrap().parse().unwrap();

    // Direct, unforwarded localhost & 127.0.0.1 auto-authenticate seamlessly as owner
    // (zero pairing wall) even with Tailscale-hardened config.toml.
    assert_loopback_primary_authed(&client, &ui_url1, port).await;
    let direct_st = client
        .get(format!("{ui_url1}/stores/primary/api/auth/status"))
        .header("host", format!("localhost:{port}"))
        .send()
        .await
        .unwrap();
    assert_eq!(direct_st.status(), StatusCode::OK);
    assert_eq!(
        direct_st
            .headers()
            .get(impromptu::COLOCATED_LOOPBACK_AUTO_AUTH_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some(impromptu::COLOCATED_LOOPBACK_AUTO_AUTH_PROXY_GATED)
    );

    // Every forwarded / Tailscale-proxied request (even with rewritten loopback Host)
    // and every LAN/Tailscale Host MUST fail closed with 401 (no auto_bearer).
    for (hdr, val) in [
        ("x-forwarded-for", "100.64.0.5"),
        ("x-forwarded-proto", "https"),
        ("x-forwarded-host", "box.tail1234.ts.net"),
        ("forwarded", "for=100.64.0.5;proto=https"),
        ("x-real-ip", "100.64.0.5"),
        ("via", "1.1 proxy"),
        ("tailscale-user-login", "alice@example.com"),
    ] {
        let resp = client
            .get(format!("{ui_url1}/stores/primary/api/auth/status"))
            .header("host", format!("localhost:{port}"))
            .header(hdr, val)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "header {hdr} must fail closed");
        assert!(resp.headers().get(impromptu::COLOCATED_LOOPBACK_AUTO_AUTH_HEADER).is_none());
    }
    for remote_host in [format!("192.168.1.42:{port}"), "box.tail1234.ts.net".to_string()] {
        let resp = client
            .get(format!("{ui_url1}/stores/primary/api/auth/status"))
            .header("host", &remote_host)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "host {remote_host} must fail closed");
    }
    // Unforwarded DNS rebinding stays rejected 403.
    assert_eq!(
        client
            .get(format!("{ui_url1}/stores/primary/api/auth/status"))
            .header("host", format!("evil.example:{port}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Mint a pairing code and exchange it via forwarded Tailscale Serve /api/auth/pair/web.
    let owner_secret = fs::read_to_string(data_dir.join("run/local_auth_secret")).unwrap();
    let start_res = client
        .post(format!("{ui_url1}/stores/primary/api/auth/pair/start"))
        .header("host", format!("localhost:{port}"))
        .bearer_auth(owner_secret.trim())
        .json(&serde_json::json!({ "label": "Tailscale Safari" }))
        .send()
        .await
        .unwrap();
    assert_eq!(start_res.status(), StatusCode::OK, "pair/start should succeed with DeviceAuthStore wired");
    let start_json: Value = start_res.json().await.unwrap();
    let code = start_json["code"].as_str().expect("pairing code").to_string();
    let pair_iid = start_json["instance_id"].as_str().expect("pair instance_id").to_string();

    let hello1: Value =
        client.get(format!("{ui_url1}/stores/primary/api/hello")).send().await.unwrap().json().await.unwrap();
    assert_eq!(hello1["instance_id"].as_str(), Some(pair_iid.as_str()));

    let web_res = client
        .post(format!("{ui_url1}/stores/primary/api/auth/pair/web"))
        .header("host", format!("127.0.0.1:{port}"))
        .header("x-forwarded-for", "100.64.0.5")
        .header("x-forwarded-host", "box.tail1234.ts.net")
        .header("x-forwarded-proto", "https")
        .header("origin", "https://box.tail1234.ts.net")
        .json(&serde_json::json!({
            "code": code,
            "device_label": "Tailscale Safari",
            "platform": "web"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(web_res.status(), StatusCode::OK, "pair/web should succeed");
    let raw_cookie = web_res
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|s| s.starts_with("imp_ui_device="))
        .expect("imp_ui_device Set-Cookie");
    assert!(
        raw_cookie.to_ascii_lowercase().contains("; secure"),
        "forwarded HTTPS pairing cookie must enforce Secure: {raw_cookie}"
    );
    let cookie_pair = raw_cookie.split(';').next().unwrap().to_string();

    assert_eq!(
        client
            .get(format!("{ui_url1}/stores/primary/api/auth/status"))
            .header("host", format!("127.0.0.1:{port}"))
            .header("x-forwarded-for", "100.64.0.5")
            .header("x-forwarded-host", "box.tail1234.ts.net")
            .header("x-forwarded-proto", "https")
            .header("cookie", &cookie_pair)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    shutdown_imp_up(child1, &sock1).await;

    // Restart: paired browser cookie continues to authenticate forwarded traffic with 0 401s,
    // while unauthenticated forwarded traffic stays 401 and direct loopback stays 200.
    let (child2, ready2) = spawn_imp_up_ready(
        &imp_bin,
        &home,
        &cfg_home,
        &state_home,
        &data_dir,
        port,
        &tmp.path().join("dev2.stderr.log"),
    );
    let ui_url2 = ready2["ui_url"].as_str().unwrap().to_string();
    let sock2 = PathBuf::from(ready2["supervise_sock"].as_str().unwrap());
    assert_eq!(
        client
            .get(format!("{ui_url2}/stores/primary/api/auth/status"))
            .header("host", format!("127.0.0.1:{port}"))
            .header("x-forwarded-for", "100.64.0.5")
            .header("x-forwarded-host", "box.tail1234.ts.net")
            .header("x-forwarded-proto", "https")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{ui_url2}/stores/primary/api/auth/status"))
            .header("host", format!("127.0.0.1:{port}"))
            .header("x-forwarded-for", "100.64.0.5")
            .header("x-forwarded-host", "box.tail1234.ts.net")
            .header("x-forwarded-proto", "https")
            .header("cookie", &cookie_pair)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        client
            .post(format!("{ui_url2}/stores/primary/api/v1/read"))
            .header("host", format!("127.0.0.1:{port}"))
            .header("x-forwarded-for", "100.64.0.5")
            .header("x-forwarded-host", "box.tail1234.ts.net")
            .header("x-forwarded-proto", "https")
            .header("origin", "https://box.tail1234.ts.net")
            .header("cookie", &cookie_pair)
            .json(&serde_json::json!({ "op": "read", "read": "SyncMeta" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_loopback_primary_authed(&client, &ui_url2, port).await;
    shutdown_imp_up(child2, &sock2).await;
}

fn pid_is_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn isolated_imp_cmd(
    imp_bin: &Path,
    home: &Path,
    cfg_home: &Path,
    state_home: &Path,
    data_home: &Path,
) -> Command {
    let mut cmd = Command::new(imp_bin);
    cmd.env("HOME", home)
        .env("XDG_CONFIG_HOME", cfg_home)
        .env("XDG_STATE_HOME", state_home)
        .env("XDG_DATA_HOME", data_home)
        .env("IMP_SECRET_BACKEND", "vault")
        .env("NO_COLOR", "1");
    for key in [
        "IMP_CONFIG_PATH",
        "IMP_STORE_PATH",
        "IMP_STORE_TARGET",
        "IMP_STORE_SOCKET",
        "IMP_UI_TOKEN",
        "IMP_UI_AUTH_TOKEN",
        "IMP_MULTI_USER",
        "IMP_SUPERVISOR_OWNER_TOKEN",
        "IMP_SUPERVISOR_LOOPBACK_PROXY",
        "IMP_SUPERVISOR_DEVICE_AUTH_DIR",
        "IMP_SUPERVISOR_MANAGED_UI",
        "IMP_SUPERVISOR_WAKE_ROUTER",
        "IMP_SUPERVISOR_LEAD_RUNTIME",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

async fn wait_for_lead_state(
    sock_path: &Path,
    expected: impromptu::supervise::LeadAgentState,
    timeout: Duration,
) -> impromptu::supervise::SuperviseResponse {
    let deadline = Instant::now() + timeout;
    loop {
        let resp = send_supervise_request(sock_path, &SuperviseRequest::Status).await.unwrap();
        if resp.lead.as_ref().is_some_and(|l| l.state == expected) {
            return resp;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for lead state {expected:?}; last={:?}",
            resp.lead
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

async fn query_lead_actor_tags(client: &Client, ui_url: &str) -> Option<Vec<String>> {
    let resp = client
        .post(format!("{ui_url}/stores/primary/api/v1/query"))
        .header("origin", ui_url)
        .header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({ "op": "tagged_page", "query": { "tag": "actor", "limit": 50 } }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let node = body
        .pointer("/result/items")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|it| it.get("node"))
        .find(|n| n["id"].as_str() == Some("agent:lead") && n["deleted"].as_bool() != Some(true))?;
    Some(
        node["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
    )
}

async fn assert_lead_actor_offline_in_db(store_path: &Path) {
    let store = impromptu::supervise::open_sqlite_store_at(store_path, true)
        .await
        .expect("open store.db");
    let node = store
        .node_get("agent:lead")
        .expect("read agent:lead")
        .expect("agent:lead must exist in store.db");
    assert!(node.tags.iter().any(|t| t == "role:lead"), "tags={:?}", node.tags);
    assert!(node.tags.iter().any(|t| t == "offline"), "expected offline tag, got {:?}", node.tags);
}

#[tokio::test]
async fn imp_up_fresh_zero_provider_waits_then_autolaunches_lead_and_stops_cleanly() {
    use impromptu::supervise::LeadAgentState;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_home = tmp.path().join("xdg_data");
    let data_dir = state_home.join("impromptu");
    for d in [&home, &cfg_home, &state_home, &data_home] {
        fs::create_dir_all(d).unwrap();
    }
    let imp_bin = common::find_imp_binary();
    let client = http_client();

    let (mut child, ready) = spawn_imp_up_ready(
        &imp_bin,
        &home,
        &cfg_home,
        &state_home,
        &data_dir,
        0,
        &tmp.path().join("fresh.stderr.log"),
    );
    let ui_url = ready["ui_url"].as_str().unwrap().to_string();
    let sock = PathBuf::from(ready["supervise_sock"].as_str().unwrap());
    let store_path = PathBuf::from(ready["store_path"].as_str().unwrap());

    assert_eq!(ready["lead"]["state"], "waiting_for_provider", "ready={ready}");
    assert!(ready["lead"]["reason"].as_str().is_some_and(|r| !r.is_empty()));
    assert_eq!(query_lead_actor_tags(&client, &ui_url).await, None);

    // `imp status --json` and plain text both report waiting_for_provider with healthy 3-proc triad.
    let st_out = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home)
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(st_out.status.success(), "{}", String::from_utf8_lossy(&st_out.stderr));
    let st_json: Value = serde_json::from_slice(&st_out.stdout).unwrap();
    assert_eq!(st_json["triad"]["lead"]["state"], "waiting_for_provider");
    let procs = st_json["triad"]["processes"].as_array().unwrap();
    assert_eq!(procs.len(), 3);
    let agent_proc = procs.iter().find(|p| p["name"] == "agent").unwrap();
    assert_eq!(agent_proc["running"], true);
    assert_eq!(agent_proc["ready"], true);
    assert_eq!(agent_proc["restarts"], 0);

    let st_txt = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home)
        .args(["status"])
        .output()
        .unwrap();
    assert!(st_txt.status.success());
    let txt = String::from_utf8_lossy(&st_txt.stdout);
    assert!(txt.contains("Lead:      waiting_for_provider"), "status text:\n{txt}");

    // Configuring a model launches `lead` live without restarting `imp up`.
    let cfg_path = cfg_home.join("impromptu/config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(&cfg_path, "[models]\ndefault = \"echo:test\"\n").unwrap();

    let live = wait_for_lead_state(&sock, LeadAgentState::Ready, Duration::from_secs(25)).await;
    let lead = live.lead.unwrap();
    let lead_pid1 = lead.pid.expect("live lead pid");
    assert!(pid_is_alive(lead_pid1));
    assert_eq!(lead.provider.as_deref(), Some("echo"));
    assert_eq!(lead.model.as_deref(), Some("echo:test"));
    let tags = query_lead_actor_tags(&client, &ui_url).await.expect("agent:lead actor in State");
    assert!(tags.iter().any(|t| t == "actor"), "tags={tags:?}");
    assert!(tags.iter().any(|t| t == "role:lead"), "tags={tags:?}");
    assert!(!tags.iter().any(|t| t == "offline"), "tags={tags:?}");

    // Malformed config degrades `lead` without crashing the 3-process triad; fixing recovers it.
    fs::write(&cfg_path, "[models\ndefault = \"broken\"\n").unwrap();
    let deg = wait_for_lead_state(&sock, LeadAgentState::Degraded, Duration::from_secs(15)).await;
    assert_eq!(deg.ready, Some(true), "triad must stay ready when lead degrades");
    assert_eq!(deg.processes.as_ref().map(Vec::len), Some(3));
    assert!(!pid_is_alive(lead_pid1), "old lead pid should be stopped on degraded config");

    fs::write(&cfg_path, "[models]\ndefault = \"echo:test\"\n").unwrap();
    let rec = wait_for_lead_state(&sock, LeadAgentState::Ready, Duration::from_secs(25)).await;
    let lead_pid2 = rec.lead.unwrap().pid.expect("recovered lead pid");
    assert!(pid_is_alive(lead_pid2));

    // `imp down` stops the supervisor and `lead` cleanly with zero orphans.
    let down = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home)
        .args(["down", "--data-dir", data_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(down.status.success(), "{}", String::from_utf8_lossy(&down.stderr));
    let exit = child.wait().unwrap();
    assert!(exit.success(), "expected clean exit, got {exit}");
    assert!(!pid_is_alive(lead_pid2), "lead pid {lead_pid2} leaked after imp down");
    assert_lead_actor_offline_in_db(&store_path).await;
}

#[tokio::test]
async fn imp_up_upgraded_config_with_ui_enabled_and_gemini_secret_launches_lead() {
    use impromptu::supervise::LeadAgentState;
    use std::io::Write;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_home = tmp.path().join("xdg_data");
    for d in [&home, &cfg_home, &state_home, &data_home] {
        fs::create_dir_all(d).unwrap();
    }
    let store_path = state_home.join("impromptu/store.db");
    let cfg_path = cfg_home.join("impromptu/config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(
        &cfg_path,
        format!(
            "[store]\npath = \"{}\"\n\n[ui]\nbind = \"127.0.0.1\"\nport = 0\nenabled = true\n\n[plugins.gemini]\nenabled = true\ndefault_model = \"gemini-2.5-flash\"\n",
            store_path.display()
        ),
    )
    .unwrap();

    let imp_bin = common::find_imp_binary();
    let client = http_client();

    let up1 = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home)
        .args(["up", "--detach", "--port", "0", "--json"])
        .output()
        .unwrap();
    assert!(up1.status.success(), "{}", String::from_utf8_lossy(&up1.stderr));
    let ready1: Value = serde_json::from_slice(&up1.stdout).unwrap();
    let ui_url1 = ready1["ui_url"].as_str().unwrap().to_string();
    let sock1 = PathBuf::from(ready1["supervise_sock"].as_str().unwrap());

    assert_eq!(ready1["lead"]["state"], "waiting_for_provider", "ready1={ready1}");
    let reason = ready1["lead"]["reason"].as_str().unwrap_or("");
    assert!(reason.contains("gemini") && reason.contains("needs_secret"), "reason={reason}");

    // Storing the provider secret via stdin auto-launches `lead` without restarting `imp up`.
    let mut set_cmd = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home)
        .args(["secret", "set", "GEMINI_API_KEY", "--pkg", "gemini", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    set_cmd.stdin.take().unwrap().write_all(b"test-gemini-key-for-supervise-e2e\n").unwrap();
    let set_out = set_cmd.wait_with_output().unwrap();
    assert!(set_out.status.success(), "{}", String::from_utf8_lossy(&set_out.stderr));

    let live1 = wait_for_lead_state(&sock1, LeadAgentState::Ready, Duration::from_secs(25)).await;
    let lead1 = live1.lead.unwrap();
    let lead_pid1 = lead1.pid.expect("gemini lead pid");
    assert!(pid_is_alive(lead_pid1));
    assert_eq!(lead1.provider.as_deref(), Some("gemini"));
    assert_eq!(lead1.model.as_deref(), Some("gemini-2.5-flash"));
    let tags1 = query_lead_actor_tags(&client, &ui_url1).await.expect("agent:lead actor");
    assert!(tags1.iter().any(|t| t == "role:lead") && !tags1.iter().any(|t| t == "offline"));

    let down1 = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home)
        .args(["down", "--json"])
        .output()
        .unwrap();
    assert!(down1.status.success(), "{}", String::from_utf8_lossy(&down1.stderr));
    assert!(!pid_is_alive(lead_pid1), "lead pid {lead_pid1} leaked after imp down");
    assert_lead_actor_offline_in_db(&store_path).await;

    // Restarting with the upgraded config + persisted secret launches `lead` immediately on boot
    // and re-registers `agent:lead` online (retaining `role:lead`, clearing `offline`).
    let up2 = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home)
        .args(["up", "--detach", "--port", "0", "--json"])
        .output()
        .unwrap();
    assert!(up2.status.success(), "{}", String::from_utf8_lossy(&up2.stderr));
    let ready2: Value = serde_json::from_slice(&up2.stdout).unwrap();
    let ui_url2 = ready2["ui_url"].as_str().unwrap().to_string();
    assert_eq!(ready2["lead"]["state"], "ready", "ready2={ready2}");
    let lead_pid2 = ready2["lead"]["pid"].as_u64().unwrap() as u32;
    assert!(pid_is_alive(lead_pid2));
    let tags2 = query_lead_actor_tags(&client, &ui_url2).await.expect("agent:lead after restart");
    assert!(tags2.iter().any(|t| t == "role:lead") && !tags2.iter().any(|t| t == "offline"));

    let down2 = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home)
        .args(["down", "--json"])
        .output()
        .unwrap();
    assert!(down2.status.success(), "{}", String::from_utf8_lossy(&down2.stderr));
    assert!(!pid_is_alive(lead_pid2), "lead pid {lead_pid2} leaked after second imp down");
}

fn write_stub_claude_cli(dir: &Path, log_dir: &Path) -> PathBuf {
    fs::create_dir_all(log_dir).unwrap();
    let bin = dir.join("claude-stub");
    let script = format!(
        r#"#!/bin/sh
set -eu
if [ "${{1:-}}" = "--version" ]; then
  echo "2.1.50 (Claude Code)"
  exit 0
fi
if [ "${{1:-}}" = "auth" ] && [ "${{2:-}}" = "status" ]; then
  echo '{{"loggedIn":true}}'
  exit 0
fi
LOG_DIR='{log_dir}'
printf '%s\n' "$$" >> "$LOG_DIR/pids"
printf '%s\n' "${{ANTHROPIC_API_KEY:-unset}}" >> "$LOG_DIR/keys"
printf '{{"type":"system","subtype":"init","session_id":"stub-lead-sid","model":"sonnet"}}\n'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG_DIR/stdin"
  case "$line" in
    *TRIGGER_PROVIDER_FAIL*)
      printf '{{"type":"result","subtype":"error_during_execution","is_error":true,"result":"stub provider auth failed"}}\n'
      ;;
    *)
      printf '{{"type":"assistant","requestId":"req_stub","message":{{"id":"msg_stub","model":"sonnet","content":[{{"type":"text","text":"ack from stub claude lead"}}]}}}}\n'
      printf '{{"type":"result","subtype":"success","is_error":false,"result":"ack from stub claude lead","usage":{{"input_tokens":10,"output_tokens":5}}}}\n'
      ;;
  esac
done
"#,
        log_dir = log_dir.display()
    );
    fs::write(&bin, script).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// Replaces a file the live supervisor is polling, so it can never read a half-written one.
fn replace_file(path: &std::path::Path, contents: String) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, contents)?;
    fs::rename(&tmp, path)
}

fn set_plugin_secret_stdin(
    imp_bin: &Path,
    dirs: (&Path, &Path, &Path, &Path),
    pkg: &str,
    key: &str,
    value: &str,
) {
    use std::io::Write;
    let mut cmd = isolated_imp_cmd(imp_bin, dirs.0, dirs.1, dirs.2, dirs.3)
        .args(["secret", "set", key, "--pkg", pkg, "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(cmd.stdin.take().unwrap(), "{value}").unwrap();
    let out = cmd.wait_with_output().unwrap();
    assert!(out.status.success(), "secret set {pkg}/{key}: {}", String::from_utf8_lossy(&out.stderr));
}

async fn wait_for_new_ready_lead_pid(
    sock_path: &Path,
    prev_pid: u32,
    timeout: Duration,
) -> u32 {
    use impromptu::supervise::LeadAgentState;
    let deadline = Instant::now() + timeout;
    loop {
        let resp = send_supervise_request(sock_path, &SuperviseRequest::Status).await.unwrap();
        if let Some(ref lead) = resp.lead {
            if lead.state == LeadAgentState::Ready {
                if let Some(pid) = lead.pid.filter(|&p| p != prev_pid) {
                    return pid;
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for ready lead pid != {prev_pid}; last={:?}",
            resp.lead
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn imp_up_agent_runtime_lead_handles_ui_message_wake_rotates_secret_and_stops_cleanly() {
    use impromptu::supervise::LeadAgentState;
    use impromptu_store::CommitOp;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_home = tmp.path().join("xdg_data");
    let data_dir = state_home.join("impromptu");
    let stub_logs = tmp.path().join("claude_logs");
    for d in [&home, &cfg_home, &state_home, &data_home] {
        fs::create_dir_all(d).unwrap();
    }
    let stub_bin = write_stub_claude_cli(tmp.path(), &stub_logs);
    let cfg_path = cfg_home.join("impromptu/config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    // Zero model_provider and zero API key: pure CLI-authenticated agent_runtime = 1 provider.
    fs::write(
        &cfg_path,
        format!(
            "[plugins.claude]\nenabled = true\nbinary_path = \"{}\"\n",
            stub_bin.display()
        ),
    )
    .unwrap();

    let imp_bin = common::find_imp_binary();
    let client = http_client();
    let dirs = (home.as_path(), cfg_home.as_path(), state_home.as_path(), data_home.as_path());
    let up = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home)
        .args(["up", "--detach", "--data-dir", data_dir.to_str().unwrap(), "--port", "0", "--json"])
        .output()
        .unwrap();
    assert!(up.status.success(), "imp up failed: {}", String::from_utf8_lossy(&up.stderr));
    let ready: Value = serde_json::from_slice(&up.stdout).unwrap();
    let ui_url = ready["ui_url"].as_str().unwrap().to_string();
    let sock = PathBuf::from(ready["supervise_sock"].as_str().unwrap());
    let store_path = PathBuf::from(ready["store_path"].as_str().unwrap());

    assert_eq!(ready["lead"]["state"], "ready", "ready={ready}");
    assert_eq!(ready["lead"]["provider"], "claude", "ready={ready}");
    assert_eq!(ready["lead"]["model"], "claude/sonnet", "ready={ready}");
    let lead_pid1 = ready["lead"]["pid"].as_u64().expect("lead pid") as u32;
    assert!(pid_is_alive(lead_pid1));

    let tags = query_lead_actor_tags(&client, &ui_url).await.expect("agent:lead actor in State");
    for expected in ["actor", "agent", "role:lead", "standing", "runtime:claude"] {
        assert!(tags.iter().any(|t| t == expected), "missing {expected} in {tags:?}");
    }
    assert!(!tags.iter().any(|t| t == "offline"), "tags={tags:?}");

    // Commit a human UI message through the UI's same-origin Store proxy and verify
    // WakeRouter -> wake.deliver (actor="store") -> StandingSupervisor -> stub claude turn.
    let commit_resp = client
        .post(format!("{ui_url}/stores/primary/api/v1/commit"))
        .header("origin", &ui_url)
        .header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({
            "client_op_id": "ui-msg-rt-1",
            "preconditions": [],
            "ops": [CommitOp::PutNode {
                id: Some("msg:ui-rt-1".into()),
                tags: vec!["message".into(), "channel:general".into()],
                owner: "human:owner".into(),
                body: serde_json::json!({ "body": "hello standing claude lead" }),
            }],
        }))
        .send()
        .await
        .unwrap();
    let commit_status = commit_resp.status();
    let commit_text = commit_resp.text().await.unwrap();
    assert_eq!(commit_status, StatusCode::OK, "commit failed: {commit_text}");

    let stdin_log = stub_logs.join("stdin");
    let turn_deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let seen = fs::read_to_string(&stdin_log).unwrap_or_else(|_| String::new());
        if seen.contains("[store:wake.deliver") && seen.contains("hello standing claude lead") {
            let store = impromptu::supervise::open_sqlite_store_at(&store_path, true)
                .await
                .unwrap();
            let node = store.node_get("agent:lead").unwrap().unwrap();
            if node.body.pointer("/meta/last_turn_status").and_then(Value::as_str)
                == Some("completed")
            {
                assert_eq!(
                    node.body.pointer("/spec/model").and_then(Value::as_str),
                    Some("claude/sonnet"),
                    "agent:lead must retain canonical spec.model after turn: {}",
                    node.body
                );
                let events = store.events_since(0, Some(500)).unwrap();
                assert!(
                    events.iter().any(|e| {
                        e.kind == "wake.deliver"
                            && e.target == "agent:lead"
                            && e.actor == "store"
                    }),
                    "expected store-authored wake.deliver for agent:lead"
                );
                break;
            }
        }
        if Instant::now() >= turn_deadline {
            let lead_log = fs::read_to_string(data_dir.join("logs/lead.log"))
                .unwrap_or_else(|_| String::new());
            let state_log = fs::read_to_string(data_dir.join("logs/state.log"))
                .unwrap_or_else(|_| String::new());
            panic!(
                "timed out waiting for wake.deliver turn completion\nstdin={seen}\nlead.log={lead_log}\nstate.log={state_log}"
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Store an initial API key (triggers secret-digest restart), then switch to api_key mode
    // (triggers non-model config-digest restart) and verify the stub receives v1.
    set_plugin_secret_stdin(&imp_bin, dirs, "claude", "ANTHROPIC_API_KEY", "test-claude-key-v1-e2e");
    let lead_pid_sec1 = wait_for_new_ready_lead_pid(&sock, lead_pid1, Duration::from_secs(20)).await;
    assert!(!pid_is_alive(lead_pid1), "old lead pid {lead_pid1} leaked after secret set");

    replace_file(
        &cfg_path,
        format!(
            "[plugins.claude]\nenabled = true\nbinary_path = \"{}\"\ncredential_mode = \"api_key\"\n",
            stub_bin.display()
        ),
    )
    .unwrap();
    let lead_pid2 = wait_for_new_ready_lead_pid(&sock, lead_pid_sec1, Duration::from_secs(20)).await;
    assert!(!pid_is_alive(lead_pid_sec1), "old lead pid {lead_pid_sec1} leaked after config edit");
    let keys_log = stub_logs.join("keys");
    let wait_last_key = |expected: &str| {
        let keys_log = keys_log.clone();
        let expected = expected.to_string();
        async move {
            let dl = Instant::now() + Duration::from_secs(10);
            loop {
                let keys = fs::read_to_string(&keys_log).unwrap_or_else(|_| String::new());
                if keys.lines().last() == Some(expected.as_str()) {
                    return;
                }
                assert!(Instant::now() < dl, "expected '{expected}' in stub keys log, got:\n{keys}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    wait_last_key("test-claude-key-v1-e2e").await;

    // Unrelated sibling secret + sibling toggle must NOT churn the live lead PID.
    set_plugin_secret_stdin(&imp_bin, dirs, "codex", "OPENAI_API_KEY", "test-codex-sibling-e2e");
    replace_file(
        &cfg_path,
        format!(
            "[plugins.claude]\nenabled = true\nbinary_path = \"{}\"\ncredential_mode = \"api_key\"\n\n[plugins.codex]\nenabled = false\n",
            stub_bin.display()
        ),
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let after_sib = wait_for_lead_state(&sock, LeadAgentState::Ready, Duration::from_secs(5)).await;
    assert_eq!(after_sib.lead.as_ref().and_then(|l| l.pid), Some(lead_pid2));

    // Rotating the active provider's secret while Ready restarts lead with the new secret.
    set_plugin_secret_stdin(&imp_bin, dirs, "claude", "ANTHROPIC_API_KEY", "test-claude-key-v2-e2e");
    let lead_pid3 = wait_for_new_ready_lead_pid(&sock, lead_pid2, Duration::from_secs(20)).await;
    assert!(!pid_is_alive(lead_pid2), "old lead pid {lead_pid2} leaked after secret rotation");
    wait_last_key("test-claude-key-v2-e2e").await;

    // Direct-Store UI flow (task-7621): create a user agent without the `offline` tag, patch
    // `agent:lead` spec.model via CAS, and dispatch `setup.models` `set_default` to `agent:lead`
    // so `[models].default` persists and `LeadSupervisor` hot-swaps `lead` with zero restart.
    let create_resp = client
        .post(format!("{ui_url}/stores/primary/api/v1/commit"))
        .header("origin", &ui_url)
        .header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({
            "client_op_id": "ui-create-worker-7621",
            "preconditions": [{ "NodeVersion": { "id": "agent:worker-ui-1", "expected": 0 } }],
            "ops": [{
                "PutNode": {
                    "id": "agent:worker-ui-1",
                    "tags": ["actor", "agent", "standing", "user_created", "role:worker"],
                    "body": {
                        "spec": { "role": "worker", "model": "claude/sonnet", "keep_alive": false },
                        "meta": { "status": "offline", "model": "claude/sonnet" }
                    }
                }
            }]
        }))
        .send()
        .await
        .unwrap();
    let create_st = create_resp.status();
    let create_txt = create_resp.text().await.unwrap();
    assert_eq!(create_st, StatusCode::OK, "create agent failed: {create_txt}");

    let store = impromptu::supervise::open_sqlite_store_at(&store_path, true).await.unwrap();
    let worker = store.node_get("agent:worker-ui-1").unwrap().expect("worker-ui-1");
    assert_eq!(worker.body.pointer("/spec/model").and_then(Value::as_str), Some("claude/sonnet"));
    assert!(!worker.tags.iter().any(|t| t == "offline"));
    // The live lead also writes `agent:lead`, so re-read the version after a CAS conflict.
    let mut attempt = 0;
    loop {
        attempt += 1;
        let lead_ver = store.node_get("agent:lead").unwrap().expect("agent:lead").version;
        let patch_resp = client
            .post(format!("{ui_url}/stores/primary/api/v1/commit"))
            .header("origin", &ui_url)
            .header("sec-fetch-site", "same-origin")
            .json(&serde_json::json!({
                "client_op_id": format!("ui-patch-lead-7621-{attempt}"),
                "preconditions": [{ "NodeVersion": { "id": "agent:lead", "expected": lead_ver } }],
                "ops": [{
                    "PatchNode": {
                        "id": "agent:lead",
                        "patch": { "spec": { "model": "claude/opus" }, "meta": { "model": "claude/opus" } }
                    }
                }]
            }))
            .send()
            .await
            .unwrap();
        let patch_st = patch_resp.status();
        let patch_txt = patch_resp.text().await.unwrap();
        if patch_st == StatusCode::CONFLICT && attempt < 10 {
            continue;
        }
        assert_eq!(patch_st, StatusCode::OK, "patch agent:lead failed: {patch_txt}");
        break;
    }
    drop(store);

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let cmd_resp = client
        .post(format!("{ui_url}/stores/primary/api/v1/commit"))
        .header("origin", &ui_url)
        .header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({
            "client_op_id": "ui-set-default-7621",
            "preconditions": [],
            "ops": [
                {
                    "PutNode": {
                        "id": "cmd:ui-set-default-7621",
                        "tags": ["agent_command", "status:queued"],
                        "body": {
                            "op": "setup.models",
                            "door": "two_way",
                            "params": { "plugin": "claude", "action": "set_default", "model": "claude/opus" },
                            "client_op_id": "ui-set-default-7621",
                            "created_at_ms": now_ms
                        }
                    }
                },
                {
                    "PutEdge": {
                        "src": "cmd:ui-set-default-7621",
                        "dst": "agent:lead",
                        "kind": "assigned_to"
                    }
                }
            ]
        }))
        .send()
        .await
        .unwrap();
    let cmd_st = cmd_resp.status();
    let cmd_txt = cmd_resp.text().await.unwrap();
    assert_eq!(cmd_st, StatusCode::OK, "dispatch setup.models failed: {cmd_txt}");

    let lead_pid4 = wait_for_new_ready_lead_pid(&sock, lead_pid3, Duration::from_secs(20)).await;
    assert!(!pid_is_alive(lead_pid3), "old lead pid {lead_pid3} leaked after model switch");
    let after_model = wait_for_lead_state(&sock, LeadAgentState::Ready, Duration::from_secs(5)).await;
    assert_eq!(after_model.lead.as_ref().and_then(|l| l.model.as_deref()), Some("claude/opus"));
    let cfg_after = fs::read_to_string(&cfg_path).unwrap();
    assert!(cfg_after.contains("default = \"claude/opus\""), "cfg={cfg_after}");
    assert!(!cfg_after.contains("default_model ="), "cfg must not touch [plugins.claude]: {cfg_after}");
    {
        let store = impromptu::supervise::open_sqlite_store_at(&store_path, true)
            .await
            .unwrap();
        let lead_node = store.node_get("agent:lead").unwrap().expect("agent:lead");
        assert_eq!(lead_node.body.pointer("/spec/model").and_then(Value::as_str), Some("claude/opus"));
    }

    // `imp down` stops supervisor, lead, and every stub claude CLI child with 0 orphans.
    let down = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home)
        .args(["down", "--data-dir", data_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(down.status.success(), "{}", String::from_utf8_lossy(&down.stderr));
    assert!(!pid_is_alive(lead_pid4), "lead pid {lead_pid4} leaked after imp down");
    let stub_pids: Vec<u32> = fs::read_to_string(stub_logs.join("pids"))
        .unwrap()
        .lines()
        .filter_map(|l| l.trim().parse::<u32>().ok())
        .collect();
    assert!(!stub_pids.is_empty(), "expected stub claude PIDs recorded");
    for spid in stub_pids {
        assert!(!pid_is_alive(spid), "stub claude pid {spid} leaked after imp down");
    }
    assert_lead_actor_offline_in_db(&store_path).await;
}

#[tokio::test]
async fn imp_up_lead_reason_reports_trailing_log_and_failed_reload_blocks_lead_spawn() {
    use impromptu::supervise::LeadAgentState;
    use std::io::Write;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_home = tmp.path().join("xdg_data");
    let data_dir = state_home.join("impromptu");
    let stub_logs = tmp.path().join("claude_logs");
    for d in [&home, &cfg_home, &state_home, &data_home] {
        fs::create_dir_all(d).unwrap();
    }
    let stub_bin = write_stub_claude_cli(tmp.path(), &stub_logs);
    let cfg_path = cfg_home.join("impromptu/config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(&cfg_path, "[models]\ndefault = \"echo:test\"\n").unwrap();

    let imp_bin = common::find_imp_binary();
    let (mut child, ready) = spawn_imp_up_ready(
        &imp_bin,
        &home,
        &cfg_home,
        &state_home,
        &data_dir,
        0,
        &tmp.path().join("p2.stderr.log"),
    );
    let sock = PathBuf::from(ready["supervise_sock"].as_str().unwrap());
    let store_path = PathBuf::from(ready["store_path"].as_str().unwrap());
    assert_eq!(ready["lead"]["state"], "ready", "ready={ready}");

    // Append >4 KiB of earlier output to lead.log, then trigger a startup failure before app.start.
    let lead_log_path = data_dir.join("logs/lead.log");
    {
        let mut f = fs::OpenOptions::new().create(true).append(true).open(&lead_log_path).unwrap();
        writeln!(f, "STALE_HEAD_MARKER").unwrap();
        for i in 0..120 {
            writeln!(f, "{{\"event\":\"noise\",\"seq\":{i},\"pad\":\"{}\"}}", "a".repeat(48))
                .unwrap();
        }
    }
    fs::write(
        &cfg_path,
        format!(
            "[plugins.claude]\nenabled = true\nbinary_path = \"{}\"\nunknown_bad_key_xyz = true\n",
            stub_bin.display()
        ),
    )
    .unwrap();
    let deg = wait_for_lead_state(&sock, LeadAgentState::Degraded, Duration::from_secs(20)).await;
    let reason = deg.lead.as_ref().and_then(|l| l.reason.as_deref()).unwrap_or("");
    assert!(reason.chars().count() <= 400, "reason too long ({}): {reason}", reason.chars().count());
    assert!(reason.contains("imp lead failed during startup"), "reason={reason}");
    assert!(reason.contains("unknown_bad_key_xyz"), "expected trailing error in reason={reason}");
    assert!(!reason.contains("STALE_HEAD_MARKER"), "stale head leaked into reason={reason}");

    // Recover lead to Ready, then trigger a failed Reload (triad.state becomes None).
    fs::write(&cfg_path, "[models]\ndefault = \"echo:test\"\n").unwrap();
    let rec = wait_for_lead_state(&sock, LeadAgentState::Ready, Duration::from_secs(25)).await;
    let live_pid = rec.lead.unwrap().pid.expect("recovered lead pid");
    assert!(pid_is_alive(live_pid));

    let broken_bin_dir = data_dir.join("slots/v-broken/bin");
    fs::create_dir_all(&broken_bin_dir).unwrap();
    let broken_bin = broken_bin_dir.join("imp");
    fs::write(&broken_bin, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&broken_bin, fs::Permissions::from_mode(0o755)).unwrap();
    atomic_symlink_replace(Path::new("v-broken"), &data_dir.join("slots/current")).unwrap();

    let reload_resp = send_supervise_request(&sock, &SuperviseRequest::Reload).await.unwrap();
    assert!(!reload_resp.ok, "expected failed Reload, got {reload_resp:?}");
    assert!(!pid_is_alive(live_pid), "lead pid {live_pid} leaked after failed Reload");
    assert_lead_actor_offline_in_db(&store_path).await;

    let st_down = send_supervise_request(&sock, &SuperviseRequest::Status).await.unwrap();
    assert_eq!(st_down.phase.as_deref(), Some("degraded"));
    assert!(st_down.processes.as_ref().is_none_or(|ps| ps.iter().all(|p| p.name != "state")));
    assert_eq!(st_down.lead.as_ref().map(|l| l.state), Some(LeadAgentState::Stopped));
    assert_eq!(st_down.lead.as_ref().and_then(|l| l.pid), None);

    // Editing config.toml while triad.state is None must never spawn a new lead.
    fs::write(&cfg_path, "[models]\ndefault = \"echo:after-failed-reload\"\n").unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let st_after = send_supervise_request(&sock, &SuperviseRequest::Status).await.unwrap();
    assert_eq!(st_after.lead.as_ref().map(|l| l.state), Some(LeadAgentState::Stopped));
    assert_eq!(st_after.lead.as_ref().and_then(|l| l.pid), None);
    assert_lead_actor_offline_in_db(&store_path).await;

    let down = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home)
        .args(["down", "--data-dir", data_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(down.status.success(), "{}", String::from_utf8_lossy(&down.stderr));
    let exit = child.wait().unwrap();
    assert!(exit.success(), "expected clean exit, got {exit}");
}

struct IsolatedDownGuard {
    imp_bin: PathBuf,
    home: PathBuf,
    cfg_home: PathBuf,
    state_home: PathBuf,
    data_home: PathBuf,
}

impl Drop for IsolatedDownGuard {
    fn drop(&mut self) {
        let _ = isolated_imp_cmd(
            &self.imp_bin,
            &self.home,
            &self.cfg_home,
            &self.state_home,
            &self.data_home,
        )
        .env_remove("IMP_SUPERVISE_DETACHED")
        .args(["down"])
        .output();
    }
}

fn free_loopback_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn collect_all_status_pids(st: &impromptu::supervise::SuperviseResponse) -> Vec<u32> {
    let mut pids = Vec::new();
    if let Some(p) = st.supervisor_pid {
        pids.push(p);
    }
    for proc_snap in st.processes.as_deref().unwrap_or(&[]) {
        if let Some(p) = proc_snap.pid {
            pids.push(p);
        }
    }
    if let Some(p) = st.lead.as_ref().and_then(|l| l.pid) {
        pids.push(p);
    }
    pids
}

fn assert_all_pids_dead(pids: &[u32], label: &str) {
    for &pid in pids {
        assert!(
            !common::is_pid_alive(pid as i32),
            "{label}: orphaned pid {pid} still alive (tracked={pids:?})"
        );
    }
}

#[tokio::test]
async fn imp_up_detach_restarts_running_supervisor_applies_config_and_preserves_data() {
    use impromptu::supervise::LeadAgentState;
    use impromptu_store::CommitOp;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_home = tmp.path().join("xdg_data");
    let data_dir = state_home.join("impromptu");
    for d in [&home, &cfg_home, &state_home, &data_home] {
        fs::create_dir_all(d).unwrap();
    }
    let imp_bin = common::find_imp_binary();
    let _guard = IsolatedDownGuard {
        imp_bin: imp_bin.clone(),
        home: home.clone(),
        cfg_home: cfg_home.clone(),
        state_home: state_home.clone(),
        data_home: data_home.clone(),
    };
    let mk = || {
        let mut cmd = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home);
        cmd.env_remove("IMP_SUPERVISE_DETACHED").stdin(Stdio::null());
        cmd
    };

    let port1 = free_loopback_port();
    let port2 = free_loopback_port();
    let cfg_path = cfg_home.join("impromptu/config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    let cfg_v1 = format!("[ui]\nbind = \"127.0.0.1\"\nport = {port1}\n\n[models]\ndefault = \"echo:v1\"\n");
    fs::write(&cfg_path, &cfg_v1).unwrap();

    // 1. Initial `imp up --detach --json` boots triad + standing `agent:lead`.
    let up1 = mk().args(["up", "--detach", "--json"]).output().unwrap();
    assert!(up1.status.success(), "up1 failed: {}", String::from_utf8_lossy(&up1.stderr));
    let ready1: Value = serde_json::from_slice(&up1.stdout).expect("up1 json");
    let ui_url1 = ready1["ui_url"].as_str().unwrap().to_string();
    assert_eq!(ui_url1, format!("http://127.0.0.1:{port1}"));
    let sock = PathBuf::from(ready1["supervise_sock"].as_str().unwrap());
    let store_path = PathBuf::from(ready1["store_path"].as_str().unwrap());
    let st1 = wait_for_lead_state(&sock, LeadAgentState::Ready, Duration::from_secs(25)).await;
    let sup_pid1 = st1.supervisor_pid.expect("sup_pid1");
    let lead_pid1 = st1.lead.as_ref().and_then(|l| l.pid).expect("lead_pid1");
    let pids1 = collect_all_status_pids(&st1);
    assert_eq!(pids1.len(), 5, "expected supervisor + 3 triad + lead, got {pids1:?}");

    // Disable idle pooling so synchronous same-port restarts on this current-thread
    // runtime never reuse a closed keep-alive socket from the previous supervisor.
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(10))
        .build()
        .expect("build reqwest client");
    assert_eq!(client.get(format!("{ui_url1}/healthz")).send().await.unwrap().status(), StatusCode::OK);
    let commit = client
        .post(format!("{ui_url1}/stores/primary/api/v1/commit"))
        .header("origin", &ui_url1)
        .header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({
            "client_op_id": "restart-keep-note-1",
            "preconditions": [],
            "ops": [CommitOp::PutNode {
                id: Some("note:keep-across-restart".into()),
                tags: vec!["note".into()],
                owner: "human:owner".into(),
                body: serde_json::json!({ "text": "preserve me across imp up restart" }),
            }],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(commit.status(), StatusCode::OK, "{}", commit.text().await.unwrap_or_default());

    // 2. `--dry-run`, `--init-only`, `--supervised`, foreign `--port`, and invalid config
    //    must all leave the running supervisor untouched with the exact same PID.
    let dry = mk().args(["up", "--dry-run", "--json"]).output().unwrap();
    assert!(dry.status.success(), "{}", String::from_utf8_lossy(&dry.stderr));
    let dry_v: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_v["already_running"], true);
    assert_eq!(dry_v["would_restart"], true);

    let init_only = mk().args(["up", "--init-only", "--json"]).output().unwrap();
    assert!(init_only.status.success(), "{}", String::from_utf8_lossy(&init_only.stderr));

    let sup_dup = mk()
        .args(["up", "--supervised", "--port", &port1.to_string()])
        .output()
        .unwrap();
    assert!(!sup_dup.status.success(), "--supervised must not replace a live supervisor");
    let sup_dup_err = String::from_utf8_lossy(&sup_dup.stderr);
    assert!(
        sup_dup_err.contains("another supervisor is already listening"),
        "unexpected --supervised stderr: {sup_dup_err}"
    );

    let foreign = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let foreign_port = foreign.local_addr().unwrap().port();
    let foreign_up = mk()
        .args(["up", "--detach", "--port", &foreign_port.to_string()])
        .output()
        .unwrap();
    assert!(!foreign_up.status.success(), "foreign port must fail");
    let foreign_err = String::from_utf8_lossy(&foreign_up.stderr);
    assert!(
        foreign_err.contains("already in use"),
        "expected clear port-in-use error, got: {foreign_err}"
    );
    assert!(std::net::TcpStream::connect(("127.0.0.1", foreign_port)).is_ok());
    drop(foreign);

    fs::write(&cfg_path, "[ui]\nbind = \"0.0.0.0\"\ndevice_auth = false\n").unwrap();
    let bad_cfg = mk().args(["up", "--detach"]).output().unwrap();
    assert!(!bad_cfg.status.success(), "non-loopback config without device_auth must fail before stopping");
    fs::write(&cfg_path, &cfg_v1).unwrap();

    let st_same = send_supervise_request(&sock, &SuperviseRequest::Status).await.unwrap();
    assert_eq!(st_same.supervisor_pid, Some(sup_pid1));
    assert!(common::is_pid_alive(sup_pid1 as i32));
    // Re-snapshot in case the brief config write triggered a lead reconcile.
    let mut pids1_all = pids1;
    for p in collect_all_status_pids(&st_same) {
        if !pids1_all.contains(&p) {
            pids1_all.push(p);
        }
    }

    // 3. Second `imp up --detach` (Text mode, same port) cleanly replaces supervisor 1.
    let up2 = mk().args(["up", "--detach"]).output().unwrap();
    assert!(up2.status.success(), "up2 failed: {}", String::from_utf8_lossy(&up2.stderr));
    let up2_stdout = String::from_utf8_lossy(&up2.stdout);
    assert!(
        up2_stdout.contains(&format!("Restarting running Impromptu supervisor (pid={sup_pid1})...")),
        "missing restart notice in stdout:\n{up2_stdout}"
    );
    let st2 = wait_for_lead_state(&sock, LeadAgentState::Ready, Duration::from_secs(25)).await;
    let sup_pid2 = st2.supervisor_pid.expect("sup_pid2");
    let lead_pid2 = st2.lead.as_ref().and_then(|l| l.pid).expect("lead_pid2");
    assert_ne!(sup_pid2, sup_pid1);
    assert_ne!(lead_pid2, lead_pid1);
    assert_all_pids_dead(&pids1_all, "after second imp up --detach");
    assert_eq!(client.get(format!("{ui_url1}/healthz")).send().await.unwrap().status(), StatusCode::OK);
    assert_eq!(client.get(format!("{ui_url1}/readyz")).send().await.unwrap().status(), StatusCode::OK);
    let tags2 = query_lead_actor_tags(&client, &ui_url1).await.expect("agent:lead after restart");
    assert!(tags2.iter().any(|t| t == "role:lead") && !tags2.iter().any(|t| t == "offline"), "tags2={tags2:?}");
    {
        let store = impromptu::supervise::open_sqlite_store_at(&store_path, true).await.unwrap();
        let lead_node = store.node_get("agent:lead").unwrap().expect("agent:lead node");
        assert_eq!(
            lead_node.body.pointer("/meta/pid").and_then(Value::as_u64),
            Some(u64::from(lead_pid2))
        );
        let note = store.node_get("note:keep-across-restart").unwrap().expect("preserved note");
        assert_eq!(note.body["text"], "preserve me across imp up restart");
    }
    let pids2 = collect_all_status_pids(&st2);

    // 4. Editing `config.toml` (new port + new model) and re-running `imp up --detach --json`
    //    emits pure JSON, releases the old port, and serves the updated config.
    let cfg_v2 = format!("[ui]\nbind = \"127.0.0.1\"\nport = {port2}\n\n[models]\ndefault = \"echo:v2\"\n");
    fs::write(&cfg_path, &cfg_v2).unwrap();
    let up3 = mk().args(["up", "--detach", "--json"]).output().unwrap();
    assert!(up3.status.success(), "up3 failed: {}", String::from_utf8_lossy(&up3.stderr));
    let ready3: Value = serde_json::from_slice(&up3.stdout).expect("up3 stdout must stay pure JSON");
    let ui_url3 = ready3["ui_url"].as_str().unwrap().to_string();
    assert_eq!(ui_url3, format!("http://127.0.0.1:{port2}"));
    let st3 = wait_for_lead_state(&sock, LeadAgentState::Ready, Duration::from_secs(25)).await;
    let sup_pid3 = st3.supervisor_pid.expect("sup_pid3");
    let lead_pid3 = st3.lead.as_ref().and_then(|l| l.pid).expect("lead_pid3");
    assert_ne!(sup_pid3, sup_pid2);
    assert_ne!(lead_pid3, lead_pid2);
    assert_eq!(st3.lead.as_ref().and_then(|l| l.model.as_deref()), Some("echo:v2"));
    assert_all_pids_dead(&pids2, "after config-change imp up --detach");
    assert!(
        std::net::TcpListener::bind(("127.0.0.1", port1)).is_ok(),
        "old port {port1} was not released"
    );
    assert_eq!(client.get(format!("{ui_url3}/healthz")).send().await.unwrap().status(), StatusCode::OK);
    let pids3 = collect_all_status_pids(&st3);

    // 5. Removing `[models]` and restarting into foreground `imp up` replaces the detached
    //    supervisor, marks `agent:lead` offline in store.db, and keeps user data intact.
    fs::write(&cfg_path, format!("[ui]\nbind = \"127.0.0.1\"\nport = {port2}\n")).unwrap();
    let (fg_child, ready4) = spawn_imp_up_ready(
        &imp_bin,
        &home,
        &cfg_home,
        &state_home,
        &data_dir,
        port2,
        &tmp.path().join("fg_restart.stderr.log"),
    );
    let sup_pid4 = ready4["supervisor_pid"].as_u64().unwrap() as u32;
    assert_ne!(sup_pid4, sup_pid3);
    assert_eq!(ready4["lead"]["state"], "waiting_for_provider");
    assert_all_pids_dead(&pids3, "after foreground imp up restart");
    assert_eq!(client.get(format!("{ui_url3}/healthz")).send().await.unwrap().status(), StatusCode::OK);
    assert_lead_actor_offline_in_db(&store_path).await;
    {
        let store = impromptu::supervise::open_sqlite_store_at(&store_path, true).await.unwrap();
        let note = store.node_get("note:keep-across-restart").unwrap().expect("preserved note");
        assert_eq!(note.body["text"], "preserve me across imp up restart");
    }

    shutdown_imp_up(fg_child, &sock).await;
    assert!(!common::is_pid_alive(sup_pid4 as i32));
}

#[tokio::test]
async fn imp_up_recovers_from_stale_socket_and_rejects_foreign_port_and_non_socket() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_home = tmp.path().join("xdg_data");
    let run_dir = state_home.join("impromptu/run");
    for d in [&home, &cfg_home, &state_home, &data_home, &run_dir] {
        fs::create_dir_all(d).unwrap();
    }
    fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let sock = run_dir.join("supervise.sock");

    let imp_bin = common::find_imp_binary();
    let _guard = IsolatedDownGuard {
        imp_bin: imp_bin.clone(),
        home: home.clone(),
        cfg_home: cfg_home.clone(),
        state_home: state_home.clone(),
        data_home: data_home.clone(),
    };
    let mk = || {
        let mut cmd = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home);
        cmd.env_remove("IMP_SUPERVISE_DETACHED").stdin(Stdio::null());
        cmd
    };

    let help = mk().args(["--help"]).output().unwrap();
    assert!(help.status.success());
    assert!(
        String::from_utf8_lossy(&help.stdout).contains("(re)start Impromptu"),
        "expected (re)start in imp --help:\n{}",
        String::from_utf8_lossy(&help.stdout)
    );

    // 1. Unrelated process holding the requested UI port fails clearly without touching it.
    let foreign = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let foreign_port = foreign.local_addr().unwrap().port();
    let busy = mk()
        .args(["up", "--detach", "--port", &foreign_port.to_string()])
        .output()
        .unwrap();
    assert!(!busy.status.success());
    let busy_err = String::from_utf8_lossy(&busy.stderr);
    assert!(
        busy_err.contains(&format!("0.0.0.0:{foreign_port} is already in use")),
        "unexpected stderr: {busy_err}"
    );
    assert!(std::net::TcpStream::connect(("127.0.0.1", foreign_port)).is_ok());
    drop(foreign);

    // 2. Non-socket regular file at `supervise.sock` is refused and never unlinked.
    fs::write(&sock, b"not-a-socket").unwrap();
    let non_sock = mk().args(["up", "--detach", "--port", "0"]).output().unwrap();
    assert!(!non_sock.status.success());
    assert!(
        String::from_utf8_lossy(&non_sock.stderr).contains("refusing to unlink non-socket"),
        "stderr: {}",
        String::from_utf8_lossy(&non_sock.stderr)
    );
    assert_eq!(fs::read(&sock).unwrap(), b"not-a-socket");
    fs::remove_file(&sock).unwrap();

    // 3. Live unresponsive Unix socket is refused and never unlinked.
    let live_unresponsive = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let hung = mk().args(["up", "--detach", "--port", "0"]).output().unwrap();
    assert!(!hung.status.success());
    assert!(
        String::from_utf8_lossy(&hung.stderr).contains("another supervisor is already listening"),
        "stderr: {}",
        String::from_utf8_lossy(&hung.stderr)
    );
    assert!(std::os::unix::net::UnixStream::connect(&sock).is_ok());

    // 4. Dropping the listener leaves a stale `supervise.sock`: `--dry-run` keeps it,
    //    then `imp up --detach` cleans it up and starts normally without error.
    drop(live_unresponsive);
    assert!(fs::symlink_metadata(&sock).is_ok(), "stale socket must remain on disk");
    let dry = mk().args(["up", "--dry-run", "--port", "0", "--json"]).output().unwrap();
    assert!(dry.status.success(), "{}", String::from_utf8_lossy(&dry.stderr));
    let dry_v: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_v["already_running"], false);
    assert_eq!(dry_v["would_restart"], false);
    assert!(fs::symlink_metadata(&sock).is_ok(), "--dry-run must not unlink stale socket");

    let up = mk().args(["up", "--detach", "--port", "0", "--json"]).output().unwrap();
    assert!(up.status.success(), "stale socket recovery failed: {}", String::from_utf8_lossy(&up.stderr));
    let ready: Value = serde_json::from_slice(&up.stdout).unwrap();
    let ui_url = ready["ui_url"].as_str().unwrap();
    let sup_pid = ready["supervisor_pid"].as_u64().unwrap() as i32;
    assert_eq!(
        http_client().get(format!("{ui_url}/healthz")).send().await.unwrap().status(),
        StatusCode::OK
    );

    let down = mk().args(["down", "--json"]).output().unwrap();
    assert!(down.status.success(), "{}", String::from_utf8_lossy(&down.stderr));
    assert!(!common::is_pid_alive(sup_pid));
}

#[tokio::test]
async fn imp_up_default_lan_bind_and_pairing_never_leaks_store_port() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let data_home = tmp.path().join("data");
    let stub_bin = tmp.path().join("bin");
    fs::create_dir_all(&stub_bin).unwrap();
    for (name, script) in [
        (
            "ip",
            "#!/bin/sh\nprintf '2: wlan0 inet 192.168.1.42/24 scope global wlan0\\n'\n",
        ),
        (
            "ifconfig",
            "#!/bin/sh\nprintf 'en0: flags=8863<UP>\\n\\tinet 192.168.1.42 netmask 0xffffff00\\n'\n",
        ),
    ] {
        let p = stub_bin.join(name);
        fs::write(&p, script).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let imp_bin = common::find_imp_binary();
    let _guard = IsolatedDownGuard {
        imp_bin: imp_bin.clone(),
        home: home.clone(),
        cfg_home: cfg_home.clone(),
        state_home: state_home.clone(),
        data_home: data_home.clone(),
    };
    let mk = || {
        let mut cmd = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home);
        cmd.env_remove("IMP_SUPERVISE_DETACHED")
            .env("PATH", &stub_bin)
            .stdin(Stdio::null());
        cmd
    };
    let client = http_client();

    // 1. Fresh zero-config `imp up` defaults to device-auth-gated `0.0.0.0`,
    //    never leaks the ephemeral `imp state` port, and mints LAN pairing URLs
    //    in both `POST /stores/primary/api/auth/pair/start` and `imp pair`.
    let up = mk().args(["up", "--detach", "--port", "0", "--json"]).output().unwrap();
    assert!(up.status.success(), "up failed: {}", String::from_utf8_lossy(&up.stderr));
    let ready: Value = serde_json::from_slice(&up.stdout).unwrap();
    assert_eq!(ready["ui_bind"].as_str(), Some("0.0.0.0"), "ready={ready}");
    let ui_url = ready["ui_url"].as_str().unwrap().to_string();
    let store_url = ready["store_url"].as_str().unwrap().to_string();
    let ui_port = reqwest::Url::parse(&ui_url).unwrap().port().unwrap();
    let store_port = reqwest::Url::parse(&store_url).unwrap().port().unwrap();
    assert_ne!(ui_port, store_port);
    let assert_no_store_port = |body: &str, port: u16, label: &str| {
        assert!(
            !body.contains(&format!(":{port}"))
                && !body.contains(&format!("%3A{port}"))
                && !body.contains(&format!("--port {port}")),
            "{label} leaked store port {port}: {body}"
        );
    };
    let lan_host = format!("192.168.1.42:{ui_port}");
    let lan_url = format!("http://{lan_host}");
    let lan_url_enc = format!("http%3A%2F%2F192.168.1.42%3A{ui_port}");

    // Unauthenticated request targeting the LAN Host NEVER receives auto_bearer (401).
    let unauth_lan = client
        .get(format!("{ui_url}/stores/primary/api/auth/devices"))
        .header("Host", &lan_host)
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_lan.status(), StatusCode::UNAUTHORIZED);

    // Local desktop browser clicking "Pair a device" via /stores/primary/api/auth/pair/start
    // gets a phone-scannable LAN QR targeting `ui_port`, NEVER `store_port`.
    let pair_resp = client
        .post(format!("{ui_url}/stores/primary/api/auth/pair/start"))
        .header("Origin", &ui_url)
        .json(&serde_json::json!({ "scope": "owner", "label": "Phone" }))
        .send()
        .await
        .unwrap();
    assert_eq!(pair_resp.status(), StatusCode::OK);
    let pair_body = pair_resp.text().await.unwrap();
    assert_no_store_port(&pair_body, store_port, "pair/start");
    let pair_v: Value = serde_json::from_str(&pair_body).unwrap();
    let qr_uri = pair_v["qr_uri"].as_str().expect("qr_uri");
    assert!(qr_uri.contains(&format!("url={lan_url_enc}")), "got qr_uri={qr_uri}");
    assert!(pair_v["web_pair_url"].is_null(), "got {pair_v}");

    // Redeeming the minted code over the LAN Host sets a cookie WITHOUT `; Secure`
    // (so WKWebView / mobile Safari accepts it over cleartext LAN HTTP) and authenticates.
    let qr_code = pair_v["qr_code"].as_str().expect("qr_code");
    let redeem = client
        .post(format!("{ui_url}/stores/primary/api/auth/pair/web"))
        .header("Host", &lan_host)
        .header("Origin", &lan_url)
        .json(&serde_json::json!({
            "code": qr_code,
            "device_label": "Test iPhone",
            "platform": "ios",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(redeem.status(), StatusCode::OK);
    let set_cookies: Vec<String> = redeem
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    assert!(!set_cookies.is_empty(), "expected Set-Cookie");
    for sc in &set_cookies {
        assert!(!sc.to_ascii_lowercase().contains("; secure"), "unexpected Secure on LAN: {sc}");
    }
    let cookie_hdr = set_cookies
        .iter()
        .map(|sc| sc.split(';').next().unwrap())
        .collect::<Vec<_>>()
        .join("; ");
    let authed_lan = client
        .get(format!("{ui_url}/stores/primary/api/auth/devices"))
        .header("Host", &lan_host)
        .header("Cookie", &cookie_hdr)
        .send()
        .await
        .unwrap();
    assert_eq!(authed_lan.status(), StatusCode::OK);

    // `/api/auth/remote-access` and `/config.json` never leak `store_port`.
    let ra_resp = client
        .get(format!("{ui_url}/stores/primary/api/auth/remote-access"))
        .send()
        .await
        .unwrap();
    assert_eq!(ra_resp.status(), StatusCode::OK);
    let ra_body = ra_resp.text().await.unwrap();
    assert_no_store_port(&ra_body, store_port, "remote-access");
    let cfg_json = client.get(format!("{ui_url}/config.json")).send().await.unwrap().text().await.unwrap();
    assert_no_store_port(&cfg_json, store_port, "config.json");

    // `imp pair --json` reads the live supervisor endpoint and mints the same LAN `ui_port` URL.
    let cli_pair = mk().args(["pair", "--json"]).output().unwrap();
    assert!(cli_pair.status.success(), "pair failed: {}", String::from_utf8_lossy(&cli_pair.stderr));
    let cli_pair_s = String::from_utf8_lossy(&cli_pair.stdout);
    assert_no_store_port(&cli_pair_s, store_port, "imp pair");
    assert!(cli_pair_s.contains(&lan_url_enc), "expected {lan_url_enc} in {cli_pair_s}");

    assert!(mk().args(["down", "--json"]).output().unwrap().status.success());

    // 2. `--localhost-only` binds `127.0.0.1` and still rewrites pair/start to `ui_port` (not `store_port`).
    let up_lo = mk()
        .args(["up", "--detach", "--port", "0", "--localhost-only", "--json"])
        .output()
        .unwrap();
    assert!(up_lo.status.success(), "up_lo failed: {}", String::from_utf8_lossy(&up_lo.stderr));
    let ready_lo: Value = serde_json::from_slice(&up_lo.stdout).unwrap();
    assert_eq!(ready_lo["ui_bind"].as_str(), Some("127.0.0.1"), "ready_lo={ready_lo}");
    let lo_ui_url = ready_lo["ui_url"].as_str().unwrap().to_string();
    let lo_store_port = reqwest::Url::parse(ready_lo["store_url"].as_str().unwrap())
        .unwrap()
        .port()
        .unwrap();
    let lo_pair_body = client
        .post(format!("{lo_ui_url}/stores/primary/api/auth/pair/start"))
        .header("Origin", &lo_ui_url)
        .json(&serde_json::json!({ "scope": "owner" }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_no_store_port(&lo_pair_body, lo_store_port, "localhost-only pair/start");
    assert!(lo_pair_body.contains(&format!("{lo_ui_url}/pair#code=")), "got {lo_pair_body}");
    assert!(mk().args(["down", "--json"]).output().unwrap().status.success());

    // 3. `device_auth = false` defaults to loopback `127.0.0.1`, and explicit `bind = "0.0.0.0"`
    //    with `device_auth = false` fails closed.
    let cfg_path = cfg_home.join("impromptu/config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(&cfg_path, "[ui]\ndevice_auth = false\n").unwrap();
    let up_off = mk().args(["up", "--detach", "--port", "0", "--json"]).output().unwrap();
    assert!(up_off.status.success(), "up_off failed: {}", String::from_utf8_lossy(&up_off.stderr));
    let ready_off: Value = serde_json::from_slice(&up_off.stdout).unwrap();
    assert_eq!(ready_off["ui_bind"].as_str(), Some("127.0.0.1"), "ready_off={ready_off}");
    assert!(mk().args(["down", "--json"]).output().unwrap().status.success());

    fs::write(&cfg_path, "[ui]\nbind = \"0.0.0.0\"\ndevice_auth = false\n").unwrap();
    let up_bad = mk().args(["up", "--detach", "--port", "0", "--json"]).output().unwrap();
    assert!(!up_bad.status.success(), "0.0.0.0 with device_auth=false must fail closed");
    let bad_err = String::from_utf8_lossy(&up_bad.stderr);
    assert!(bad_err.contains("device_auth"), "expected device_auth error, got: {bad_err}");
}

#[tokio::test]
async fn imp_up_main_chat_read_markers_reply_and_failure_surfacing_e2e() {
    use impromptu::supervise::LeadAgentState;
    use impromptu_store::{CommitOp, SqlVal};
    use std::collections::BTreeMap;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_home = tmp.path().join("xdg_data");
    let data_dir = state_home.join("impromptu");
    let stub_logs = tmp.path().join("claude_logs");
    for d in [&home, &cfg_home, &state_home, &data_home] {
        fs::create_dir_all(d).unwrap();
    }
    let stub_bin = write_stub_claude_cli(tmp.path(), &stub_logs);
    let cfg_path = cfg_home.join("impromptu/config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(
        &cfg_path,
        format!("[plugins.claude]\nenabled = true\nbinary_path = \"{}\"\n", stub_bin.display()),
    )
    .unwrap();

    let imp_bin = common::find_imp_binary();
    let client = http_client();
    let up = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home)
        .args(["up", "--detach", "--data-dir", data_dir.to_str().unwrap(), "--port", "0", "--json"])
        .output()
        .unwrap();
    assert!(up.status.success(), "imp up failed: {}", String::from_utf8_lossy(&up.stderr));
    let ready: Value = serde_json::from_slice(&up.stdout).unwrap();
    let ui_url = ready["ui_url"].as_str().unwrap().to_string();
    let sock = PathBuf::from(ready["supervise_sock"].as_str().unwrap());
    let store_path = PathBuf::from(ready["store_path"].as_str().unwrap());
    assert_eq!(ready["lead"]["state"], "ready", "ready={ready}");

    let commit_url = format!("{ui_url}/stores/primary/api/v1/commit");

    // 1. Exact UI `ui_read_markers` TablePut succeeds on a fresh AgentRuntime-only `imp up`
    //    (zero `unknown column 'updated_at_ms'`, zero unregistered-table error) and clamps monotonically.
    let principal = "human:owner";
    let scope_key = "thread:msg-01a2c810-b312-7eff-93e4-997f2706ff77";
    let pk = format!("rm:{}:{principal}:{scope_key}", principal.len());
    for (idx, seq) in [12_i64, 4_i64].into_iter().enumerate() {
        let op = CommitOp::TablePut {
            table: "ui_read_markers".into(),
            pk: SqlVal::Text(pk.clone()),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Text(pk.clone())),
                ("principal".into(), SqlVal::Text(principal.into())),
                ("scope_key".into(), SqlVal::Text(scope_key.into())),
                ("last_read_seq".into(), SqlVal::Int(seq)),
            ]),
            actor: principal.into(),
            silent: true,
        };
        let resp = client
            .post(&commit_url)
            .header("origin", &ui_url)
            .header("sec-fetch-site", "same-origin")
            .json(&serde_json::json!({
                "client_op_id": format!("ui-rm-e2e-{idx}"),
                "preconditions": [],
                "ops": [op],
            }))
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body = resp.text().await.unwrap();
        assert_eq!(status, StatusCode::OK, "ui_read_markers seq={seq} failed: {body}");
    }
    {
        use impromptu_store::{StoreRead, StoreReadResult};
        let ro = impromptu::supervise::open_sqlite_store_at(&store_path, true).await.unwrap();
        let pk_q = pk.clone();
        let res = tokio::task::spawn_blocking(move || {
            ro.read(StoreRead::TableGet { table: "ui_read_markers".into(), pk: SqlVal::Text(pk_q) })
                .unwrap()
        })
        .await
        .unwrap();
        match res {
            StoreReadResult::TableRow(Some(row)) => {
                assert_eq!(row.columns.get("last_read_seq"), Some(&SqlVal::Int(12)), "row={row:?}");
            }
            other => panic!("expected ui_read_markers row, got {other:?}"),
        }
    }

    // 2. Post an unmentioned human message in `#main` matching the exact UI `swarm_direct.ts`
    //    payload (no `@lead` mention, no `channel:main` tag) and verify `@lead` replies in-thread.
    let post_main = |id: &str, text: &str| {
        let op_id = format!("ui-post-{id}");
        let op = CommitOp::PutNode {
            id: Some(id.into()),
            tags: vec!["message".into()],
            owner: principal.into(),
            body: serde_json::json!({
                "text": text,
                "body": text,
                "author": principal,
                "channel": "main",
                "created_at": 1_798_652_700_000_i64,
            }),
        };
        let client = client.clone();
        let commit_url = commit_url.clone();
        let ui_url = ui_url.clone();
        async move {
            let resp = client
                .post(&commit_url)
                .header("origin", &ui_url)
                .header("sec-fetch-site", "same-origin")
                .json(&serde_json::json!({
                    "client_op_id": op_id,
                    "preconditions": [],
                    "ops": [op],
                }))
                .send()
                .await
                .unwrap();
            let status = resp.status();
            let body = resp.text().await.unwrap();
            assert_eq!(status, StatusCode::OK, "post failed: {body}");
        }
    };
    let read_lead = || {
        let store_path = store_path.clone();
        async move {
            let store = impromptu::supervise::open_sqlite_store_at(&store_path, true).await.unwrap();
            tokio::task::spawn_blocking(move || store.node_get("agent:lead").unwrap().unwrap())
                .await
                .unwrap()
        }
    };
    let read_replies = |root_id: String| {
        let store_path = store_path.clone();
        async move {
            let store = impromptu::supervise::open_sqlite_store_at(&store_path, true).await.unwrap();
            tokio::task::spawn_blocking(move || {
                let dst = format!("node:{root_id}");
                store
                    .edge_list_kind(None, Some(&dst), Some("replies_to"))
                    .unwrap()
                    .into_iter()
                    .filter_map(|e| store.node_get(&e.src).unwrap())
                    .filter(|n| !n.deleted)
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap()
        }
    };

    let hello_id = "msg-main-hello-e2e";
    post_main(hello_id, "Hello! Testing, testing").await;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let lead = read_lead().await;
        let consumed = lead.body["meta"]["consumed_wake_seq"].as_u64().unwrap_or(0);
        if consumed > 0
            && lead.body["meta"]["last_turn_status"] == "completed"
            && !read_replies(hello_id.into()).await.is_empty()
        {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for #main reply; lead={lead:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let hello_replies = read_replies(hello_id.into()).await;
    assert_eq!(hello_replies.len(), 1, "expected 1 #main reply, got {hello_replies:?}");
    assert_eq!(hello_replies[0].owner, "agent:lead");
    assert_eq!(hello_replies[0].body["body"], "ack from stub claude lead");

    // 3. Provider failure on an unmentioned `#main` message surfaces `meta.last_turn_error` AND
    //    an inline `replies_to` error reply instead of stalling silently.
    let fail_id = "msg-main-fail-e2e";
    post_main(fail_id, "TRIGGER_PROVIDER_FAIL").await;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let lead = read_lead().await;
        let status = lead.body["meta"]["last_turn_status"].as_str().unwrap_or("");
        let err = lead.body["meta"]["last_turn_error"].as_str().unwrap_or("");
        if status == "failed"
            && err.contains("stub provider auth failed")
            && !read_replies(fail_id.into()).await.is_empty()
        {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for failed turn state; lead={lead:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let fail_replies = read_replies(fail_id.into()).await;
    assert_eq!(fail_replies.len(), 1, "expected 1 inline error reply, got {fail_replies:?}");
    assert_eq!(fail_replies[0].body["error"], true);
    let fail_text = fail_replies[0].body["body"].as_str().unwrap_or("");
    assert!(
        fail_text.contains("could not respond") && fail_text.contains("stub provider auth failed"),
        "unexpected error reply: {fail_text}"
    );

    // 4. Disabling the only provider publishes `supervisor_state = "waiting_for_provider"` +
    //    `offline` on `agent:lead`; re-enabling clears both supervisor fields.
    fs::write(
        &cfg_path,
        format!("[plugins.claude]\nenabled = false\nbinary_path = \"{}\"\n", stub_bin.display()),
    )
    .unwrap();
    wait_for_lead_state(&sock, LeadAgentState::WaitingForProvider, Duration::from_secs(20)).await;
    let waiting_lead = read_lead().await;
    assert_eq!(waiting_lead.body["meta"]["supervisor_state"], "waiting_for_provider");
    assert!(
        waiting_lead.body["meta"]["supervisor_reason"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty()),
        "missing supervisor_reason: {waiting_lead:?}"
    );
    assert!(waiting_lead.has_tag("offline"), "expected offline tag: {waiting_lead:?}");

    fs::write(
        &cfg_path,
        format!("[plugins.claude]\nenabled = true\nbinary_path = \"{}\"\n", stub_bin.display()),
    )
    .unwrap();
    wait_for_lead_state(&sock, LeadAgentState::Ready, Duration::from_secs(20)).await;
    let ready_lead = read_lead().await;
    assert!(ready_lead.body["meta"].get("supervisor_state").is_none(), "lead={ready_lead:?}");
    assert!(ready_lead.body["meta"].get("supervisor_reason").is_none(), "lead={ready_lead:?}");

    let down = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home)
        .args(["down", "--data-dir", data_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(down.status.success(), "{}", String::from_utf8_lossy(&down.stderr));
}

#[tokio::test]
async fn imp_up_ready_banner_auto_qr_when_unpaired_and_compact_after_pairing() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let data_home = tmp.path().join("data");
    let stub_bin = tmp.path().join("bin");
    fs::create_dir_all(&stub_bin).unwrap();
    for (name, script) in [
        (
            "ip",
            "#!/bin/sh\nprintf '2: wlan0 inet 192.168.1.42/24 scope global wlan0\\n'\n",
        ),
        (
            "ifconfig",
            "#!/bin/sh\nprintf 'en0: flags=8863<UP>\\n\\tinet 192.168.1.42 netmask 0xffffff00\\n'\n",
        ),
    ] {
        let p = stub_bin.join(name);
        fs::write(&p, script).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let imp_bin = common::find_imp_binary();
    let _guard = IsolatedDownGuard {
        imp_bin: imp_bin.clone(),
        home: home.clone(),
        cfg_home: cfg_home.clone(),
        state_home: state_home.clone(),
        data_home: data_home.clone(),
    };
    let mk = || {
        let mut cmd = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home);
        cmd.env_remove("IMP_SUPERVISE_DETACHED")
            .env_remove("IMP_AGENT")
            .env("PATH", &stub_bin)
            .env("LC_ALL", "C.UTF-8")
            .env("TERM", "xterm-256color")
            .env("COLUMNS", "200")
            .stdin(Stdio::null());
        cmd
    };
    let has_qr_glyph = |s: &str| s.chars().any(|c| matches!(c, '█' | '▀' | '▄'));
    let qr_line_count = |s: &str| s.lines().filter(|l| has_qr_glyph(l)).count();
    let extract_prefix = |s: &str, prefix: &str| -> String {
        s.lines()
            .find_map(|l| l.strip_prefix(prefix))
            .unwrap_or_else(|| panic!("missing line starting with {prefix:?} in:\n{s}"))
            .trim()
            .to_string()
    };
    let no_redirect = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // 1. Fresh `imp up --detach` (0 paired devices, text mode, LAN) prints the ready
    //    `http://localhost:<port>` URL, LAN pairing link, 8-char short code, and compact QR.
    let up_lan = mk().args(["up", "--detach", "--port", "0"]).output().unwrap();
    assert!(up_lan.status.success(), "up_lan failed: {}", String::from_utf8_lossy(&up_lan.stderr));
    let lan_out = String::from_utf8_lossy(&up_lan.stdout);
    let local_url = extract_prefix(&lan_out, "This computer (no pairing needed): ");
    assert!(local_url.starts_with("http://localhost:"), "got local_url={local_url}");
    let lan_port = reqwest::Url::parse(&local_url).unwrap().port().unwrap();
    let lan_link = extract_prefix(&lan_out, "Phone / other device (scan QR or open link): ");
    let lan_prefix = format!("http://192.168.1.42:{lan_port}/pair#code=");
    let lan_code = lan_link
        .strip_prefix(&lan_prefix)
        .unwrap_or_else(|| panic!("expected {lan_prefix}..., got {lan_link}"));
    assert!(!lan_code.is_empty());
    let short_line = extract_prefix(&lan_out, "Short code: ");
    let short_code = short_line.split_whitespace().next().unwrap();
    assert_eq!(short_code.len(), 9, "expected XXXX-XXXX short code, got {short_code}");
    assert_eq!(short_code.as_bytes()[4], b'-');
    assert!(qr_line_count(&lan_out) >= 10, "expected terminal QR in:\n{lan_out}");
    assert!(!lan_out.contains('\x1b'), "NO_COLOR text mode must be ANSI-free");
    assert!(!lan_out.contains("Run imp pair to add another device"));

    // Verify `/` and `/api/hello` return 200 (no redirect to `/pair`) and owner auth works
    // on both localhost and 127.0.0.1 while LAN stays 401.
    let lan_ui_url = format!("http://127.0.0.1:{lan_port}");
    for host in [format!("localhost:{lan_port}"), format!("127.0.0.1:{lan_port}")] {
        let root = no_redirect.get(format!("{lan_ui_url}/")).header("host", &host).send().await.unwrap();
        assert_eq!(root.status(), StatusCode::OK, "root for {host}");
        let hello = no_redirect
            .get(format!("{lan_ui_url}/api/hello"))
            .header("host", &host)
            .send()
            .await
            .unwrap();
        assert_eq!(hello.status(), StatusCode::OK, "/api/hello for {host}");
    }
    assert_loopback_primary_authed(&no_redirect, &lan_ui_url, lan_port).await;
    assert_eq!(
        no_redirect
            .get(format!("{lan_ui_url}/stores/primary/api/auth/status"))
            .header("host", format!("192.168.1.42:{lan_port}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // 2. `--json` and `--agent` remain 100% pure JSON with zero QR glyphs (still 0 paired).
    for flag in ["--json", "--agent"] {
        let up_j = mk().args(["up", "--detach", "--port", "0", flag]).output().unwrap();
        assert!(up_j.status.success(), "{flag} failed: {}", String::from_utf8_lossy(&up_j.stderr));
        let raw = String::from_utf8_lossy(&up_j.stdout);
        let val: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("{flag} must emit pure JSON ({e}), got:\n{raw}"));
        assert_eq!(val["event"].as_str(), Some("triad_ready"));
        assert!(!has_qr_glyph(&raw), "{flag} leaked QR glyphs: {raw}");
        assert!(!raw.contains("This computer") && !raw.contains("Short code:"));
    }

    // 3. `--localhost-only` with no Tailscale/public_url skips auto-minting a loopback QR.
    let up_lo = mk()
        .args(["up", "--detach", "--port", "0", "--localhost-only"])
        .output()
        .unwrap();
    assert!(up_lo.status.success(), "up_lo failed: {}", String::from_utf8_lossy(&up_lo.stderr));
    let lo_out = String::from_utf8_lossy(&up_lo.stdout);
    assert!(lo_out.contains("This computer (no pairing needed): http://localhost:"));
    assert!(lo_out.contains("Phone / other device: local-only"));
    assert!(!has_qr_glyph(&lo_out), "localhost-only must not print QR:\n{lo_out}");

    // 4. Tailscale-hardened config (0 paired devices) prints Tailscale HTTPS pairing link + QR,
    //    and the printed single-use code redeems directly without running `imp pair`.
    let cfg_path = cfg_home.join("impromptu/config.toml");
    fs::write(
        &cfg_path,
        format!(
            "[ui]\ndevice_auth = true\ntrusted_proxies = [\"127.0.0.1/32\", \"::1/128\"]\npublic_url = \"https://box.tail1234.ts.net\"\nauth_token = \"{}\"\n",
            "d".repeat(64),
        ),
    )
    .unwrap();
    let up_ts = mk().args(["up", "--detach", "--port", "0"]).output().unwrap();
    assert!(up_ts.status.success(), "up_ts failed: {}", String::from_utf8_lossy(&up_ts.stderr));
    let ts_out = String::from_utf8_lossy(&up_ts.stdout);
    let ts_local = extract_prefix(&ts_out, "This computer (no pairing needed): ");
    let ts_port = reqwest::Url::parse(&ts_local).unwrap().port().unwrap();
    let ts_link = extract_prefix(&ts_out, "Phone / other device (scan QR or open link): ");
    let ts_code = ts_link
        .strip_prefix("https://box.tail1234.ts.net/pair#code=")
        .unwrap_or_else(|| panic!("expected Tailscale pair link, got {ts_link}"));
    assert!(qr_line_count(&ts_out) >= 10, "expected Tailscale QR in:\n{ts_out}");
    let redeem = no_redirect
        .post(format!("http://127.0.0.1:{ts_port}/stores/primary/api/auth/pair/web"))
        .header("host", format!("127.0.0.1:{ts_port}"))
        .header("x-forwarded-for", "100.64.0.9")
        .header("x-forwarded-host", "box.tail1234.ts.net")
        .header("x-forwarded-proto", "https")
        .header("origin", "https://box.tail1234.ts.net")
        .json(&serde_json::json!({
            "code": ts_code,
            "device_label": "Owner iPhone",
            "platform": "ios",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(redeem.status(), StatusCode::OK, "auto-printed pairing code must redeem");

    // 5. Once >= 1 device is paired, subsequent `imp up` restarts stay compact (no QR spam).
    let up_paired = mk().args(["up", "--detach", "--port", "0"]).output().unwrap();
    assert!(
        up_paired.status.success(),
        "up_paired failed: {}",
        String::from_utf8_lossy(&up_paired.stderr)
    );
    let paired_out = String::from_utf8_lossy(&up_paired.stdout);
    assert!(paired_out.contains("This computer (no pairing needed): http://localhost:"));
    assert!(paired_out.contains("Phone / other device: https://box.tail1234.ts.net\n"));
    assert!(paired_out.contains("Run imp pair to add another device\n"));
    assert!(!has_qr_glyph(&paired_out), "paired restart must not spam QR:\n{paired_out}");
    assert!(!paired_out.contains("Short code:"), "paired restart must not mint code:\n{paired_out}");

    // 6. Explicit `--pair` still prints a QR (once, non-blocking) even when already paired.
    let up_force = mk().args(["up", "--detach", "--pair", "--port", "0"]).output().unwrap();
    assert!(
        up_force.status.success(),
        "up_force failed: {}",
        String::from_utf8_lossy(&up_force.stderr)
    );
    let force_out = String::from_utf8_lossy(&up_force.stdout);
    assert!(force_out.contains("This computer (no pairing needed): http://localhost:"));
    assert!(qr_line_count(&force_out) >= 10, "expected QR with --pair in:\n{force_out}");
    assert_eq!(force_out.matches("Short code:").count(), 1, "must not double-print QR:\n{force_out}");
    assert!(!force_out.contains("Run imp pair to add another device"));
}

async fn read_repl_until(
    rx: &mut tokio::io::DuplexStream,
    buf: &mut String,
    pred: impl Fn(&str) -> bool,
    timeout: Duration,
    label: &str,
) {
    use tokio::io::AsyncReadExt;
    let mut chunk = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + timeout;
    while !pred(buf) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for {label}; got:\n{buf}");
        let n = tokio::time::timeout(rem, rx.read(&mut chunk))
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {label}; got:\n{buf}"))
            .expect("read repl output");
        assert!(n > 0, "unexpected EOF waiting for {label}; got:\n{buf}");
        buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
    }
}

#[tokio::test]
async fn imp_up_repl_e2e_executes_status_pair_and_down_against_live_triad() {
    use impromptu::cli::OutputFormat;
    use impromptu::supervise::{SuperviseRunner, UpReplIo, UP_REPL_COMMAND_BAR, UP_REPL_PROMPT};

    const CHILD_ENV: &str = "IMP_TEST_UP_REPL_E2E_CHILD";
    const IMP_BIN_ENV: &str = "IMP_TEST_UP_REPL_IMP_BIN";
    const ROOT_ENV: &str = "IMP_TEST_UP_REPL_ROOT";

    // Re-exec this single test in a subprocess with isolated HOME/XDG/PATH so
    // `SuperviseRunner::run_with_repl_io` stays hermetic alongside parallel tests.
    if std::env::var_os(CHILD_ENV).is_none() {
        let tmp = TempDir::new().expect("tempdir");
        let home = tmp.path().join("home");
        let cfg_home = tmp.path().join("cfg");
        let state_home = tmp.path().join("state");
        let data_home = tmp.path().join("data");
        let empty_bin = tmp.path().join("bin");
        for d in [&home, &cfg_home, &state_home, &data_home, &empty_bin] {
            fs::create_dir_all(d).unwrap();
        }
        let raw_imp_bin = common::find_imp_binary();
        let imp_bin = if raw_imp_bin.is_absolute() {
            raw_imp_bin
        } else {
            std::env::current_dir().expect("cwd").join(raw_imp_bin)
        };
        let self_exe = std::env::current_exe().expect("current_exe");
        let mut cmd = isolated_imp_cmd(&self_exe, &home, &cfg_home, &state_home, &data_home);
        cmd.args([
            "--exact",
            "imp_up_repl_e2e_executes_status_pair_and_down_against_live_triad",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ENV, "1")
        .env(IMP_BIN_ENV, &imp_bin)
        .env(ROOT_ENV, tmp.path())
        .env("PATH", &empty_bin)
        .env("IMP_NO_TAILSCALE", "1")
        .env("LC_ALL", "C.UTF-8")
        .env("TERM", "xterm-256color")
        .env("COLUMNS", "200")
        .env_remove("IMP_SUPERVISE_DETACHED")
        .env_remove("IMP_AGENT")
        .stdin(Stdio::null());
        let out = cmd.output().expect("spawn hermetic repl e2e child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "repl e2e child failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
            out.status
        );
        assert!(
            stdout.contains(UP_REPL_COMMAND_BAR),
            "expected interactive command bar in ready output:\n{stdout}"
        );
        return;
    }

    let root = PathBuf::from(std::env::var_os(ROOT_ENV).expect("root env"));
    let imp_bin = PathBuf::from(std::env::var_os(IMP_BIN_ENV).expect("imp bin env"));
    let cfg_dir = root.join("cfg/impromptu");
    let data_dir = root.join("state/impromptu");
    fs::create_dir_all(&cfg_dir).unwrap();
    let cfg_path = cfg_dir.join("config.toml");
    fs::write(
        &cfg_path,
        "[ui]\nbind = \"127.0.0.1\"\ndevice_auth = true\ntrusted_proxies = [\"127.0.0.1/32\", \"::1/128\"]\npublic_url = \"https://box.tail1234.ts.net\"\n",
    )
    .unwrap();

    let runner = SuperviseRunner::from_args(
        &UpArgs {
            port: Some(0),
            data_dir: Some(data_dir),
            no_tailscale: true,
            ..Default::default()
        },
        Some(&cfg_path),
        None,
        OutputFormat::Text,
    )
    .expect("build SuperviseRunner");

    // Seed `slots/current` to the real `imp` binary so the in-process supervisor
    // spawns `imp` rather than the `supervise_test` executable.
    let slot_bin_dir = runner.layout.slots_dir.join("slot-test/bin");
    fs::create_dir_all(&slot_bin_dir).unwrap();
    std::os::unix::fs::symlink(&imp_bin, slot_bin_dir.join("imp")).unwrap();
    std::os::unix::fs::symlink("slot-test", runner.layout.current_slot_link()).unwrap();

    let sock_path = runner.layout.supervise_sock.clone();
    let store_path = runner.layout.store_path.clone();
    let (mut in_tx, in_rx) = tokio::io::duplex(4096);
    let (out_tx, mut out_rx) = tokio::io::duplex(64 * 1024);
    let repl_io = UpReplIo::new(TokioBufReader::new(in_rx), out_tx).with_imp_bin(imp_bin);

    let sup_task = tokio::spawn(async move { runner.run_with_repl_io(repl_io).await });

    let mut out = String::new();
    read_repl_until(
        &mut out_rx,
        &mut out,
        |s| s.ends_with(UP_REPL_PROMPT),
        Duration::from_secs(45),
        "initial imp> prompt",
    )
    .await;

    let live = send_supervise_request(&sock_path, &SuperviseRequest::Status)
        .await
        .expect("live status");
    assert!(live.ok);
    assert_eq!(live.phase.as_deref(), Some("running"));

    out.clear();
    in_tx.write_all(b"status\n").await.unwrap();
    read_repl_until(
        &mut out_rx,
        &mut out,
        |s| s.ends_with(UP_REPL_PROMPT),
        Duration::from_secs(30),
        "status output + prompt",
    )
    .await;
    assert!(out.contains("Triad:"), "expected Triad line in status output:\n{out}");
    assert!(out.contains("running"), "expected running status in:\n{out}");

    out.clear();
    in_tx.write_all(b"pair\n").await.unwrap();
    read_repl_until(
        &mut out_rx,
        &mut out,
        |s| s.ends_with(UP_REPL_PROMPT),
        Duration::from_secs(30),
        "pair output + prompt",
    )
    .await;
    assert!(out.contains("Short code:"), "expected Short code in pair output:\n{out}");
    assert!(
        out.contains("https://box.tail1234.ts.net"),
        "expected configured pairing URL in pair output:\n{out}"
    );
    assert!(
        out.chars().any(|c| matches!(c, '█' | '▀' | '▄')),
        "expected terminal QR glyphs in pair output:\n{out}"
    );

    out.clear();
    in_tx.write_all(b"unknowncmd\n").await.unwrap();
    read_repl_until(
        &mut out_rx,
        &mut out,
        |s| s.ends_with(UP_REPL_PROMPT),
        Duration::from_secs(10),
        "unknown command hint + prompt",
    )
    .await;
    assert!(
        out.contains("Unknown command 'unknowncmd'. Type 'help' for available commands."),
        "got:\n{out}"
    );

    out.clear();
    in_tx.write_all(b"down\n").await.unwrap();
    read_repl_until(
        &mut out_rx,
        &mut out,
        |s| s.contains("Stopping Impromptu (data preserved)..."),
        Duration::from_secs(15),
        "shutdown message",
    )
    .await;

    let res = tokio::time::timeout(Duration::from_secs(20), sup_task)
        .await
        .expect("supervisor shuts down cleanly on down")
        .expect("supervisor task join");
    assert!(res.is_ok(), "supervisor returned error: {res:?}");
    assert!(!sock_path.exists(), "supervise.sock must be removed after shutdown");
    assert!(store_path.is_file(), "store.db must be preserved after shutdown");
}

#[tokio::test]
async fn imp_up_non_tty_pipe_never_starts_repl_or_blocks_on_stdin() {
    use impromptu::supervise::{UP_REPL_COMMAND_BAR, UP_REPL_PROMPT};
    use std::io::Write;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let data_home = tmp.path().join("data");
    let empty_bin = tmp.path().join("bin");
    let data_dir = state_home.join("impromptu");
    for d in [&home, &cfg_home, &state_home, &data_home, &empty_bin] {
        fs::create_dir_all(d).unwrap();
    }

    let imp_bin = common::find_imp_binary();
    let mut cmd = isolated_imp_cmd(&imp_bin, &home, &cfg_home, &state_home, &data_home);
    cmd.args(["up", "--port", "0", "--no-tailscale", "--localhost-only", "--data-dir"])
        .arg(&data_dir)
        .env("PATH", &empty_bin)
        .env("IMP_NO_TAILSCALE", "1")
        .env_remove("IMP_SUPERVISE_DETACHED")
        .env_remove("IMP_AGENT")
        // Clear CI/test markers so this test strictly exercises non-TTY pipe gating.
        .env_remove("CI")
        .env_remove("TEST_TMPDIR")
        .env_remove("CARGO_MANIFEST_DIR")
        .env_remove("NEXTEST")
        .env_remove("IMP_DIE_WITH_PARENT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().expect("spawn foreground imp up");
    let mut stdin = child.stdin.take().expect("stdin pipe");
    let stdout = child.stdout.take().expect("stdout pipe");
    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    let out_thread = std::thread::spawn(move || {
        let mut collected = String::new();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut signaled = false;
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            if !signaled && line.contains("Impromptu triad ready:") {
                signaled = true;
                let _ = ready_tx.send(());
            }
            collected.push_str(&line);
            line.clear();
        }
        collected
    });

    if ready_rx.recv_timeout(Duration::from_secs(45)).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        let seen = out_thread.join().unwrap_or_default();
        panic!("foreground imp up did not become ready on piped stdin; stdout:\n{seen}");
    }

    // Sending `down\n` and closing stdin (EOF) must be completely ignored.
    let _ = stdin.write_all(b"down\n");
    drop(stdin);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(child.try_wait().unwrap().is_none(), "non-TTY imp up must ignore piped down/EOF");

    let sock_path = data_dir.join("run/supervise.sock");
    let status = send_supervise_request(&sock_path, &SuperviseRequest::Status)
        .await
        .expect("status after piped EOF");
    assert!(status.ok);
    assert_eq!(status.phase.as_deref(), Some("running"));

    let sd = send_supervise_request(&sock_path, &SuperviseRequest::Shutdown)
        .await
        .expect("shutdown");
    assert!(sd.ok);
    let deadline = Instant::now() + Duration::from_secs(20);
    let exit = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("non-TTY imp up did not exit after Shutdown");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(exit.success(), "expected clean exit, got {exit}");
    let collected = out_thread.join().expect("join stdout reader");
    assert!(!collected.contains(UP_REPL_PROMPT), "non-TTY printed prompt:\n{collected}");
    assert!(!collected.contains(UP_REPL_COMMAND_BAR), "non-TTY printed command bar:\n{collected}");
}

fn spawn_imp_up_supervised_with_config(
    imp_bin: &Path,
    home: &Path,
    cfg_path: &Path,
    state_home: &Path,
    data_dir: &Path,
    stderr_log: &Path,
) -> (std::process::Child, Value) {
    let stderr_file = fs::File::create(stderr_log).unwrap();
    let mut cmd = Command::new(imp_bin);
    cmd.env("HOME", home)
        .env("XDG_CONFIG_HOME", cfg_path.parent().unwrap())
        .env("XDG_STATE_HOME", state_home)
        .args([
            "--output-format",
            "jsonl",
            "up",
            "--supervised",
            "--config",
            cfg_path.to_str().unwrap(),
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
        "IMP_MULTI_USER",
        "IMP_SUPERVISOR_OWNER_TOKEN",
        "IMP_SUPERVISOR_LOOPBACK_PROXY",
        "IMP_SUPERVISOR_DEVICE_AUTH_DIR",
        "IMP_SUPERVISOR_TS_STORE_SOCK",
        "IMP_SUPERVISOR_TS_BRIDGE_TOKEN",
    ] {
        cmd.env_remove(key);
    }
    let mut child = cmd.spawn().expect("spawn imp up --supervised");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(val) = serde_json::from_str::<Value>(line.trim()) {
                if val["event"].as_str() == Some("triad_ready") {
                    let _ = tx.send(val);
                    break;
                }
            }
        }
    });
    match rx.recv_timeout(Duration::from_secs(45)) {
        Ok(val) => (child, val),
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            let err_txt = fs::read_to_string(stderr_log).unwrap_or_default();
            panic!("imp up --supervised did not emit triad_ready ({e}); stderr:\n{err_txt}");
        }
    }
}

fn find_files_named(root: &Path, name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if entry.file_name() == name {
                found.push(p.clone());
            }
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                stack.push(p);
            }
        }
    }
    found
}

#[tokio::test]
async fn imp_up_supervised_postgres_unreachable_fails_closed_without_sqlite() {
    let tmp = TempDir::new().expect("tempdir");
    let data_dir = tmp.path().join("data");
    let cfg_dir = data_dir.join("config");
    let state_home = data_dir.join("run/state");
    let auth_dir = data_dir.join("auth");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&state_home).unwrap();
    let cfg_path = cfg_dir.join("config.toml");
    fs::write(
        &cfg_path,
        format!(
            "[store]\nbackend = \"postgres\"\n\n\
             [store.postgres]\nschema = \"public\"\nscope = \"default\"\nmax_connections = 8\n\
             statement_cache_capacity = 64\nlisten = true\n\n\
             [store.http]\nbind = \"127.0.0.1:7710\"\ntrusted_proxies = [\"127.0.0.1/32\"]\n\
             allow_remote = false\nallow_funnel = false\nenable_tailscale_probe = false\n\n\
             [ui]\nenabled = true\nbind = \"127.0.0.1\"\nport = 7700\nallow_remote = false\n\
             allow_unauthenticated = false\ndevice_auth = true\nauth_dir = {:?}\n\
             trusted_proxies = [\"127.0.0.1/32\"]\nallow_funnel = false\nhot_reload = false\n",
            auth_dir.display().to_string(),
        ),
    )
    .unwrap();

    // Reserve and immediately release an ephemeral loopback port so Postgres is unreachable.
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = probe.local_addr().unwrap().port();
    drop(probe);

    let secret_pw = "s3cr3t_pg_pw_7711";
    let dsn = format!(
        "postgres://impromptu:{secret_pw}@127.0.0.1:{closed_port}/impromptu?sslmode=disable"
    );
    let imp_bin = common::find_imp_binary();
    let mut cmd = tokio::process::Command::new(&imp_bin);
    cmd.env("HOME", &data_dir)
        .env("XDG_CONFIG_HOME", &cfg_dir)
        .env("XDG_STATE_HOME", &state_home)
        .env("IMP_POSTGRES_URL", &dsn)
        .args([
            "--output-format",
            "jsonl",
            "up",
            "--supervised",
            "--config",
            cfg_path.to_str().unwrap(),
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--port",
            "0",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in [
        "IMP_CONFIG_PATH",
        "IMP_STORE_PATH",
        "IMP_STORE_TARGET",
        "IMP_STORE_SOCKET",
        "IMP_DATABASE_URL",
        "IMP_POSTGRES_URL_FILE",
    ] {
        cmd.env_remove(key);
    }
    let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .expect("imp up --supervised must fail promptly instead of booting SQLite")
        .expect("wait imp up --supervised");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = format!("{stdout}\n{stderr}");
    assert!(!out.status.success(), "expected non-zero exit, got:\n{combined}");
    assert!(
        combined.to_ascii_lowercase().contains("postgres"),
        "expected clear postgres failure diagnostic, got:\n{combined}"
    );
    assert!(!combined.contains(secret_pw), "DSN password leaked in output:\n{combined}");
    assert!(!combined.contains("\"backend\":\"sqlite\""), "fell back to sqlite:\n{combined}");
    assert!(!combined.contains("triad_ready"), "must not emit triad_ready:\n{combined}");
    let state_log = fs::read_to_string(data_dir.join("logs/state.log")).unwrap_or_default();
    assert!(!state_log.contains("\"backend\":\"sqlite\""), "state.log:\n{state_log}");
    let stray = find_files_named(&data_dir, "store.db");
    assert!(stray.is_empty(), "must never create stray store.db, found: {stray:?}");
}

#[tokio::test]
async fn imp_up_supervised_mode_a_tailscale_unix_socket_e2e() {
    use std::os::unix::fs::FileTypeExt;
    use tokio::io::AsyncReadExt;

    let tmp = tempfile::Builder::new().prefix("impts-").tempdir_in("/tmp").unwrap();
    let data_dir = tmp.path().join("d");
    let cfg_dir = data_dir.join("cfg");
    let run_dir = data_dir.join("run");
    let state_home = tmp.path().join("sh");
    let auth_dir = tmp.path().join("auth");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&run_dir).unwrap();
    fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir_all(&state_home).unwrap();

    let whois_sock = tmp.path().join("tailscaled.sock");
    let serve_sock = run_dir.join("tailscale-ui.sock");
    let bridge_sock = run_dir.join("tailscale-store.sock");

    // Pre-create a stale socket at `tailscale-ui.sock` to prove stale-socket cleanup on bind.
    {
        let stale = std::os::unix::net::UnixListener::bind(&serve_sock).unwrap();
        drop(stale);
    }
    assert!(fs::symlink_metadata(&serve_sock).unwrap().file_type().is_socket());

    // Mock `tailscaled` LocalAPI `/localapi/v0/whois` Unix socket.
    let whois_listener = tokio::net::UnixListener::bind(&whois_sock).unwrap();
    let whois_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = whois_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let (status, body) = if req.contains("addr=100.64.0.5") {
                    (
                        "200 OK",
                        serde_json::json!({
                            "Node": { "ID": 101, "StableID": "nAlice", "Name": "laptop.tail1234.ts.net.", "Tags": [] },
                            "UserProfile": { "ID": 42, "LoginName": "alice@example.com", "DisplayName": "Alice" }
                        })
                        .to_string(),
                    )
                } else {
                    ("404 Not Found", "{\"error\":\"unknown\"}".to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let my_uid = impromptu::supervise::current_process_uid().unwrap();
    let cfg_path = cfg_dir.join("config.toml");
    fs::write(
        &cfg_path,
        format!(
            "[store]\nbackend = \"sqlite\"\n\n\
             [store.http]\nbind = \"127.0.0.1:7710\"\ntrusted_proxies = [\"127.0.0.1/32\"]\n\
             allow_remote = false\nallow_funnel = false\nenable_tailscale_probe = true\n\
             public_url = \"https://imp.tail1234.ts.net\"\n\n\
             [store.http.auth.tailscale]\nidentity_auth = true\nserve_socket = {:?}\n\
             tailscaled_socket = {:?}\nexpected_daemon_uid = {my_uid}\n\
             owner_login = \"alice@example.com\"\nauto_claim_owner = true\n\
             allow_users = [\"alice@example.com\"]\n\n\
             [ui]\nenabled = true\nbind = \"127.0.0.1\"\nport = 7700\nallow_remote = false\n\
             allow_unauthenticated = false\ndevice_auth = true\nauth_dir = {:?}\n\
             trusted_proxies = [\"127.0.0.1/32\"]\nallow_funnel = false\nhot_reload = false\n\
             public_url = \"https://imp.tail1234.ts.net\"\n",
            serve_sock.display().to_string(),
            whois_sock.display().to_string(),
            auth_dir.display().to_string(),
        ),
    )
    .unwrap();

    let imp_bin = common::find_imp_binary();
    let (child, ready) = spawn_imp_up_supervised_with_config(
        &imp_bin,
        &data_dir,
        &cfg_path,
        &state_home,
        &data_dir,
        &tmp.path().join("ts.stderr.log"),
    );
    let ui_url = ready["ui_url"].as_str().unwrap().to_string();
    let sup_sock = PathBuf::from(ready["supervise_sock"].as_str().unwrap());

    let meta = fs::symlink_metadata(&serve_sock).expect("tailscale-ui.sock must exist");
    assert!(meta.file_type().is_socket());
    assert_eq!(meta.mode() & 0o777, 0o600, "tailscale-ui.sock must be 0600");
    let bmeta = fs::symlink_metadata(&bridge_sock).expect("tailscale-store.sock must exist");
    assert!(bmeta.file_type().is_socket());
    assert_eq!(bmeta.mode() & 0o777, 0o600, "tailscale-store.sock must be 0600");

    // 1. TCP loopback MUST NEVER trust Tailscale-User-* headers (401, before any owner claim).
    let tcp_spoof = http_client()
        .get(format!("{ui_url}/stores/primary/api/auth/status"))
        .header("x-forwarded-for", "100.64.0.5")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "imp.tail1234.ts.net")
        .header("tailscale-user-login", "alice@example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(tcp_spoof.status(), StatusCode::UNAUTHORIZED);

    // 2. Same-UID process connecting directly to internal tailscale-store.sock without the
    //    ephemeral bridge token MUST be rejected 403.
    let direct_bridge = Client::builder()
        .redirect(Policy::none())
        .unix_socket(bridge_sock.as_path())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let bridge_spoof = direct_bridge
        .get("http://imp.tail1234.ts.net/api/auth/status")
        .header("x-forwarded-for", "100.64.0.5")
        .header("x-forwarded-proto", "https")
        .header("tailscale-user-login", "alice@example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(bridge_spoof.status(), StatusCode::FORBIDDEN);

    // 3. Over tailscale-ui.sock: 200 OK Workbench UI + authenticated Store proxy + __Host- cookies.
    let ts_client = Client::builder()
        .redirect(Policy::none())
        .unix_socket(serve_sock.as_path())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let ui_resp = ts_client
        .get("http://imp.tail1234.ts.net/")
        .header("x-forwarded-for", "100.64.0.5")
        .header("tailscale-user-login", "alice@example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(ui_resp.status(), StatusCode::OK);
    let ui_html = ui_resp.text().await.unwrap();
    assert!(ui_html.contains("imp-static-shell"), "expected Workbench UI shell");

    let auth_resp = ts_client
        .get("http://imp.tail1234.ts.net/stores/primary/api/auth/status")
        .header("x-forwarded-for", "100.64.0.5")
        .header("tailscale-user-login", "alice@example.com")
        .send()
        .await
        .unwrap();
    let auth_status = auth_resp.status();
    let auth_cookies: Vec<String> = auth_resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::to_string)
        .collect();
    let auth_body = auth_resp.text().await.unwrap();
    assert_eq!(auth_status, StatusCode::OK, "auth/status failed: {auth_body}");
    assert!(
        auth_cookies.iter().any(|c| c.starts_with("__Host-imp_ui_session=")),
        "expected __Host-imp_ui_session cookie, got {auth_cookies:?}"
    );
    assert!(
        auth_cookies.iter().any(|c| c.starts_with("__Host-imp_ui_device=")),
        "expected __Host-imp_ui_device cookie, got {auth_cookies:?}"
    );

    let read_resp = ts_client
        .post("http://imp.tail1234.ts.net/stores/primary/api/v1/read")
        .header("x-forwarded-for", "100.64.0.5")
        .header("tailscale-user-login", "alice@example.com")
        .header("origin", "https://imp.tail1234.ts.net")
        .json(&serde_json::json!({ "op": "read", "read": "SyncMeta" }))
        .send()
        .await
        .unwrap();
    assert_eq!(read_resp.status(), StatusCode::OK, "store read over unix sock failed");

    // 4. Funnel requests are rejected 403 on tailscale-ui.sock.
    let funnel = ts_client
        .get("http://imp.tail1234.ts.net/stores/primary/api/auth/status")
        .header("x-forwarded-for", "100.64.0.5")
        .header("tailscale-user-login", "alice@example.com")
        .header("tailscale-funnel-request", "?1")
        .send()
        .await
        .unwrap();
    assert_eq!(funnel.status(), StatusCode::FORBIDDEN);

    shutdown_imp_up(child, &sup_sock).await;
    whois_task.abort();

    // 5. Wrong expected_daemon_uid rejects non-daemon Unix peers (and non-socket path fails closed).
    let wrong_uid = my_uid.wrapping_add(1);
    let data_dir2 = tmp.path().join("d2");
    let state_home2 = tmp.path().join("sh2");
    let auth_dir2 = tmp.path().join("auth2");
    fs::create_dir_all(&state_home2).unwrap();
    let wrong_cfg = fs::read_to_string(&cfg_path)
        .unwrap()
        .replace(
            &format!("expected_daemon_uid = {my_uid}"),
            &format!("expected_daemon_uid = {wrong_uid}"),
        )
        .replace(
            &format!("{:?}", auth_dir.display().to_string()),
            &format!("{:?}", auth_dir2.display().to_string()),
        );
    fs::write(&cfg_path, wrong_cfg).unwrap();
    let (child2, ready2) = spawn_imp_up_supervised_with_config(
        &imp_bin,
        &data_dir2,
        &cfg_path,
        &state_home2,
        &data_dir2,
        &tmp.path().join("ts_wrong.stderr.log"),
    );
    let sup_sock2 = PathBuf::from(ready2["supervise_sock"].as_str().unwrap());
    let mut s = UnixStream::connect(&serve_sock).await.unwrap();
    let _ = s.write_all(b"GET / HTTP/1.1\r\nHost: imp.tail1234.ts.net\r\nConnection: close\r\n\r\n").await;
    let mut buf = [0u8; 64];
    let read_res = tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf)).await.unwrap();
    assert!(matches!(read_res, Ok(0) | Err(_)), "wrong UID peer must be dropped: {read_res:?}");
    shutdown_imp_up(child2, &sup_sock2).await;

    let regular_file = tmp.path().join("not-a-socket");
    fs::write(&regular_file, b"keep").unwrap();
    assert!(
        impromptu::store_server::TailscaleServeUnixListener::bind(&regular_file, my_uid).is_err(),
        "must refuse to unlink non-socket file at serve_socket"
    );
    assert_eq!(fs::read(&regular_file).unwrap(), b"keep");
}

fn extract_cloud_pair_token(raw: &str) -> String {
    let trimmed = raw.trim();
    let candidate = trimmed
        .split_once("pair=")
        .map(|(_, rest)| rest.split_whitespace().next().unwrap_or(""))
        .unwrap_or(trimmed);
    assert_eq!(candidate.len(), 43, "unexpected cloud bootstrap token output: {raw:?}");
    assert!(
        candidate.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "invalid base64url token: {candidate:?}"
    );
    candidate.to_string()
}

#[tokio::test]
async fn imp_up_supervised_mode_b_caddy_pairing_e2e() {
    let tmp = TempDir::new().expect("tempdir");
    let data_dir = tmp.path().join("data");
    let cfg_dir = data_dir.join("config");
    let state_home = tmp.path().join("state_home");
    let auth_dir = tmp.path().join("auth");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&state_home).unwrap();
    let host = "203-0-113-9.sslip.io";
    let cfg_path = cfg_dir.join("config.toml");
    let write_mode_b_cfg = |ui_trusted: &str| {
        fs::write(
            &cfg_path,
            format!(
                "[store]\nbackend = \"sqlite\"\n\n\
                 [store.http]\nbind = \"127.0.0.1:7710\"\ntrusted_proxies = [\"127.0.0.1/32\"]\n\
                 allow_remote = false\nallow_funnel = false\nenable_tailscale_probe = false\n\
                 public_url = \"https://{host}\"\n\n\
                 [ui]\nenabled = true\nbind = \"127.0.0.1\"\nport = 7700\nallow_remote = false\n\
                 allow_unauthenticated = false\ndevice_auth = true\nauth_dir = {:?}\n\
                 trusted_proxies = {ui_trusted}\nallow_funnel = false\nhot_reload = false\n\
                 public_url = \"https://{host}\"\n",
                auth_dir.display().to_string(),
            ),
        )
        .unwrap();
    };
    write_mode_b_cfg("[\"127.0.0.1/32\"]");

    let imp_bin = common::find_imp_binary();
    let (child, ready) = spawn_imp_up_supervised_with_config(
        &imp_bin,
        &data_dir,
        &cfg_path,
        &state_home,
        &data_dir,
        &tmp.path().join("modeb.stderr.log"),
    );
    let ui_url = ready["ui_url"].as_str().unwrap().to_string();
    let sup_sock = PathBuf::from(ready["supervise_sock"].as_str().unwrap());

    let pair_out = Command::new(&imp_bin)
        .env("HOME", &data_dir)
        .env("XDG_CONFIG_HOME", &cfg_dir)
        .env("XDG_STATE_HOME", &state_home)
        .args(["pair", "--cloud-bootstrap", "--ttl", "900", "--config", cfg_path.to_str().unwrap()])
        .output()
        .expect("run imp pair --cloud-bootstrap");
    assert!(
        pair_out.status.success(),
        "imp pair failed: {}",
        String::from_utf8_lossy(&pair_out.stderr)
    );
    let tok = extract_cloud_pair_token(&String::from_utf8_lossy(&pair_out.stdout));
    let client = http_client();

    // 1. Unauthenticated Caddy-forwarded request gets 401.
    let unauth = client
        .get(format!("{ui_url}/stores/primary/api/auth/status"))
        .header("host", host)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", host)
        .header("x-forwarded-for", "198.51.100.42")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // 2. GET & HEAD /?pair=<tok> serve non-burning, non-reflecting landing page targeting /api/auth/pair/web.
    let landing = client
        .get(format!("{ui_url}/?pair={tok}"))
        .header("host", host)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", host)
        .header("x-forwarded-for", "198.51.100.42")
        .send()
        .await
        .unwrap();
    assert_eq!(landing.status(), StatusCode::OK);
    assert!(
        landing.headers()[reqwest::header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .contains("no-store")
    );
    assert_eq!(landing.headers()[reqwest::header::REFERRER_POLICY], "no-referrer");
    let landing_html = landing.text().await.unwrap();
    assert!(landing_html.contains("/api/auth/pair/web"), "{landing_html}");
    assert!(landing_html.contains("history.replaceState"), "{landing_html}");
    assert!(!landing_html.contains(&tok), "landing page must never reflect raw token");
    let head_resp = client
        .head(format!("{ui_url}/?pair={tok}"))
        .header("host", host)
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .unwrap();
    assert_eq!(head_resp.status(), StatusCode::OK);

    // 3. Plain-HTTP POST /api/auth/pair/web (no X-Forwarded-Proto) fails closed with 400 E_TLS_REQUIRED.
    let body_json = serde_json::json!({
        "code": tok,
        "mode": "cloud_bootstrap",
        "device_label": "Cloud Browser",
        "platform": "web"
    });
    let no_tls = client
        .post(format!("{ui_url}/api/auth/pair/web"))
        .header("origin", &ui_url)
        .json(&body_json)
        .send()
        .await
        .unwrap();
    assert_eq!(no_tls.status(), StatusCode::BAD_REQUEST);
    let no_tls_body = no_tls.text().await.unwrap();
    assert!(no_tls_body.contains("E_TLS_REQUIRED"), "{no_tls_body}");

    // 4. Caddy-forwarded HTTPS POST /api/auth/pair/web returns 200 OK + __Host-imp_ui_* cookies.
    let redeem = client
        .post(format!("{ui_url}/api/auth/pair/web"))
        .header("host", host)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", host)
        .header("x-forwarded-for", "198.51.100.42")
        .header("origin", format!("https://{host}"))
        .json(&body_json)
        .send()
        .await
        .unwrap();
    let redeem_status = redeem.status();
    let set_cookies: Vec<String> = redeem
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::to_string)
        .collect();
    let redeem_body = redeem.text().await.unwrap();
    assert_eq!(redeem_status, StatusCode::OK, "pair/web failed: {redeem_body}");
    for prefix in ["__Host-imp_ui_device=", "__Host-imp_ui_session="] {
        let sc = set_cookies
            .iter()
            .find(|c| c.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing {prefix} in {set_cookies:?}"));
        let lc = sc.to_ascii_lowercase();
        assert!(lc.contains("; httponly"), "{sc}");
        assert!(lc.contains("; secure"), "{sc}");
        assert!(lc.contains("; samesite=strict"), "{sc}");
        assert!(sc.split(';').any(|a| a.trim() == "Path=/"), "{sc}");
        assert!(!lc.contains("domain="), "{sc}");
    }
    let sess_cookie = set_cookies
        .iter()
        .find(|c| c.starts_with("__Host-imp_ui_session="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    // 5. Replay is rejected 401 E_PAIR_CODE_USED.
    let replay = client
        .post(format!("{ui_url}/api/auth/pair/web"))
        .header("host", host)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", host)
        .header("x-forwarded-for", "198.51.100.42")
        .header("origin", format!("https://{host}"))
        .json(&body_json)
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
    assert!(replay.text().await.unwrap().contains("E_PAIR_CODE_USED"));

    // 6. Authenticated GET /, GET auth/status, and POST /api/v1/read succeed.
    let home_resp = client
        .get(format!("{ui_url}/"))
        .header("host", host)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", host)
        .header("cookie", &sess_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(home_resp.status(), StatusCode::OK);
    assert!(home_resp.text().await.unwrap().contains("imp-static-shell"));

    let st_resp = client
        .get(format!("{ui_url}/stores/primary/api/auth/status"))
        .header("host", host)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", host)
        .header("x-forwarded-for", "198.51.100.42")
        .header("cookie", &sess_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(st_resp.status(), StatusCode::OK);

    let read_resp = client
        .post(format!("{ui_url}/stores/primary/api/v1/read"))
        .header("host", host)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", host)
        .header("x-forwarded-for", "198.51.100.42")
        .header("origin", format!("https://{host}"))
        .header("cookie", &sess_cookie)
        .json(&serde_json::json!({ "op": "read", "read": "SyncMeta" }))
        .send()
        .await
        .unwrap();
    assert_eq!(read_resp.status(), StatusCode::OK, "authenticated store read failed");
    shutdown_imp_up(child, &sup_sock).await;

    // 7. Without `[ui].trusted_proxies`, spoofed X-Forwarded-Proto: https fails closed (400 E_TLS_REQUIRED).
    let data_dir2 = tmp.path().join("d2");
    let state_home2 = tmp.path().join("state_home2");
    fs::create_dir_all(&state_home2).unwrap();
    write_mode_b_cfg("[]");
    let (child2, ready2) = spawn_imp_up_supervised_with_config(
        &imp_bin,
        &data_dir2,
        &cfg_path,
        &state_home2,
        &data_dir2,
        &tmp.path().join("modeb_untrusted.stderr.log"),
    );
    let ui_url2 = ready2["ui_url"].as_str().unwrap().to_string();
    let sup_sock2 = PathBuf::from(ready2["supervise_sock"].as_str().unwrap());
    let spoof = client
        .post(format!("{ui_url2}/api/auth/pair/web"))
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", host)
        .header("origin", format!("https://{host}"))
        .json(&body_json)
        .send()
        .await
        .unwrap();
    assert_eq!(spoof.status(), StatusCode::BAD_REQUEST);
    assert!(spoof.text().await.unwrap().contains("E_TLS_REQUIRED"));
    let spoof_unauth = client
        .get(format!("{ui_url2}/stores/primary/api/auth/status"))
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .unwrap();
    assert_eq!(spoof_unauth.status(), StatusCode::UNAUTHORIZED);
    shutdown_imp_up(child2, &sup_sock2).await;
}
