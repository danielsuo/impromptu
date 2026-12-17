use impromptu_services::auto_update::{
    acquire_head_sync_lock, acquire_head_sync_lock_async, acquire_head_sync_lock_status_async,
    atomic_swap_binaries, build_oss_pipeline, extract_busy_agents_from_state, load_upgrade_config,
    rollback_binaries, run_command_streaming_with_stdin, AutoUpdateRunner, AutoreloadConfig,
    Autoreloader, CommandDetector, DetectorConfig, DirWatchDetector, GitRepoDetector,
    LockAcquireError, PrecompiledBinaryUpdater, UpdateCandidate, UpdateDetector, UpdateFuture,
    UpdateOutcome, Updater, UpdaterConfig, UpgradeConfig, MAX_CMD_CAPTURE_BYTES,
};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn write_exec(path: &Path, body: &str) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn upgrade_config_preserves_legacy_defaults_and_parses_stages() {
    let tmp = tempfile::tempdir().unwrap();
    let legacy_cfg = tmp.path().join("legacy.toml");
    fs::write(
        &legacy_cfg,
        "[upgrade]\nenabled = true\npoll_secs = 120\ncheck_cmd = [\"echo\", \"{}\"]\n",
    )
    .unwrap();
    let legacy = load_upgrade_config(Some(&legacy_cfg)).unwrap();
    assert!(legacy.enabled);
    assert!(!legacy.auto_apply);
    assert!(legacy.defer_when_busy);
    assert_eq!(legacy.poll_secs, 120);
    assert_eq!(legacy.check_cmd, Some(vec!["echo".into(), "{}".into()]));

    let staged_cfg = tmp.path().join("staged.toml");
    fs::write(
        &staged_cfg,
        r#"
[upgrade]
enabled = true
auto_apply = true

[upgrade.detector]
kind = "git"
repo = "/tmp/repo"
remote = "origin"
branch = "main"
poll_secs = 60

[upgrade.updater]
kind = "precompiled_binary"
source_dir = "/tmp/stage"
bin_dir = "/tmp/bin"

[upgrade.autoreload]
kind = "systemd"
unit = "impromptu.service"
"#,
    )
    .unwrap();
    let staged: UpgradeConfig = load_upgrade_config(Some(&staged_cfg)).unwrap();
    assert!(staged.auto_apply);
    assert!(matches!(staged.detector, Some(DetectorConfig::Git { .. })));
    assert!(matches!(staged.updater, Some(UpdaterConfig::PrecompiledBinary { .. })));
    assert!(matches!(staged.autoreload, Some(AutoreloadConfig::Systemd { .. })));
    assert!(build_oss_pipeline(&staged).is_some());
}

#[tokio::test]
async fn git_repo_detector_finds_new_upstream_commit() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("skipping real git test: git binary unavailable in sandbox");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("upstream.git");
    let seed = tmp.path().join("seed");
    let local = tmp.path().join("local");
    fs::create_dir_all(&bare).unwrap();
    fs::create_dir_all(&seed).unwrap();

    git(&bare, &["init", "--bare"]);
    git(&seed, &["init", "-b", "main"]);
    fs::write(seed.join("README.md"), "v1\n").unwrap();
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-m", "v1"]);
    git(&seed, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(&seed, &["push", "origin", "main"]);

    git(tmp.path(), &["clone", bare.to_str().unwrap(), local.to_str().unwrap()]);
    let det = GitRepoDetector {
        repo: local.clone(),
        remote: "origin".into(),
        branch: Some("main".into()),
    };
    assert!(det.probe().await.unwrap().is_none());

    fs::write(seed.join("README.md"), "v2\n").unwrap();
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-m", "v2 release"]);
    let target_sha = git(&seed, &["rev-parse", "HEAD"]);
    git(&seed, &["push", "origin", "main"]);

    let cand = det.probe().await.unwrap().expect("expected git update");
    assert_eq!(cand.source, "git");
    assert_eq!(cand.target_rev, target_sha);
    assert!(cand.summary.as_deref().unwrap_or("").contains("v2 release"));
}

