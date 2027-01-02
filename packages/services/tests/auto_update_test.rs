use impromptu_services::auto_update::{
    acquire_head_sync_lock, acquire_head_sync_lock_async, acquire_head_sync_lock_status_async,
    atomic_swap_binaries, build_catalog_snapshot_from_probe, build_detector, build_oss_pipeline,
    build_updater, extract_busy_agents_from_state, load_install_metadata, load_upgrade_config,
    rollback_binaries, run_command_streaming_with_stdin, AutoUpdateRunner, AutoreloadConfig,
    Autoreloader, BuildInfo, CatalogProbeInput, CommandDetector, DetectorConfig, DirWatchDetector,
    GitHubReleaseDetector, GitRepoDetector, InstallChannel, LockAcquireError,
    PrecompiledBinaryUpdater, UpdateCandidate, UpdateDetector, UpdateFuture, UpdateOutcome,
    UpdateSourceMode, Updater, UpdaterConfig, UpgradeConfig, VersionUpdateState,
    DEFAULT_GITHUB_API_BASE,
    DEFAULT_GITHUB_RELEASE_REPO, DEFAULT_RELEASE_BASE_URL, INSTALL_METADATA_FILENAME,
    MAX_CMD_CAPTURE_BYTES,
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

    git(&bare, &["init", "--bare", "-b", "main"]);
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
        running_version: "0.0.2757".into(),
        running_commit: None,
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
async fn git_repo_detector_reports_checkout_newer_than_running_build() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("skipping real git test: git binary unavailable in sandbox");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("upstream.git");
    let local = tmp.path().join("local");
    fs::create_dir_all(&bare).unwrap();
    fs::create_dir_all(&local).unwrap();
    git(&bare, &["init", "--bare", "-b", "main"]);
    git(&local, &["init", "-b", "main"]);
    let manifest = local.join("Cargo.toml");
    fs::write(&manifest, "[workspace.package]\nversion = \"0.0.2760\"\n").unwrap();
    git(&local, &["add", "."]);
    git(&local, &["commit", "-m", "sync 2760"]);
    git(&local, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(&local, &["push", "origin", "main"]);
    let head = git(&local, &["rev-parse", "HEAD"]);
    let det = |running: &str| GitRepoDetector {
        repo: local.clone(),
        remote: "origin".into(),
        branch: Some("main".into()),
        running_version: running.into(),
        running_commit: None,
    };

    // Checkout == upstream, but the running binary predates both.
    let cand = det("0.0.2757").probe().await.unwrap().expect("stale build must be reported");
    assert_eq!(cand.target_rev, head);
    let snap = build_catalog_snapshot_from_probe(
        &UpgradeConfig::default(),
        CatalogProbeInput {
            detector_channel: Some("git"),
            probed: true,
            candidate: Some(&cand),
            build_info: BuildInfo::default(),
            packages: Vec::new(),
            checked_at_ms: 1_000,
            read_only: false,
        },
    );
    assert_eq!(snap.server.status, VersionUpdateState::UpdateAvailable);
    assert_eq!(snap.server.current_version.as_deref(), Some("0.0.2757"));
    assert_eq!(snap.server.available_version.as_deref(), Some("0.0.2760"));

    // Same or newer running build stays up to date; versions compare numerically.
    assert!(det("0.0.2760").probe().await.unwrap().is_none());
    assert!(det("0.0.10000").probe().await.unwrap().is_none());

    // Same version, but built from an older commit of this history.
    fs::write(local.join("fix.txt"), "fix").unwrap();
    git(&local, &["add", "."]);
    git(&local, &["commit", "-m", "direct fix"]);
    git(&local, &["push", "origin", "main"]);
    let fixed = git(&local, &["rev-parse", "HEAD"]);
    let built_from = |commit: &str| GitRepoDetector {
        running_commit: Some(commit.into()),
        ..det("0.0.2760")
    };
    let cand = built_from(&head).probe().await.unwrap().expect("older commit must be reported");
    assert_eq!(cand.current_rev.as_deref(), Some(head.as_str()));
    assert_eq!(cand.target_rev, fixed);
    let snap = build_catalog_snapshot_from_probe(
        &UpgradeConfig::default(),
        CatalogProbeInput {
            detector_channel: Some("git"),
            probed: true,
            candidate: Some(&cand),
            build_info: BuildInfo::default(),
            packages: Vec::new(),
            checked_at_ms: 1_000,
            read_only: false,
        },
    );
    assert_eq!(snap.server.status, VersionUpdateState::UpdateAvailable);

    // The current commit (full or abbreviated) and commits outside this history are not updates.
    assert!(built_from(&fixed).probe().await.unwrap().is_none());
    assert!(built_from(&fixed[..12]).probe().await.unwrap().is_none());
    assert!(built_from("0123456789abcdef0123456789abcdef01234567").probe().await.unwrap().is_none());

    // An uncommitted version edit must not count as an update.
    fs::write(&manifest, "[workspace.package]\nversion = \"0.0.9999\"\n").unwrap();
    assert!(det("0.0.2760").probe().await.unwrap().is_none());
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

#[test]
fn github_release_detector_semver_filtering_and_scrubbing() {
    let eval = |payload: serde_json::Value, cur: &str| {
        let bytes = serde_json::to_vec(&payload).unwrap();
        GitHubReleaseDetector::evaluate_release_json(&bytes, DEFAULT_GITHUB_RELEASE_REPO, cur)
    };

    // Numeric semver ordering (not lexicographic): 0.0.10 > 0.0.9, 0.1.0 > 0.0.9999, 1.0.0 > 0.99.99.
    for (cur, tag, expected) in [
        ("0.0.9", "v0.0.10", Some("0.0.10")),
        ("0.0.10", "v0.0.9", None),
        ("0.0.10", "v0.0.10", None),
        ("0.0.1578", "v0.0.1580", Some("0.0.1580")),
        ("0.0.9999", "v0.1.0", Some("0.1.0")),
        ("0.99.99", "v1.0.0", Some("1.0.0")),
    ] {
        let res = eval(
            json!({
                "tag_name": tag,
                "name": format!("Impromptu {tag}"),
                "draft": false,
                "prerelease": false,
                "html_url": format!("https://github.com/danielsuo/impromptu/releases/tag/{tag}"),
            }),
            cur,
        )
        .unwrap();
        assert_eq!(
            res.as_ref().map(|c| c.target_rev.as_str()),
            expected,
            "cur={cur} tag={tag}"
        );
        if let Some(cand) = res {
            assert_eq!(cand.source, "github");
            assert_eq!(cand.current_rev.as_deref(), Some(cur));
            assert_eq!(cand.summary.as_deref(), Some(format!("Impromptu {tag}").as_str()));
            assert_eq!(cand.metadata["repo"], DEFAULT_GITHUB_RELEASE_REPO);
            assert_eq!(cand.metadata["tag_name"], tag);
            assert_eq!(
                cand.metadata["release_url"],
                format!("https://github.com/danielsuo/impromptu/releases/tag/{tag}")
            );
        }
    }

    // Drafts, prereleases, mobile-v*, and non-canonical tags are ignored cleanly.
    assert_eq!(
        eval(json!({"tag_name": "v9.0.0", "draft": true, "prerelease": false}), "0.0.1").unwrap(),
        None
    );
    assert_eq!(
        eval(json!({"tag_name": "v9.0.0", "draft": false, "prerelease": true}), "0.0.1").unwrap(),
        None
    );
    for ignored_tag in [
        "mobile-v9.0.0",
        "ios-v9.0.0",
        "v9.0.0-rc.1",
        "v9.0.0+build.1",
        "v0.0.09",
        "0.0.10",
        "v1.2",
        "v1.2.3.4",
        "v 0.0.10",
        "v1234567890.0.0",
        "v123456.123456.12345",
        "",
    ] {
        assert_eq!(
            eval(json!({"tag_name": ignored_tag}), "0.0.1").unwrap(),
            None,
            "expected ignored tag: {ignored_tag:?}"
        );
    }

    // Redundant release titles collapse to None; insecure html_url is dropped; secrets scrubbed.
    for redundant in ["", "   ", "v0.0.2", "0.0.2"] {
        let cand = eval(json!({"tag_name": "v0.0.2", "name": redundant}), "0.0.1")
            .unwrap()
            .unwrap();
        assert_eq!(cand.summary, None, "name={redundant:?}");
    }
    let scrubbed = eval(
        json!({
            "tag_name": "v0.0.2",
            "name": "Fix via https://alice@example.com/r key=sk-test-1234567890abcdef",
            "html_url": "http://insecure.example.com/r",
        }),
        "0.0.1",
    )
    .unwrap()
    .unwrap();
    let sum = scrubbed.summary.unwrap();
    assert!(!sum.contains("alice@") && !sum.contains("sk-test-1234567890abcdef"), "{sum}");
    assert!(scrubbed.metadata["release_url"].is_null());

    // Malformed JSON and non-canonical current_version fail closed.
    assert!(
        GitHubReleaseDetector::evaluate_release_json(b"{not-json", DEFAULT_GITHUB_RELEASE_REPO, "0.0.1")
            .is_err()
    );
    assert!(eval(json!({"tag_name": "v0.0.2"}), "not-semver").is_err());

    // Direct parse_canonical_semver / set_build_version boundary checks (non-canonical ignored).
    use impromptu_services::auto_update::{build_version, parse_canonical_semver, set_build_version};
    assert_eq!(parse_canonical_semver(" 0.0.1582 \n"), Some("0.0.1582"));
    assert_eq!(parse_canonical_semver("123456.12345.12345"), Some("123456.12345.12345"));
    for bad in ["", "v0.0.1", "0.0.01", "0.1", "0.1.2.3", "0.1.2-rc.1", "1234567890.0.0", "123456.123456.12345"] {
        assert_eq!(parse_canonical_semver(bad), None, "bad={bad:?}");
    }
    let before = build_version();
    set_build_version(None);
    set_build_version(Some(""));
    set_build_version(Some("v9.9.9-invalid"));
    assert_eq!(build_version(), before);
}

#[test]
fn github_release_detector_endpoint_and_config_validation() {
    let def = GitHubReleaseDetector::new(DEFAULT_GITHUB_RELEASE_REPO).unwrap();
    assert_eq!(
        def.endpoint_url(),
        Some("https://api.github.com/repos/danielsuo/impromptu/releases/latest")
    );
    assert_eq!(def.kind(), "github_release");
    assert_eq!(def.channel(), "github");
    assert_eq!(
        GitHubReleaseDetector::with_api_base("acme/my.repo", "https://ghe.example.com/api/v3/")
            .unwrap()
            .endpoint_url(),
        Some("https://ghe.example.com/api/v3/repos/acme/my.repo/releases/latest")
    );
    assert!(GitHubReleaseDetector::with_api_base("acme/repo", "http://127.0.0.1:18080").is_ok());

    for bad_repo in ["", "acme", "acme/", "/repo", "a/b/c", "../repo", "acme/..", "acme/r?x=1"] {
        assert!(
            GitHubReleaseDetector::new(bad_repo).is_err(),
            "expected invalid repo: {bad_repo:?}"
        );
    }
    for bad_base in [
        "",
        "http://api.github.com",
        "https://user:pass@api.github.com",
        "https://api.github.com?foo=1",
        "https://api.github.com#frag",
        "https://127.0.0.1:8443",
        "https://169.254.169.254",
        "http://127.0.0.1:0",
        "ftp://api.github.com",
    ] {
        assert!(
            GitHubReleaseDetector::with_api_base(DEFAULT_GITHUB_RELEASE_REPO, bad_base).is_err(),
            "expected invalid api_base: {bad_base:?}"
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    let ok_cfg = tmp.path().join("ok.toml");
    fs::write(&ok_cfg, "[upgrade.detector]\nkind = \"github_release\"\n").unwrap();
    let parsed = load_upgrade_config(Some(&ok_cfg)).unwrap();
    assert_eq!(
        parsed.detector,
        Some(DetectorConfig::GithubRelease {
            repo: DEFAULT_GITHUB_RELEASE_REPO.into(),
            api_base: DEFAULT_GITHUB_API_BASE.into(),
            poll_secs: 600,
        })
    );
    let built = build_detector(&parsed).unwrap();
    assert_eq!(built.channel(), "github");
    assert!(built.current_version().is_some());

    let bad_cfg = tmp.path().join("bad.toml");
    fs::write(
        &bad_cfg,
        "[upgrade.detector]\nkind = \"timer\"\n[upgrade.detector.inner]\nkind = \"github_release\"\napi_base = \"http://example.com\"\n",
    )
    .unwrap();
    assert!(load_upgrade_config(Some(&bad_cfg)).is_err());
}

#[tokio::test]
async fn install_metadata_wires_release_and_head_channels_and_switching() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let meta_path = tmp.path().join(INSTALL_METADATA_FILENAME);
    fs::write(&cfg_path, "[ui]\nport = 7700\n").unwrap();

    // Absent install.toml leaves detector unconfigured.
    assert!(load_install_metadata(&meta_path).unwrap().is_none());
    let base = load_upgrade_config(Some(&cfg_path)).unwrap();
    assert!(base.detector.is_none());
    assert!(base.updater.is_none());

    // channel = "release" tracks GitHub Releases and never configures a git/source updater.
    fs::write(
        &meta_path,
        format!(
            "channel = \"release\"\nrepo = \"{DEFAULT_GITHUB_RELEASE_REPO}\"\ninstall_dir = \"/opt/imp/bin\"\nversion = \"v0.4.1\"\nrelease_base_url = \"{DEFAULT_RELEASE_BASE_URL}\"\n"
        ),
    )
    .unwrap();
    let rel_meta = load_install_metadata(&meta_path).unwrap().unwrap();
    assert_eq!(rel_meta.channel, InstallChannel::Release);
    let rel_cfg = load_upgrade_config(Some(&cfg_path)).unwrap();
    assert_eq!(rel_cfg.channel, "release");
    assert_eq!(
        rel_cfg.release_base_url.as_deref(),
        Some(DEFAULT_RELEASE_BASE_URL)
    );
    assert_eq!(
        rel_cfg.detector,
        Some(DetectorConfig::GithubRelease {
            repo: DEFAULT_GITHUB_RELEASE_REPO.into(),
            api_base: DEFAULT_GITHUB_API_BASE.into(),
            poll_secs: 600,
        })
    );
    assert!(rel_cfg.updater.is_none());
    assert!(build_updater(&rel_cfg).is_none());
    let rel_det = build_detector(&rel_cfg).unwrap();
    assert_eq!(rel_det.channel(), "github");
    let rel_snap = build_catalog_snapshot_from_probe(
        &rel_cfg,
        CatalogProbeInput {
            detector_channel: Some(rel_det.channel()),
            probed: true,
            candidate: None,
            build_info: BuildInfo::default(),
            packages: Vec::new(),
            checked_at_ms: 1_000,
            read_only: false,
        },
    );
    assert_eq!(rel_snap.mode, UpdateSourceMode::ReleaseArtifact);
    assert!(rel_snap.server.configured);
    assert!(!rel_snap.server.can_apply);

    // Release pipeline must not falsely claim Applied via NoopUpdater or run git pull.
    let rel_pipe = build_oss_pipeline(&rel_cfg).unwrap();
    assert_eq!(rel_pipe.updater.kind(), "manual_release");
    let (tx, _rx) = mpsc::unbounded_channel();
    let dummy_cand = UpdateCandidate {
        source: "github".into(),
        current_rev: Some("0.4.1".into()),
        target_rev: "0.4.2".into(),
        summary: None,
        metadata: json!(null),
    };
    let err = rel_pipe.updater.apply(&dummy_cand, tx).await.unwrap_err();
    assert!(err.contains("install.sh --release"), "unexpected err: {err}");

    // Switch to channel = "head" with managed source_dir (default git_url).
    let src_dir = tmp.path().join("src");
    let bin_dir = tmp.path().join("bin");
    fs::write(
        &meta_path,
        format!(
            "channel = \"head\"\nrepo = \"{DEFAULT_GITHUB_RELEASE_REPO}\"\ninstall_dir = \"{}\"\nsource_dir = \"{}\"\nremote = \"origin\"\nbranch = \"main\"\n",
            bin_dir.display(),
            src_dir.display()
        ),
    )
    .unwrap();
    let head_cfg = load_upgrade_config(Some(&cfg_path)).unwrap();
    assert_eq!(head_cfg.channel, "head");
    assert_eq!(
        head_cfg.detector,
        Some(DetectorConfig::Git {
            repo: src_dir.clone(),
            remote: "origin".into(),
            branch: Some("main".into()),
            poll_secs: 600,
        })
    );
    assert_eq!(build_detector(&head_cfg).unwrap().channel(), "git");
    match head_cfg.updater.as_ref() {
        Some(UpdaterConfig::SourceBuild {
            argv,
            workdir,
            reload_target,
            ..
        }) => {
            assert_eq!(
                argv,
                &vec![
                    "sh".to_string(),
                    src_dir.join("install.sh").display().to_string(),
                    "--head".to_string(),
                    "--src-dir".to_string(),
                    src_dir.display().to_string(),
                    "--install-dir".to_string(),
                    bin_dir.display().to_string(),
                    "--no-modify-path".to_string(),
                    "--no-setup".to_string(),
                    "--yes".to_string(),
                ]
            );
            assert_eq!(workdir.as_deref(), Some(src_dir.as_path()));
            assert_eq!(reload_target.as_deref(), Some(bin_dir.join("imp").as_path()));
        }
        other => panic!("expected SourceBuild updater, got {other:?}"),
    }

    // Custom git_url is forwarded via env IMP_GIT_URL without embedding secrets.
    fs::write(
        &meta_path,
        format!(
            "channel = \"head\"\nsource_dir = \"{}\"\ngit_url = \"file:///tmp/upstream.git\"\n",
            src_dir.display()
        ),
    )
    .unwrap();
    let custom_cfg = load_upgrade_config(Some(&cfg_path)).unwrap();
    match custom_cfg.updater.as_ref() {
        Some(UpdaterConfig::SourceBuild { argv, .. }) => {
            assert_eq!(argv[0], "env");
            assert_eq!(argv[1], "IMP_GIT_URL=file:///tmp/upstream.git");
            assert_eq!(argv[2], "sh");
        }
        other => panic!("expected SourceBuild updater, got {other:?}"),
    }

    // Tarball-only head install (no source_dir) clears stale release detector cleanly.
    fs::write(&meta_path, "channel = \"head\"\n").unwrap();
    let tar_cfg = load_upgrade_config(Some(&cfg_path)).unwrap();
    assert_eq!(tar_cfg.channel, "head");
    assert!(tar_cfg.detector.is_none());
    assert!(tar_cfg.updater.is_none());

    // Switch back to release even when config.toml is absent.
    fs::remove_file(&cfg_path).unwrap();
    fs::write(&meta_path, "channel = \"release\"\n").unwrap();
    let back_cfg = load_upgrade_config(Some(&cfg_path)).unwrap();
    assert_eq!(back_cfg.channel, "release");
    assert!(matches!(
        back_cfg.detector,
        Some(DetectorConfig::GithubRelease { .. })
    ));
    assert!(back_cfg.updater.is_none());
}

#[test]
fn install_metadata_respects_explicit_config_and_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let meta_path = tmp.path().join(INSTALL_METADATA_FILENAME);

    fs::write(
        &meta_path,
        "channel = \"head\"\nsource_dir = \"/opt/imp/src\"\nremote = \"origin\"\nbranch = \"main\"\n",
    )
    .unwrap();

    // Explicit detector + channel win and never inherit head's SourceBuild updater.
    fs::write(
        &cfg_path,
        "[upgrade]\nchannel = \"canary\"\n[upgrade.detector]\nkind = \"github_release\"\n",
    )
    .unwrap();
    let explicit = load_upgrade_config(Some(&cfg_path)).unwrap();
    assert_eq!(explicit.channel, "canary");
    assert!(matches!(
        explicit.detector,
        Some(DetectorConfig::GithubRelease { .. })
    ));
    assert!(explicit.updater.is_none());

    // Explicit check_cmd also suppresses install.toml detector/updater.
    fs::write(
        &cfg_path,
        "[upgrade]\ncheck_cmd = [\"echo\", \"{}\"]\n",
    )
    .unwrap();
    let legacy = load_upgrade_config(Some(&cfg_path)).unwrap();
    assert!(legacy.detector.is_none());
    assert!(legacy.updater.is_none());

    // Explicit mode = "release_artifact" ignores head install.toml completely.
    fs::write(
        &cfg_path,
        "[upgrade]\nmode = \"release_artifact\"\nallow_source_build = false\n",
    )
    .unwrap();
    let cloud = load_upgrade_config(Some(&cfg_path)).unwrap();
    assert_eq!(cloud.channel, "stable");
    assert!(cloud.detector.is_none());
    assert!(cloud.updater.is_none());

    // Explicit allow_source_build = false keeps head detector but omits SourceBuild updater.
    fs::write(&cfg_path, "[upgrade]\nallow_source_build = false\n").unwrap();
    let no_build = load_upgrade_config(Some(&cfg_path)).unwrap();
    assert!(matches!(no_build.detector, Some(DetectorConfig::Git { .. })));
    assert!(no_build.updater.is_none());

    // Explicit channel = "release" overrides head install.toml without inheriting Git/SourceBuild.
    fs::write(&cfg_path, "[upgrade]\nchannel = \"release\"\n").unwrap();
    let rel_override = load_upgrade_config(Some(&cfg_path)).unwrap();
    assert_eq!(rel_override.channel, "release");
    assert!(rel_override.detector.is_none(), "got {:?}", rel_override.detector);
    assert!(rel_override.updater.is_none(), "got {:?}", rel_override.updater);

    // Explicit channel = "head" overrides release install.toml without inheriting GithubRelease.
    fs::write(&meta_path, "channel = \"release\"\n").unwrap();
    fs::write(&cfg_path, "[upgrade]\nchannel = \"head\"\n").unwrap();
    let head_override = load_upgrade_config(Some(&cfg_path)).unwrap();
    assert_eq!(head_override.channel, "head");
    assert!(head_override.detector.is_none(), "got {:?}", head_override.detector);
    assert!(head_override.updater.is_none(), "got {:?}", head_override.updater);

    // Fail-closed validation on malformed/unsafe install.toml files.
    fs::write(&cfg_path, "").unwrap();
    for bad in [
        "not = [valid toml",
        "channel = \"nightly\"\n",
        "channel = \"release\"\napply_cmd = [\"rm\", \"-rf\", \"/\"]\n",
        "channel = \"head\"\nsource_dir = \"relative/src\"\n",
        "channel = \"head\"\ninstall_dir = \"relative/bin\"\n",
        "channel = \"head\"\nsource_dir = \"/opt/src\"\nremote = \"--upload-pack=evil\"\n",
        "channel = \"head\"\nsource_dir = \"/opt/src\"\nremote = \"\"\n",
        "channel = \"head\"\nsource_dir = \"/opt/src\"\nbranch = \"--evil\"\n",
        "channel = \"head\"\nsource_dir = \"/opt/src\"\nbranch = \"   \"\n",
        "channel = \"head\"\nsource_dir = \"/opt/src\"\ngit_url = \"https://user:pass@github.com/a/b.git\"\n",
        "channel = \"head\"\nsource_dir = \"/opt/src\"\ngit_url = \"http://github.com/a/b.git\"\n",
        "channel = \"head\"\nsource_dir = \"/opt/src\"\ngit_url = \"ext::sh -c id\"\n",
        "channel = \"head\"\nsource_dir = \"/opt/src\"\ngit_url = \"file://evil.example/repo.git\"\n",
        "channel = \"release\"\nrelease_base_url = \"http://example.com/releases\"\n",
    ] {
        fs::write(&meta_path, bad).unwrap();
        assert!(
            load_upgrade_config(Some(&cfg_path)).is_err(),
            "expected install.toml rejection for: {bad:?}"
        );
    }

    // Oversized install.toml fails closed.
    let oversized = format!("channel = \"release\"\n# {}\n", "a".repeat(20_000));
    fs::write(&meta_path, oversized).unwrap();
    assert!(load_upgrade_config(Some(&cfg_path)).is_err());

    // Symlinked install.toml fails closed on Unix.
    #[cfg(unix)]
    {
        fs::remove_file(&meta_path).unwrap();
        let target = tmp.path().join("real_install.toml");
        fs::write(&target, "channel = \"release\"\n").unwrap();
        std::os::unix::fs::symlink(&target, &meta_path).unwrap();
        assert!(load_upgrade_config(Some(&cfg_path)).is_err());
    }

    // DetectorConfig::Git option injection in config.toml fails closed.
    fs::remove_file(&meta_path).unwrap();
    fs::write(
        &cfg_path,
        "[upgrade.detector]\nkind = \"git\"\nrepo = \"/tmp/r\"\nremote = \"--upload-pack=evil\"\n",
    )
    .unwrap();
    assert!(load_upgrade_config(Some(&cfg_path)).is_err());
}

#[tokio::test]
async fn install_metadata_head_detector_probes_origin_main_multi_commit_delta() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("skipping real git test: git binary unavailable in sandbox");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("upstream.git");
    let seed = tmp.path().join("seed");
    let managed = tmp.path().join("managed_src");
    let cfg_dir = tmp.path().join("cfg");
    fs::create_dir_all(&bare).unwrap();
    fs::create_dir_all(&seed).unwrap();
    fs::create_dir_all(&cfg_dir).unwrap();

    git(&bare, &["init", "--bare", "-b", "main"]);
    git(&seed, &["init", "-b", "main"]);
    fs::write(seed.join("README.md"), "c1\n").unwrap();
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-m", "docs: initial"]);
    git(&seed, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(&seed, &["push", "origin", "main"]);
    git(
        tmp.path(),
        &["clone", "--branch", "main", "--", bare.to_str().unwrap(), managed.to_str().unwrap()],
    );
    let initial_sha = git(&managed, &["rev-parse", "HEAD"]);

    let cfg_path = cfg_dir.join("config.toml");
    fs::write(&cfg_path, "[ui]\nport = 7700\n").unwrap();
    fs::write(
        cfg_dir.join(INSTALL_METADATA_FILENAME),
        format!(
            "channel = \"head\"\nsource_dir = \"{}\"\nremote = \"origin\"\nbranch = \"main\"\ngit_url = \"file://{}\"\n",
            managed.display(),
            bare.display()
        ),
    )
    .unwrap();

    let cfg = load_upgrade_config(Some(&cfg_path)).unwrap();
    let det = build_detector(&cfg).unwrap();
    assert!(det.probe().await.unwrap().is_none());

    fs::write(seed.join("README.md"), "c2\n").unwrap();
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-m", "feat: second commit"]);
    fs::write(seed.join("README.md"), "c3\n").unwrap();
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-m", "fix: third commit"]);
    let target_sha = git(&seed, &["rev-parse", "HEAD"]);
    git(&seed, &["push", "origin", "main"]);

    let cand = det.probe().await.unwrap().expect("expected head update");
    assert_eq!(cand.source, "git");
    assert_eq!(cand.current_rev.as_deref(), Some(initial_sha.as_str()));
    assert_eq!(cand.target_rev, target_sha);
    assert_eq!(
        cand.metadata.get("total_pending_count").and_then(|v| v.as_u64()),
        Some(2)
    );
    assert_eq!(
        cand.metadata
            .get("pending_changes")
            .and_then(|v| v.as_array())
            .map(Vec::len),
        Some(2)
    );
    // Probe fetches objects for delta calculation without advancing local HEAD.
    assert_eq!(git(&managed, &["rev-parse", "HEAD"]), initial_sha);

    let snap = build_catalog_snapshot_from_probe(
        &cfg,
        CatalogProbeInput {
            detector_channel: Some(det.channel()),
            probed: true,
            candidate: Some(&cand),
            build_info: BuildInfo::default(),
            packages: Vec::new(),
            checked_at_ms: 2_000,
            read_only: false,
        },
    );
    assert_eq!(snap.mode, UpdateSourceMode::SourceCheckout);
    assert!(snap.server.can_apply);
    assert_eq!(snap.server.total_pending_count, Some(2));
}
