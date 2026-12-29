//! Integration and failure-mode tests for `Self-Update U3`:
//! isolated staging (`slots/staging-<run_id>/`), `lease:system:self_update` single-flight
//! exclusivity, ephemeral canary verification, pre-swap `VACUUM INTO` backup, atomic
//! slot swap + `/readyz` + soak health gate, `.failed` quarantine, automatic LKG
//! rollback with `attention:update_rolled_back` `InboxNode` escalation, and
//! `imp upgrade {stage,apply,rollback,status}` CLI commands.

use agent_test_common as common;
use clap::Parser;
use impromptu::cli::UpgradeCommand;
use impromptu::supervise::{
    atomic_symlink_replace, bootstrap_zero_config, connect_supervise_http_store,
    is_slot_quarantined, open_sqlite_store_at, read_self_update_lease_status, read_slot_symlink,
    rollback_to_lkg, run_standalone_self_update, scrub_update_log_line, send_supervise_request,
    CandidateSource, SelfUpdateLeaseGuard, SelfUpdateOpts, SuperviseLayout, SuperviseRequest,
    UpdateStageEvent, MAINTENANCE_NODE_ID, SELF_UPDATE_LEASE_ID,
};
use impromptu::{AgentCli, EngineCommand};
use impromptu_store::{Caller, CommitOp, NodeQuery};
use reqwest::{redirect::Policy, Client, StatusCode};
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::sync::mpsc as tokio_mpsc;

fn test_layout(root: &Path) -> SuperviseLayout {
    let cfg_dir = root.join("config/impromptu");
    let state_dir = root.join("state/impromptu");
    let store_path = state_dir.join("store.db");
    SuperviseLayout::from_dirs(cfg_dir, None, state_dir, store_path, "127.0.0.1".into(), 0)
}

