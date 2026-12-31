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
        Some(EngineCommand::Upgrade(ref a)) if matches!(a.command, Some(UpgradeCommand::Stage { .. }))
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
        Some(EngineCommand::Upgrade(ref a))
            if matches!(a.command, Some(UpgradeCommand::Apply { force: true, .. }))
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
        Some(EngineCommand::Upgrade(ref a))
            if matches!(a.command, Some(UpgradeCommand::Rollback { bin_dir: Some(_), .. }))
    ));

    let status = AgentCli::try_parse_from(["imp", "upgrade", "status", "--json"])
        .expect("parse imp upgrade status");
    assert!(status.opts.json);
    assert!(matches!(
        status.command,
        Some(EngineCommand::Upgrade(ref a))
            if matches!(a.command, Some(UpgradeCommand::Status { .. }))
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

#[test]
fn ensure_initial_slot_seeded_refreshes_on_changed_exe_and_cli_sync_guards() {
    use impromptu::supervise::{
        ensure_initial_slot_seeded, ensure_initial_slot_seeded_from, read_slot_manifest,
        resolve_cli_sync_target, sync_cli_binary_to_current_slot_at, CliBinSyncStatus,
        INITIAL_SLOT_ID,
    };

    let tmp = TempDir::new().expect("tmp");
    let layout = test_layout(tmp.path());
    let v1 = tmp.path().join("bin-v1");
    let v2 = tmp.path().join("bin-v2");
    let v3 = tmp.path().join("bin-v3");
    for (p, body) in [
        (&v1, "#!/bin/sh\necho v1\n"),
        (&v2, "#!/bin/sh\necho v2\n"),
        (&v3, "#!/bin/sh\necho v3\n"),
    ] {
        fs::write(p, body).unwrap();
        fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Initial seed from v1.
    assert_eq!(ensure_initial_slot_seeded_from(&layout, &v1).unwrap(), INITIAL_SLOT_ID);
    let init_dir = layout.slots_dir.join(INITIAL_SLOT_ID);
    let init_bin = init_dir.join("bin/imp");
    assert_eq!(fs::read_to_string(&init_bin).unwrap(), "#!/bin/sh\necho v1\n");
    let m1 = read_slot_manifest(&init_dir).unwrap().expect("manifest v1");

    // Same hash is a no-op.
    assert_eq!(ensure_initial_slot_seeded_from(&layout, &v1).unwrap(), INITIAL_SLOT_ID);
    let m1_again = read_slot_manifest(&init_dir).unwrap().expect("manifest v1 again");
    assert_eq!(m1_again.bin_sha256, m1.bin_sha256);

    // Different hash refreshes slot-initial atomically, preserves 0755, and clears stale .failed.
    fs::write(init_dir.join(".failed"), "stale").unwrap();
    assert_eq!(ensure_initial_slot_seeded_from(&layout, &v2).unwrap(), INITIAL_SLOT_ID);
    assert_eq!(fs::read_to_string(&init_bin).unwrap(), "#!/bin/sh\necho v2\n");
    assert_eq!(fs::metadata(&init_bin).unwrap().permissions().mode() & 0o777, 0o755);
    assert!(!init_dir.join(".failed").exists());
    let m2 = read_slot_manifest(&init_dir).unwrap().expect("manifest v2");
    assert_ne!(m2.bin_sha256, m1.bin_sha256);

    // Running from inside slots_dir never triggers a self-overwrite.
    let other_in_slot = create_slot_with_exe(&layout, "slot-other").join("bin/imp");
    assert_eq!(
        ensure_initial_slot_seeded_from(&layout, &other_in_slot).unwrap(),
        INITIAL_SLOT_ID
    );
    assert_eq!(fs::read_to_string(&init_bin).unwrap(), "#!/bin/sh\necho v2\n");

    // Direct `ensure_initial_slot_seeded()` refreshes stale slot-initial from `current_exe()`.
    assert_eq!(ensure_initial_slot_seeded(&layout).unwrap(), INITIAL_SLOT_ID);
    let cur_exe = std::env::current_exe().unwrap();
    assert_eq!(
        fs::metadata(&init_bin).unwrap().len(),
        fs::metadata(&cur_exe).unwrap().len()
    );
    let m_exe = read_slot_manifest(&init_dir).unwrap().expect("manifest exe");
    assert_ne!(m_exe.bin_sha256, m2.bin_sha256);

    // Once promoted off slot-initial, neither slot-initial nor slot-other is touched.
    atomic_symlink_replace(Path::new("slot-other"), &layout.current_slot_link()).unwrap();
    assert_eq!(ensure_initial_slot_seeded_from(&layout, &v3).unwrap(), "slot-other");
    assert_eq!(
        read_slot_manifest(&init_dir).unwrap().unwrap().bin_sha256,
        m_exe.bin_sha256
    );
    assert_eq!(fs::read_to_string(&other_in_slot).unwrap(), "#!/bin/sh\nexit 0\n");

    // `resolve_cli_sync_target` isolates non-default `--data-dir` from ambient `install.toml`,
    // `argv0`, and `current_exe`, while honoring explicit `--config` `install.toml` and
    // `IMP_INSTALL_DIR`, and skips build outputs / non-`imp` names / `.runfiles` on default dir.
    let dbg_dir = tmp.path().join("target/debug");
    let runfiles_bin = tmp.path().join("foo.runfiles/bin");
    let user_bin = tmp.path().join("home/.local/bin");
    let meta_bin = tmp.path().join("meta/bin");
    fs::create_dir_all(&dbg_dir).unwrap();
    fs::create_dir_all(&runfiles_bin).unwrap();
    fs::create_dir_all(&user_bin).unwrap();
    fs::create_dir_all(&layout.config_dir).unwrap();
    fs::set_permissions(&user_bin, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        layout.config_dir.join("install.toml"),
        format!("channel = \"release\"\ninstall_dir = \"{}\"\n", meta_bin.display()),
    )
    .unwrap();
    assert_eq!(
        resolve_cli_sync_target(
            &layout,
            None,
            Some(&user_bin.join("imp")),
            Some(&user_bin.join("imp")),
            None
        ),
        None,
        "non-default --data-dir must not touch ambient install.toml, argv0, or current_exe"
    );
    let explicit_cfg = layout.config_dir.join("config.toml");
    assert_eq!(
        resolve_cli_sync_target(&layout, Some(&explicit_cfg), Some(&user_bin.join("imp")), None, None),
        Some(meta_bin.join("imp")),
        "explicit --config install.toml remains honored"
    );
    let empty_cfg_dir = tmp.path().join("empty-cfg");
    fs::create_dir_all(&empty_cfg_dir).unwrap();
    let empty_cfg = empty_cfg_dir.join("config.toml");
    fs::write(&empty_cfg, "").unwrap();
    let default_layout = SuperviseLayout::resolve(Some(&empty_cfg), None, None, None).unwrap();
    let expected_fallback = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".local/bin/imp"))
        .filter(|p| fs::symlink_metadata(p).is_ok());
    assert_eq!(
        resolve_cli_sync_target(&default_layout, Some(&empty_cfg), Some(&dbg_dir.join("imp")), None, None),
        expected_fallback
    );
    assert_eq!(
        resolve_cli_sync_target(&default_layout, Some(&empty_cfg), Some(&user_bin.join("imp-vb-backing")), None, None),
        expected_fallback
    );
    assert_eq!(
        resolve_cli_sync_target(&default_layout, Some(&empty_cfg), Some(&runfiles_bin.join("imp")), None, None),
        expected_fallback
    );
    assert_eq!(
        resolve_cli_sync_target(&default_layout, Some(&empty_cfg), Some(&user_bin.join("imp")), None, None),
        Some(user_bin.join("imp"))
    );
    let override_dir = tmp.path().join("custom-install");
    assert_eq!(
        resolve_cli_sync_target(
            &layout,
            None,
            Some(&user_bin.join("imp")),
            None,
            Some(&override_dir)
        ),
        Some(override_dir.join("imp"))
    );

    // `sync_cli_binary_to_current_slot_at` atomically symlinks without chmodding parent dir.
    let cli_target = user_bin.join("imp");
    fs::write(&cli_target, "#!/bin/sh\necho old\n").unwrap();
    let rep = sync_cli_binary_to_current_slot_at(&layout, &cli_target).unwrap();
    assert_eq!(rep.status, CliBinSyncStatus::Synced);
    assert!(rep.symlinked);
    assert_eq!(fs::metadata(&user_bin).unwrap().permissions().mode() & 0o777, 0o755);
    assert_eq!(
        fs::canonicalize(&cli_target).unwrap(),
        fs::canonicalize(&other_in_slot).unwrap()
    );
    let rep2 = sync_cli_binary_to_current_slot_at(&layout, &cli_target).unwrap();
    assert_eq!(rep2.status, CliBinSyncStatus::AlreadySynced);
    let in_slot = sync_cli_binary_to_current_slot_at(&layout, &other_in_slot).unwrap();
    assert_eq!(in_slot.status, CliBinSyncStatus::SkippedInSlot);
    let dir_target = tmp.path().join("a-dir");
    fs::create_dir_all(&dir_target).unwrap();
    assert!(sync_cli_binary_to_current_slot_at(&layout, &dir_target).is_err());

    // Unwritable parent dir returns SkippedUnwritable (never silently claims Synced).
    let ro_bin = tmp.path().join("ro/bin");
    fs::create_dir_all(&ro_bin).unwrap();
    fs::write(ro_bin.join("imp"), "old").unwrap();
    fs::set_permissions(&ro_bin, fs::Permissions::from_mode(0o555)).unwrap();
    let ro_rep = sync_cli_binary_to_current_slot_at(&layout, &ro_bin.join("imp")).unwrap();
    fs::set_permissions(&ro_bin, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(ro_rep.status, CliBinSyncStatus::SkippedUnwritable);
    assert!(ro_rep.detail.as_deref().is_some_and(|d| d.contains("not writable")));
}

fn isolated_cli_cmd(bin: &Path, home: &Path, xdg_cfg: &Path, xdg_state: &Path, empty_path: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env("HOME", home)
        .env("XDG_CONFIG_HOME", xdg_cfg)
        .env("XDG_STATE_HOME", xdg_state)
        .env("XDG_DATA_HOME", home.join("d"))
        .env("XDG_CACHE_HOME", home.join("k"))
        .env("PATH", empty_path)
        .env("IMP_TAILSCALE_BIN_DIRS", "")
        .env("NO_COLOR", "1");
    for key in [
        "IMP_CONFIG_PATH",
        "IMP_STORE_PATH",
        "IMP_STORE_TARGET",
        "IMP_STORE_SOCKET",
        "IMP_UI_TOKEN",
        "IMP_UI_AUTH_TOKEN",
        "IMP_AGENT",
        "IMP_INSTALL_DIR",
        "IMP_RELEASE_BASE_URL",
        "IMP_TEST_SLOT_MARKER",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

#[cfg(target_os = "linux")]
fn proc_has_env_entry(pid: u32, needle: &[u8]) -> bool {
    fs::read(format!("/proc/{pid}/environ"))
        .map(|raw| raw.split(|&b| b == 0).any(|entry| entry == needle))
        .unwrap_or(false)
}

#[tokio::test]
async fn unified_upgrade_rollback_down_and_status_live_triad_zero_split_brain() {
    let tmp = tempfile::Builder::new()
        .prefix("imp-cl1-")
        .tempdir_in("/tmp")
        .expect("short /tmp dir for sun_path");
    let home = tmp.path().join("h");
    let xdg_cfg = tmp.path().join("c");
    let xdg_state = tmp.path().join("s");
    let data_dir = xdg_state.join("impromptu");
    let install_bin_dir = home.join(".local/bin");
    let installed_imp = install_bin_dir.join("imp");
    let empty_path = tmp.path().join("p");
    fs::create_dir_all(&install_bin_dir).unwrap();
    fs::create_dir_all(&xdg_cfg).unwrap();
    fs::create_dir_all(&xdg_state).unwrap();
    fs::create_dir_all(&empty_path).unwrap();

    let src_imp = common::find_imp_binary();
    fs::copy(&src_imp, &installed_imp).expect("copy vA imp");
    fs::set_permissions(&installed_imp, fs::Permissions::from_mode(0o755)).unwrap();

    let mk = || isolated_cli_cmd(&installed_imp, &home, &xdg_cfg, &xdg_state, &empty_path);

    let va_ver = String::from_utf8(mk().arg("--version").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();

    // `imp upgrade --help` shows unified flags and hides legacy subcommands + CI flags.
    let upg_help = mk().args(["upgrade", "--help"]).output().unwrap();
    assert!(upg_help.status.success());
    let upg_help_s = String::from_utf8_lossy(&upg_help.stdout);
    assert!(!upg_help_s.contains("Commands:"), "legacy subcommands leaked:\n{upg_help_s}");
    for flag in ["--check", "--rollback", "--status", "--version", "--force", "--dry-run", "--data-dir", "--json"] {
        assert!(upg_help_s.contains(flag), "missing {flag} in:\n{upg_help_s}");
    }
    for hidden in ["--bin", "--soak-secs", "--expected-version", "--ui-dir", "--repo"] {
        assert!(!upg_help_s.contains(hidden), "hidden {hidden} leaked:\n{upg_help_s}");
    }

    // `imp down` is idempotent when nothing is running (text + `--agent`).
    let down_idle = mk().args(["down", "--data-dir", data_dir.to_str().unwrap()]).output().unwrap();
    assert!(down_idle.status.success(), "{}", String::from_utf8_lossy(&down_idle.stderr));
    assert!(String::from_utf8_lossy(&down_idle.stdout).contains("already stopped"));

    let down_agent = mk()
        .args(["--agent", "down", "--data-dir", data_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(down_agent.status.success());
    let down_agent_s = String::from_utf8_lossy(&down_agent.stdout);
    assert_eq!(down_agent_s.lines().count(), 1, "expected 1-line JSON: {down_agent_s}");
    assert!(!down_agent_s.contains("\x1b["));
    let down_agent_v: Value = serde_json::from_str(down_agent_s.trim()).unwrap();
    assert_eq!(down_agent_v["status"], "already_stopped");
    assert_eq!(down_agent_v["already_stopped"], true);

    // Boot live `imp up` from installed `~/.local/bin/imp`.
    let stderr_log = tmp.path().join("up.stderr");
    let stderr_file = fs::File::create(&stderr_log).unwrap();
    let mut child = mk()
        .args(["--output-format", "jsonl", "up", "--data-dir", data_dir.to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .expect("spawn imp up");
    let stdout = child.stdout.take().unwrap();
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
    let store_path = PathBuf::from(ready["store_path"].as_str().unwrap());
    let slots_dir = data_dir.join("slots");

    // `imp status --check --json` shows live triad, /readyz, zero drift, service, tailscale, devices, doctor.
    let st_out = mk()
        .args(["status", "--data-dir", data_dir.to_str().unwrap(), "--check", "--json"])
        .output()
        .unwrap();
    assert!(st_out.status.success(), "stderr={}", String::from_utf8_lossy(&st_out.stderr));
    let st_v: Value = serde_json::from_slice(&st_out.stdout).unwrap();
    assert_eq!(st_v["triad"]["running"], true);
    assert_eq!(st_v["triad"]["ui_readyz"], true);
    assert_eq!(st_v["triad"]["store_readyz"], true);
    let va_procs = st_v["triad"]["processes"].as_array().expect("processes");
    assert_eq!(va_procs.len(), 3);
    let va_pids: Vec<u32> = va_procs.iter().map(|p| p["pid"].as_u64().unwrap() as u32).collect();
    assert_eq!(st_v["slots"]["current_slot"], "slot-initial");
    assert_eq!(st_v["slots"]["drifted"], false);
    assert_eq!(st_v["slots"]["triad_slot_drift"], false);
    assert_eq!(st_v["service"]["installed"], false);
    assert_eq!(st_v["tailscale"]["installed"], false);
    assert_eq!(st_v["paired_devices"]["active"], 0);
    assert!(st_v["doctor"]["secret_store"].is_object());

    // Build synthetic vB wrapper delegating to a separate backing copy of `imp`.
    let cand_dir = tmp.path().join("cand");
    fs::create_dir_all(&cand_dir).unwrap();
    let backing = cand_dir.join("imp-vb-backing");
    fs::copy(&src_imp, &backing).unwrap();
    fs::set_permissions(&backing, fs::Permissions::from_mode(0o755)).unwrap();
    let vb_bin = cand_dir.join("imp-vb");
    let vb_script = format!(
        "#!/bin/sh\nset -eu\nif [ \"$#\" -eq 1 ] && [ \"$1\" = \"--version\" ]; then\n  echo 'imp 0.0.1+test-vb'\n  exit 0\nfi\nif [ \"$#\" -eq 1 ] && [ \"$1\" = \"--build-info\" ]; then\n  echo '{{\"name\":\"imp\",\"version\":\"0.0.1+test-vb\",\"build_rev\":\"test-vb\"}}'\n  exit 0\nfi\nexport IMP_TEST_SLOT_MARKER=vb\nexec '{}' \"$@\"\n",
        backing.display()
    );
    fs::write(&vb_bin, vb_script).unwrap();
    fs::set_permissions(&vb_bin, fs::Permissions::from_mode(0o755)).unwrap();

    // P1.2: upgrading/rolling back a non-default `--data-dir` sandbox must NOT clobber the
    // ambient installed `~/.local/bin/imp` binary (even when invoked from `~/.local/bin/imp`).
    let sandbox_dir = tmp.path().join("sb");
    let sb_layout = layout_for_data_dir(&sandbox_dir);
    create_slot_with_exe(&sb_layout, "slot-a");
    create_slot_with_exe(&sb_layout, "slot-b");
    atomic_symlink_replace(Path::new("slot-b"), &sb_layout.current_slot_link()).unwrap();
    atomic_symlink_replace(Path::new("slot-a"), &sb_layout.lkg_slot_link()).unwrap();
    let sb_rb = mk()
        .args(["upgrade", "--rollback", "--data-dir", sandbox_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(sb_rb.status.success(), "sb rollback: {}", String::from_utf8_lossy(&sb_rb.stderr));
    let sb_rb_v: Value = serde_json::from_slice(&sb_rb.stdout).unwrap();
    assert_eq!(sb_rb_v["cli_sync"]["status"], "skipped_no_target");
    assert!(
        !fs::symlink_metadata(&installed_imp).unwrap().file_type().is_symlink(),
        "non-default --data-dir must not replace ambient ~/.local/bin/imp"
    );

    // Bare unified `imp upgrade` (vA -> vB): zero cli_slot_mismatch, zero triad_slot_mismatch.
    let upg_out = mk()
        .args([
            "upgrade",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--slot",
            "slot-vb",
            "--bin",
            vb_bin.to_str().unwrap(),
            "--soak-secs",
            "0",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        upg_out.status.success(),
        "upgrade failed: stdout={} stderr={}",
        String::from_utf8_lossy(&upg_out.stdout),
        String::from_utf8_lossy(&upg_out.stderr)
    );
    let upg_v: Value = serde_json::from_slice(&upg_out.stdout).unwrap();
    assert_eq!(upg_v["ok"], true);
    assert_eq!(upg_v["canary_passed"], true);
    assert_eq!(upg_v["active_slot"], "slot-vb");
    assert_eq!(upg_v["cli_sync"]["status"], "synced");
    assert_eq!(upg_v["cli_sync"]["symlinked"], true);
    assert!(fs::symlink_metadata(&installed_imp).unwrap().file_type().is_symlink());
    assert_eq!(
        fs::canonicalize(&installed_imp).unwrap(),
        fs::canonicalize(slots_dir.join("current/bin/imp")).unwrap()
    );
    let post_upg_ver = String::from_utf8(mk().arg("--version").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    assert_eq!(post_upg_ver, "imp 0.0.1+test-vb");

    let vb_status = send_supervise_request(&sock_path, &SuperviseRequest::Status).await.unwrap();
    assert_eq!(vb_status.active_slot.as_deref(), Some("slot-vb"));
    let vb_procs = vb_status.processes.expect("vb procs");
    assert_eq!(vb_procs.len(), 3);
    let vb_pids: Vec<u32> = vb_procs.iter().map(|p| p.pid.expect("vb pid")).collect();
    for pid in &vb_pids {
        assert!(!va_pids.contains(pid), "stale vA pid {pid} survived upgrade");
        #[cfg(target_os = "linux")]
        assert!(
            proc_has_env_entry(*pid, b"IMP_TEST_SLOT_MARKER=vb"),
            "triad pid {pid} missing vB marker"
        );
    }

    // Unified `imp upgrade --rollback` (vB -> vA): reloads live triad AND keeps CLI on lkg!
    let rb_out = mk()
        .args([
            "upgrade",
            "--rollback",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--reason",
            "test rollback",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        rb_out.status.success(),
        "rollback failed: stdout={} stderr={}",
        String::from_utf8_lossy(&rb_out.stdout),
        String::from_utf8_lossy(&rb_out.stderr)
    );
    let rb_v: Value = serde_json::from_slice(&rb_out.stdout).unwrap();
    assert_eq!(rb_v["restored_slot"], "slot-initial");
    assert_eq!(rb_v["quarantined_slot"], "slot-vb");
    assert_eq!(rb_v["supervisor_live"], true);
    assert_eq!(rb_v["supervisor_reloaded"], true);
    assert_eq!(rb_v["supervisor_restart_required"], false);
    assert_eq!(rb_v["active_slot"], "slot-initial");
    assert_eq!(
        fs::canonicalize(&installed_imp).unwrap(),
        fs::canonicalize(slots_dir.join("slot-initial/bin/imp")).unwrap()
    );
    let post_rb_ver = String::from_utf8(mk().arg("--version").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    assert_eq!(post_rb_ver, va_ver);

    // P2.6: `imp up --service` invoked via symlinked `~/.local/bin/imp -> slots/current/bin/imp`
    // records the stable symlink instead of baking the concrete `slots/slot-initial/bin/imp`.
    let svc_dry = mk()
        .args(["up", "--service", "--port", "7719", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(svc_dry.status.success(), "{}", String::from_utf8_lossy(&svc_dry.stderr));
    let svc_dry_v: Value = serde_json::from_slice(&svc_dry.stdout).unwrap();
    assert_eq!(svc_dry_v["imp_bin"].as_str(), Some(installed_imp.to_str().unwrap()));
    assert!(!svc_dry_v["unit_content"].as_str().unwrap().contains("slot-initial"));

    let rb_status = send_supervise_request(&sock_path, &SuperviseRequest::Status).await.unwrap();
    assert_eq!(rb_status.active_slot.as_deref(), Some("slot-initial"));
    assert_eq!(rb_status.ready, Some(true));
    let rb_procs = rb_status.processes.expect("rb procs");
    assert_eq!(rb_procs.len(), 3);
    for proc_snap in &rb_procs {
        let pid = proc_snap.pid.expect("rb pid");
        assert!(!vb_pids.contains(&pid), "stale vB pid {pid} ({}) survived rollback", proc_snap.name);
        #[cfg(target_os = "linux")]
        assert!(
            !proc_has_env_entry(pid, b"IMP_TEST_SLOT_MARKER=vb"),
            "triad proc {} (pid {pid}) still running vB after rollback",
            proc_snap.name
        );
    }

    // `imp down --dry-run` leaves supervisor running.
    let down_dry = mk()
        .args(["down", "--data-dir", data_dir.to_str().unwrap(), "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(down_dry.status.success());
    let down_dry_v: Value = serde_json::from_slice(&down_dry.stdout).unwrap();
    assert_eq!(down_dry_v["status"], "would_stop");
    assert_eq!(down_dry_v["supervisor_stopped"], false);
    assert!(send_supervise_request(&sock_path, &SuperviseRequest::Status).await.unwrap().ok);

    // `imp --agent down` stops supervisor + triad, frees port, preserves store.db (even before parent wait!).
    let down_live = mk()
        .args(["--agent", "down", "--data-dir", data_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        down_live.status.success(),
        "down failed: stdout={} stderr={}",
        String::from_utf8_lossy(&down_live.stdout),
        String::from_utf8_lossy(&down_live.stderr)
    );
    let down_live_s = String::from_utf8_lossy(&down_live.stdout);
    assert_eq!(down_live_s.lines().count(), 1, "expected 1-line JSON: {down_live_s}");
    assert!(!down_live_s.contains("\x1b["));
    let down_live_v: Value = serde_json::from_slice(&down_live.stdout).unwrap();
    assert_eq!(down_live_v["status"], "stopped");
    assert_eq!(down_live_v["method"], "supervise_socket");
    assert_eq!(down_live_v["supervisor_stopped"], true);
    assert_eq!(down_live_v["port_released"], true);
    assert!(!sock_path.exists(), "supervise.sock should be removed");
    assert!(store_path.is_file() && fs::metadata(&store_path).unwrap().len() > 0);
    let exit = child.wait().expect("wait supervisor");
    assert!(exit.success(), "supervisor exit: {exit}");

    // Second `imp down` is idempotent and keeps store.db intact.
    let down_again = mk().args(["down", "--data-dir", data_dir.to_str().unwrap()]).output().unwrap();
    assert!(down_again.status.success());
    assert!(String::from_utf8_lossy(&down_again.stdout).contains("already stopped"));
    assert!(store_path.is_file());
}

#[test]
fn cli_status_flags_slot_drift_stays_read_only_and_supports_check_strict() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("h");
    let xdg_cfg = tmp.path().join("c");
    let xdg_state = tmp.path().join("s");
    let data_dir = xdg_state.join("impromptu");
    let empty_path = tmp.path().join("p");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(xdg_cfg.join("impromptu")).unwrap();
    fs::create_dir_all(&empty_path).unwrap();

    let layout = layout_for_data_dir(&data_dir);
    create_slot_with_exe(&layout, "slot-stale");
    atomic_symlink_replace(Path::new("slot-stale"), &layout.current_slot_link()).unwrap();
    atomic_symlink_replace(Path::new("slot-stale"), &layout.lkg_slot_link()).unwrap();

    let imp_bin = common::find_imp_binary();
    let mk = || isolated_cli_cmd(&imp_bin, &home, &xdg_cfg, &xdg_state, &empty_path);

    let out_json = mk()
        .args(["--agent", "status", "--data-dir", data_dir.to_str().unwrap(), "--check"])
        .output()
        .unwrap();
    assert!(out_json.status.success(), "stderr={}", String::from_utf8_lossy(&out_json.stderr));
    let raw = String::from_utf8_lossy(&out_json.stdout);
    assert_eq!(raw.lines().count(), 1, "expected 1-line JSON: {raw}");
    let v: Value = serde_json::from_str(raw.trim()).unwrap();
    assert_eq!(v["triad"]["running"], false);
    assert_eq!(v["slots"]["current_slot"], "slot-stale");
    assert_eq!(v["slots"]["drifted"], true);
    assert!(v["slots"]["drift_reason"].as_str().is_some_and(|s| s.contains("differs")));
    assert!(v["doctor"]["secret_store"].is_object());
    assert!(
        !xdg_cfg.join("impromptu/auth/devices.db").exists(),
        "imp status must not create devices.db"
    );

    let out_text = mk()
        .args(["status", "--data-dir", data_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out_text.status.success());
    let text = String::from_utf8_lossy(&out_text.stdout);
    assert!(text.starts_with("Config:"), "got:\n{text}");
    assert!(text.contains("DRIFT"), "expected DRIFT in:\n{text}");
}