#[tokio::test]
async fn command_detector_parses_available_and_up_to_date_payloads() {
    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("check.sh");
    write_exec(
        &script,
        "#!/bin/sh\necho '{\"available\":true,\"current\":\"v1\",\"latest\":\"v2\",\"summary\":\"fix\"}'\n",
    );
    let det = CommandDetector { argv: vec![script.to_str().unwrap().into()] };
    let cand = det.probe().await.unwrap().expect("expected candidate");
    assert_eq!(cand.current_rev.as_deref(), Some("v1"));
    assert_eq!(cand.target_rev, "v2");
    assert_eq!(cand.summary.as_deref(), Some("fix"));

    write_exec(
        &script,
        "#!/bin/sh\necho '{\"available\":false,\"current\":\"v2\",\"latest\":\"v2\"}'\n",
    );
    assert!(det.probe().await.unwrap().is_none());
}

#[tokio::test]
async fn dir_watch_detector_wakes_on_updated_binary() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("impromptu-ui");
    write_exec(&bin, "#!/bin/sh\necho v1\n");

    let det = DirWatchDetector::new(bin.clone(), Some(bin.clone()), Duration::from_millis(40));
    assert!(det.probe().await.unwrap().is_none());

    let stop = CancellationToken::new();
    let sc = stop.clone();
    let handle = tokio::spawn(async move { det.detect(sc).await });
    tokio::time::sleep(Duration::from_millis(60)).await;
    write_exec(&bin, "#!/bin/sh\necho v2-longer\n");

    let cand = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .expect("expected dir_watch candidate");
    stop.cancel();
    assert_eq!(cand.source, "dir_watch");
}

#[tokio::test]
async fn precompiled_updater_swaps_with_prev_backup_and_rolls_back() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("stage");
    let dst = tmp.path().join("bin");
    let stamp = tmp.path().join("state/.synced_rev");
    write_exec(&src.join("imp"), "#!/bin/sh\necho new-imp\n");
    write_exec(&dst.join("imp"), "#!/bin/sh\necho old-imp\n");

    let upd = PrecompiledBinaryUpdater {
        source_dir: src.clone(),
        bin_dir: dst.clone(),
        binaries: Vec::new(),
        lock_file: Some(tmp.path().join("sync.lock")),
        stamp_file: Some(stamp.clone()),
        reload_target: None,
    };
    let cand = UpdateCandidate {
        source: "dir_watch".into(),
        current_rev: Some("rev1".into()),
        target_rev: "rev2".into(),
        summary: None,
        metadata: json!({}),
    };
    let (tx, _rx) = mpsc::unbounded_channel();
    let out = upd.apply(&cand, tx).await.unwrap();
    assert!(matches!(out, UpdateOutcome::Applied { .. }));
    assert!(fs::read_to_string(dst.join("imp")).unwrap().contains("new-imp"));
    assert_eq!(fs::read_to_string(&stamp).unwrap().trim(), "rev2");

    let swapped = atomic_swap_binaries(&src, &dst, &["imp".into()], true).unwrap();
    assert_eq!(swapped.len(), 1);
    let restored = rollback_binaries(&dst, &["imp".into()], false).unwrap();
    assert_eq!(restored.len(), 1);
    assert!(fs::read_to_string(dst.join("imp")).unwrap().contains("old-imp"));
}

#[test]
fn oss_head_sync_lock_and_busy_agent_guard_behave_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let lock_path = tmp.path().join("head_sync.lock");
    let g = acquire_head_sync_lock(&lock_path, "test-a", Duration::from_millis(200)).unwrap();
    let err = acquire_head_sync_lock(&lock_path, "test-b", Duration::from_millis(50)).unwrap_err();
    assert!(err.contains("test-a"), "{err}");
    drop(g);
    let _g2 = acquire_head_sync_lock(&lock_path, "test-b", Duration::from_millis(200)).unwrap();

    let state = json!({
        "agents": [
            { "id": "stale", "online": false, "stale": true, "live_status": "stale", "working_on": "t0" },
            { "id": "idle", "online": true, "stale": false, "live_status": "idle", "working_on": null },
            { "id": "lead", "online": true, "stale": false, "live_status": "working", "working_on": "t1" }
        ]
    });
    assert_eq!(extract_busy_agents_from_state(&state), vec!["lead".to_string()]);
}