fn layout_for_data_dir(data_dir: &Path) -> SuperviseLayout {
    SuperviseLayout::from_dirs(
        data_dir.join("cfg"),
        None,
        data_dir.to_path_buf(),
        data_dir.join("store.db"),
        "127.0.0.1".into(),
        0,
    )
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
fn cli_upgrade_parses_stage_apply_rollback_and_status_preserving_legacy_flags() {
    let stage = AgentCli::try_parse_from([
        "imp",
        "upgrade",
        "stage",
        "--data-dir",
        "/tmp/imp-u3",
        "--bin",
        "/tmp/cand/imp",
        "--slot",
        "slot-test",
        "--json",
    ])
    .expect("parse imp upgrade stage");
    assert!(matches!(
        stage.command,
        Some(EngineCommand::Upgrade { command: UpgradeCommand::Stage { .. } })
    ));

    let apply = AgentCli::try_parse_from([
        "imp",
        "upgrade",
        "apply",
        "--staging-dir",
        "/tmp/imp-u3/slots/staging-1",
        "--soak-secs",
        "5",
        "--force",
    ])
    .expect("parse imp upgrade apply");
    assert!(matches!(
        apply.command,
        Some(EngineCommand::Upgrade { command: UpgradeCommand::Apply { force: true, .. } })
    ));

    let legacy_rb = AgentCli::try_parse_from([
        "imp",
        "upgrade",
        "rollback",
        "--bin-dir",
        "/tmp/bin",
        "--dry-run",
    ])
    .expect("parse legacy rollback --bin-dir");
    assert!(matches!(
        legacy_rb.command,
        Some(EngineCommand::Upgrade { command: UpgradeCommand::Rollback { bin_dir: Some(_), .. } })
    ));

    let status = AgentCli::try_parse_from(["imp", "upgrade", "status", "--json"])
        .expect("parse imp upgrade status");
    assert!(matches!(
        status.command,
        Some(EngineCommand::Upgrade { command: UpgradeCommand::Status { json: true, .. } })
    ));
}

#[test]
fn scrub_update_log_line_redacts_tokens_and_bearer_headers() {
    let line = "Authorization: Bearer imp_secret_123456 token=sk-abc123def456 ok";
    let scrubbed = scrub_update_log_line(line);
    assert!(!scrubbed.contains("imp_secret_123456"), "token leaked: {scrubbed}");
    assert!(!scrubbed.contains("sk-abc123def456"), "api key leaked: {scrubbed}");
    assert!(scrubbed.contains("[REDACTED]"), "expected redaction marker: {scrubbed}");
}

#[tokio::test]
async fn self_update_lease_guard_enforces_single_flight_and_quarantine_blocks_unforced() {
    let tmp = TempDir::new().expect("tempdir");
    let layout = test_layout(tmp.path());
    bootstrap_zero_config(&layout).await.expect("bootstrap");

    let g1 = SelfUpdateLeaseGuard::acquire(
        &layout,
        "run-1",
        None,
        None,
        60_000,
        Duration::from_secs(15),
    )
    .await
    .expect("acquire first self-update lease");

    // Verify lease node is present in Store.
    {
        let store = open_sqlite_store_at(&layout.store_path, true).await.expect("open store");
        let node = store.node_get(SELF_UPDATE_LEASE_ID).expect("query lease").expect("lease exists");
        assert!(node.tags.iter().any(|t| t == "lease"), "unexpected lease tags: {:?}", node.tags);
    }

    // Second concurrent acquire must fail immediately with E_UPDATE_IN_PROGRESS / already held.
    let Err(err) = SelfUpdateLeaseGuard::acquire(
        &layout,
        "run-2",
        None,
        None,
        60_000,
        Duration::from_secs(15),
    )
    .await
    else {
        panic!("second concurrent acquire must fail");
    };
    assert!(
        err.contains("already") || err.contains("E_UPDATE_IN_PROGRESS"),
        "unexpected contention error: {err}"
    );

    g1.release(&layout, None, None).await.expect("release first lease");

    // After release, a new guard succeeds.
    let g2 = SelfUpdateLeaseGuard::acquire(
        &layout,
        "run-2",
        None,
        None,
        60_000,
        Duration::from_secs(15),
    )
    .await
    .expect("re-acquire after release");
    g2.release(&layout, None, None).await.expect("release second lease");

    // Quarantine marker written by rollback_to_lkg blocks re-promotion unless force=true.
    create_slot_with_exe(&layout, "slot-good");
    atomic_symlink_replace(Path::new("slot-good"), &layout.lkg_slot_link()).unwrap();
    create_slot_with_exe(&layout, "slot-bad");
    atomic_symlink_replace(Path::new("slot-bad"), &layout.current_slot_link()).unwrap();
    rollback_to_lkg(&layout, Some("slot-bad"), "canary crashed").expect("rollback + quarantine");
    assert!(is_slot_quarantined(&layout, "slot-bad"));
}

#[tokio::test]
async fn failed_build_and_failed_canary_leave_live_slots_untouched_release_lease_and_redact_logs() {
    let tmp = TempDir::new().expect("tempdir");
    let layout = test_layout(tmp.path());
    bootstrap_zero_config(&layout).await.expect("bootstrap");

    create_slot_with_exe(&layout, "slot-live");
    atomic_symlink_replace(Path::new("slot-live"), &layout.current_slot_link()).unwrap();
    atomic_symlink_replace(Path::new("slot-live"), &layout.lkg_slot_link()).unwrap();

    // 1. Failing custom build command that prints a secret token must scrub emitted logs,
    //    clean up `slots/staging-*`, release `lease:system:self_update`, and keep `slots/current` intact.
    let repo_dir = tmp.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    let mut build_opts = SelfUpdateOpts::new(CandidateSource::SourceBuild {
        repo_dir: repo_dir.clone(),
        build_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo 'Authorization: Bearer imp_build_secret_999 token=sk-build_key_888' >&2; exit 2".into(),
        ]),
        cargo_target_dir: None,
        skip_frontend: true,
        target_rev: Some("rev-bad".into()),
    });
    build_opts.slot_id = Some("slot-failed-build".into());

    let (tx, mut rx) = tokio_mpsc::unbounded_channel::<UpdateStageEvent>();
    let build_err = run_standalone_self_update(&layout, build_opts, false, Some(&tx))
        .await
        .expect_err("failing build must return Err");
    drop(tx);
    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }
    assert!(!build_err.contains("imp_build_secret_999"), "error leaked secret: {build_err}");
    for ev in &events {
        assert!(!ev.message.contains("imp_build_secret_999"), "event leaked token: {ev:?}");
        assert!(!ev.message.contains("sk-build_key_888"), "event leaked api key: {ev:?}");
    }
    assert_eq!(read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(), Some("slot-live"));
    assert_eq!(read_slot_symlink(&layout.lkg_slot_link()).unwrap().as_deref(), Some("slot-live"));
    let staging_leftovers: Vec<_> = fs::read_dir(&layout.slots_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("staging-"))
        .collect();
    assert!(staging_leftovers.is_empty(), "staging dir leaked: {staging_leftovers:?}");
    let lease_after_build = read_self_update_lease_status(&layout, None, None).await.unwrap();
    assert!(
        lease_after_build.is_none_or(|l| !l.held),
        "lease:system:self_update must be released on failed build"
    );

    // 2. Binary that passes `--version` but fails ephemeral canary `imp state --http`
    //    must abort BEFORE touching `slots/current` and release `lease:system:self_update`.
    let bad_canary_bin = tmp.path().join("bad-canary-imp");
    fs::write(
        &bad_canary_bin,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'imp 0.0.1-test'; exit 0; fi\nif [ \"$1\" = \"--build-info\" ]; then echo '{\"version\":\"0.0.1-test\"}'; exit 0; fi\necho 'canary state crash' >&2\nexit 19\n",
    )
    .unwrap();
    fs::set_permissions(&bad_canary_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let mut canary_opts = SelfUpdateOpts::new(CandidateSource::StagedBinary {
        bin_path: bad_canary_bin,
        ui_dir: None,
        target_rev: Some("rev-bad-canary".into()),
    });
    canary_opts.slot_id = Some("slot-bad-canary".into());
    canary_opts.canary_timeout = Duration::from_secs(5);

    let canary_err = run_standalone_self_update(&layout, canary_opts, false, None)
        .await
        .expect_err("failed canary must abort pre-swap");
    assert!(
        canary_err.contains("canary") || canary_err.contains("imp state"),
        "unexpected canary error: {canary_err}"
    );
    assert_eq!(read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(), Some("slot-live"));
    assert!(!layout.slots_dir.join("slot-bad-canary").exists(), "bad canary slot must not be promoted");
    let lease_after_canary = read_self_update_lease_status(&layout, None, None).await.unwrap();
    assert!(
        lease_after_canary.is_none_or(|l| !l.held),
        "lease:system:self_update must be released on failed canary"
    );

    // 3. Timed-out build kills entire process group (including grandchildren) and releases lease.
    let pid_file = tmp.path().join("grandchild.pid");
    let mut timeout_opts = SelfUpdateOpts::new(CandidateSource::SourceBuild {
        repo_dir,
        build_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("sleep 30 & echo $! > \"{}\"; wait", pid_file.display()),
        ]),
        cargo_target_dir: None,
        skip_frontend: true,
        target_rev: Some("rev-timeout".into()),
    });
    timeout_opts.slot_id = Some("slot-timeout".into());
    timeout_opts.build_timeout = Duration::from_millis(400);

    let timeout_err = run_standalone_self_update(&layout, timeout_opts, false, None)
        .await
        .expect_err("build timeout must return Err");
    assert!(timeout_err.contains("timed out"), "unexpected timeout err: {timeout_err}");
    if let Ok(raw_pid) = fs::read_to_string(&pid_file) {
        if let Ok(pid) = raw_pid.trim().parse::<i32>() {
            for _ in 0..20 {
                if !common::is_pid_alive(pid) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(!common::is_pid_alive(pid), "build grandchild pid {pid} survived timeout kill");
        }
    }
    let lease_after_timeout = read_self_update_lease_status(&layout, None, None).await.unwrap();
    assert!(
        lease_after_timeout.is_none_or(|l| !l.held),
        "lease:system:self_update must be released after build timeout"
    );
}