struct MockDetector(Arc<AtomicBool>);
impl UpdateDetector for MockDetector {
    fn kind(&self) -> &'static str {
        "mock"
    }
    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            if !self.0.load(Ordering::SeqCst) {
                return Ok(None);
            }
            Ok(Some(UpdateCandidate {
                source: "mock".into(),
                current_rev: Some("r1".into()),
                target_rev: "r2".into(),
                summary: None,
                metadata: json!({}),
            }))
        })
    }
}

struct MockUpdater(Arc<AtomicUsize>);
impl Updater for MockUpdater {
    fn kind(&self) -> &'static str {
        "mock"
    }
    fn apply<'a>(
        &'a self,
        candidate: &'a UpdateCandidate,
        _log_tx: mpsc::UnboundedSender<String>,
    ) -> UpdateFuture<'a, Result<UpdateOutcome, String>> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(UpdateOutcome::Applied {
                new_rev: candidate.target_rev.clone(),
                reload_target: None,
                restart_needed: true,
            })
        })
    }
}

struct MockReloader {
    busy: Arc<AtomicBool>,
    reloads: Arc<AtomicUsize>,
}
impl Autoreloader for MockReloader {
    fn kind(&self) -> &'static str {
        "mock"
    }
    fn is_busy(&self) -> UpdateFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async move {
            Ok(if self.busy.load(Ordering::SeqCst) { vec!["lead".into()] } else { Vec::new() })
        })
    }
    fn reload<'a>(&'a self, _outcome: &'a UpdateOutcome) -> UpdateFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.reloads.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

#[tokio::test]
async fn runner_skips_when_current_defers_when_busy_and_reloads_when_idle() {
    let available = Arc::new(AtomicBool::new(false));
    let busy = Arc::new(AtomicBool::new(false));
    let applies = Arc::new(AtomicUsize::new(0));
    let reloads = Arc::new(AtomicUsize::new(0));
    let runner = AutoUpdateRunner {
        detector: Box::new(MockDetector(Arc::clone(&available))),
        updater: Box::new(MockUpdater(Arc::clone(&applies))),
        autoreloader: Box::new(MockReloader {
            busy: Arc::clone(&busy),
            reloads: Arc::clone(&reloads),
        }),
        defer_when_busy: true,
    };

    let (tx, _rx) = mpsc::unbounded_channel();
    let r0 = runner.run_once(false, tx.clone()).await.unwrap();
    assert!(!r0.changed);
    assert_eq!(applies.load(Ordering::SeqCst), 0);

    available.store(true, Ordering::SeqCst);
    busy.store(true, Ordering::SeqCst);
    let r1 = runner.run_once(false, tx.clone()).await.unwrap();
    assert!(r1.changed && r1.deferred_busy);
    assert_eq!(applies.load(Ordering::SeqCst), 0);
    assert_eq!(reloads.load(Ordering::SeqCst), 0);

    busy.store(false, Ordering::SeqCst);
    let r2 = runner.run_once(false, tx).await.unwrap();
    assert!(r2.changed && !r2.deferred_busy && r2.reloaded);
    assert_eq!(applies.load(Ordering::SeqCst), 1);
    assert_eq!(reloads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn runner_rechecks_busy_after_apply_to_prevent_toctou_reload() {
    struct BusyFlippingUpdater {
        applies: Arc<AtomicUsize>,
        busy: Arc<AtomicBool>,
    }
    impl Updater for BusyFlippingUpdater {
        fn kind(&self) -> &'static str {
            "flipper"
        }
        fn apply<'a>(
            &'a self,
            candidate: &'a UpdateCandidate,
            _log_tx: mpsc::UnboundedSender<String>,
        ) -> UpdateFuture<'a, Result<UpdateOutcome, String>> {
            Box::pin(async move {
                self.applies.fetch_add(1, Ordering::SeqCst);
                // Simulate an agent becoming busy mid-build before reload.
                self.busy.store(true, Ordering::SeqCst);
                Ok(UpdateOutcome::Applied {
                    new_rev: candidate.target_rev.clone(),
                    reload_target: None,
                    restart_needed: true,
                })
            })
        }
    }

    let available = Arc::new(AtomicBool::new(true));
    let busy = Arc::new(AtomicBool::new(false));
    let applies = Arc::new(AtomicUsize::new(0));
    let reloads = Arc::new(AtomicUsize::new(0));
    let runner = AutoUpdateRunner {
        detector: Box::new(MockDetector(available)),
        updater: Box::new(BusyFlippingUpdater {
            applies: Arc::clone(&applies),
            busy: Arc::clone(&busy),
        }),
        autoreloader: Box::new(MockReloader { busy, reloads: Arc::clone(&reloads) }),
        defer_when_busy: true,
    };

    let (tx, _rx) = mpsc::unbounded_channel();
    let rep = runner.run_once(false, tx).await.unwrap();
    assert!(rep.changed);
    assert!(rep.deferred_busy);
    assert!(!rep.reloaded);
    assert_eq!(applies.load(Ordering::SeqCst), 1);
    assert_eq!(reloads.load(Ordering::SeqCst), 0);
}

#[test]
fn atomic_swap_and_rollback_reject_path_traversal_names() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("bin");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dst).unwrap();

    for bad in ["../evil", "/tmp/evil", "sub/bin", "..", ".", "", "foo.prev", "foo.failed"] {
        let e1 = atomic_swap_binaries(&src, &dst, &[bad.to_string()], false).unwrap_err();
        assert!(e1.contains("invalid binary name"), "swap accepted {bad}: {e1}");
        let e2 = rollback_binaries(&dst, &[bad.to_string()], false).unwrap_err();
        assert!(e2.contains("invalid binary name"), "rollback accepted {bad}: {e2}");
    }
}

#[tokio::test]
async fn async_flock_and_bounded_process_group_runner_work() {
    let tmp = tempfile::tempdir().unwrap();
    let lock_path = tmp.path().join("async.lock");
    let g = acquire_head_sync_lock_async(&lock_path, "holder-1", Duration::from_millis(200))
        .await
        .unwrap();
    let err = acquire_head_sync_lock_async(&lock_path, "holder-2", Duration::from_millis(60))
        .await
        .unwrap_err();
    assert!(err.contains("holder-1"), "{err}");
    drop(g);
    let _g2 = acquire_head_sync_lock_async(&lock_path, "holder-2", Duration::from_millis(200))
        .await
        .unwrap();

    // Output cap at 64 KiB.
    let spam_cmd = vec![
        "sh".to_string(),
        "-c".to_string(),
        "i=0; line='aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'; while [ $i -lt 2000 ]; do echo \"$line\"; i=$((i+1)); done".to_string(),
    ];
    let (code, out, _) =
        run_command_streaming_with_stdin(&spam_cmd, None, None, Duration::from_secs(10), None)
            .await
            .unwrap();
    assert_eq!(code, 0);
    assert!(out.len() <= MAX_CMD_CAPTURE_BYTES, "len={}", out.len());

    // Timeout kills the process group promptly.
    let slow_cmd = vec!["sh".to_string(), "-c".to_string(), "sleep 30 & wait".to_string()];
    let err =
        run_command_streaming_with_stdin(&slow_cmd, None, None, Duration::from_millis(120), None)
            .await
            .unwrap_err();
    assert!(err.contains("timed out"), "{err}");

    // Typed LockAcquireError::Busy + stale dead-PID lock file reclamation.
    let typed_lock = tmp.path().join("typed.lock");
    let held = acquire_head_sync_lock_status_async(
        &typed_lock,
        "active-audit",
        Duration::from_millis(200),
    )
    .await
    .unwrap();
    let busy_err =
        acquire_head_sync_lock_status_async(&typed_lock, "gate-waiter", Duration::from_millis(40))
            .await
            .unwrap_err();
    assert!(
        matches!(&busy_err, LockAcquireError::Busy { holder, .. } if holder.contains("active-audit")),
        "expected Busy with active-audit holder, got: {busy_err:?}"
    );
    drop(held);

    // Simulate a crashed process that left a dead PID banner behind in the lock file.
    std::fs::write(&typed_lock, "impromptu-demo-audit pid=999999999\n").unwrap();
    let _reclaimed = acquire_head_sync_lock_status_async(
        &typed_lock,
        "gate-reclaimer",
        Duration::from_millis(50),
    )
    .await
    .expect("stale/dead PID lock file without flock must be reclaimed immediately");
    let new_holder = std::fs::read_to_string(&typed_lock).unwrap();
    assert!(new_holder.contains("gate-reclaimer"), "{new_holder}");
}