#[tokio::test]
async fn live_triad_self_update_backs_up_store_swaps_slots_and_preserves_state() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_dir = tmp.path().join("u3_live_data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_home).unwrap();
    fs::create_dir_all(&state_home).unwrap();

    let imp_bin = common::find_imp_binary();
    let stderr_log = tmp.path().join("u3_live.stderr.log");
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
            if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                let _ = tx.send(v);
            }
        }
    });

    let ready = loop {
        match rx.recv_timeout(Duration::from_secs(45)) {
            Ok(v) if v["event"] == "triad_ready" => break v,
            Ok(_) => continue,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("imp up failed: {e}; stderr={}", fs::read_to_string(&stderr_log).unwrap_or_default());
            }
        }
    };

    let sock_path = PathBuf::from(ready["supervise_sock"].as_str().unwrap());
    let init_status = send_supervise_request(&sock_path, &SuperviseRequest::Status).await.unwrap();
    let initial_slot = init_status.active_slot.expect("initial slot seeded");
    let layout = layout_for_data_dir(&data_dir);

    // Seed a user marker node via live HTTP Store before update, to verify backup & continuity.
    let pre_store_url = init_status.store_url.clone().unwrap();
    let client = http_client();
    assert_eq!(client.get(format!("{pre_store_url}/readyz")).send().await.unwrap().status(), StatusCode::OK);
    {
        let store = connect_supervise_http_store(&layout, &pre_store_url)
            .await
            .expect("connect live http store");
        store
            .commit_as(
                &Caller::new("human:owner"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("note:u3-continuity".to_string()),
                    tags: vec!["test:u3".to_string()],
                    owner: "human:owner".to_string(),
                    body: serde_json::json!({ "marker": "before-upgrade" }),
                }],
            )
            .expect("commit continuity marker");
    }

    // First verify live `supervise.sock` enforces `--expected-version` pre-swap without dropping triad.
    let bad_ver_out = Command::new(&imp_bin)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .args([
            "upgrade",
            "apply",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--bin",
            imp_bin.to_str().unwrap(),
            "--slot",
            "slot-v2",
            "--expected-version",
            "99.99.99-mismatch",
            "--json",
        ])
        .output()
        .expect("run apply with mismatched expected_version");
    assert!(!bad_ver_out.status.success(), "mismatched --expected-version must fail live apply");
    assert_eq!(
        read_slot_symlink(&data_dir.join("slots/current")).unwrap().as_deref(),
        Some(initial_slot.as_str())
    );

    // Prepare custom UI dir to verify live `SuperviseRequest::ApplyUpdate` forwards `--ui-dir`.
    let custom_ui_dir = tmp.path().join("custom_ui");
    fs::create_dir_all(&custom_ui_dir).unwrap();
    fs::write(custom_ui_dir.join("index.html"), "<html>u3-ui</html>").unwrap();

    // Run `imp upgrade apply` via CLI targeting `--data-dir` (which routes through `supervise.sock`).
    let apply_out = Command::new(&imp_bin)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .args([
            "upgrade",
            "apply",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--bin",
            imp_bin.to_str().unwrap(),
            "--ui-dir",
            custom_ui_dir.to_str().unwrap(),
            "--slot",
            "slot-v2",
            "--target-rev",
            "rev-v2",
            "--soak-secs",
            "1",
            "--json",
        ])
        .output()
        .expect("run imp upgrade apply");
    assert!(
        apply_out.status.success(),
        "imp upgrade apply failed: status={} stdout={} stderr={}",
        apply_out.status,
        String::from_utf8_lossy(&apply_out.stdout),
        String::from_utf8_lossy(&apply_out.stderr)
    );
    let apply_resp: Value =
        serde_json::from_slice(&apply_out.stdout).expect("parse upgrade apply json");
    assert_eq!(apply_resp["ok"], true, "apply response: {apply_resp}");
    assert_eq!(apply_resp["active_slot"], "slot-v2");
    assert_eq!(
        fs::read_to_string(data_dir.join("slots/slot-v2/ui/index.html")).unwrap(),
        "<html>u3-ui</html>"
    );

    // Verify symlinks (`current = slot-v2`, `lkg = initial_slot`), manifest, pre-swap VACUUM INTO backup, maintenance cleared, and continuity.
    assert_eq!(
        read_slot_symlink(&data_dir.join("slots/current")).unwrap().as_deref(),
        Some("slot-v2")
    );
    assert_eq!(
        read_slot_symlink(&data_dir.join("slots/lkg")).unwrap().as_deref(),
        Some(initial_slot.as_str())
    );
    let manifest_raw = fs::read_to_string(data_dir.join("slots/slot-v2/slot-manifest.json")).unwrap();
    let manifest: Value = serde_json::from_str(&manifest_raw).unwrap();
    assert_eq!(manifest["slot_id"], "slot-v2");
    assert_eq!(manifest["git_sha"], "rev-v2");
    assert!(manifest["bin_sha256"].as_str().is_some_and(|s| s.len() == 64));

    let backups: Vec<PathBuf> = fs::read_dir(data_dir.join("backups"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("store-pre-migrate-")))
        .collect();
    assert!(!backups.is_empty(), "expected pre-update VACUUM INTO backup in backups/");
    let bmode = fs::metadata(&backups[0]).unwrap().permissions().mode() & 0o777;
    assert_eq!(bmode, 0o600, "backup sqlite db must be 0600");
    let backup_store = open_sqlite_store_at(&backups[0], true)
        .await
        .expect("open backup sqlite store");
    assert!(backup_store.node_get("note:u3-continuity").unwrap().is_some());

    // Live UI & Store on new slot are ready and `system:maintenance` is cleared.
    let post_ui_url = apply_resp["ui_url"].as_str().expect("post ui_url");
    let post_store_url = apply_resp["store_url"].as_str().expect("post store_url");
    assert_eq!(client.get(format!("{post_ui_url}/readyz")).send().await.unwrap().status(), StatusCode::OK);
    assert_eq!(client.get(format!("{post_store_url}/readyz")).send().await.unwrap().status(), StatusCode::OK);

    {
        let store = connect_supervise_http_store(&layout, post_store_url)
            .await
            .expect("connect post-update http store");
        assert!(store.node_get("note:u3-continuity").unwrap().is_some());
        let m = store
            .node_get(MAINTENANCE_NODE_ID)
            .unwrap()
            .expect("system:maintenance node must be written during draining & cleared");
        assert_eq!(m.body["active"], false, "maintenance mode must be cleared: {m:?}");
        assert_eq!(m.body["mode"], "live", "maintenance mode must be live: {m:?}");
    }

    // Shutdown live supervisor cleanly.
    let sd = send_supervise_request(&sock_path, &SuperviseRequest::Shutdown).await.unwrap();
    assert!(sd.ok);
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if child.try_wait().unwrap().is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[tokio::test]
async fn failed_post_swap_restart_rolls_back_to_lkg_quarantines_slot_and_alerts_inbox() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_dir = tmp.path().join("u3_rollback_data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_home).unwrap();
    fs::create_dir_all(&state_home).unwrap();

    let imp_bin = common::find_imp_binary();
    let stderr_log = tmp.path().join("u3_rb.stderr.log");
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
            if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                let _ = tx.send(v);
            }
        }
    });

    let ready = loop {
        match rx.recv_timeout(Duration::from_secs(45)) {
            Ok(v) if v["event"] == "triad_ready" => break v,
            Ok(_) => continue,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("imp up failed: {e}; stderr={}", fs::read_to_string(&stderr_log).unwrap_or_default());
            }
        }
    };
    let sock_path = PathBuf::from(ready["supervise_sock"].as_str().unwrap());
    let init_status = send_supervise_request(&sock_path, &SuperviseRequest::Status).await.unwrap();
    let initial_slot = init_status.active_slot.expect("initial slot");

    // Create a poisoned candidate wrapper binary:
    // - `--version`, `--build-info`, and `store` work cleanly (so canary HTTP /readyz PASSES!)
    // - `ui` exits immediately with code 42 (simulating a post-swap runtime crash during soak!).
    let bad_bin = tmp.path().join("imp-poisoned");
    let wrapper = format!(
        "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = \"ui\" ]; then\n    echo 'simulated ui crash' >&2\n    exit 42\n  fi\ndone\nexec \"{}\" \"$@\"\n",
        imp_bin.display()
    );
    fs::write(&bad_bin, wrapper).unwrap();
    fs::set_permissions(&bad_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let apply_out = Command::new(&imp_bin)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .args([
            "upgrade",
            "apply",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--bin",
            bad_bin.to_str().unwrap(),
            "--slot",
            "slot-poison",
            "--soak-secs",
            "2",
            "--json",
        ])
        .output()
        .expect("run imp upgrade apply with poisoned bin");
    assert!(!apply_out.status.success(), "poisoned update must fail & roll back");
    let resp: Value = serde_json::from_slice(&apply_out.stdout).expect("parse rollback json");
    assert_eq!(resp["ok"], false);
    assert_eq!(resp["active_slot"], initial_slot);
    assert_eq!(resp["update_outcome"]["outcome"], "rolled_back");
    assert_eq!(resp["update_outcome"]["failed_slot"], "slot-poison");
    assert_eq!(resp["update_outcome"]["restored_slot"], initial_slot);

    // Slot must be rolled back to LKG, bad slot quarantined, and live triad healthy again on LKG.
    assert_eq!(
        read_slot_symlink(&data_dir.join("slots/current")).unwrap().as_deref(),
        Some(initial_slot.as_str())
    );
    assert!(is_slot_quarantined(&layout_for_data_dir(&data_dir), "slot-poison"));
    let post_status = send_supervise_request(&sock_path, &SuperviseRequest::Status).await.unwrap();
    assert_eq!(post_status.ready, Some(true));

    // Verify InboxNode escalation (`attention:update_rolled_back`) was recorded in Store.
    {
        let post_store_url = post_status.store_url.as_deref().expect("post store_url");
        let store = connect_supervise_http_store(&layout_for_data_dir(&data_dir), post_store_url)
            .await
            .expect("connect store after rollback");
        let inbox_nodes = store
            .node_query(NodeQuery {
                any_tags: vec!["attention:update_rolled_back".to_string()],
                ..Default::default()
            })
            .expect("query rollback inbox nodes");
        assert!(
            !inbox_nodes.is_empty(),
            "expected InboxNode with attention:update_rolled_back after rollback"
        );
    }

    // Re-attempting quarantined `slot-poison` without `--force` must be refused immediately.
    let retry_out = Command::new(&imp_bin)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .args([
            "upgrade",
            "apply",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--bin",
            bad_bin.to_str().unwrap(),
            "--slot",
            "slot-poison",
            "--json",
        ])
        .output()
        .expect("retry quarantined slot");
    assert!(!retry_out.status.success());
    let retry_json: Value = serde_json::from_slice(&retry_out.stdout).unwrap();
    assert!(
        retry_json["error"].as_str().unwrap_or("").contains("quarantined"),
        "expected quarantine rejection: {retry_json}"
    );

    // Colliding with active slot (even with --force) must be refused pre-swap with triad still live.
    let collide_out = Command::new(&imp_bin)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .args([
            "upgrade",
            "apply",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--bin",
            imp_bin.to_str().unwrap(),
            "--slot",
            &initial_slot,
            "--force",
            "--json",
        ])
        .output()
        .expect("collide active slot");
    assert!(!collide_out.status.success());
    let collide_status = send_supervise_request(&sock_path, &SuperviseRequest::Status).await.unwrap();
    assert_eq!(collide_status.ready, Some(true), "triad must stay live after pre-swap slot collision");

    // Re-attempting quarantined `slot-poison` WITH `--force` and good binary succeeds and clears `.failed`.
    let force_out = Command::new(&imp_bin)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .args([
            "upgrade",
            "apply",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--bin",
            imp_bin.to_str().unwrap(),
            "--slot",
            "slot-poison",
            "--force",
            "--soak-secs",
            "1",
            "--json",
        ])
        .output()
        .expect("force re-apply quarantined slot");
    assert!(
        force_out.status.success(),
        "force re-apply failed: stdout={} stderr={}",
        String::from_utf8_lossy(&force_out.stdout),
        String::from_utf8_lossy(&force_out.stderr)
    );
    assert!(!is_slot_quarantined(&layout_for_data_dir(&data_dir), "slot-poison"));
    assert_eq!(
        read_slot_symlink(&data_dir.join("slots/current")).unwrap().as_deref(),
        Some("slot-poison")
    );

    let sd = send_supervise_request(&sock_path, &SuperviseRequest::Shutdown).await.unwrap();
    assert!(sd.ok);
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if child.try_wait().unwrap().is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[test]
fn upgrade_stage_status_and_manual_rollback_cli_smoke() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_dir = tmp.path().join("u3_cli_data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(cfg_home.join("impromptu")).unwrap();
    fs::create_dir_all(&state_home).unwrap();
    fs::write(cfg_home.join("impromptu/config.toml"), "[ui]\nport = 0\n").unwrap();

    let imp_bin = common::find_imp_binary();
    let imp_cmd = || {
        let mut cmd = Command::new(&imp_bin);
        cmd.env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home);
        for key in [
            "IMP_CONFIG_PATH",
            "IMP_SWARM_CONFIG",
            "IMP_STORE_PATH",
            "IMP_STORE_TARGET",
            "IMP_STORE_SOCKET",
            "IMP_UI_TOKEN",
            "IMP_UI_AUTH_TOKEN",
        ] {
            cmd.env_remove(key);
        }
        cmd
    };
    let assert_ephemeral_ui_port = |label: &str, out: &std::process::Output| {
        assert!(
            out.status.success(),
            "{label} failed: status={} stdout={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let json: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{label} invalid json ({e}): {}", String::from_utf8_lossy(&out.stdout)));
        if let Some(ui_url) = json["ui_url"].as_str() {
            let port: u16 = ui_url
                .trim_end_matches('/')
                .rsplit(':')
                .next()
                .and_then(|p| p.parse().ok())
                .unwrap_or_else(|| panic!("{label} ui_url missing numeric port: {ui_url}"));
            assert_ne!(port, 0, "{label} ui_url reported unresolved port 0: {ui_url}");
            assert_ne!(port, 7700, "{label} ui_url unexpectedly bound default port 7700: {ui_url}");
        }
    };

    // 1. Corrupt candidate binary fails `imp upgrade stage` cleanly without creating a live slot.
    let bad_bin = tmp.path().join("corrupt-imp");
    fs::write(&bad_bin, "not a valid executable").unwrap();
    fs::set_permissions(&bad_bin, fs::Permissions::from_mode(0o755)).unwrap();
    let bad_stage = imp_cmd()
        .args([
            "upgrade",
            "stage",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--bin",
            bad_bin.to_str().unwrap(),
            "--slot",
            "slot-corrupt",
        ])
        .output()
        .expect("run bad stage");
    assert!(!bad_stage.status.success(), "corrupt binary must fail stage");
    assert!(!data_dir.join("slots/current").exists());

    // 2. Real `imp` binary passes `imp upgrade stage --json`, then `apply --staging-dir`.
    let stage_out = imp_cmd()
        .args([
            "upgrade",
            "stage",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--bin",
            imp_bin.to_str().unwrap(),
            "--slot",
            "slot-s1",
            "--json",
        ])
        .output()
        .expect("run imp upgrade stage");
    assert!(
        stage_out.status.success(),
        "stage failed: stdout={} stderr={}",
        String::from_utf8_lossy(&stage_out.stdout),
        String::from_utf8_lossy(&stage_out.stderr)
    );
    let stage_json: Value = serde_json::from_slice(&stage_out.stdout).expect("stage json");
    let staging_dir = stage_json["staging_dir"].as_str().expect("staging_dir");
    assert_eq!(stage_json["canary_passed"], true);

    let apply_s1 = imp_cmd()
        .args([
            "upgrade",
            "apply",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--staging-dir",
            staging_dir,
            "--slot",
            "slot-s1",
            "--soak-secs",
            "0",
            "--json",
        ])
        .output()
        .expect("apply s1");
    assert_ephemeral_ui_port("apply s1", &apply_s1);

    // Apply slot-s2 directly from `--bin`, then slot-s3, verify `imp upgrade status --json`, then `imp upgrade rollback`.
    let apply_s2 = imp_cmd()
        .args([
            "upgrade",
            "apply",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--bin",
            imp_bin.to_str().unwrap(),
            "--slot",
            "slot-s2",
            "--soak-secs",
            "0",
            "--json",
        ])
        .output()
        .expect("apply s2");
    assert_ephemeral_ui_port("apply s2", &apply_s2);

    let apply_s3 = imp_cmd()
        .args([
            "upgrade",
            "apply",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--bin",
            imp_bin.to_str().unwrap(),
            "--slot",
            "slot-s3",
            "--soak-secs",
            "0",
            "--json",
        ])
        .output()
        .expect("apply s3");
    assert_ephemeral_ui_port("apply s3", &apply_s3);

    let st_out = imp_cmd()
        .args(["upgrade", "status", "--data-dir", data_dir.to_str().unwrap(), "--json"])
        .output()
        .expect("status");
    assert!(
        st_out.status.success(),
        "status failed: stdout={} stderr={}",
        String::from_utf8_lossy(&st_out.stdout),
        String::from_utf8_lossy(&st_out.stderr)
    );
    let st_json: Value = serde_json::from_slice(&st_out.stdout).expect("status json");
    assert_eq!(st_json["current_slot"], "slot-s3");
    assert_eq!(st_json["lkg_slot"], "slot-s2");
    assert_eq!(st_json["lkg_prev_slot"], "slot-s1");

    // Simulate manual `imp upgrade rollback` on current `slot-s3` -> restores `lkg` (`slot-s2`) and quarantines `slot-s3`.
    let layout = layout_for_data_dir(&data_dir);
    let rb_out = imp_cmd()
        .args([
            "upgrade",
            "rollback",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--slot",
            "slot-s3",
            "--reason",
            "operator rollback",
            "--json",
        ])
        .output()
        .expect("rollback");
    assert!(
        rb_out.status.success(),
        "rollback failed: stdout={} stderr={}",
        String::from_utf8_lossy(&rb_out.stdout),
        String::from_utf8_lossy(&rb_out.stderr)
    );
    let rb_json: Value = serde_json::from_slice(&rb_out.stdout).expect("rollback json");
    assert_eq!(rb_json["restored_slot"], "slot-s2");
    assert_eq!(rb_json["quarantined_slot"], "slot-s3");
    assert_eq!(
        read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(),
        Some("slot-s2")
    );
    assert!(is_slot_quarantined(&layout, "slot-s3"));
}
