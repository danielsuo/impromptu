//! Behavioral tests for `plugins/flywheel`:
//! - leaf-mergeable `[flywheel]` config & strict boundary validation,
//! - fail-closed `store.commit.before` `LandingGate`,
//! - automatic `store.commit.after` & on-demand `flywheel_cleanup` / `flywheel/cleanup` RPC,
//! - bundled skills discovery & relative-link integrity.

use impromptu_core::plugin::load_specs_from_paths;
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::Context;
use impromptu_flywheel::{
    run_plugin_io_with_env, run_plugin_io_with_store, run_store_cleanup, sanitize_slug,
    sync_store_channel, task_root_message_id, ui_assets::RepoChangedFile, ActivePrepState,
    BatchTier, CandidatePrepOutcome, ChannelPopulator, ChannelSyncReq, CleanupReq, DiffRangeResult,
    FlywheelConfig, HeadRebaseOutcome, IntegrationPrepReceipt, IntegrationWorkspaceOps,
    LandingGate, MergeTrainState, PreSubmitCheckScope, PromoteCmdError, PromoteRunner,
    PromoteStepOutcome, PromoteTrain, PromoteTrainState, ShellIntegrationWorkspaceOps,
    StackCandidateOutcome, SubmitOutcome, SubmitRunner, VerifyStackOutcome, WorkspaceCleaner,
    WorkspaceMode, DEFAULT_REQUIRED_APPROVALS, DEFAULT_STALE_TTL_SECS, EVENT_BATCH_ASSEMBLED,
    EVENT_BATCH_PEELED, EVENT_BATCH_PROMOTED, EVENT_BATCH_SUBMITTED, EVENT_BATCH_VERIFIED,
    FLYWHEEL_CHANNEL, FLYWHEEL_CHANNEL_NODE_ID, FLYWHEEL_CHANNEL_TAG, FLYWHEEL_PLUGIN_TOML,
    METHOD_FLYWHEEL_CHANNEL_SYNC, METHOD_FLYWHEEL_CLEANUP, STATE_MERGE_TRAIN_KEY,
    STATE_PROMOTE_TRAIN_KEY, TAG_FLYWHEEL_TASK_ROOT, TAG_PLUGIN_CHANNEL,
};
use impromptu_store::{
    human_caller, Caller, CommitError, CommitOp, Handle, MemoryBackend, Node, NodePutReq,
    ProtectedWrites, Store, StoreBackend, StoreHooks,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::BufReader;

fn store_with_flywheel(config: FlywheelConfig) -> Store {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut hooks_ctx = Context::new();
    hooks_ctx.install(&LandingGate::new(config.clone())).unwrap();
    hooks_ctx.install(&WorkspaceCleaner::new(config)).unwrap();
    let hooks = StoreHooks::new("default", backend.clone(), hooks_ctx).unwrap();
    Store::from_backend_unhooked(backend).with_hooks(hooks)
}

fn git_available() -> bool {
    Command::new("git").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn init_workspaces_for_cleanup(base: &Path) -> (PathBuf, PathBuf, PathBuf, bool) {
    if git_available() {
        let origin = base.join("repo");
        let ws_root = base.join("worktrees");
        fs::create_dir_all(&origin).unwrap();
        fs::create_dir_all(&ws_root).unwrap();

        let run = |dir: &Path, args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .expect("spawn git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        run(&origin, &["init", "-q"]);
        fs::write(origin.join("README.md"), "hello\n").unwrap();
        run(&origin, &["add", "README.md"]);
        run(&origin, &["commit", "-q", "-m", "init"]);

        let clean_wt = ws_root.join("task-clean");
        let dirty_wt = ws_root.join("task-dirty");
        run(&origin, &["worktree", "add", "-q", "-b", "br-clean", clean_wt.to_str().unwrap()]);
        run(&origin, &["worktree", "add", "-q", "-b", "br-dirty", dirty_wt.to_str().unwrap()]);
        fs::write(dirty_wt.join("untracked.txt"), "unsaved work\n").unwrap();

        (ws_root, clean_wt, dirty_wt, true)
    } else {
        // Hermetic fallback (e.g. Forge sandboxes without `git` on PATH): exercise the
        // `WorkspaceMode::Custom` status_cmd/remove_cmd contract against real directories.
        let ws_root = base.join("worktrees");
        let clean_wt = ws_root.join("task-clean");
        let dirty_wt = ws_root.join("task-dirty");
        fs::create_dir_all(&clean_wt).unwrap();
        fs::create_dir_all(&dirty_wt).unwrap();
        fs::write(dirty_wt.join("untracked.txt"), "unsaved work\n").unwrap();
        (ws_root, clean_wt, dirty_wt, false)
    }
}

#[test]
fn flywheel_config_leaf_merge_preserves_siblings_and_validates_strictly() {
    let default_cfg = FlywheelConfig::default();
    assert!(default_cfg.enabled);
    assert!(default_cfg.show_in_chat);
    assert!(default_cfg.require_submitted_on_done);
    assert!(!default_cfg.effective_require_dev_gate());
    assert!(!default_cfg.should_enforce_dev_gate());
    assert_eq!(default_cfg.default_required_approvals, DEFAULT_REQUIRED_APPROVALS);
    assert_eq!(default_cfg.workspace.mode, WorkspaceMode::Worktree);
    assert_eq!(default_cfg.workspace.stale_ttl_secs, DEFAULT_STALE_TTL_SECS);
    assert!(default_cfg.cleanup.preserve_dirty);

    // Overriding one leaf in `promotion` and one leaf in `workspace` preserves all sibling defaults
    // and flips `effective_require_dev_gate()` to `true` automatically.
    let base_layer = json!({
        "workspace": { "mode": "custom" },
        "verify": { "fast_cmd": ["cargo", "check"] }
    });
    let overlay_layer = json!({
        "promotion": { "dev_url": "http://127.0.0.1:7701" }
    });
    let merged = FlywheelConfig::from_merged_layers(&[&base_layer, &overlay_layer])
        .expect("leaf-merged flywheel config");
    assert_eq!(merged.workspace.mode, WorkspaceMode::Custom);
    assert_eq!(merged.workspace.stale_ttl_secs, DEFAULT_STALE_TTL_SECS);
    assert_eq!(merged.verify.fast_cmd, Some(vec!["cargo".into(), "check".into()]));
    assert_eq!(merged.verify.test_cmd, None);
    assert_eq!(merged.promotion.dev_url.as_deref(), Some("http://127.0.0.1:7701"));
    assert!(merged.effective_require_dev_gate());
    assert!(merged.should_enforce_dev_gate());
    assert!(merged.cleanup.reap_ephemeral_workers);
    assert!(merged.cleanup.remove_clean_workspaces);
    assert!(merged.cleanup.prune_tmp_dirs);
    assert!(merged.cleanup.preserve_dirty);

    // Strict validation rejects unknown keys, empty cmd arrays, bad URLs, unsafe roots, bad slugs.
    assert!(FlywheelConfig::from_value(&json!({ "unknown_key": true })).is_err());
    assert!(FlywheelConfig::from_value(&json!({ "verify": { "fast_cmd": [] } })).is_err());
    assert!(
        FlywheelConfig::from_value(&json!({ "promotion": { "dev_url": "ftp://bad" } })).is_err()
    );
    assert!(FlywheelConfig::from_value(&json!({ "workspace": { "root": "/" } })).is_err());
    assert!(
        FlywheelConfig::from_value(&json!({ "cleanup": { "tmp_prefixes": ["/tmp"] } })).is_err()
    );
    assert!(sanitize_slug("task_id", "../escape").is_err());
    assert!(sanitize_slug("task_id", "task-1; rm -rf /").is_err());
    assert_eq!(sanitize_slug("task_id", "task-6328").unwrap(), "task-6328");
}

#[test]
fn landing_gate_blocks_unsubmitted_pending_cl_and_missing_dev_gate_and_allows_exemptions() {
    let mut cfg = FlywheelConfig::default();
    cfg.promotion.dev_url = Some("http://127.0.0.1:7701".to_string());
    let store = store_with_flywheel(cfg);
    let caller = Caller::new("agent:lead");

    // 1. Create a code task with `pending_cl` in `status:in_progress`.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-3".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({ "title": "Fix bug", "pending_cl": "10042" }),
                expected_version: None,
            },
        )
        .unwrap();

    // Closing `task-3` as `status:done` while `pending_cl` has no `submitted_cl` MUST fail closed.
    let err = store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::RemoveTags {
                    id: "task-3".into(),
                    tags: vec!["status:in_progress".into()],
                    actor: caller.principal.clone(),
                },
                CommitOp::AddTags {
                    id: "task-3".into(),
                    tags: vec!["status:done".into()],
                    actor: caller.principal.clone(),
                },
            ],
        )
        .expect_err("unsubmitted pending_cl must be vetoed on status:done");
    assert!(
        err.to_string().contains("no verified submitted_cl")
            && err.to_string().contains("submit -> dev gate -> promote -> done"),
        "unexpected error: {err}"
    );

    // Stripping `pending_cl` in the same commit without `submitted_cl` MUST also fail closed.
    let err_strip = store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::PutNode {
                    owner: "agent:worker1".into(),
                    id: Some("task-3".into()),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({ "title": "Fix bug" }),
                },
                CommitOp::RemoveTags {
                    id: "task-3".into(),
                    tags: vec!["status:in_progress".into()],
                    actor: caller.principal.clone(),
                },
            ],
        )
        .expect_err("stripping pending_cl without submitted_cl must be vetoed");
    assert!(err_strip.to_string().contains("no verified submitted_cl"), "{err_strip}");

    // Setting `submitted_cl` WITHOUT `dev_verified` while `dev_url` is set MUST fail closed.
    let err_dev = store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::PutNode {
                    owner: "agent:worker1".into(),
                    id: Some("task-3".into()),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({
                        "title": "Fix bug",
                        "pending_cl": "10042",
                        "submitted_cl": 10042u64
                    }),
                },
                CommitOp::RemoveTags {
                    id: "task-3".into(),
                    tags: vec!["status:in_progress".into()],
                    actor: caller.principal.clone(),
                },
            ],
        )
        .expect_err("missing dev_verified must be vetoed when dev_url is configured");
    assert!(err_dev.to_string().contains("missing dev_verified receipt"), "{err_dev}");

    // Stale `dev_verified_cl < submitted_cl` MUST fail closed.
    let err_stale = store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::PutNode {
                    owner: "agent:worker1".into(),
                    id: Some("task-3".into()),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({
                        "title": "Fix bug",
                        "pending_cl": "10042",
                        "submitted_cl": 10042u64,
                        "dev_verified_cl": 10001u64
                    }),
                },
                CommitOp::RemoveTags {
                    id: "task-3".into(),
                    tags: vec!["status:in_progress".into()],
                    actor: caller.principal.clone(),
                },
            ],
        )
        .expect_err("stale dev_verified_cl must be vetoed");
    assert!(err_stale.to_string().contains("missing dev_verified receipt"), "{err_stale}");

    // Setting `submitted_cl` + valid `dev_verified` MUST succeed!
    store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::PutNode {
                    owner: "agent:worker1".into(),
                    id: Some("task-3".into()),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({
                        "title": "Fix bug",
                        "pending_cl": "10042",
                        "submitted_cl": 10042u64,
                        "dev_verified": { "build_cl": 10042u64, "ok": true }
                    }),
                },
                CommitOp::RemoveTags {
                    id: "task-3".into(),
                    tags: vec!["status:in_progress".into()],
                    actor: caller.principal.clone(),
                },
            ],
        )
        .expect("submitted_cl + dev_verified must pass landing_gate");

    // 2. `hold_pending` tag cleanly bypasses both gates.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-hold".into()),
                tags: vec!["task".into(), "status:done".into(), "hold_pending".into()],
                body: json!({ "title": "Hold CL", "pending_cl": "999" }),
                expected_version: None,
            },
        )
        .expect("hold_pending must pass landing_gate");

    // 3. `resolution = "already_shipped"` cleanly bypasses both gates.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-shipped".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "title": "Already landed", "pending_cl": "888", "resolution": "already_shipped" }),
                expected_version: None,
            },
        )
        .expect("already_shipped must pass landing_gate");

    // 4. Non-code task cleanly passes even when dev_url is configured.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-noncode".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "title": "Answer user question" }),
                expected_version: None,
            },
        )
        .expect("non-code task must pass landing_gate");
}

#[test]
fn landing_gate_runs_verify_submitted_cmd_with_env_vars_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("verify_cl.sh");
    fs::write(
        &script,
        "#!/bin/sh\n[ \"$FLYWHEEL_SUBMITTED_CL\" = \"123456\" ] && [ \"$FLYWHEEL_TASK_ID\" = \"task-v\" ]\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut cfg = FlywheelConfig::default();
    cfg.landing.verify_submitted_cmd = Some(vec![script.to_string_lossy().into_owned()]);
    let store = store_with_flywheel(cfg);
    let caller = Caller::new("agent:lead");

    // Wrong submitted_cl fails verification.
    let err = store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-v".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "pending_cl": "999999", "submitted_cl": "999999" }),
                expected_version: None,
            },
        )
        .expect_err("failed verify_submitted_cmd must veto");
    assert!(err.to_string().contains("failed verification"), "{err}");

    // Matching submitted_cl passes verification.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-v".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "pending_cl": "123456", "submitted_cl": "123456" }),
                expected_version: None,
            },
        )
        .expect("verified submitted_cl must pass");
}

#[tokio::test]
async fn cleanup_removes_clean_worktree_and_tmp_and_reaps_ephemeral_while_preserving_dirty_and_standing(
) {
    let tmp = tempfile::tempdir().unwrap();
    let (ws_root, clean_wt, dirty_wt, used_git) = init_workspaces_for_cleanup(tmp.path());

    // Scratch dirs under configured tmp_prefix.
    let tmp_prefix_base = tmp.path().join("scratch");
    fs::create_dir_all(&tmp_prefix_base).unwrap();
    let tmp_prefix = format!("{}/imp-task-", tmp_prefix_base.display());

    let scratch_closed = tmp_prefix_base.join("imp-task-task-clean");
    let scratch_live_pid = tmp_prefix_base.join("imp-task-task-dirty");
    let scratch_active = tmp_prefix_base.join("imp-task-task-active");
    fs::create_dir_all(&scratch_closed).unwrap();
    fs::create_dir_all(&scratch_live_pid).unwrap();
    fs::create_dir_all(&scratch_active).unwrap();
    // Write current process PID into `scratch_live_pid/.pid` so it MUST be preserved!
    fs::write(scratch_live_pid.join(".pid"), format!("{}\n", std::process::id())).unwrap();

    // Symlink inside ws_root pointing outside MUST be refused.
    let outside_dir = tmp.path().join("outside-keep");
    fs::create_dir_all(&outside_dir).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_dir, ws_root.join("task-sym")).unwrap();

    let mut cfg = FlywheelConfig::default();
    cfg.workspace.root = Some(ws_root.to_string_lossy().into_owned());
    if !used_git {
        cfg.workspace.mode = WorkspaceMode::Custom;
        cfg.workspace.status_cmd = Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            "test -f \"$FLYWHEEL_WORKSPACE_PATH/untracked.txt\" && echo dirty || true".into(),
        ]);
        cfg.workspace.remove_cmd =
            Some(vec!["/bin/sh".into(), "-c".into(), "rm -rf \"$FLYWHEEL_WORKSPACE_PATH\"".into()]);
    }
    cfg.cleanup.tmp_prefixes = vec![tmp_prefix];
    cfg.cleanup.tmp_grace_secs = 0;

    let store = store_with_flywheel(cfg.clone());
    let caller = Caller::new("agent:lead");

    // Seed standing workers (`lead`, `reviewer`, `worker1`) and ephemeral workers (`eph-done`, `eph-busy`).
    for (id, tags) in [
        ("agent:lead", vec!["actor", "agent", "standing", "role:lead"]),
        ("agent:reviewer", vec!["actor", "agent", "standing", "role:reviewer"]),
        ("agent:worker1", vec!["actor", "agent", "standing", "role:worker"]),
        ("agent:eph-done", vec!["actor", "agent", "ephemeral", "ephemeral_for:task-clean"]),
        ("agent:eph-busy", vec!["actor", "agent", "ephemeral", "ephemeral_for:task-active"]),
    ] {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(String::from).collect(),
                    body: json!({ "meta": {} }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    // Seed an active task (`task-active`), a closed dirty task (`task-dirty`), a symlink task (`task-sym`),
    // and an in-progress task (`task-clean`) that we will transition to `status:done`.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-active".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({ "title": "Busy task", "owner": "agent:eph-busy" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .edge_put_kind(&caller, "agent:eph-busy", &Handle::Node("task-active".into()), "working_on")
        .unwrap();

    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-dirty".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({
                    "title": "Dirty done task",
                    "submitted_cl": "555",
                    "workspace_path": dirty_wt.to_string_lossy()
                }),
                expected_version: None,
            },
        )
        .unwrap();

    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-sym".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({
                    "title": "Symlink task",
                    "submitted_cl": "556",
                    "workspace_path": ws_root.join("task-sym").to_string_lossy()
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // Closing `task-clean` triggers `store.commit.after` automatic cleanup!
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-clean".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({
                    "title": "Clean done task",
                    "pending_cl": "777",
                    "submitted_cl": "777",
                    "workspace_path": clean_wt.to_string_lossy()
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // Automatic `store.commit.after` removed `clean_wt`, removed `scratch_closed`, and reaped `agent:eph-done`.
    assert!(!clean_wt.exists(), "clean worktree must be removed on task done");
    assert!(!scratch_closed.exists(), "closed task scratch dir must be pruned on task done");
    let eph_done = store.node_get("agent:eph-done").unwrap().unwrap();
    assert!(eph_done.has_tag("offline") && eph_done.has_tag("retired"));

    // Dirty worktree, outside symlink target, live-PID scratch dir, active scratch dir, and standing/busy workers MUST remain intact!
    assert!(dirty_wt.exists(), "dirty worktree must be preserved");
    assert!(dirty_wt.join("untracked.txt").is_file());
    assert!(outside_dir.exists(), "symlink target outside workspace.root must never be touched");
    assert!(scratch_live_pid.exists(), "scratch dir with live holder PID must be preserved");
    assert!(scratch_active.exists(), "scratch dir for active task must be preserved");
    for standing_id in ["agent:lead", "agent:reviewer", "agent:worker1", "agent:eph-busy"] {
        let n = store.node_get(standing_id).unwrap().unwrap();
        assert!(!n.has_tag("retired"), "{standing_id} must never be retired");
    }

    // Explicit `run_store_cleanup` sweep reports preserved dirty/symlink/busy entries and does zero harm.
    let report1 = run_store_cleanup(&store, &caller, &cfg, &CleanupReq::default())
        .await
        .expect("cleanup sweep 1");
    assert!(report1.reaped_workers.is_empty(), "already-reaped worker must be idempotent");
    assert!(report1.removed_workspaces.is_empty(), "clean_wt already removed");
    assert!(report1.removed_tmp_dirs.is_empty(), "scratch_closed already removed");
    assert!(
        report1.preserved_dirty.iter().any(|e| e.reason == "dirty_workspace"),
        "dirty worktree must appear in preserved_dirty: {report1:?}"
    );
    assert!(
        report1.preserved_dirty.iter().any(|e| e.reason == "symlink_refused"),
        "symlink must appear in preserved_dirty: {report1:?}"
    );
    assert!(
        report1.preserved_workers.iter().any(|e| e.target == "agent:eph-busy"),
        "busy ephemeral worker must be preserved: {report1:?}"
    );
    assert!(
        report1.skipped_tmp_dirs.iter().any(|e| e.reason == "live_holder_pid"),
        "live holder PID scratch dir must be skipped: {report1:?}"
    );
    assert!(
        report1.skipped_tmp_dirs.iter().any(|e| e.reason == "task_active"),
        "active task scratch dir must be skipped: {report1:?}"
    );

    // Second sweep is strictly idempotent.
    let report2 = run_store_cleanup(&store, &caller, &cfg, &CleanupReq::default())
        .await
        .expect("cleanup sweep 2");
    assert_eq!(report1, report2);

    // Exercise `flywheel/cleanup` RPC over two independent in-process duplex streams so dropping
    // the client closes the server's read half cleanly without a `tokio::io::split` refcount cycle.
    let (cw, sr) = tokio::io::duplex(64 * 1024);
    let (sw, cr) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(run_plugin_io_with_store(BufReader::new(sr), sw, store, caller, cfg));
    let client = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    let resp = client
        .call(
            METHOD_FLYWHEEL_CLEANUP,
            json!({ "dry_run": true }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("flywheel/cleanup RPC");
    assert_eq!(resp["dry_run"], json!(true));
    assert!(resp["preserved_dirty"].as_array().is_some_and(|a| !a.is_empty()));
    client
        .notify(impromptu_turn::contract::METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" }))
        .await
        .expect("shutdown notify");
    drop(client);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv).await.expect("server shutdown");
}

#[test]
fn bundled_flywheel_skills_are_discovered_valid_and_have_live_relative_links() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let plugin_dir = if manifest_dir.join("plugin.toml").is_file() {
        manifest_dir
    } else {
        // Fallback when running under Bazel runfiles.
        let srcdir = PathBuf::from(std::env::var("TEST_SRCDIR").expect("TEST_SRCDIR"));
        let mut found = None;
        for entry in walk(&srcdir) {
            if entry.ends_with("plugins/flywheel/plugin.toml") {
                found = entry.parent().map(Path::to_path_buf);
                break;
            }
        }
        found.expect("locate plugins/flywheel/plugin.toml in runfiles")
    };

    // Materialize a real directory copy so symlinked Bazel/Forge runfile trees still exercise
    // `load_specs_from_paths` strict path-containment validation hermetically.
    let tmp_bundle = tempfile::tempdir().unwrap();
    copy_dir_deref(&plugin_dir, tmp_bundle.path());

    let specs = load_specs_from_paths(&[tmp_bundle.path().to_path_buf()], None)
        .expect("load flywheel plugin.toml");
    let spec = specs.into_iter().next().expect("flywheel spec");
    let names: Vec<String> = spec
        .skill_paths
        .iter()
        .filter_map(|p| p.parent()?.file_name()?.to_str().map(String::from))
        .collect();
    assert_eq!(
        names,
        vec!["flywheel".to_string()],
        "expected single consolidated 'flywheel' skill bundle, got {names:?}"
    );

    for sp in &spec.skill_paths {
        let raw =
            fs::read_to_string(sp).unwrap_or_else(|e| panic!("read skill {}: {e}", sp.display()));
        assert!(!raw.trim().is_empty(), "empty skill {}", sp.display());
        assert!(raw.starts_with("---\n"), "missing YAML frontmatter in {}", sp.display());
        let expected_name = sp.parent().unwrap().file_name().unwrap().to_str().unwrap();
        assert!(
            raw.contains(&format!("name: {expected_name}")),
            "frontmatter name mismatch in {}",
            sp.display()
        );
        // Every `references/<file>.md` link in SKILL.md must resolve to a live file.
        let skill_dir = sp.parent().unwrap();
        let mut cursor = raw.as_str();
        let mut checked_refs = 0usize;
        while let Some(idx) = cursor.find("references/") {
            let tail = &cursor[idx..];
            let end = tail
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.')))
                .unwrap_or(tail.len());
            let rel = &tail[..end];
            if rel.ends_with(".md") {
                assert!(
                    skill_dir.join(rel).is_file(),
                    "broken relative reference `{rel}` in {}",
                    sp.display()
                );
                checked_refs += 1;
            }
            cursor = &tail[end..];
        }
        assert!(
            checked_refs >= 10,
            "expected >=10 live reference links in flywheel SKILL.md, got {checked_refs}"
        );
        // SKILL.md must carry the OSS-pure deploy-dev-first parallel workflow contract and drop
        // the superseded ephemeral-only pre-review restriction.
        for required in [
            "Deploy-`dev`-First, Upload & Test in Parallel",
            "root-cause fix",
            "stateful/logic UI",
            "[swarm.review_fast_track]",
            "[swarm.task_dispatch].stage_cleanup_cmd",
            "zero rebuild and zero re-test",
            "exit `75`",
            "--port 0",
        ] {
            assert!(
                raw.contains(required),
                "flywheel SKILL.md missing deploy-dev-first phrase `{required}`"
            );
        }
        for stale in [
            "strictly reserved for post-submit",
            "never target the\n        shared post-submit `dev` canary",
            "never restart the shared post-submit `dev` canary",
            "<= 100",
            "> 100",
            "no reviewer spawn",
            "no\nreviewer spawn",
            "do **not** write new unit or CDP",
        ] {
            assert!(!raw.contains(stale), "flywheel SKILL.md still contains stale phrase `{stale}`");
        }
        // Every markdown file in the skill bundle must be free of stale pre-consolidation paths
        // and wrong-depth relative links (SKILL.md is 4 levels deep; references/*.md is 5 levels).
        for md in walk(skill_dir).into_iter().filter(|p| p.extension().is_some_and(|e| e == "md")) {
            let text = fs::read_to_string(&md).unwrap();
            assert!(
                !text.contains("skills/developing-impromptu"),
                "stale pre-consolidation path in {}",
                md.display()
            );
            for bad in [
                "](../../docs/",
                "](../../specs/",
                "](../../ui/",
                "](../../skills/",
                "](../../../docs/",
                "](../../../specs/",
                "](../../../ui/",
                "](../../../skills/",
                "](../../../../docs/",
                "](../../../../../docs/",
            ] {
                assert!(
                    !text.contains(bad),
                    "stale wrong-depth relative link `{bad}` in {}",
                    md.display()
                );
            }
        }
    }
}

#[tokio::test]
async fn cleanup_reaps_dead_ephemeral_agent_state_dirs_and_protects_standing_active_and_live() {
    let tmp = tempfile::tempdir().unwrap();
    let agents_root = tmp.path().join("agents");
    let outside_dir = tmp.path().join("outside-target");
    fs::create_dir_all(&agents_root).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(outside_dir.join("keep.txt"), "do not delete\n").unwrap();

    // 1. Finished ephemeral worker dir (like ~/.local/state/impromptu/agents/w-done).
    let w_done_dir = agents_root.join("w-done");
    fs::create_dir_all(w_done_dir.join("impromptu/target")).unwrap();
    fs::write(w_done_dir.join("agent.stderr.log"), "done\n").unwrap();

    // 2. Orphaned dead ephemeral worker dir with no Store actor row.
    let w_orphan_dir = agents_root.join("w-orphan");
    fs::create_dir_all(&w_orphan_dir).unwrap();
    fs::write(w_orphan_dir.join("agent.stderr.log"), "orphan\n").unwrap();

    // 3. Standing agent dirs (`lead`, `worker1`, `reviewer`) — MUST NEVER be removed.
    for standing in ["lead", "worker1", "reviewer"] {
        let d = agents_root.join(standing);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("agent.stderr.log"), "standing\n").unwrap();
    }

    // 4. Busy ephemeral worker with an active task — MUST be preserved.
    let w_busy_dir = agents_root.join("w-busy");
    fs::create_dir_all(&w_busy_dir).unwrap();
    fs::write(w_busy_dir.join("agent.stderr.log"), "busy\n").unwrap();

    // 5. Ephemeral dir with a live holder PID — MUST be preserved.
    let w_live_dir = agents_root.join("w-live");
    fs::create_dir_all(&w_live_dir).unwrap();
    fs::write(w_live_dir.join("agent.pid"), format!("{}\n", std::process::id())).unwrap();

    // 6. Symlink escaping `agents_root` — MUST be refused.
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_dir, agents_root.join("w-symlink")).unwrap();

    let store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
    let caller = Caller::human("owner").unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-done".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "title": "Finished task", "owner": "agent:w-done", "submitted_cl": "900" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-active".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({ "title": "Active task", "owner": "agent:w-busy" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:w-done".into()),
                tags: vec![
                    "actor".into(),
                    "ephemeral".into(),
                    "ephemeral_for:task-done".into(),
                    "status:online".into(),
                ],
                body: json!({ "status": "online" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:w-busy".into()),
                tags: vec![
                    "actor".into(),
                    "ephemeral".into(),
                    "ephemeral_for:task-active".into(),
                    "status:online".into(),
                ],
                body: json!({ "status": "online" }),
                expected_version: None,
            },
        )
        .unwrap();

    let mut cfg = FlywheelConfig::default();
    cfg.cleanup.agent_state_root = Some(agents_root.to_string_lossy().into_owned());
    cfg.cleanup.tmp_grace_secs = 0;
    cfg.cleanup.prune_tmp_dirs = false;
    cfg.cleanup.remove_clean_workspaces = false;

    let report = run_store_cleanup(&store, &caller, &cfg, &CleanupReq::default()).await.unwrap();
    assert!(report.reaped_workers.iter().any(|w| w == "agent:w-done"));
    assert!(!w_done_dir.exists(), "finished ephemeral agent state dir must be removed");
    assert!(!w_orphan_dir.exists(), "orphaned dead ephemeral agent state dir must be removed");
    assert_eq!(report.removed_agent_state_dirs.len(), 2);

    for standing in ["lead", "worker1", "reviewer"] {
        assert!(
            agents_root.join(standing).exists(),
            "standing agent dir `{standing}` must be preserved"
        );
    }
    assert!(w_busy_dir.exists(), "busy ephemeral worker dir must be preserved");
    assert!(w_live_dir.exists(), "live-PID ephemeral worker dir must be preserved");
    assert!(
        outside_dir.join("keep.txt").exists(),
        "symlink escape target outside agent_state_root must never be touched"
    );

    // Strictly idempotent on second run.
    let second = run_store_cleanup(&store, &caller, &cfg, &CleanupReq::default()).await.unwrap();
    assert!(second.reaped_workers.is_empty());
    assert!(second.removed_agent_state_dirs.is_empty());
}

#[tokio::test]
async fn cleanup_preserves_active_task_workspace_id_and_resuming_agent_state_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let ws_root = tmp.path().join("workspaces");
    let agents_root = tmp.path().join("agents");
    let active_ws = ws_root.join("dev-task-77-a1");
    let nested_ws = active_ws.join("repo");
    let worker_dir = agents_root.join("worker-task-77");
    let reviewer_dir = agents_root.join("reviewer-task-77");
    let done_dir = agents_root.join("worker-task-78");
    for d in [&nested_ws, &worker_dir, &reviewer_dir, &done_dir] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(worker_dir.join("pause_checkpoint.json"), "{}").unwrap();
    fs::write(reviewer_dir.join("pause_checkpoint.json"), "{}").unwrap();

    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("lead");
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-77".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                body: json!({
                    "title": "active across restart",
                    "status": "in_review",
                    "workspace_id": "dev-task-77-a1",
                    "workspace_path": nested_ws.to_string_lossy(),
                    "dispatched_workers": ["worker-task-77"],
                    "dispatched_reviewer": "reviewer-task-77",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    // Simulate a reviewer actor retired between restart and checkpoint resume (while task-77 stays active).
    store
        .node_put(
            &Caller::new("reviewer-task-77"),
            NodePutReq {
                id: Some("agent:reviewer-task-77".into()),
                tags: vec![
                    "actor".into(),
                    "agent".into(),
                    "ephemeral".into(),
                    "ephemeral_for:task-77".into(),
                    "offline".into(),
                    "retired".into(),
                ],
                body: json!({ "meta": { "ephemeral": true, "retired": true } }),
                expected_version: None,
            },
        )
        .unwrap();

    // Sleep slightly past `stale_ttl_secs = 1` so stale-workspace scan inspects `dev-task-77-a1`.
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;

    let mut cfg = FlywheelConfig::default();
    cfg.workspace.root = Some(ws_root.to_string_lossy().into_owned());
    cfg.workspace.stale_ttl_secs = 1;
    cfg.cleanup.agent_state_root = Some(agents_root.to_string_lossy().into_owned());
    cfg.cleanup.tmp_grace_secs = 0;
    cfg.cleanup.prune_tmp_dirs = false;
    cfg.cleanup.remove_clean_workspaces = true;

    let report = run_store_cleanup(&store, &caller, &cfg, &CleanupReq::default()).await.unwrap();
    assert!(active_ws.exists(), "active task workspace_id must survive stale scan: {report:?}");
    assert!(worker_dir.exists(), "active task worker state dir must be preserved: {report:?}");
    assert!(reviewer_dir.exists(), "active task reviewer state dir must be preserved: {report:?}");
    assert!(!done_dir.exists(), "unrelated orphan state dir should still be pruned: {report:?}");
}

#[tokio::test]
async fn cleanup_protects_active_task_and_standing_actor_past_500_historical_nodes() {
    // Regression test for >500 historical done tasks & >500 retired actors: active queries use
    // `exclude_tags` so an active task and standing/busy actor are never silently truncated.
    let tmp = tempfile::tempdir().unwrap();
    let agents_root = tmp.path().join("agents");
    let scratch_parent = tmp.path().join("scratch");
    fs::create_dir_all(&agents_root).unwrap();
    fs::create_dir_all(&scratch_parent).unwrap();

    let standing_dir = agents_root.join("custom-standing");
    let busy_dir = agents_root.join("w-busy-501");
    let done_dir = agents_root.join("w-done-501");
    let active_scratch = scratch_parent.join("imp-task-active-501");
    let done_scratch = scratch_parent.join("imp-task-done-501");
    for d in [&standing_dir, &busy_dir, &done_dir, &active_scratch, &done_scratch] {
        fs::create_dir_all(d).unwrap();
    }

    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend_unhooked(backend);
    let caller = Caller::agent("lead").unwrap();

    // Seed the active task + standing/busy actors FIRST (oldest timestamps), then flood >520
    // newer done tasks and >520 newer retired actors so a naive `limit=500` query drops them.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-active-501".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({ "status": "in_progress", "owner": "agent:w-busy-501" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-done-501".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "status": "done", "submitted_cl": "cl/1" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:custom-standing".into()),
                tags: vec!["actor".into(), "agent".into(), "standing".into()],
                body: json!({ "status": "online" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:w-busy-501".into()),
                tags: vec![
                    "actor".into(),
                    "agent".into(),
                    "ephemeral".into(),
                    "ephemeral_for:task-active-501".into(),
                ],
                body: json!({ "status": "online" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:w-done-501".into()),
                tags: vec![
                    "actor".into(),
                    "agent".into(),
                    "ephemeral".into(),
                    "ephemeral_for:task-done-501".into(),
                ],
                body: json!({ "status": "online" }),
                expected_version: None,
            },
        )
        .unwrap();

    for i in 0..520 {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("task-hist-{i:04}")),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({ "status": "done" }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("agent:w-hist-{i:04}")),
                    tags: vec![
                        "actor".into(),
                        "agent".into(),
                        "ephemeral".into(),
                        "offline".into(),
                        "retired".into(),
                    ],
                    body: json!({ "meta": { "retired": true } }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let mut cfg = FlywheelConfig::default();
    cfg.cleanup.agent_state_root = Some(agents_root.to_string_lossy().into_owned());
    cfg.cleanup.tmp_prefixes = vec![scratch_parent.join("imp-").to_string_lossy().into_owned()];
    cfg.cleanup.tmp_grace_secs = 0;
    cfg.cleanup.remove_clean_workspaces = false;

    let report = run_store_cleanup(&store, &caller, &cfg, &CleanupReq::default()).await.unwrap();
    assert_eq!(report.reaped_workers, vec!["agent:w-done-501".to_string()]);
    assert!(!done_dir.exists(), "done worker state dir must be removed");
    assert!(!done_scratch.exists(), "done task scratch dir must be removed");
    assert!(standing_dir.exists(), "standing actor dir must survive >500 retired actors");
    assert!(busy_dir.exists(), "busy worker dir must survive >500 historical done tasks");
    assert!(
        active_scratch.exists(),
        "active task scratch dir must survive >500 historical done tasks"
    );
    assert!(
        report.preserved_workers.iter().any(|e| e.target == "agent:w-busy-501"),
        "busy worker must be reported as preserved: {report:?}"
    );
}

#[tokio::test]
async fn plugin_hello_fails_closed_on_malformed_config_file_section() {
    let tmp = tempfile::tempdir().unwrap();
    let bad_cfg = tmp.path().join("config.toml");
    // Syntactically broken TOML in config_path must fail hello rather than silently defaulting.
    fs::write(&bad_cfg, "[flywheel]\nenabled = \"not-a-bool\"\n").unwrap();

    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend_unhooked(backend);
    let caller = Caller::agent("lead").unwrap();
    let (cw, sr) = tokio::io::duplex(64 * 1024);
    let (sw, cr) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(run_plugin_io_with_store(
        BufReader::new(sr),
        sw,
        store,
        caller,
        FlywheelConfig::default(),
    ));
    let client = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    let err = client
        .call(
            impromptu_turn::contract::METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION,
                "agent_id": "lead",
                "host": {
                    "config_path": bad_cfg.to_string_lossy(),
                },
                "config": {},
                "group_configs": {}
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("malformed [flywheel] config file must fail hello");
    assert!(
        err.message.contains("invalid [flywheel]"),
        "expected invalid [flywheel] diagnostic, got: {}",
        err.message
    );
    client
        .notify(impromptu_turn::contract::METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" }))
        .await
        .expect("shutdown notify");
    drop(client);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv).await.expect("server shutdown");
}

#[tokio::test]
async fn subprocess_hooks_scrub_sensitive_env_vars() {
    // Verify `cleanup` and `landing_gate` subprocesses run via `scrub_std_child_env` + PGID runner.
    let tmp = tempfile::tempdir().unwrap();
    let ws_root = tmp.path().join("ws");
    let task_ws = ws_root.join("task-env");
    fs::create_dir_all(&task_ws).unwrap();

    // `status_cmd` prints `LEAKED` if `OPENAI_API_KEY` survived scrubbing (forcing dirty preservation).
    let mut cfg = FlywheelConfig::default();
    cfg.workspace.mode = WorkspaceMode::Custom;
    cfg.workspace.root = Some(ws_root.to_string_lossy().into_owned());
    cfg.workspace.status_cmd = Some(vec![
        "sh".into(),
        "-c".into(),
        "if [ -n \"${OPENAI_API_KEY:-}\" ]; then echo LEAKED; fi".into(),
    ]);
    cfg.workspace.remove_cmd =
        Some(vec!["sh".into(), "-c".into(), "rm -rf \"$FLYWHEEL_WORKSPACE_PATH\"".into()]);
    cfg.cleanup.prune_tmp_dirs = false;
    cfg.cleanup.reap_ephemeral_workers = false;

    // Set a dummy secret in process env for the assertion; `scrub_std_child_env` must strip it.
    std::env::set_var("OPENAI_API_KEY", "sk-test-flywheel-must-be-scrubbed");
    let store = store_with_flywheel(cfg.clone());
    let caller = Caller::agent("lead").unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-env".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({
                    "status": "done",
                    "workspace_path": task_ws.to_string_lossy(),
                }),
                expected_version: None,
            },
        )
        .unwrap();
    std::env::remove_var("OPENAI_API_KEY");
    assert!(
        !task_ws.exists(),
        "clean workspace should be removed because OPENAI_API_KEY was scrubbed from status_cmd"
    );
}

#[tokio::test]
async fn cleanup_preserves_active_turn_live_pid_service_actors_and_hold_pending_or_locked_worktrees(
) {
    let tmp = tempfile::tempdir().unwrap();
    let agents_root = tmp.path().join("agents");
    fs::create_dir_all(&agents_root).unwrap();

    // #1a: ephemeral worker with `active_turn = true` (no `meta.pid`), ephemeral worker with live
    // `meta.pid`, and `service` actor — ALL must be preserved in both Store and `agent_state_root`!
    let w_turn_dir = agents_root.join("w-turn");
    let w_pid_dir = agents_root.join("w-live-pid");
    let w_service_dir = agents_root.join("w-service");
    for d in [&w_turn_dir, &w_pid_dir, &w_service_dir] {
        fs::create_dir_all(d).unwrap();
    }

    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend_unhooked(backend);
    let caller = Caller::agent("lead").unwrap();

    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-done-ref".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "status": "done", "submitted_cl": "cl/10" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:w-turn".into()),
                tags: vec![
                    "actor".into(),
                    "agent".into(),
                    "ephemeral".into(),
                    "ephemeral_for:task-done-ref".into(),
                ],
                body: json!({ "meta": { "active_turn": true } }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:w-live-pid".into()),
                tags: vec![
                    "actor".into(),
                    "agent".into(),
                    "ephemeral".into(),
                    "ephemeral_for:task-done-ref".into(),
                ],
                body: json!({ "meta": { "pid": std::process::id() } }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:w-service".into()),
                tags: vec!["actor".into(), "agent".into(), "service".into(), "ephemeral".into()],
                body: json!({ "status": "online" }),
                expected_version: None,
            },
        )
        .unwrap();

    // #1c: `hold_pending` task workspace AND locked git worktree must NEVER be deleted.
    let ws_root = tmp.path().join("ws");
    fs::create_dir_all(&ws_root).unwrap();
    let held_ws = ws_root.join("task-held");
    fs::create_dir_all(&held_ws).unwrap();
    fs::write(held_ws.join("draft.txt"), "keep\n").unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-held".into()),
                tags: vec!["task".into(), "status:done".into(), "hold_pending".into()],
                body: json!({
                    "status": "done",
                    "pending_cl": "cl/99",
                    "workspace_path": held_ws.to_string_lossy(),
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let locked_ws = ws_root.join("task-locked");
    if git_available() {
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let run_git = |args: &[&str]| {
            let st = Command::new("git").args(args).current_dir(&repo).status().unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Test"]);
        fs::write(repo.join("README.md"), "hi\n").unwrap();
        run_git(&["add", "README.md"]);
        run_git(&["commit", "-m", "init"]);
        run_git(&["worktree", "add", "-b", "b-locked", locked_ws.to_str().unwrap()]);
        run_git(&["worktree", "lock", locked_ws.to_str().unwrap()]);
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("task-locked".into()),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({
                        "status": "done",
                        "submitted_cl": "cl/100",
                        "workspace_path": locked_ws.to_string_lossy(),
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let mut cfg = FlywheelConfig::default();
    cfg.workspace.mode = WorkspaceMode::Worktree;
    cfg.workspace.root = Some(ws_root.to_string_lossy().into_owned());
    cfg.cleanup.agent_state_root = Some(agents_root.to_string_lossy().into_owned());
    cfg.cleanup.tmp_grace_secs = 0;
    cfg.cleanup.prune_tmp_dirs = false;

    let report = run_store_cleanup(&store, &caller, &cfg, &CleanupReq::default()).await.unwrap();
    assert!(report.reaped_workers.is_empty(), "none of the protected actors should be reaped");
    assert!(w_turn_dir.exists(), "active_turn worker dir must never be deleted");
    assert!(w_pid_dir.exists(), "live-PID worker dir must never be deleted");
    assert!(w_service_dir.exists(), "service actor dir must never be deleted");
    assert!(
        report
            .preserved_workers
            .iter()
            .any(|e| e.target == "agent:w-turn" && e.reason == "active_turn"),
        "expected active_turn preservation: {report:?}"
    );
    assert!(
        report
            .preserved_workers
            .iter()
            .any(|e| e.target == "agent:w-live-pid" && e.reason == "live_pid"),
        "expected live_pid preservation: {report:?}"
    );
    assert!(held_ws.exists(), "hold_pending workspace must be preserved");
    assert!(
        report.preserved_dirty.iter().any(|e| e.reason == "hold_pending"),
        "expected hold_pending in preserved_dirty: {report:?}"
    );
    if git_available() {
        assert!(locked_ws.exists(), "locked git worktree must never be force-deleted");
        assert!(
            report.preserved_dirty.iter().any(|e| e.reason == "git_worktree_remove_nonzero"),
            "expected git_worktree_remove_nonzero in preserved_dirty: {report:?}"
        );
    }
}

#[test]
fn flywheel_show_in_chat_schema_and_fail_closed_validation() {
    // Omitted `show_in_chat` defaults to `true`; explicit `false` works; non-booleans fail closed.
    assert!(FlywheelConfig::from_value(&json!({})).unwrap().show_in_chat);
    assert!(!FlywheelConfig::from_value(&json!({ "show_in_chat": false })).unwrap().show_in_chat);
    for bad in [json!("true"), json!("false"), json!(1), json!(0), json!([]), json!({})] {
        assert!(
            FlywheelConfig::from_value(&json!({ "show_in_chat": bad })).is_err(),
            "non-boolean show_in_chat={bad} must fail closed"
        );
    }

    // `plugin.toml` declares `show_in_chat` under `flywheel` (`x-category = "plugins"`) and
    // contributes `imp::flywheel` via `config_schema."x-channels"`.
    let (spec, _) = impromptu_core::plugin::parse_plugin_manifest_str(
        "flywheel",
        Path::new("."),
        FLYWHEEL_PLUGIN_TOML,
        None,
    )
    .expect("parse flywheel plugin.toml");
    let schema = spec.config_schema.expect("config_schema");
    assert_eq!(schema["x-section"], json!("plugins.flywheel"));
    assert_eq!(schema["x-category"], json!("plugins"));
    assert!(
        schema["properties"].get("enabled").is_none(),
        "[[groups]] name = \"flywheel\" owns the single canonical plugins.flywheel.enabled toggle"
    );
    let sub_ids: Vec<&str> = schema["x-sections"]
        .as_array()
        .expect("x-sections")
        .iter()
        .filter_map(|s| s["x-section"].as_str())
        .collect();
    assert!(
        !sub_ids.is_empty() && sub_ids.iter().all(|id| id.starts_with("plugins.flywheel.")),
        "all flywheel x-sections must live under plugins.flywheel.*: {sub_ids:?}"
    );
    let prop = &schema["properties"]["show_in_chat"];
    assert_eq!(prop["type"], json!("boolean"));
    assert_eq!(prop["default"], json!(true));
    assert_eq!(prop["x-reload"], json!("hot"));
    let channels = schema["x-channels"].as_array().expect("x-channels array");
    assert_eq!(channels.len(), 1);
    assert_eq!(channels[0]["id"], json!(FLYWHEEL_CHANNEL));
    assert_eq!(channels[0]["visibility_key"], json!("show_in_chat"));
    assert_eq!(channels[0]["route_about_tags"], json!(["task"]));
}

#[test]
fn flywheel_channel_backfill_detaches_human_main_threads_and_is_idempotent() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend_unhooked(backend);
    let human = Caller::human("alice").unwrap();
    let lead = Caller::agent("lead").unwrap();
    let worker = Caller::agent("worker1").unwrap();

    // 1. Normal human chat message on `main` (must stay untouched in `main`).
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("msg-human-main".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "author": "human:alice", "body": "Morning team!", "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();

    // 2. Human-authored root thread in `main` that a task was mistakenly attached to.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("msg-human-ask".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "author": "human:alice", "body": "Please fix scroll jitter", "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-attached".into()),
                tags: vec!["task".into(), "status:in_progress".into(), "channel:main".into()],
                body: json!({
                    "title": "Fix scroll jitter",
                    "status": "in_progress",
                    "thread_id": "msg-human-ask",
                    "channel": "main",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // 3. Existing agent-created task with its own root thread + plan/review replies on `main`.
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("msg-task-root".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({
                    "author": "agent:lead",
                    "body": "[task] task-10 created: Add channel switcher",
                    "channel": "main",
                    "task_id": "task-10",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-10".into()),
                tags: vec!["task".into(), "status:in_review".into(), "channel:main".into()],
                body: json!({
                    "title": "Add channel switcher",
                    "status": "in_review",
                    "thread_id": "msg-task-root",
                    "channel": "main",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .commit_as(
            &worker,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-task-reply".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "agent:worker1".into(),
                    body: json!({
                        "author": "agent:worker1",
                        "body": "Plan: reuse imp-tabs; opened PR #42.",
                        "thread_id": "msg-task-root",
                        "reply_to": "msg-task-root",
                        "channel": "main",
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:worker1".into(),
                    src: "msg-task-reply".into(),
                    dst: Handle::Node("msg-task-root".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();

    // 4. Existing task with NO thread_id yet (gets a synthesized root in `imp::flywheel`).
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-orphan".into()),
                tags: vec!["task".into(), "status:todo".into()],
                body: json!({ "title": "Orphan task", "status": "todo" }),
                expected_version: None,
            },
        )
        .unwrap();

    let cfg = FlywheelConfig::default();
    let r1 = sync_store_channel(&store, &lead, &cfg, &ChannelSyncReq::default()).unwrap();
    assert_eq!(r1.channel, FLYWHEEL_CHANNEL);
    assert!(r1.enabled && r1.show_in_chat && r1.visible);
    assert!(r1.channel_node_updated);
    assert!(r1.tasks_migrated >= 3, "report={r1:?}");
    assert!(r1.roots_created >= 2, "report={r1:?}");

    // Channel node projected cleanly with `channel:imp::flywheel` tag & `plugin_channel`.
    let ch_node = store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().expect("channel node");
    assert!(ch_node.has_tag(TAG_PLUGIN_CHANNEL));
    assert!(ch_node.has_tag(FLYWHEEL_CHANNEL_TAG));
    assert_eq!(ch_node.body["name"], json!(FLYWHEEL_CHANNEL));
    assert_eq!(ch_node.body["visible"], json!(true));

    // Normal human messages stay in `main`!
    for id in ["msg-human-main", "msg-human-ask"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(!n.has_tag(FLYWHEEL_CHANNEL_TAG), "{id} must stay in main: {:?}", n.tags);
        assert_eq!(n.body["channel"], json!("main"));
    }

    // `task-attached` was detached onto its own `imp::flywheel` root message.
    let detached_root_id = task_root_message_id("task-attached");
    let detached_root = store.node_get(&detached_root_id).unwrap().expect("detached task root");
    assert!(detached_root.has_tag(FLYWHEEL_CHANNEL_TAG));
    assert!(detached_root.has_tag(TAG_FLYWHEEL_TASK_ROOT));
    assert_eq!(detached_root.body["channel"], json!(FLYWHEEL_CHANNEL));
    let task_att = store.node_get("task-attached").unwrap().unwrap();
    assert_eq!(task_att.body["thread_id"], json!("msg-human-ask"));
    assert_eq!(task_att.body["flywheel_thread_id"], json!(detached_root_id));
    assert_eq!(task_att.body["channel"], json!(FLYWHEEL_CHANNEL));

    // `task-10`, its root, and its reply are all in `imp::flywheel` (and NOT tagged `channel:main`).
    for id in ["task-10", "msg-task-root", "msg-task-reply", "task-orphan"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(n.has_tag(FLYWHEEL_CHANNEL_TAG), "{id} missing flywheel tag: {:?}", n.tags);
        assert!(!n.has_tag("channel:main"), "{id} must not retain channel:main: {:?}", n.tags);
        assert_eq!(n.body["channel"], json!(FLYWHEEL_CHANNEL));
    }
    let orphan_root = store.node_get(&task_root_message_id("task-orphan")).unwrap().expect("orphan root");
    assert!(orphan_root.has_tag(FLYWHEEL_CHANNEL_TAG));

    // Second run is a strict no-op (idempotent).
    let r2 = sync_store_channel(&store, &lead, &cfg, &ChannelSyncReq::default()).unwrap();
    assert!(!r2.channel_node_updated, "r2={r2:?}");
    assert_eq!(r2.tasks_migrated, 0, "r2={r2:?}");
    assert_eq!(r2.roots_created, 0, "r2={r2:?}");
    assert_eq!(r2.messages_migrated, 0, "r2={r2:?}");

    // Toggling `show_in_chat = false` hides the channel while keeping routed messages in `imp::flywheel`.
    let mut hidden_cfg = cfg.clone();
    hidden_cfg.show_in_chat = false;
    let r3 = sync_store_channel(&store, &lead, &hidden_cfg, &ChannelSyncReq::default()).unwrap();
    assert!(r3.enabled && !r3.show_in_chat && !r3.visible && r3.channel_node_updated);
    let ch_hidden = store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().unwrap();
    assert_eq!(ch_hidden.body["visible"], json!(false));
    assert_eq!(ch_hidden.body["show_in_chat"], json!(false));
    assert!(store.node_get("msg-task-root").unwrap().unwrap().has_tag(FLYWHEEL_CHANNEL_TAG));

    // Disabling plugin sets `enabled = false, visible = false`.
    let mut off_cfg = cfg;
    off_cfg.enabled = false;
    let r4 = sync_store_channel(&store, &lead, &off_cfg, &ChannelSyncReq::default()).unwrap();
    assert!(!r4.enabled && !r4.visible && r4.channel_node_updated);
    let ch_off = store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().unwrap();
    assert_eq!(ch_off.body["enabled"], json!(false));
    assert_eq!(ch_off.body["visible"], json!(false));
}

#[test]
fn flywheel_channel_populator_hook_routes_live_tasks_and_replies() {
    let cfg = FlywheelConfig::default();
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut hooks_ctx = Context::new();
    hooks_ctx.install(&LandingGate::new(cfg.clone())).unwrap();
    hooks_ctx.install(&ChannelPopulator::new(cfg.clone())).unwrap();
    hooks_ctx.install(&WorkspaceCleaner::new(cfg)).unwrap();
    let hooks = StoreHooks::new("default", backend.clone(), hooks_ctx).unwrap();
    let store = Store::from_backend_unhooked(backend).with_hooks(hooks);
    let lead = Caller::agent("lead").unwrap();
    let worker = Caller::agent("worker1").unwrap();
    let human = Caller::human("alice").unwrap();

    // Direct human message stays in `main`.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("msg-direct".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "author": "human:alice", "body": "Hello!", "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();

    // Creating a new task auto-registers `channel:imp::flywheel` and creates a task root in `imp::flywheel`.
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-live".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({ "title": "Live flywheel task", "status": "in_progress" }),
                expected_version: None,
            },
        )
        .unwrap();

    let ch = store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().expect("auto-registered channel");
    assert_eq!(ch.body["visible"], json!(true));
    let root_id = task_root_message_id("task-live");
    let root = store.node_get(&root_id).unwrap().expect("live task root");
    assert!(root.has_tag(FLYWHEEL_CHANNEL_TAG));
    assert_eq!(root.body["channel"], json!(FLYWHEEL_CHANNEL));

    // A reply posted to the task root without an explicit `imp::flywheel` tag is routed to `imp::flywheel`.
    store
        .commit_as(
            &worker,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-live-reply".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "agent:worker1".into(),
                    body: json!({
                        "author": "agent:worker1",
                        "body": "Review addressed; dev :7701 verified.",
                        "thread_id": root_id,
                        "reply_to": root_id,
                        "channel": "main",
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:worker1".into(),
                    src: "msg-live-reply".into(),
                    dst: Handle::Node(root_id.clone()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();
    let reply = store.node_get("msg-live-reply").unwrap().unwrap();
    assert!(reply.has_tag(FLYWHEEL_CHANNEL_TAG), "reply tags={:?}", reply.tags);
    assert!(!reply.has_tag("channel:main"), "reply tags={:?}", reply.tags);
    assert_eq!(reply.body["channel"], json!(FLYWHEEL_CHANNEL));

    // Direct human message never touched.
    let direct = store.node_get("msg-direct").unwrap().unwrap();
    assert!(!direct.has_tag(FLYWHEEL_CHANNEL_TAG));
    assert_eq!(direct.body["channel"], json!("main"));
}

#[tokio::test]
async fn flywheel_rpc_config_reload_hot_toggles_show_in_chat_and_rejects_non_bool() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "[flywheel]\nenabled = true\n").unwrap();

    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend_unhooked(backend);
    let caller = Caller::agent("lead").unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-rpc-1".into()),
                tags: vec!["task".into(), "status:todo".into()],
                body: json!({ "title": "RPC backfill task", "status": "todo" }),
                expected_version: None,
            },
        )
        .unwrap();

    let (cw, sr) = tokio::io::duplex(64 * 1024);
    let (sw, cr) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(run_plugin_io_with_store(
        BufReader::new(sr),
        sw,
        store.clone(),
        human_caller(),
        FlywheelConfig::default(),
    ));
    let client = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    client
        .call(
            impromptu_turn::contract::METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION,
                "agent_id": "lead",
                "host": { "config_path": cfg_path.to_string_lossy() },
                "config": {},
                "group_configs": {}
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("hello");

    let sync_res = client
        .call(METHOD_FLYWHEEL_CHANNEL_SYNC, json!({}), Some(Duration::from_secs(5)), None)
        .await
        .expect("flywheel/channel_sync");
    assert_eq!(sync_res["channel"], json!(FLYWHEEL_CHANNEL));
    assert_eq!(sync_res["visible"], json!(true));
    assert!(store.node_get(&task_root_message_id("task-rpc-1")).unwrap().is_some());

    // Non-boolean `show_in_chat` rejected fail-closed on `config/reload`; previous visible=true stays intact.
    let bad = client
        .call(
            impromptu_core::plugin::METHOD_CONFIG_RELOAD,
            json!({ "config": { "show_in_chat": "nope" }, "group_configs": {} }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await;
    assert!(bad.is_err(), "non-bool show_in_chat must fail config/reload");
    assert_eq!(
        store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().unwrap().body["visible"],
        json!(true)
    );

    // Hot-reload `show_in_chat = false` -> `visible = false`, then back to `true` -> `visible = true`.
    for expected in [false, true] {
        client
            .call(
                impromptu_core::plugin::METHOD_CONFIG_RELOAD,
                json!({ "config": { "show_in_chat": expected }, "group_configs": {} }),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("config/reload");
        let ch = store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().unwrap();
        assert_eq!(ch.body["show_in_chat"], json!(expected));
        assert_eq!(ch.body["visible"], json!(expected));
    }

    // Group-scoped `flywheel_channel` toggle & `show_in_chat` override take precedence even while
    // the agent-scoped `flywheel` group remains enabled.
    client
        .call(
            impromptu_core::plugin::METHOD_CONFIG_RELOAD,
            json!({
                "config": {},
                "group_configs": {
                    "flywheel": { "enabled": true, "config": {} },
                    "flywheel_channel": { "enabled": false, "config": {} }
                }
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("config/reload disable flywheel_channel");
    let ch_grp_off = store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().unwrap();
    assert_eq!(ch_grp_off.body["enabled"], json!(false));
    assert_eq!(ch_grp_off.body["visible"], json!(false));

    client
        .call(
            impromptu_core::plugin::METHOD_CONFIG_RELOAD,
            json!({
                "config": {},
                "group_configs": {
                    "flywheel": { "enabled": true, "config": {} },
                    "flywheel_channel": { "enabled": true, "config": { "show_in_chat": false } }
                }
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("config/reload group show_in_chat=false");
    let ch_grp_hide = store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().unwrap();
    assert_eq!(ch_grp_hide.body["enabled"], json!(true));
    assert_eq!(ch_grp_hide.body["show_in_chat"], json!(false));
    assert_eq!(ch_grp_hide.body["visible"], json!(false));

    client
        .notify(impromptu_turn::contract::METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" }))
        .await
        .expect("shutdown");
    drop(client);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv).await.expect("server shutdown");

    // An unprivileged `agent:*` host's `config/reload` succeeds without mutating `channel:imp::flywheel`.
    let (acw, asr) = tokio::io::duplex(64 * 1024);
    let (asw, acr) = tokio::io::duplex(64 * 1024);
    let asrv = tokio::spawn(run_plugin_io_with_store(
        BufReader::new(asr),
        asw,
        store.clone(),
        caller,
        FlywheelConfig::default(),
    ));
    let aclient = RpcPeer::spawn(BufReader::new(acr), acw, RpcRegistry::new());
    aclient
        .call(
            impromptu_turn::contract::METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION,
                "agent_id": "lead",
                "host": { "config_path": cfg_path.to_string_lossy(), "principal": "agent:lead" },
                "config": {},
                "group_configs": {}
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("agent hello");
    aclient
        .call(
            impromptu_core::plugin::METHOD_CONFIG_RELOAD,
            json!({ "config": { "show_in_chat": true }, "group_configs": {} }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("agent config/reload");
    assert_eq!(
        store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().unwrap().body["show_in_chat"],
        json!(false),
        "unprivileged agent config/reload must not mutate protected channel node"
    );
    aclient
        .notify(impromptu_turn::contract::METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" }))
        .await
        .expect("agent shutdown");
    drop(aclient);
    let _ = tokio::time::timeout(Duration::from_secs(5), asrv).await.expect("agent shutdown");
}

#[test]
fn protected_writes_blocks_agent_plugin_channel_spoof_and_allows_human_task_migration() {
    use impromptu_swarm::{consolidate_main_channel, swarm_protected_writes_rules};

    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut hooks_ctx = Context::new();
    hooks_ctx
        .install(&ProtectedWrites::default().with_rules(swarm_protected_writes_rules()))
        .unwrap();
    let hooks = StoreHooks::new("default", backend.clone(), hooks_ctx).unwrap();
    let store = Store::from_backend_unhooked(backend).with_hooks(hooks);

    let alice = Caller::human("alice").unwrap();
    let rogue = Caller::agent("rogue").unwrap();

    // Seed a legacy-channel task + reply before `ChannelPopulator` is installed, then run
    // `consolidate_main_channel` (which stamps human-sourced `channel:main` as `human_caller()`).
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-pre".into()),
                tags: vec!["task".into(), "status:todo".into(), "channel:ops".into()],
                body: json!({
                    "title": "Pre-existing consolidated task",
                    "status": "todo",
                    "channel": "ops",
                    "thread_id": "msg-pre-root",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-pre-root".into()),
                    tags: vec!["message".into(), "channel:ops".into()],
                    owner: alice.principal.clone(),
                    body: json!({
                        "body": "[task] task-pre created",
                        "node_id": "task-pre",
                        "thread_id": "msg-pre-root",
                        "channel": "ops",
                    }),
                },
                CommitOp::PutNode {
                    id: Some("msg-pre-reply".into()),
                    tags: vec!["message".into(), "channel:ops".into()],
                    owner: alice.principal.clone(),
                    body: json!({
                        "body": "Human follow-up",
                        "thread_id": "msg-pre-root",
                        "reply_to": "msg-pre-root",
                        "channel": "ops",
                    }),
                },
                CommitOp::PutEdge {
                    actor: alice.principal.clone(),
                    src: "msg-pre-reply".into(),
                    dst: Handle::Node("msg-pre-root".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();
    consolidate_main_channel(&store).unwrap();
    assert!(store.node_get("task-pre").unwrap().unwrap().has_tag("channel:main"));
    assert!(store.node_get("msg-pre-reply").unwrap().unwrap().has_tag("channel:main"));

    // Seed a detached human `main` root + task attached to it + task reply with stale reply edges.
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-human-main".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: alice.principal.clone(),
                    body: json!({ "body": "Please fix login", "channel": "main" }),
                },
                CommitOp::PutNode {
                    id: Some("task-detached".into()),
                    tags: vec!["task".into(), "status:todo".into(), "channel:main".into()],
                    owner: alice.principal.clone(),
                    body: json!({
                        "title": "Fix login",
                        "status": "todo",
                        "channel": "main",
                        "thread_id": "msg-human-main",
                    }),
                },
                CommitOp::PutNode {
                    id: Some("msg-det-reply".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: alice.principal.clone(),
                    body: json!({
                        "body": "Plan for task-detached",
                        "node_id": "task-detached",
                        "thread_id": "msg-human-main",
                        "reply_to": "msg-human-main",
                        "channel": "main",
                    }),
                },
                CommitOp::PutEdge {
                    actor: alice.principal.clone(),
                    src: "msg-det-reply".into(),
                    dst: Handle::Node("task-detached".into()),
                    kind: Some("about".into()),
                },
                CommitOp::PutEdge {
                    actor: alice.principal.clone(),
                    src: "msg-det-reply".into(),
                    dst: Handle::Node("msg-human-main".into()),
                    kind: Some("reply_to".into()),
                },
                CommitOp::PutEdge {
                    actor: alice.principal.clone(),
                    src: "msg-det-reply".into(),
                    dst: Handle::Node("msg-human-main".into()),
                    kind: Some("replies_to".into()),
                },
                CommitOp::PutEdge {
                    actor: alice.principal.clone(),
                    src: "msg-det-reply".into(),
                    dst: Handle::Node("msg-human-main".into()),
                    kind: Some("parent".into()),
                },
            ],
        )
        .unwrap();

    // (a) Unprivileged `agent:rogue` cannot spoof `channel:imp::*`, add `plugin_channel`, or strip
    //     human-sourced `channel:main` from a human node.
    for (label, id, tags) in [
        (
            "spoof channel:imp::rogue",
            "channel:imp::rogue",
            vec!["channel", TAG_PLUGIN_CHANNEL, "channel:imp::rogue"],
        ),
        ("spoof plugin_channel tag on arbitrary id", "rogue-ch", vec!["channel", TAG_PLUGIN_CHANNEL]),
        ("spoof channel:imp:: prefix without tag", "channel:imp::rogue2", vec!["channel"]),
    ] {
        let err = store
            .commit_as(
                &rogue,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    owner: rogue.principal.clone(),
                    body: json!({
                        "name": "imp::rogue",
                        "source": "plugin",
                        "plugin": "rogue",
                        "enabled": true,
                        "show_in_chat": true,
                        "visible": true,
                    }),
                }],
            )
            .expect_err(label);
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{label}: got {err:?}");
    }
    let human_msg = store.node_get("msg-human-main").unwrap().unwrap();
    let strip_err = store
        .commit_as(
            &rogue,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg-human-main".into()),
                tags: vec!["message".into(), FLYWHEEL_CHANNEL_TAG.into()],
                owner: human_msg.owner.clone(),
                body: human_msg.body.clone(),
            }],
        )
        .expect_err("agent must not strip human-sourced channel:main");
    assert!(matches!(strip_err, CommitError::PermissionDenied(_)), "got {strip_err:?}");

    // (b) Install `ChannelPopulator` and create a live human-tagged task + reply: `store` principal
    //     migrates `channel:main` -> `channel:imp::flywheel` without `PermissionDenied` and
    //     auto-registers `channel:imp::flywheel` (which also backfills `task-pre` & `task-detached`).
    store.install_hook_plugin(&ChannelPopulator::default()).unwrap();
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-live-human".into()),
                tags: vec!["task".into(), "status:todo".into(), "channel:main".into()],
                body: json!({
                    "title": "Human feedback task",
                    "status": "todo",
                    "channel": "main",
                    "created_by": alice.principal,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let live_root_id = task_root_message_id("task-live-human");
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-live-human-reply".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: alice.principal.clone(),
                    body: json!({
                        "body": "Extra repro details",
                        "thread_id": live_root_id,
                        "reply_to": live_root_id,
                        "channel": "main",
                    }),
                },
                CommitOp::PutEdge {
                    actor: alice.principal.clone(),
                    src: "msg-live-human-reply".into(),
                    dst: Handle::Node(live_root_id.clone()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();

    let after_errs = store.hooks().unwrap().after_errors();
    assert!(after_errs.is_empty(), "unexpected after_errors: {after_errs:?}");

    for id in [
        "task-live-human",
        "msg-live-human-reply",
        "task-pre",
        "msg-pre-root",
        "msg-pre-reply",
        "task-detached",
        "msg-det-reply",
    ] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(n.has_tag(FLYWHEEL_CHANNEL_TAG), "{id} missing {FLYWHEEL_CHANNEL_TAG}: {:?}", n.tags);
        assert!(!n.has_tag("channel:main"), "{id} still has channel:main: {:?}", n.tags);
        assert_eq!(n.body["channel"], json!(FLYWHEEL_CHANNEL), "{id}");
    }
    // Detached human root stays untouched in `main`, and stale reply edges to it are removed.
    let human_after = store.node_get("msg-human-main").unwrap().unwrap();
    assert!(human_after.has_tag("channel:main"));
    assert!(!human_after.has_tag(FLYWHEEL_CHANNEL_TAG));
    let stale_edges = store.edge_list(Some("msg-det-reply"), Some("node:msg-human-main")).unwrap();
    assert!(stale_edges.is_empty(), "stale reply edges to human root remain: {stale_edges:?}");
    let det_root_id = task_root_message_id("task-detached");
    let new_edges =
        store.edge_list(Some("msg-det-reply"), Some(&format!("node:{det_root_id}"))).unwrap();
    assert_eq!(new_edges.len(), 1, "expected replies_to edge to detached root: {new_edges:?}");
    assert_eq!(new_edges[0].kind, "replies_to");

    // `agent:rogue` cannot overwrite or delete the registered `channel:imp::flywheel` node.
    let fw_node = store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().unwrap();
    let mut hijack_body = fw_node.body.clone();
    hijack_body["visible"] = json!(false);
    hijack_body["route_about_tags"] = json!(["message"]);
    let overwrite_err = store
        .commit_as(
            &rogue,
            &[],
            &[CommitOp::PutNode {
                id: Some(FLYWHEEL_CHANNEL_NODE_ID.into()),
                tags: fw_node.tags.clone(),
                owner: fw_node.owner.clone(),
                body: hijack_body,
            }],
        )
        .expect_err("agent must not overwrite channel:imp::flywheel");
    assert!(matches!(overwrite_err, CommitError::PermissionDenied(_)), "got {overwrite_err:?}");
    let del_err = store
        .commit_as(
            &rogue,
            &[],
            &[CommitOp::DeleteNode {
                id: FLYWHEEL_CHANNEL_NODE_ID.into(),
                actor: rogue.principal.clone(),
            }],
        )
        .expect_err("agent must not delete channel:imp::flywheel");
    assert!(matches!(del_err, CommitError::PermissionDenied(_)), "got {del_err:?}");

    // `sync_store_channel` as `human_caller()` can update the `store`-owned channel node cleanly
    // (preserving its stored owner via `OMITTED_ACTOR`), while `agent:rogue` is denied.
    let hidden_cfg = FlywheelConfig { show_in_chat: false, ..Default::default() };
    assert!(sync_store_channel(&store, &rogue, &hidden_cfg, &ChannelSyncReq::default()).is_err());
    sync_store_channel(&store, &human_caller(), &hidden_cfg, &ChannelSyncReq::default())
        .expect("human_caller sync_store_channel updates store-owned channel node");
    let fw_updated = store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().unwrap();
    assert_eq!(fw_updated.body["visible"], json!(false));
    assert_eq!(fw_updated.owner, fw_node.owner);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_store_host_hello_backfills_human_tagged_tasks_over_armed_socket() {
    use impromptu_store::rpc::StoreOpenParams;
    use impromptu_store::{
        run_unix_store_server, socket_admin_token_path, STORE_SOCKET_ENV,
    };
    use impromptu_swarm::swarm_protected_writes_rules;
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "[flywheel]\nenabled = true\nshow_in_chat = true\n").unwrap();
    let db_path = tmp.path().join("store.db");
    let sock_path = tmp.path().join("s.sock");

    let mem: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut hooks_ctx = Context::new();
    hooks_ctx
        .install(&ProtectedWrites::default().with_rules(swarm_protected_writes_rules()))
        .unwrap();
    let hooks = StoreHooks::new("default", mem.clone(), hooks_ctx).unwrap();
    let store = Store::from_backend_unhooked(mem.clone()).with_hooks(hooks.clone());

    let alice = Caller::human("alice").unwrap();
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-oop-1".into()),
                tags: vec!["task".into(), "status:todo".into(), "channel:main".into()],
                body: json!({ "title": "OOP backfill", "status": "todo", "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();
    // Seed a `store`-owned channel node with stale `show_in_chat: false` to verify `OMITTED_ACTOR`
    // avoids the RPC server's reserved `"store"` owner rejection during startup sync.
    store
        .node_put(
            &Caller::store(),
            NodePutReq {
                id: Some(FLYWHEEL_CHANNEL_NODE_ID.into()),
                tags: impromptu_flywheel::flywheel_channel_node_tags().unwrap(),
                body: impromptu_flywheel::flywheel_channel_node_body(true, false),
                expected_version: None,
            },
        )
        .unwrap();

    struct SharedHookedMem {
        backend: Arc<dyn StoreBackend>,
        hooks: Arc<StoreHooks>,
    }
    impl impromptu_store::rpc_server::StoreServerOpener for SharedHookedMem {
        fn open(
            &self,
            p: &StoreOpenParams,
        ) -> Result<impromptu_store::rpc_server::OpenedStore, impromptu_core::rpc::RpcError> {
            Ok(impromptu_store::rpc_server::OpenedStore {
                backend: Arc::clone(&self.backend),
                backend_name: "memory".into(),
                path: Some(p.target.clone()),
                shared_hooks: Some(Arc::clone(&self.hooks)),
            })
        }
    }
    let opener: Arc<dyn impromptu_store::rpc_server::StoreServerOpener> =
        Arc::new(SharedHookedMem { backend: mem, hooks });
    let srv_sock = sock_path.clone();
    let store_srv = tokio::spawn(async move {
        let _ = run_unix_store_server("store", Some("0.1.0"), opener, &srv_sock).await;
    });
    let tok_file = socket_admin_token_path(&sock_path);
    for _ in 0..200 {
        if sock_path.exists() && tok_file.is_file() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(sock_path.exists() && tok_file.is_file(), "unix store server did not start");

    let mut env = BTreeMap::new();
    env.insert(STORE_SOCKET_ENV.to_string(), sock_path.to_string_lossy().into_owned());

    // 1. With `flywheel_channel` disabled (even if `flywheel` agent group is enabled), `on_hello`
    //    must NOT backfill.
    {
        let (cw, sr) = tokio::io::duplex(64 * 1024);
        let (sw, cr) = tokio::io::duplex(64 * 1024);
        let env_c = env.clone();
        let psrv = tokio::spawn(async move {
            run_plugin_io_with_env(BufReader::new(sr), sw, &env_c).await
        });
        let client = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
        client
            .call(
                impromptu_turn::contract::METHOD_PLUGIN_HELLO,
                json!({
                    "rpc_version": impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION,
                    "agent_id": "store",
                    "host": {
                        "config_path": cfg_path.to_string_lossy(),
                        "store_target": db_path.to_string_lossy(),
                        "principal": "store",
                    },
                    "config": {},
                    "group_configs": {
                        "flywheel": { "enabled": true, "config": {} },
                        "flywheel_channel": { "enabled": false, "config": {} },
                    }
                }),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("hello disabled group");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(store.node_get("task-oop-1").unwrap().unwrap().has_tag("channel:main"));
        let _ = client
            .notify(impromptu_turn::contract::METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" }))
            .await;
        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(5), psrv).await;
    }

    // 2. With `flywheel_channel` enabled and `principal = "store"`, `on_hello` backfills the
    //    human-tagged task and updates the `store`-owned channel node over the armed socket.
    {
        let (cw, sr) = tokio::io::duplex(64 * 1024);
        let (sw, cr) = tokio::io::duplex(64 * 1024);
        let psrv = tokio::spawn(async move {
            run_plugin_io_with_env(BufReader::new(sr), sw, &env).await
        });
        let client = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
        client
            .call(
                impromptu_turn::contract::METHOD_PLUGIN_HELLO,
                json!({
                    "rpc_version": impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION,
                    "agent_id": "store",
                    "host": {
                        "config_path": cfg_path.to_string_lossy(),
                        "store_target": db_path.to_string_lossy(),
                        "principal": "store",
                    },
                    "config": {},
                    "group_configs": {
                        "flywheel_channel": { "enabled": true, "config": {} },
                    }
                }),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("hello store host");
        let mut migrated = false;
        for _ in 0..200 {
            let t = store.node_get("task-oop-1").unwrap().unwrap();
            let ch = store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().unwrap();
            if t.has_tag(FLYWHEEL_CHANNEL_TAG)
                && !t.has_tag("channel:main")
                && ch.body["visible"] == json!(true)
            {
                migrated = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(migrated, "expected OOP store-host on_hello to migrate task-oop-1 and channel node");
        assert!(store.node_get(&task_root_message_id("task-oop-1")).unwrap().is_some());
        assert_eq!(store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().unwrap().owner, "store");
        let _ = client
            .notify(impromptu_turn::contract::METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" }))
            .await;
        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(5), psrv).await;
    }

    store_srv.abort();
}

#[test]
fn channel_populator_and_backfill_do_not_duplicate_wake_router_wakes() {
    use impromptu_swarm::{
        actor_upsert, configure_swarm_store, swarm_protected_writes_rules, ActorUpsertReq,
        AttentionCap, WakeRouter, EVENT_WAKE_DELIVER,
    };

    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut hooks_ctx = Context::new();
    hooks_ctx
        .install(&ProtectedWrites::default().with_rules(swarm_protected_writes_rules()))
        .unwrap();
    let hooks = StoreHooks::new("default", backend.clone(), hooks_ctx).unwrap();
    let store = Store::from_backend_unhooked(backend).with_hooks(hooks);
    configure_swarm_store(&store);

    let admin = Caller::human("admin").unwrap();
    let alice = Caller::human("alice").unwrap();
    let w2 = Caller::agent("w2").unwrap();
    actor_upsert(
        &store,
        &admin,
        ActorUpsertReq {
            id: Some("w1".into()),
            handles: vec!["agent:w1".into(), "role:worker".into()],
            ..Default::default()
        },
    )
    .unwrap();
    actor_upsert(
        &store,
        &admin,
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // Seed two historical tasks + task-owned roots + replies with `@w1`, `notify`, and `@role:lead`
    // BEFORE installing `WakeRouter` + `ChannelPopulator`.
    for (tid, rid, mid) in [
        ("task-hist-a", "msg-hist-a-root", "msg-hist-a-reply"),
        ("task-hist-b", "msg-hist-b-root", "msg-hist-b-reply"),
    ] {
        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(tid.into()),
                        tags: vec!["task".into(), "status:in_progress".into(), "channel:main".into()],
                        owner: alice.principal.clone(),
                        body: json!({
                            "title": format!("Historical {tid} for @w1"),
                            "status": "in_progress",
                            "channel": "main",
                            "thread_id": rid,
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some(rid.into()),
                        tags: vec!["message".into(), "channel:main".into()],
                        owner: alice.principal.clone(),
                        body: json!({
                            "body": format!("[task] {tid} created @w1"),
                            "node_id": tid,
                            "thread_id": rid,
                            "channel": "main",
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some(mid.into()),
                        tags: vec!["message".into(), "channel:main".into()],
                        owner: alice.principal.clone(),
                        body: json!({
                            "body": "Historical ping @w1 @role:lead [blocker]",
                            "notify": ["agent:w1"],
                            "to": ["agent:w1"],
                            "thread_id": rid,
                            "reply_to": rid,
                            "channel": "main",
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: alice.principal.clone(),
                        src: mid.into(),
                        dst: Handle::Node(rid.into()),
                        kind: Some("reply_to".into()),
                    },
                ],
            )
            .unwrap();
    }

    // Install `WakeRouter` + zero-window `AttentionCap` (no coalescing to mask duplicates).
    store.install_hook_plugin(&WakeRouter::default()).unwrap();
    store
        .install_hook_plugin(&AttentionCap {
            enabled: true,
            window_ms: 0,
            max_open_ideas_per_scope: 20,
            deliver_leading_edge: true,
        })
        .unwrap();

    let delivered = |since: u64| -> Vec<String> {
        let mut out: Vec<String> = store
            .events_since(since, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EVENT_WAKE_DELIVER)
            .map(|e| e.target)
            .collect();
        out.sort();
        out
    };

    // 1. Backfill via `ChannelPopulator::on_after` (triggered by projecting `channel:imp::flywheel`,
    //    rewrites committed as `store` principal) -> 0 wakes!
    store.install_hook_plugin(&ChannelPopulator::default()).unwrap();
    let before_hook_backfill = store.head_seq().unwrap();
    store
        .node_put(
            &human_caller(),
            NodePutReq {
                id: Some(FLYWHEEL_CHANNEL_NODE_ID.into()),
                tags: impromptu_flywheel::flywheel_channel_node_tags().unwrap(),
                body: impromptu_flywheel::flywheel_channel_node_body(true, true),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(store.hooks().unwrap().after_errors().is_empty());
    let hist_a = store.node_get("msg-hist-a-reply").unwrap().unwrap();
    assert!(hist_a.has_tag(FLYWHEEL_CHANNEL_TAG));
    assert_eq!(hist_a.owner, alice.principal);
    assert_eq!(hist_a.body["_consolidated_at_version"], json!(hist_a.version));
    assert_eq!(
        delivered(before_hook_backfill),
        Vec::<String>::new(),
        "ChannelPopulator backfill must not re-fire historical wakes"
    );

    // 2. Backfill via `sync_store_channel` (as `human_caller()`) on a separate store with
    //    `WakeRouter` installed -> 0 wakes!
    {
        let b2: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        let h2 = StoreHooks::new("default", b2.clone(), Context::new()).unwrap();
        let s2 = Store::from_backend_unhooked(b2).with_hooks(h2);
        configure_swarm_store(&s2);
        actor_upsert(
            &s2,
            &admin,
            ActorUpsertReq {
                id: Some("w1".into()),
                handles: vec!["agent:w1".into()],
                ..Default::default()
            },
        )
        .unwrap();
        s2.commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-sync".into()),
                    tags: vec!["task".into(), "channel:main".into()],
                    owner: alice.principal.clone(),
                    body: json!({ "title": "Sync task", "thread_id": "msg-sync-root", "channel": "main" }),
                },
                CommitOp::PutNode {
                    id: Some("msg-sync-root".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: alice.principal.clone(),
                    body: json!({
                        "body": "[task] task-sync @w1",
                        "node_id": "task-sync",
                        "thread_id": "msg-sync-root",
                        "channel": "main",
                    }),
                },
            ],
        )
        .unwrap();
        s2.install_hook_plugin(&WakeRouter::default()).unwrap();
        s2.install_hook_plugin(&AttentionCap {
            enabled: true,
            window_ms: 0,
            max_open_ideas_per_scope: 20,
            deliver_leading_edge: true,
        })
        .unwrap();
        let before_sync = s2.head_seq().unwrap();
        let rep = sync_store_channel(
            &s2,
            &human_caller(),
            &FlywheelConfig::default(),
            &ChannelSyncReq::default(),
        )
        .unwrap();
        assert_eq!(rep.tasks_migrated, 1);
        assert_eq!(rep.messages_migrated, 1);
        let sync_wakes: Vec<String> = s2
            .events_since(before_sync, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EVENT_WAKE_DELIVER)
            .map(|e| e.target)
            .collect();
        assert!(sync_wakes.is_empty(), "sync_store_channel backfill must emit 0 wakes: {sync_wakes:?}");
    }

    // 3. Live reply on a task thread committed with `channel:main` mentioning `@w1` is rewritten to
    //    `channel:imp::flywheel` by `ChannelPopulator` -> EXACTLY 1 wake (not 2)!
    let before_live = store.head_seq().unwrap();
    store
        .commit_as(
            &w2,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-live-mention".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: w2.principal.clone(),
                    body: json!({
                        "body": "Hey @w1 please take a look",
                        "thread_id": "msg-hist-b-root",
                        "reply_to": "msg-hist-b-root",
                        "channel": "main",
                    }),
                },
                CommitOp::PutEdge {
                    actor: w2.principal.clone(),
                    src: "msg-live-mention".into(),
                    dst: Handle::Node("msg-hist-b-root".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();
    assert!(store.hooks().unwrap().after_errors().is_empty());
    let live_node = store.node_get("msg-live-mention").unwrap().unwrap();
    assert!(live_node.version > 1, "expected ChannelPopulator rewrite past v1");
    assert_eq!(live_node.owner, w2.principal);
    assert!(live_node.has_tag(FLYWHEEL_CHANNEL_TAG));
    assert_eq!(live_node.body["_consolidated_at_version"], json!(live_node.version));
    assert_eq!(
        delivered(before_live),
        vec!["agent:w1".to_string()],
        "live rerouted reply must deliver exactly 1 wake"
    );

    // 4. Same for a live reply authored by `human_caller()` (`DEFAULT_HUMAN_PRINCIPAL`): v1 still
    //    delivers its single wake before `ChannelPopulator`'s follow-up rewrite is applied, and the
    //    rewrite itself is suppressed.
    let hc = human_caller();
    let before_human_live = store.head_seq().unwrap();
    store
        .commit_as(
            &hc,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-live-human-mention".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: hc.principal.clone(),
                    body: json!({
                        "body": "Please check @w1",
                        "thread_id": "msg-hist-b-root",
                        "reply_to": "msg-hist-b-root",
                        "channel": "main",
                    }),
                },
                CommitOp::PutEdge {
                    actor: hc.principal.clone(),
                    src: "msg-live-human-mention".into(),
                    dst: Handle::Node("msg-hist-b-root".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();
    assert!(store.hooks().unwrap().after_errors().is_empty());
    let live_h = store.node_get("msg-live-human-mention").unwrap().unwrap();
    assert!(live_h.has_tag(FLYWHEEL_CHANNEL_TAG));
    assert_eq!(live_h.owner, hc.principal);
    assert_eq!(
        delivered(before_human_live),
        vec!["agent:w1".to_string()],
        "live human_caller rerouted reply must deliver exactly 1 wake"
    );
}

#[tokio::test]
async fn cleanup_preserves_active_and_paged_out_pm_shepherds() {
    let store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
    let caller = Caller::new("agent:lead");
    for (id, tags, meta) in [
        (
            "agent:pm-task-active",
            vec!["actor", "agent", "ephemeral", "ephemeral_for:task-1", "role:pm"],
            json!({ "pool_binding": "goal_shepherd", "goal_id": "task-1" }),
        ),
        (
            "agent:pm-task-paged",
            vec!["actor", "agent", "ephemeral", "ephemeral_for:task-2", "role:pm", "offline", "paged_out"],
            json!({ "pool_binding": "goal_shepherd", "goal_id": "task-2", "paged_out": true }),
        ),
        (
            "agent:pm-goal-3",
            vec!["actor", "agent", "ephemeral", "ephemeral_for:goal-3", "role:pm"],
            json!({ "pool_binding": "goal_shepherd", "goal_id": "goal-3" }),
        ),
    ] {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    body: json!({ "meta": meta }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    let mut cfg = FlywheelConfig::default();
    cfg.cleanup.prune_tmp_dirs = false;
    let report = run_store_cleanup(&store, &caller, &cfg, &CleanupReq::default()).await.unwrap();
    assert!(report.reaped_workers.is_empty(), "unexpected reap: {report:?}");
    for id in ["agent:pm-task-active", "agent:pm-task-paged", "agent:pm-goal-3"] {
        assert!(
            report.preserved_workers.iter().any(|e| e.target == id && e.reason == "goal_shepherd"),
            "expected {id} preserved as goal_shepherd: {report:?}"
        );
    }
}

#[test]
fn m1_3_landing_gate_container_skip_dummy_child_veto_and_activity_thread_id() {
    use impromptu_store::Precondition;
    let mut cfg = FlywheelConfig::default();
    cfg.promotion.dev_url = Some("http://127.0.0.1:7701".to_string());
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut hooks_ctx = Context::new();
    hooks_ctx.install(&LandingGate::new(cfg.clone())).unwrap();
    hooks_ctx.install(&ChannelPopulator::new(cfg.clone())).unwrap();
    hooks_ctx.install(&WorkspaceCleaner::new(cfg)).unwrap();
    let hooks = StoreHooks::new("default", backend.clone(), hooks_ctx).unwrap();
    let store = Store::from_backend_unhooked(backend).with_hooks(hooks);
    let lead = Caller::agent("lead").unwrap();
    let human = Caller::human("alice").unwrap();

    // 1. Seed a real container (`container-clean`), a dummy-child container carrying
    //    `pending_change` (`container-dirty`), a spoofed `task:container` with 0 children
    //    (`container-spoof`), and a legacy `goal` node (`goal-legacy`).
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("leaf-1".into()),
                    tags: vec!["task".into(), "status:done".into()],
                    owner: lead.principal.clone(),
                    body: json!({ "title": "Leaf 1", "status": "done" }),
                },
                CommitOp::PutNode {
                    id: Some("container-clean".into()),
                    tags: vec!["task".into(), "task:container".into(), "status:todo".into()],
                    owner: lead.principal.clone(),
                    body: json!({ "title": "Clean epic", "status": "todo" }),
                },
                CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "leaf-1".into(),
                    dst: Handle::Node("container-clean".into()),
                    kind: Some("subtask_of".into()),
                },
                CommitOp::PutNode {
                    id: Some("leaf-dummy".into()),
                    tags: vec!["task".into(), "status:done".into()],
                    owner: lead.principal.clone(),
                    body: json!({ "title": "Dummy child", "status": "done" }),
                },
                CommitOp::PutNode {
                    id: Some("container-dirty".into()),
                    tags: vec!["task".into(), "task:container".into(), "status:in_progress".into()],
                    owner: lead.principal.clone(),
                    body: json!({
                        "title": "Dirty epic with pending_change",
                        "status": "in_progress",
                        "pending_change": "rev/999001",
                    }),
                },
                CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "leaf-dummy".into(),
                    dst: Handle::Node("container-dirty".into()),
                    kind: Some("subtask_of".into()),
                },
                CommitOp::PutNode {
                    id: Some("container-spoof".into()),
                    tags: vec!["task".into(), "task:container".into(), "status:in_progress".into()],
                    owner: lead.principal.clone(),
                    body: json!({
                        "title": "Spoofed container",
                        "status": "in_progress",
                        "pending_cl": "rev/999002",
                    }),
                },
                CommitOp::PutNode {
                    id: Some("human-msg".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: human.principal.clone(),
                    body: json!({ "body": "Ship legacy goal", "channel": "main" }),
                },
                CommitOp::PutNode {
                    id: Some("goal-legacy".into()),
                    tags: vec!["goal".into(), "status:in_progress".into()],
                    owner: lead.principal.clone(),
                    body: json!({
                        "title": "Legacy goal",
                        "status": "in_progress",
                        "thread_id": "human-msg",
                        "pending_change": "rev/999003",
                    }),
                },
            ],
        )
        .unwrap();

    // `ChannelPopulator` writes `activity_thread_id` (and keeps `flywheel_thread_id` during M1-M3).
    let leaf = store.node_get("leaf-1").unwrap().unwrap();
    assert_eq!(leaf.body["activity_thread_id"], json!(task_root_message_id("leaf-1")));
    let legacy = store.node_get("goal-legacy").unwrap().unwrap();
    assert_eq!(legacy.body["activity_thread_id"], json!(task_root_message_id("goal-legacy")));
    assert_eq!(legacy.body["flywheel_thread_id"], json!(task_root_message_id("goal-legacy")));
    assert_eq!(legacy.body["thread_id"], json!("human-msg"));

    // Clean container skips `LandingGate` cleanly.
    let cc = store.node_get("container-clean").unwrap().unwrap();
    store
        .commit_as(
            &lead,
            &[Precondition::NodeVersion { id: "container-clean".into(), expected: cc.version }],
            &[
                CommitOp::RemoveTags {
                    actor: lead.principal.clone(),
                    id: "container-clean".into(),
                    tags: vec!["status:todo".into()],
                },
                CommitOp::AddTags {
                    actor: lead.principal.clone(),
                    id: "container-clean".into(),
                    tags: vec!["status:done".into()],
                },
            ],
        )
        .unwrap();

    // Container carrying `pending_change` is BLOCKED despite live `subtask_of` child (no dummy-child bypass).
    let cd = store.node_get("container-dirty").unwrap().unwrap();
    let err_dirty = store
        .commit_as(
            &lead,
            &[Precondition::NodeVersion { id: "container-dirty".into(), expected: cd.version }],
            &[
                CommitOp::RemoveTags {
                    actor: lead.principal.clone(),
                    id: "container-dirty".into(),
                    tags: vec!["status:in_progress".into()],
                },
                CommitOp::AddTags {
                    actor: lead.principal.clone(),
                    id: "container-dirty".into(),
                    tags: vec!["status:done".into()],
                },
            ],
        )
        .unwrap_err();
    assert!(err_dirty.to_string().contains("no verified submitted_cl"), "err={err_dirty}");

    // Spoofed `task:container` with 0 children is BLOCKED.
    let cs = store.node_get("container-spoof").unwrap().unwrap();
    let err_spoof = store
        .commit_as(
            &lead,
            &[Precondition::NodeVersion { id: "container-spoof".into(), expected: cs.version }],
            &[
                CommitOp::RemoveTags {
                    actor: lead.principal.clone(),
                    id: "container-spoof".into(),
                    tags: vec!["status:in_progress".into()],
                },
                CommitOp::AddTags {
                    actor: lead.principal.clone(),
                    id: "container-spoof".into(),
                    tags: vec!["status:done".into()],
                },
            ],
        )
        .unwrap_err();
    assert!(err_spoof.to_string().contains("no verified submitted_cl"), "err={err_spoof}");

    // Legacy `goal` node with `pending_change` is BLOCKED until `submitted_change` is set.
    let gl = store.node_get("goal-legacy").unwrap().unwrap();
    let err_goal = store
        .commit_as(
            &lead,
            &[Precondition::NodeVersion { id: "goal-legacy".into(), expected: gl.version }],
            &[
                CommitOp::RemoveTags {
                    actor: lead.principal.clone(),
                    id: "goal-legacy".into(),
                    tags: vec!["status:in_progress".into()],
                },
                CommitOp::AddTags {
                    actor: lead.principal.clone(),
                    id: "goal-legacy".into(),
                    tags: vec!["status:done".into()],
                },
            ],
        )
        .unwrap_err();
    assert!(err_goal.to_string().contains("no verified submitted_cl"), "err={err_goal}");

    // Setting `submitted_change` + `dev_verified` lets legacy `goal` close cleanly!
    let gl = store.node_get("goal-legacy").unwrap().unwrap();
    store
        .commit_as(
            &lead,
            &[Precondition::NodeVersion { id: "goal-legacy".into(), expected: gl.version }],
            &[
                CommitOp::PatchNode {
                    actor: lead.principal.clone(),
                    id: "goal-legacy".into(),
                    patch: json!({ "submitted_change": "rev/999003", "dev_verified": "rev/999003" }),
                },
                CommitOp::RemoveTags {
                    actor: lead.principal.clone(),
                    id: "goal-legacy".into(),
                    tags: vec!["status:in_progress".into()],
                },
                CommitOp::AddTags {
                    actor: lead.principal.clone(),
                    id: "goal-legacy".into(),
                    tags: vec!["status:done".into()],
                },
            ],
        )
        .unwrap();

    // Task carrying `submitted_change` (without `pending_change`) + dummy `subtask_of` child STILL
    // enforces `dev_verified` gate (cannot skip by attaching dummy child after moving pending -> submitted).
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("child-1".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "title": "Dummy child" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("submitted-with-dummy".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({ "title": "Submitted leaf", "submitted_change": "rev/999004" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .edge_put_kind(
            &lead,
            "child-1",
            &impromptu_store::Handle::Node("submitted-with-dummy".into()),
            "subtask_of",
        )
        .unwrap();
    let swd = store.node_get("submitted-with-dummy").unwrap().unwrap();
    let err_swd = store
        .commit_as(
            &lead,
            &[Precondition::NodeVersion { id: "submitted-with-dummy".into(), expected: swd.version }],
            &[
                CommitOp::RemoveTags {
                    actor: lead.principal.clone(),
                    id: "submitted-with-dummy".into(),
                    tags: vec!["status:in_progress".into()],
                },
                CommitOp::AddTags {
                    actor: lead.principal.clone(),
                    id: "submitted-with-dummy".into(),
                    tags: vec!["status:done".into()],
                },
            ],
        )
        .unwrap_err();
    assert!(err_swd.to_string().contains("dev_verified"), "err={err_swd}");
}

fn copy_dir_deref(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for ent in fs::read_dir(src).unwrap().flatten() {
        let p = ent.path();
        let out = dst.join(ent.file_name());
        if p.is_dir() {
            copy_dir_deref(&p, &out);
        } else if p.is_file() {
            fs::copy(&p, &out).unwrap();
        }
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[derive(Default)]
struct MockTrainHarness {
    submit_calls: Mutex<Vec<String>>,
    submit_results: Mutex<BTreeMap<String, SubmitOutcome>>,
    submit_active: Mutex<BTreeSet<String>>,
    submit_max_concurrent: Mutex<usize>,
    submit_overlaps_observed: Mutex<Vec<(String, String)>>,
    submit_barrier: Option<(String, Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    diff_result: Mutex<BTreeMap<(u64, u64), DiffRangeResult>>,
    failing_cls: Mutex<BTreeSet<u64>>,
    canary_entered: Option<(u64, Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    docs_calls: Mutex<Vec<(u64, u64)>>,
    ui_calls: Mutex<Vec<(u64, u64, u64)>>,
    canary_calls: Mutex<Vec<(u64, BatchTier, u64)>>,
    promote_calls: Mutex<Vec<(u64, BatchTier, u64)>>,
    rollback_calls: Mutex<usize>,
}

impl MockTrainHarness {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

impl SubmitRunner for MockTrainHarness {
    fn run_submit<'a>(
        &'a self,
        task: &'a Node,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, SubmitOutcome> {
        Box::pin(async move {
            self.submit_calls.lock().unwrap().push(task.id.clone());
            {
                let mut active = self.submit_active.lock().unwrap();
                for existing in active.iter() {
                    self.submit_overlaps_observed
                        .lock()
                        .unwrap()
                        .push((existing.clone(), task.id.clone()));
                }
                active.insert(task.id.clone());
                let mut max_c = self.submit_max_concurrent.lock().unwrap();
                *max_c = (*max_c).max(active.len());
            }
            if let Some((ref target_id, ref entered, ref release)) = self.submit_barrier {
                if &task.id == target_id {
                    entered.notify_one();
                    release.notified().await;
                }
            } else {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            self.submit_active.lock().unwrap().remove(&task.id);
            self.submit_results
                .lock()
                .unwrap()
                .get(&task.id)
                .cloned()
                .unwrap_or_else(|| SubmitOutcome::Fatal {
                    error: format!("unscripted task {}", task.id),
                })
        })
    }
}

impl PromoteRunner for MockTrainHarness {
    fn diff_range<'a>(
        &'a self,
        from_rev: u64,
        to_rev: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<DiffRangeResult, String>> {
        Box::pin(async move {
            Ok(self
                .diff_result
                .lock()
                .unwrap()
                .get(&(from_rev, to_rev))
                .cloned()
                .unwrap_or_default())
        })
    }

    fn verify_docs<'a>(
        &'a self,
        from_rev: u64,
        to_rev: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            self.docs_calls.lock().unwrap().push((from_rev, to_rev));
            Ok(json!({ "tier": "docs_only", "to_rev": to_rev }))
        })
    }

    fn promote_ui<'a>(
        &'a self,
        from_rev: u64,
        to_rev: u64,
        min_binary_cl: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            self.ui_calls.lock().unwrap().push((from_rev, to_rev, min_binary_cl));
            Ok(json!({ "tier": "ui_only", "to_rev": to_rev, "min_binary_cl": min_binary_cl }))
        })
    }

    fn verify_canary_rev<'a>(
        &'a self,
        rev: u64,
        tier: BatchTier,
        min_binary_cl: u64,
        _tip_task: &'a Node,
        batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            self.canary_calls.lock().unwrap().push((rev, tier, min_binary_cl));
            if let Some((gate_rev, ref entered, ref release)) = self.canary_entered {
                if rev == gate_rev {
                    entered.notify_one();
                    release.notified().await;
                }
            }
            let failing = self.failing_cls.lock().unwrap();
            if let Some(bad) = batch_cls.iter().find(|cl| failing.contains(cl)) {
                return Err(PromoteCmdError::Fatal(format!("canary failed at cl/{bad}")));
            }
            Ok(json!({ "canary_ok": rev }))
        })
    }

    fn promote_main_rev<'a>(
        &'a self,
        rev: u64,
        tier: BatchTier,
        min_binary_cl: u64,
        _tip_task: &'a Node,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            self.promote_calls.lock().unwrap().push((rev, tier, min_binary_cl));
            Ok(json!({ "promoted": rev }))
        })
    }

    fn rollback_main<'a>(
        &'a self,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            *self.rollback_calls.lock().unwrap() += 1;
            Ok(())
        })
    }
}

fn train_test_cfg() -> FlywheelConfig {
    let mut cfg = FlywheelConfig {
        scope_channels: vec!["imp::flywheel".into()],
        ..Default::default()
    };
    cfg.landing.submit_cmd = Some(vec!["mock-submit".into()]);
    cfg.landing.max_concurrent_submits = 4;
    cfg.promotion.dev_url = Some("http://127.0.0.1:7701".into());
    cfg.promotion.main_url = Some("http://127.0.0.1:7700".into());
    cfg.promotion.stage_dev_cmd = Some(vec!["mock-stage-dev".into()]);
    cfg.promotion.promote_main_cmd = Some(vec!["mock-promote-main".into()]);
    cfg.promotion.ui_promote_cmd = Some(vec!["mock-ui-promote".into()]);
    cfg.promotion.docs_verify_cmd = Some(vec!["mock-docs-verify".into()]);
    cfg.promotion.auto_bisect = true;
    cfg
}

fn put_flywheel_task(
    store: &Store,
    id: &str,
    channel: &str,
    status: &str,
    extra_tags: &[&str],
    body: Value,
) {
    let mut tags = vec!["task".to_string(), format!("channel:{channel}"), format!("status:{status}")];
    tags.extend(extra_tags.iter().map(|s| (*s).to_string()));
    let mut b = body.as_object().cloned().unwrap_or_default();
    b.entry("title").or_insert_with(|| json!(id));
    b.insert("status".into(), json!(status));
    b.insert("channel".into(), json!(channel));
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq { id: Some(id.into()), tags, body: Value::Object(b), expected_version: None },
        )
        .unwrap();
}

#[tokio::test]
async fn promote_train_coalesces_batch_and_closes_tasks_with_dev_verified() {
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());

    for (i, cl) in [101u64, 102, 103, 104, 105].into_iter().enumerate() {
        put_flywheel_task(
            &store,
            &format!("t-{i}"),
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("p{i}/**")] }),
        );
    }

    let harness = MockTrainHarness::new();
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );

    let outcome = train.run_promote_once().await.unwrap();
    assert_eq!(
        outcome,
        PromoteStepOutcome::Promoted {
            target_rev: 105,
            max_binary_cl: 105,
            tier: BatchTier::Binary,
            closed_tasks: vec![
                "t-0".into(),
                "t-1".into(),
                "t-2".into(),
                "t-3".into(),
                "t-4".into(),
            ],
        }
    );
    assert_eq!(harness.canary_calls.lock().unwrap().as_slice(), &[(105, BatchTier::Binary, 105)]);
    assert_eq!(harness.promote_calls.lock().unwrap().as_slice(), &[(105, BatchTier::Binary, 105)]);
    for i in 0..5 {
        let n = store.node_get(&format!("t-{i}")).unwrap().unwrap();
        assert!(n.has_tag("status:done"));
        assert_eq!(n.body["dev_verified_cl"], json!(105));
    }
}

#[tokio::test]
async fn promote_train_double_buffers_submit_lane_during_canary_promotion() {
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());

    put_flywheel_task(
        &store,
        "t-k1",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 103, "file_scopes": ["a/**"] }),
    );
    put_flywheel_task(
        &store,
        "t-k2",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "500", "file_scopes": ["b/**"] }),
    );

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let harness_inner = MockTrainHarness {
        canary_entered: Some((103, entered.clone(), release.clone())),
        ..Default::default()
    };
    harness_inner.submit_results.lock().unwrap().insert(
        "t-k2".into(),
        SubmitOutcome::Submitted { submitted_cl: 106, receipt: json!({ "submitted_cl": 106 }) },
    );
    let harness = Arc::new(harness_inner);

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );

    let prom_train = train.clone();
    let prom_fut = tokio::spawn(async move { prom_train.run_promote_once().await });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("Batch K entered canary");

    // While Batch K (103) is blocked in canary verification, Batch K+1 (t-k2) MUST submit freely!
    let sub_rep = tokio::time::timeout(Duration::from_secs(5), train.run_submit_once())
        .await
        .expect("submit lane did not block on promote lane")
        .unwrap();
    assert_eq!(sub_rep.submitted, vec![("t-k2".into(), 106)]);

    release.notify_one();
    let out1 = prom_fut.await.unwrap().unwrap();
    assert_eq!(
        out1,
        PromoteStepOutcome::Promoted {
            target_rev: 103,
            max_binary_cl: 103,
            tier: BatchTier::Binary,
            closed_tasks: vec!["t-k1".into()],
        }
    );
    // t-k2 (cl/106 > 103) stays approved until Batch K+1 runs!
    let tk2_mid = store.node_get("t-k2").unwrap().unwrap();
    assert!(tk2_mid.has_tag("status:approved"));

    let out2 = train.run_promote_once().await.unwrap();
    assert_eq!(
        out2,
        PromoteStepOutcome::Promoted {
            target_rev: 106,
            max_binary_cl: 106,
            tier: BatchTier::Binary,
            closed_tasks: vec!["t-k2".into()],
        }
    );
}

#[tokio::test]
async fn promote_train_parallel_disjoint_submits_and_conflict_isolation() {
    let cfg = train_test_cfg();
    let store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));

    put_flywheel_task(
        &store,
        "t-ui1",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "201", "file_scopes": ["ui/**"] }),
    );
    put_flywheel_task(
        &store,
        "t-docs",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "202", "file_scopes": ["docs/**"] }),
    );
    put_flywheel_task(
        &store,
        "t-ui2",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "203", "file_scopes": ["ui/sub/**"] }),
    );

    let harness = MockTrainHarness::new();
    {
        let mut res = harness.submit_results.lock().unwrap();
        res.insert(
            "t-ui1".into(),
            SubmitOutcome::Submitted { submitted_cl: 301, receipt: json!({ "submitted_cl": 301 }) },
        );
        res.insert(
            "t-docs".into(),
            SubmitOutcome::Conflict { error: "merge conflict in docs/x.md".into() },
        );
        res.insert(
            "t-ui2".into(),
            SubmitOutcome::Submitted { submitted_cl: 303, receipt: json!({ "submitted_cl": 303 }) },
        );
    }

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );

    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(rep.conflicts, vec!["t-docs".to_string()]);
    assert_eq!(rep.submitted.len(), 2);
    assert!(*harness.submit_max_concurrent.lock().unwrap() >= 2);
    let overlaps = harness.submit_overlaps_observed.lock().unwrap().clone();
    assert!(
        !overlaps.contains(&("t-ui1".into(), "t-ui2".into()))
            && !overlaps.contains(&("t-ui2".into(), "t-ui1".into())),
        "overlapping ui/** and ui/sub/** must serialize: {overlaps:?}"
    );

    // Only t-docs returned to in_progress; t-ui1 and t-ui2 stayed approved with submitted_cl!
    assert!(store.node_get("t-docs").unwrap().unwrap().has_tag("status:in_progress"));
    assert!(store.node_get("t-ui1").unwrap().unwrap().has_tag("status:approved"));
    assert_eq!(store.node_get("t-ui1").unwrap().unwrap().body["submitted_cl"], json!(301));
}

#[tokio::test]
async fn promote_train_tiered_fast_paths_and_mixed_batch_preserve_binary_watermark() {
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());

    let harness = MockTrainHarness::new();
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );

    // Step 1: Binary baseline cl/100 lands.
    put_flywheel_task(
        &store,
        "t-bin",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 100, "file_scopes": ["core/**"] }),
    );
    harness.diff_result.lock().unwrap().insert(
        (0, 100),
        DiffRangeResult {
            files: vec![RepoChangedFile::new("core/src/lib.rs", false)],
            per_rev: BTreeMap::from([(100, vec![RepoChangedFile::new("core/src/lib.rs", false)])]),
        },
    );
    let r_bin = train.run_promote_once().await.unwrap();
    assert!(matches!(
        r_bin,
        PromoteStepOutcome::Promoted { target_rev: 100, max_binary_cl: 100, tier: BatchTier::Binary, .. }
    ));

    // Step 2: Docs-only batch [101] skips canary & UI promote.
    put_flywheel_task(
        &store,
        "t-doc",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 101, "file_scopes": ["README.md"] }),
    );
    harness.diff_result.lock().unwrap().insert(
        (100, 101),
        DiffRangeResult {
            files: vec![RepoChangedFile::new("README.md", false)],
            per_rev: BTreeMap::from([(101, vec![RepoChangedFile::new("README.md", false)])]),
        },
    );
    let r_doc = train.run_promote_once().await.unwrap();
    assert!(matches!(
        r_doc,
        PromoteStepOutcome::Promoted { target_rev: 101, max_binary_cl: 100, tier: BatchTier::DocsOnly, .. }
    ));
    assert_eq!(harness.docs_calls.lock().unwrap().as_slice(), &[(100, 101)]);

    // Step 3: Mixed [DocsOnly 102, UiOnly 103] promotes via UiOnly with min_binary_cl=100!
    put_flywheel_task(
        &store,
        "t-doc2",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 102, "file_scopes": ["docs/**"] }),
    );
    put_flywheel_task(
        &store,
        "t-ui",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 103, "file_scopes": ["ui/**"] }),
    );
    harness.diff_result.lock().unwrap().insert(
        (101, 103),
        DiffRangeResult {
            files: vec![
                RepoChangedFile::new("docs/guide.md", false),
                RepoChangedFile::new("ui/core/app.ts", false),
                RepoChangedFile::new("ui/core/dist/app.js", false),
            ],
            per_rev: BTreeMap::from([
                (102, vec![RepoChangedFile::new("docs/guide.md", false)]),
                (
                    103,
                    vec![
                        RepoChangedFile::new("ui/core/app.ts", false),
                        RepoChangedFile::new("ui/core/dist/app.js", false),
                    ],
                ),
            ]),
        },
    );
    let r_ui = train.run_promote_once().await.unwrap();
    assert_eq!(
        r_ui,
        PromoteStepOutcome::Promoted {
            target_rev: 103,
            max_binary_cl: 100,
            tier: BatchTier::UiOnly,
            closed_tasks: vec!["t-doc2".into(), "t-ui".into()],
        }
    );
    assert_eq!(harness.ui_calls.lock().unwrap().as_slice(), &[(101, 103, 100)]);
    // Binary canary was only invoked once for cl/100!
    assert_eq!(harness.canary_calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn promote_train_auto_bisect_promotes_passing_prefix_and_isolates_culprit() {
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());

    for (id, cl) in [("t-1", 101u64), ("t-2", 102), ("t-3", 103)] {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("{id}/**")] }),
        );
    }

    let harness = MockTrainHarness::new();
    harness.failing_cls.lock().unwrap().insert(102);

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );

    let out = train.run_promote_once().await.unwrap();
    assert!(
        matches!(
            &out,
            PromoteStepOutcome::Bisected {
                promoted_rev: Some(101),
                closed_tasks,
                culprit_cl: 102,
                culprit_tasks,
                ..
            } if closed_tasks == &vec!["t-1".to_string()] && culprit_tasks == &vec!["t-2".to_string()]
        ),
        "unexpected bisect outcome: {out:?}"
    );
    assert!(store.node_get("t-1").unwrap().unwrap().has_tag("status:done"));
    let t2 = store.node_get("t-2").unwrap().unwrap();
    assert!(t2.has_tag("status:blocked"));
    assert_eq!(t2.body["bisect_culprit"], json!(true));
    assert!(store.node_get("t-3").unwrap().unwrap().has_tag("status:approved"));
    assert_eq!(train.load_state().unwrap().0.last_promoted_rev, 101);
}

#[tokio::test]
async fn flywheel_scope_excludes_cos_other_repo_and_non_flywheel_tasks() {
    let mut cfg = train_test_cfg();
    cfg.scope_repos = vec!["impromptu".into()];
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    store.install_hook_plugin(&LandingGate::new(cfg.clone())).unwrap();
    store.install_hook_plugin(&ChannelPopulator::new(cfg.clone())).unwrap();

    put_flywheel_task(
        &store,
        "t-cos",
        "cos",
        "approved",
        &[],
        json!({ "pending_cl": "901" }),
    );
    put_flywheel_task(
        &store,
        "t-other-repo",
        "main",
        "approved",
        &["repo:other_repo"],
        json!({ "pending_cl": "902", "repo": "other_repo" }),
    );
    put_flywheel_task(
        &store,
        "t-main-user",
        "main",
        "approved",
        &[],
        json!({ "pending_cl": "903" }),
    );
    put_flywheel_task(
        &store,
        "t-fw",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "904", "repo": "impromptu", "file_scopes": ["ui/**"] }),
    );

    let harness = MockTrainHarness::new();
    harness.submit_results.lock().unwrap().insert(
        "t-fw".into(),
        SubmitOutcome::Submitted { submitted_cl: 904, receipt: json!({ "submitted_cl": 904 }) },
    );

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );

    let sub = train.run_submit_once().await.unwrap();
    assert_eq!(sub.submitted, vec![("t-fw".into(), 904)]);
    let prom = train.run_promote_once().await.unwrap();
    assert!(matches!(prom, PromoteStepOutcome::Promoted { target_rev: 904, .. }));

    // None of t-cos, t-other-repo, t-main-user were hijacked into imp::flywheel or blocked on done!
    for id in ["t-cos", "t-other-repo", "t-main-user"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(!n.has_tag(FLYWHEEL_CHANNEL_TAG), "{id} must NOT enter imp::flywheel: {:?}", n.tags);
        assert!(n.has_tag("status:approved"));
        // Even closing a `cos` / `other_repo` / non-scoped task with pending_cl is NOT blocked by LandingGate!
        store
            .commit_as(
                &Caller::new("human:owner"),
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: id.into(),
                        tags: vec!["status:approved".into()],
                        actor: "human:owner".into(),
                    },
                    CommitOp::AddTags {
                        id: id.into(),
                        tags: vec!["status:done".into()],
                        actor: "human:owner".into(),
                    },
                ],
            )
            .expect("non-flywheel task must NOT be gated by LandingGate");
    }
}

#[tokio::test]
async fn promote_train_rebound_clears_worker_sets_redispatch_and_invalidates_fast_track() {
    let mut cfg = train_test_cfg();
    cfg.landing.max_consecutive_failures = 1;
    let store = store_with_flywheel(cfg.clone());

    put_flywheel_task(
        &store,
        "t-ft",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_cl": "501",
            "auto_dispatched": true,
            "dispatched_worker": "worker501",
            "fast_track_approval": {
                "change_id": "501",
                "snapshot_hash": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            },
            "file_scopes": ["ui/components/**"]
        }),
    );

    let harness = MockTrainHarness::new();
    harness.submit_results.lock().unwrap().insert(
        "t-ft".into(),
        SubmitOutcome::Conflict { error: "merge conflict in ui/components/badge.css".into() },
    );

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );

    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(rep.conflicts, vec!["t-ft".to_string()]);

    let n = store.node_get("t-ft").unwrap().unwrap();
    assert!(n.has_tag("status:in_progress"));
    assert_eq!(n.body["status"], json!("in_progress"));
    assert!(n.body["dispatched_worker"].is_null());
    assert_eq!(n.body["needs_redispatch"], json!(true));
    assert!(n.body["fast_track_approval"].is_null());
    assert_eq!(n.body["fast_track_invalidated"]["change_id"], json!("501"));
}

#[tokio::test]
async fn promote_train_mixed_binary_watermark_unsynced_docs_plugin_roots_and_culprit_hold() {
    let mut cfg = train_test_cfg();
    // Point workspace_root at an empty directory (simulating unsynced workspace before VCS sync).
    let unsynced = tempfile::tempdir().unwrap();
    cfg.promotion.workspace_root = Some(unsynced.path().display().to_string());
    cfg.promotion.plugin_roots = vec!["plugins".into(), "vendor/plugins".into()];
    let store = store_with_flywheel(cfg.clone());

    let harness = MockTrainHarness::new();
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness.clone(),
    );

    // 1. Mixed [103 (Binary), 105 (newly added DocsOnly)] sets last_promoted_binary_rev=103 (NOT 105!).
    put_flywheel_task(
        &store,
        "t-bin103",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 103, "file_scopes": ["core/**"] }),
    );
    put_flywheel_task(
        &store,
        "t-doc105",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 105, "file_scopes": ["docs/**"] }),
    );
    harness.diff_result.lock().unwrap().insert(
        (0, 105),
        DiffRangeResult {
            files: vec![
                RepoChangedFile::new("core/src/lib.rs", false),
                RepoChangedFile::new("docs/new_brand_new_guide.md", false),
            ],
            per_rev: BTreeMap::from([
                (103, vec![RepoChangedFile::new("core/src/lib.rs", false)]),
                (105, vec![RepoChangedFile::new("docs/new_brand_new_guide.md", false)]),
            ]),
        },
    );
    let r_mix = train.run_promote_once().await.unwrap();
    assert_eq!(
        r_mix,
        PromoteStepOutcome::Promoted {
            target_rev: 105,
            max_binary_cl: 103,
            tier: BatchTier::Binary,
            closed_tasks: vec!["t-bin103".into(), "t-doc105".into()],
        }
    );

    // 2. Newly added doc file (not yet on disk in unsynced workspace_root) still classifies as DocsOnly.
    put_flywheel_task(
        &store,
        "t-doc106",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 106, "file_scopes": ["docs/**"] }),
    );
    harness.diff_result.lock().unwrap().insert(
        (105, 106),
        DiffRangeResult {
            files: vec![RepoChangedFile::new("docs/brand_new_unsynced.md", false)],
            per_rev: BTreeMap::from([(106, vec![RepoChangedFile::new("docs/brand_new_unsynced.md", false)])]),
        },
    );
    let r_doc = train.run_promote_once().await.unwrap();
    assert!(matches!(
        r_doc,
        PromoteStepOutcome::Promoted { target_rev: 106, max_binary_cl: 103, tier: BatchTier::DocsOnly, .. }
    ));

    // 3. Downstream plugin root `vendor/plugins/<p>/ui/**` classifies as UiOnly.
    put_flywheel_task(
        &store,
        "t-gui107",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 107, "file_scopes": ["vendor/plugins/chat/ui/**"] }),
    );
    harness.diff_result.lock().unwrap().insert(
        (106, 107),
        DiffRangeResult {
            files: vec![RepoChangedFile::new("vendor/plugins/chat/ui/panel.css", false)],
            per_rev: BTreeMap::from([(
                107,
                vec![RepoChangedFile::new("vendor/plugins/chat/ui/panel.css", false)],
            )]),
        },
    );
    let r_ui = train.run_promote_once().await.unwrap();
    assert!(matches!(
        r_ui,
        PromoteStepOutcome::Promoted { target_rev: 107, max_binary_cl: 103, tier: BatchTier::UiOnly, .. }
    ));

    // 4. Post-bisect [108 (good), 109 (bad), 110 (good)] promotes 108, blocks 109, holds 110
    //    behind 109 instead of falsely blocking 110, then promotes 110+111 once fix 111 submits!
    for (id, cl) in [("t-108", 108u64), ("t-109", 109), ("t-110", 110)] {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("{id}/**")] }),
        );
    }
    harness.failing_cls.lock().unwrap().insert(109);
    let r_bis = train.run_promote_once().await.unwrap();
    assert!(matches!(
        r_bis,
        PromoteStepOutcome::Bisected { promoted_rev: Some(108), culprit_cl: 109, .. }
    ));
    let r_hold = train.run_promote_once().await.unwrap();
    assert_eq!(
        r_hold,
        PromoteStepOutcome::DeferredBehindCulprit { culprit_cl: 109, blocked_batch_tip: 110 }
    );
    assert!(store.node_get("t-110").unwrap().unwrap().has_tag("status:approved"));

    // Simulate fix CL 111 landing and resolving culprit 109.
    harness.failing_cls.lock().unwrap().clear();
    put_flywheel_task(
        &store,
        "t-111",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 111, "file_scopes": ["fix/**"] }),
    );
    let r_recover = train.run_promote_once().await.unwrap();
    assert!(matches!(
        r_recover,
        PromoteStepOutcome::Promoted { target_rev: 111, .. }
    ));
    assert!(store.node_get("t-110").unwrap().unwrap().has_tag("status:done"));
    assert!(store.node_get("t-111").unwrap().unwrap().has_tag("status:done"));

    // 5. Unset `ui_promote_cmd` downgrades UiOnly -> Binary instead of perpetual TempFail.
    let mut no_ui_cfg = cfg;
    no_ui_cfg.promotion.ui_promote_cmd = None;
    let train_no_ui = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(no_ui_cfg)),
        harness.clone(),
        harness,
    );
    put_flywheel_task(
        &store,
        "t-ui112",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 112, "file_scopes": ["ui/**"] }),
    );
    let r_fallback = train_no_ui.run_promote_once().await.unwrap();
    assert!(matches!(
        r_fallback,
        PromoteStepOutcome::Promoted { target_rev: 112, tier: BatchTier::Binary, .. }
    ));
}

#[derive(Default)]
struct MockIntegrationOps {
    reset_calls: Mutex<Vec<Option<u64>>>,
    stack_calls: Mutex<Vec<(String, Option<u64>)>>,
    verify_calls: Mutex<Vec<Vec<String>>>,
    rebase_calls: Mutex<Vec<(Option<u64>, Vec<String>)>>,
    stack_outcomes: Mutex<BTreeMap<String, StackCandidateOutcome>>,
    failing_task_in_verify: Mutex<Option<String>>,
    verify_delay_ms: u64,
    rebase_outcome: Mutex<Option<HeadRebaseOutcome>>,
    on_verify_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    on_stack_entered: Option<(String, Arc<tokio::sync::Notify>)>,
}

impl MockIntegrationOps {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

impl IntegrationWorkspaceOps for MockIntegrationOps {
    fn reset_and_prepare<'a>(
        &'a self,
        base_rev: Option<u64>,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
        Box::pin(async move {
            self.reset_calls.lock().unwrap().push(base_rev);
            Ok(IntegrationPrepReceipt {
                workspace_root: PathBuf::from("/tmp/mock_integration_ws"),
                base_rev,
            })
        })
    }

    fn prepare_candidate_disjoint<'a>(
        &'a self,
        _task: &'a Node,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<CandidatePrepOutcome, String>> {
        Box::pin(async move { Ok(CandidatePrepOutcome::Ready) })
    }

    fn try_stack_candidate<'a>(
        &'a self,
        task: &'a Node,
        prep: &'a IntegrationPrepReceipt,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<StackCandidateOutcome, String>> {
        Box::pin(async move {
            self.stack_calls.lock().unwrap().push((task.id.clone(), prep.base_rev));
            if let Some((ref target_id, ref notify)) = self.on_stack_entered {
                if &task.id == target_id {
                    notify.notify_one();
                }
            }
            if let Some(outcome) = self.stack_outcomes.lock().unwrap().get(&task.id).cloned() {
                return Ok(outcome);
            }
            Ok(StackCandidateOutcome::Merged {
                rev_id: format!("mock/{}", task.id),
                changed_files: impromptu_flywheel::extract_task_scopes(task),
            })
        })
    }

    fn verify_merged_stack<'a>(
        &'a self,
        _prep: &'a IntegrationPrepReceipt,
        stacked: &'a [&'a Node],
        _scope: &'a PreSubmitCheckScope,
        _touched_files: &'a [String],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<VerifyStackOutcome, String>> {
        Box::pin(async move {
            let ids: Vec<String> = stacked.iter().map(|n| n.id.clone()).collect();
            self.verify_calls.lock().unwrap().push(ids.clone());
            if self.verify_delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.verify_delay_ms)).await;
            }
            if let Some(hook) = self.on_verify_hook.lock().unwrap().take() {
                hook();
            }
            if let Some(bad) = self.failing_task_in_verify.lock().unwrap().as_ref() {
                if ids.iter().any(|id| id == bad) {
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: "mock_verify".into(),
                        error: format!("check failed due to {bad}"),
                    });
                }
            }
            Ok(VerifyStackOutcome::Passed {
                checks: vec!["mock_verify".into()],
                duration_ms: 5,
            })
        })
    }

    fn check_head_and_rebase<'a>(
        &'a self,
        base_rev: Option<u64>,
        stacked: &'a [&'a Node],
        _touched_files: &'a [String],
        _prep: &'a IntegrationPrepReceipt,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
        Box::pin(async move {
            let ids: Vec<String> = stacked.iter().map(|n| n.id.clone()).collect();
            self.rebase_calls.lock().unwrap().push((base_rev, ids));
            if let Some(out) = self.rebase_outcome.lock().unwrap().take() {
                return Ok(out);
            }
            Ok(HeadRebaseOutcome::FastForward {
                head_rev: base_rev.unwrap_or(0),
            })
        })
    }
}

#[tokio::test]
async fn merge_train_overlaps_batch_k1_prep_with_batch_k_promote() {
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());

    // Batch K task already submitted at cl/1001.
    put_flywheel_task(
        &store,
        "t-k",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 1001, "file_scopes": ["core/**"] }),
    );

    // Batch K+1 tasks pending submission.
    put_flywheel_task(
        &store,
        "t-k1a",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "2001", "file_scopes": ["ui/**"] }),
    );
    put_flywheel_task(
        &store,
        "t-k1b",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "2002", "file_scopes": ["docs/guide.md"] }),
    );

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let harness = Arc::new(MockTrainHarness {
        canary_entered: Some((1001, Arc::clone(&entered), Arc::clone(&release))),
        ..Default::default()
    });
    harness.submit_results.lock().unwrap().insert(
        "t-k1a".into(),
        SubmitOutcome::Submitted { submitted_cl: 1002, receipt: json!({ "submitted_cl": 1002 }) },
    );
    harness.submit_results.lock().unwrap().insert(
        "t-k1b".into(),
        SubmitOutcome::Submitted { submitted_cl: 1003, receipt: json!({ "submitted_cl": 1003 }) },
    );

    let int_ops = Arc::new(MockIntegrationOps {
        verify_delay_ms: 20,
        ..Default::default()
    });

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    )
    .with_integration_ops(int_ops.clone());

    let train_prom = train.clone();
    let prom_fut = tokio::spawn(async move { train_prom.run_promote_once().await });
    entered.notified().await;

    // While Batch K is blocked inside canary verification (Lane 2), Lane 1 speculatively
    // requests latest @HEAD (`None`) and uses Batch K's `1001` strictly as the minimum floor
    // (never pinning below external commits that may have landed ahead of Batch K).
    let sub_rep = train.run_submit_once().await.unwrap();
    assert_eq!(sub_rep.submitted.len(), 2);
    assert_eq!(int_ops.reset_calls.lock().unwrap().as_slice(), &[None]);
    assert_eq!(
        int_ops.stack_calls.lock().unwrap().as_slice(),
        &[("t-k1a".into(), Some(1001)), ("t-k1b".into(), Some(1001))]
    );

    let events = store.events_since(0, None).unwrap();
    let assembled = events
        .iter()
        .find(|e| e.kind == EVENT_BATCH_ASSEMBLED)
        .expect("flywheel.batch.assembled emitted");
    assert_eq!(assembled.payload["base_rev"], 1001);
    let submitted_ev = events
        .iter()
        .find(|e| e.kind == EVENT_BATCH_SUBMITTED)
        .expect("flywheel.batch.submitted emitted");
    assert!(submitted_ev.payload["overlap_ms"].as_u64().unwrap_or(0) > 0);
    assert!(events.iter().any(|e| e.kind == EVENT_BATCH_VERIFIED));

    // Release Batch K -> promotes 1001 and emits flywheel.batch.promoted.
    release.notify_one();
    let prom1 = prom_fut.await.unwrap().unwrap();
    assert!(matches!(prom1, PromoteStepOutcome::Promoted { target_rev: 1001, .. }));
    assert!(store.events_since(0, None).unwrap().iter().any(|e| e.kind == EVENT_BATCH_PROMOTED));

    // Next promote coalesces Batch K+1 (cl/1002..1003) and closes both tasks.
    let prom2 = train.run_promote_once().await.unwrap();
    assert!(matches!(prom2, PromoteStepOutcome::Promoted { target_rev: 1003, .. }));
    assert!(store.node_get("t-k1a").unwrap().unwrap().has_tag("status:done"));
    assert!(store.node_get("t-k1b").unwrap().unwrap().has_tag("status:done"));
}

#[tokio::test]
async fn merge_train_real_git_speculative_stack_conflict_peel_and_parallel_verify() {
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin");
    let int_ws = tmp.path().join("integration");
    let marker_dir = tmp.path().join("verify_markers");
    fs::create_dir_all(&origin).unwrap();
    fs::create_dir_all(&int_ws).unwrap();
    fs::create_dir_all(&marker_dir).unwrap();

    let prep_script = tmp.path().join("prep.sh");
    let stack_script = tmp.path().join("stack.sh");

    if git_available() {
        let git = |dir: &Path, args: &[&str]| {
            let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed in {}: {}",
                dir.display(),
                String::from_utf8_lossy(&out.stderr)
            );
            out
        };

        git(&origin, &["init", "-b", "main"]);
        git(&origin, &["config", "user.email", "test@example.com"]);
        git(&origin, &["config", "user.name", "Test"]);
        fs::create_dir_all(origin.join("src")).unwrap();
        fs::write(origin.join("src/a.txt"), "line1\n").unwrap();
        fs::write(origin.join("src/b.txt"), "b1\n").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-m", "base"]);

        let mk_patch = |branch: &str, file: &str, content: &str| -> String {
            git(&origin, &["checkout", "-b", branch, "main"]);
            fs::write(origin.join(file), content).unwrap();
            git(&origin, &["add", file]);
            git(&origin, &["commit", "-m", branch]);
            let patch_path = tmp.path().join(format!("{branch}.patch"));
            let diff = git(&origin, &["format-patch", "-1", "--stdout", "HEAD"]);
            fs::write(&patch_path, &diff.stdout).unwrap();
            git(&origin, &["checkout", "main"]);
            patch_path.display().to_string()
        };

        // Advance main with a conflicting edit on src/b.txt so p-conflict conflicts when stacked.
        let p_clean1 = mk_patch("clean1", "src/a.txt", "line1\nline2_clean1\n");
        let p_conflict = mk_patch("conflict", "src/b.txt", "conflict_branch_change\n");
        let p_clean2 = mk_patch("clean2", "src/c.txt", "c_new_file\n");

        git(&origin, &["checkout", "main"]);
        fs::write(origin.join("src/b.txt"), "main_upstream_b\n").unwrap();
        git(&origin, &["add", "src/b.txt"]);
        git(&origin, &["commit", "-m", "head_b"]);

        // Clone origin into isolated integration workspace.
        git(tmp.path(), &["clone", origin.to_str().unwrap(), int_ws.to_str().unwrap()]);
        git(&int_ws, &["config", "user.email", "test@example.com"]);
        git(&int_ws, &["config", "user.name", "Test"]);

        fs::write(
            &prep_script,
            r#"#!/bin/sh
set -e
cd "$FLYWHEEL_INTEGRATION_WORKSPACE"
git checkout -q main
git reset -q --hard origin/main
git clean -fdx -q
printf '{"workspace_root":"%s"}' "$FLYWHEEL_INTEGRATION_WORKSPACE"
"#,
        )
        .unwrap();

        fs::write(
            &stack_script,
            format!(
                r#"#!/bin/sh
set -e
cd "$FLYWHEEL_INTEGRATION_WORKSPACE"
case "$FLYWHEEL_PENDING_CL" in
  201) PATCH="{p_clean1}"; FILE="src/a.txt" ;;
  202) PATCH="{p_conflict}"; FILE="src/b.txt" ;;
  203) PATCH="{p_clean2}"; FILE="src/c.txt" ;;
  *) echo "unknown cl $FLYWHEEL_PENDING_CL" >&2; exit 2 ;;
esac
if ! git apply --3way "$PATCH" >/dev/null 2>&1; then
  git reset --hard -q HEAD
  git clean -fdx -q
  printf '{{"conflict":true,"conflict_files":["%s"],"error":"git 3-way conflict on %s"}}' "$FILE" "$FILE"
  exit 0
fi
git add -A
git commit -q -m "stack $FLYWHEEL_TASK_ID"
printf '{{"rev_id":"%s","changed_files":["%s"]}}' "$FLYWHEEL_PENDING_CL" "$FILE"
"#
            ),
        )
        .unwrap();
    } else {
        // Forge sandbox fallback without `git`: POSIX tree copy + conflict marker check.
        fs::create_dir_all(origin.join("src")).unwrap();
        fs::write(origin.join("src/a.txt"), "line1\n").unwrap();
        fs::write(origin.join("src/b.txt"), "main_upstream_b\n").unwrap();

        fs::write(
            &prep_script,
            format!(
                r#"#!/bin/sh
set -e
rm -rf "$FLYWHEEL_INTEGRATION_WORKSPACE/src"
cp -R "{}/src" "$FLYWHEEL_INTEGRATION_WORKSPACE/src"
printf '{{"workspace_root":"%s"}}' "$FLYWHEEL_INTEGRATION_WORKSPACE"
"#,
                origin.display()
            ),
        )
        .unwrap();

        fs::write(
            &stack_script,
            r#"#!/bin/sh
set -e
cd "$FLYWHEEL_INTEGRATION_WORKSPACE"
case "$FLYWHEEL_PENDING_CL" in
  201) printf "line1\nline2_clean1\n" > src/a.txt; printf '{"rev_id":"201","changed_files":["src/a.txt"]}' ;;
  202) printf '{"conflict":true,"conflict_files":["src/b.txt"],"error":"conflict on src/b.txt"}'; exit 0 ;;
  203) printf "c_new_file\n" > src/c.txt; printf '{"rev_id":"203","changed_files":["src/c.txt"]}' ;;
  *) echo "unknown cl $FLYWHEEL_PENDING_CL" >&2; exit 2 ;;
esac
"#,
        )
        .unwrap();
    }

    // Two parallel verify scripts prove concurrent OS execution & scoped env vars.
    let v1_script = tmp.path().join("verify1.sh");
    let v2_script = tmp.path().join("verify2.sh");
    fs::write(
        &v1_script,
        format!(
            r#"#!/bin/sh
set -e
date +%s%N > "{}/v1_start"
sleep 0.15
test -f "$FLYWHEEL_INTEGRATION_WORKSPACE/src/c.txt"
printf "%s" "$FLYWHEEL_BATCH_TASKS" > "{}/v1_tasks"
date +%s%N > "{}/v1_end"
"#,
            marker_dir.display(),
            marker_dir.display(),
            marker_dir.display(),
        ),
    )
    .unwrap();
    fs::write(
        &v2_script,
        format!(
            r#"#!/bin/sh
set -e
date +%s%N > "{}/v2_start"
sleep 0.15
test -f "$FLYWHEEL_INTEGRATION_WORKSPACE/src/a.txt"
printf "%s" "$FLYWHEEL_TOUCHED_FILES" > "{}/v2_files"
date +%s%N > "{}/v2_end"
"#,
            marker_dir.display(),
            marker_dir.display(),
            marker_dir.display(),
        ),
    )
    .unwrap();

    let mut cfg = train_test_cfg();
    cfg.landing.integration_workspace_root = Some(int_ws.display().to_string());
    cfg.landing.integration_prepare_cmd = Some(vec!["/bin/sh".into(), prep_script.display().to_string()]);
    cfg.landing.integration_stack_cmd = Some(vec!["/bin/sh".into(), stack_script.display().to_string()]);
    cfg.landing.pre_submit_verify_cmds = vec![
        vec!["/bin/sh".into(), v1_script.display().to_string()],
        vec!["/bin/sh".into(), v2_script.display().to_string()],
    ];

    let store = store_with_flywheel(cfg.clone());
    put_flywheel_task(
        &store,
        "t-clean1",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "201", "file_scopes": ["src/a.txt"] }),
    );
    put_flywheel_task(
        &store,
        "t-conflict",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_cl": "202",
            "file_scopes": ["src/b.txt"],
            "fast_track_approval": { "change_id": "202", "snapshot_hash": "sha256:abc" }
        }),
    );
    put_flywheel_task(
        &store,
        "t-clean2",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "203", "file_scopes": ["src/c.txt"] }),
    );

    let harness = MockTrainHarness::new();
    harness.submit_results.lock().unwrap().insert(
        "t-clean1".into(),
        SubmitOutcome::Submitted { submitted_cl: 2201, receipt: json!({ "submitted_cl": 2201 }) },
    );
    harness.submit_results.lock().unwrap().insert(
        "t-clean2".into(),
        SubmitOutcome::Submitted { submitted_cl: 2203, receipt: json!({ "submitted_cl": 2203 }) },
    );

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness,
    );

    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(rep.conflicts, vec!["t-conflict".to_string()]);
    assert_eq!(rep.submitted.len(), 2);

    // Peeled conflict task returned to in_progress with conflict_files + cleared fast_track.
    let peeled = store.node_get("t-conflict").unwrap().unwrap();
    assert!(peeled.has_tag("status:in_progress"));
    assert_eq!(peeled.body["conflict_files"], json!(["src/b.txt"]));
    assert!(peeled.body["fast_track_approval"].is_null());

    // Parallel verify ran concurrently in separate OS processes (v2 started before v1 ended!).
    let v1_end: u128 = fs::read_to_string(marker_dir.join("v1_end")).unwrap().trim().parse().unwrap();
    let v2_start: u128 = fs::read_to_string(marker_dir.join("v2_start")).unwrap().trim().parse().unwrap();
    assert!(v2_start < v1_end, "verify cmds did not overlap: v2_start={v2_start} v1_end={v1_end}");
    assert_eq!(fs::read_to_string(marker_dir.join("v1_tasks")).unwrap(), "t-clean1,t-clean2");

    let events = store.events_since(0, None).unwrap();
    assert!(events.iter().any(|e| e.kind == EVENT_BATCH_PEELED && e.payload["task_id"] == "t-conflict"));
    assert!(events.iter().any(|e| e.kind == EVENT_BATCH_VERIFIED));
    assert!(events.iter().any(|e| e.kind == EVENT_BATCH_SUBMITTED));
}

#[tokio::test]
async fn merge_train_binary_search_isolates_failing_verify_culprit() {
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());

    for (idx, id) in ["t1", "t2", "t3", "t4"].into_iter().enumerate() {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({
                "pending_cl": format!("{}", 400 + idx),
                "file_scopes": [format!("pkg_{id}/**")],
                "created_at": 1000 + idx as i64,
            }),
        );
    }

    let harness = MockTrainHarness::new();
    for (idx, id) in ["t1", "t2", "t3", "t4"].into_iter().enumerate() {
        harness.submit_results.lock().unwrap().insert(
            id.into(),
            SubmitOutcome::Submitted {
                submitted_cl: 500 + idx as u64,
                receipt: json!({ "submitted_cl": 500 + idx }),
            },
        );
    }

    let int_ops = MockIntegrationOps::new();
    *int_ops.failing_task_in_verify.lock().unwrap() = Some("t3".into());

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness,
    )
    .with_integration_ops(int_ops.clone());

    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(rep.conflicts, vec!["t3".to_string()]);
    assert_eq!(rep.submitted.len(), 3);
    assert!(store.node_get("t3").unwrap().unwrap().has_tag("status:in_progress"));
    assert!(store.node_get("t1").unwrap().unwrap().body["submitted_cl"].as_u64() == Some(500));
    assert!(store.node_get("t2").unwrap().unwrap().body["submitted_cl"].as_u64() == Some(501));
    assert!(store.node_get("t4").unwrap().unwrap().body["submitted_cl"].as_u64() == Some(503));

    // Verify binary search peeled t3 and verified [t1, t2, t4] green.
    let vcalls = int_ops.verify_calls.lock().unwrap().clone();
    assert!(
        vcalls.iter().any(|c| c == &vec!["t1", "t2", "t4"]),
        "remaining subset [t1,t2,t4] must verify green: {vcalls:?}"
    );
}

#[tokio::test]
async fn merge_train_p0_preemption_and_incremental_head_rebase() {
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());

    // Start with a single P2 task.
    put_flywheel_task(
        &store,
        "t-p2",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "601", "priority": 2, "file_scopes": ["ui/**"] }),
    );

    let harness = MockTrainHarness::new();
    harness.submit_results.lock().unwrap().insert(
        "t-p0".into(),
        SubmitOutcome::Submitted { submitted_cl: 700, receipt: json!({ "submitted_cl": 700 }) },
    );
    harness.submit_results.lock().unwrap().insert(
        "t-p2".into(),
        SubmitOutcome::Submitted { submitted_cl: 701, receipt: json!({ "submitted_cl": 701 }) },
    );

    // During initial verify of [t-p2], inject a P0 task AND simulate a clean disjoint @HEAD advance.
    let int_ops = MockIntegrationOps::new();
    let store_hook = store.clone();
    *int_ops.on_verify_hook.lock().unwrap() = Some(Box::new(move || {
        put_flywheel_task(
            &store_hook,
            "t-p0",
            "imp::flywheel",
            "approved",
            &[],
            json!({ "pending_cl": "600", "priority": 0, "file_scopes": ["core/**"] }),
        );
    }));
    *int_ops.rebase_outcome.lock().unwrap() = Some(HeadRebaseOutcome::RebasedCleanNoOverlap {
        head_rev: 699,
        external_files: vec!["docs/other.md".into()],
    });

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness,
    )
    .with_integration_ops(int_ops.clone());

    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(rep.submitted.len(), 2);

    // Verify P0 preempted and was re-verified at the front [t-p0, t-p2], and RebasedCleanNoOverlap
    // skipped any third redundant verification pass!
    let vcalls = int_ops.verify_calls.lock().unwrap().clone();
    assert_eq!(vcalls, vec![vec!["t-p2".to_string()], vec!["t-p0".to_string(), "t-p2".to_string()]]);

    let verified_ev = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == EVENT_BATCH_VERIFIED)
        .unwrap();
    assert_eq!(verified_ev.payload["head_rebased"], true);
    assert_eq!(verified_ev.payload["tasks"], json!(["t-p0", "t-p2"]));
}

#[tokio::test]
async fn merge_train_recovers_stale_active_prep_on_boot_and_idempotent_already_submitted() {
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());

    // Pre-populate both Lane 2 state and stale Lane 1 active_prep simulating a hard crash.
    let promote_id = format!("state:human:owner:{STATE_PROMOTE_TRAIN_KEY}");
    let promote_state = PromoteTrainState {
        last_promoted_rev: 800,
        ..Default::default()
    };
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(promote_id),
                tags: vec!["state".into(), "flywheel".into()],
                body: serde_json::to_value(&promote_state).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    let merge_id = format!("state:human:owner:{STATE_MERGE_TRAIN_KEY}");
    let stale_state = MergeTrainState {
        next_batch_seq: 4,
        active_prep: Some(ActivePrepState {
            batch_id: 5,
            base_rev: Some(800),
            phase: "verifying".into(),
            candidate_task_ids: vec!["t-crashed".into()],
            pid: 999_999,
            started_at_ms: 1234,
        }),
        ..Default::default()
    };
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(merge_id),
                tags: vec!["state".into(), "flywheel".into()],
                body: serde_json::to_value(&stale_state).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    // Candidate was actually already submitted before the crash -> AlreadySubmitted reconciles without double submit!
    put_flywheel_task(
        &store,
        "t-already",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "801", "file_scopes": ["core/**"] }),
    );
    let harness = MockTrainHarness::new();
    let int_ops = MockIntegrationOps::new();
    int_ops.stack_outcomes.lock().unwrap().insert(
        "t-already".into(),
        StackCandidateOutcome::AlreadySubmitted {
            submitted_cl: 805,
            receipt: json!({ "submitted_cl": 805, "reconciled": true }),
        },
    );

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    )
    .with_integration_ops(int_ops.clone());

    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(rep.submitted, vec![("t-already".to_string(), 805)]);
    assert!(harness.submit_calls.lock().unwrap().is_empty(), "must not double-submit");

    // Reset called at latest @HEAD (`None`) for stale boot recovery AND for new batch assembly.
    assert_eq!(int_ops.reset_calls.lock().unwrap().as_slice(), &[None, None]);
    let (post_promote, _) = train.load_state().unwrap();
    assert_eq!(post_promote.last_promoted_rev, 800, "Lane 1 must not clobber Lane 2 state");
    let (post_merge, _) = train.load_merge_train_state().unwrap();
    assert!(post_merge.active_prep.is_none());
    assert!(post_merge.next_batch_seq >= 5);
    assert!(store
        .events_since(0, None)
        .unwrap()
        .iter()
        .any(|e| e.kind == "trace.flywheel_promote_train" && e.payload["action"] == "boot_reset_stale_prep"));
}

#[tokio::test]
async fn merge_train_rejects_aliased_integration_workspace_and_omits_unset_env_var() {
    // Config validation rejects integration_workspace_root aliasing or nesting workspace.root.
    let err = FlywheelConfig::from_value(&json!({
        "workspace": { "root": "/tmp/live_ws/mono/subproject/app" },
        "landing": { "integration_workspace_root": "/tmp/live_ws/mono" }
    }))
    .unwrap_err();
    assert!(err.contains("must not alias or nest"), "unexpected err: {err}");

    let err2 = FlywheelConfig::from_value(&json!({
        "promotion": { "workspace_root": "/tmp/prom_ws/mono" },
        "landing": { "integration_workspace_root": "/tmp/prom_ws/mono" }
    }))
    .unwrap_err();
    assert!(err2.contains("must not alias or nest"), "unexpected err2: {err2}");

    // When integration_workspace_root is None, ShellIntegrationWorkspaceOps must NOT export
    // FLYWHEEL_INTEGRATION_WORKSPACE to integration_prepare_cmd.
    let tmp = tempfile::tempdir().unwrap();
    let prep_script = tmp.path().join("check_env.sh");
    let out_ws = tmp.path().join("real_int_ws");
    fs::create_dir_all(&out_ws).unwrap();
    fs::write(
        &prep_script,
        format!(
            r#"#!/bin/sh
set -e
if [ -n "${{FLYWHEEL_INTEGRATION_WORKSPACE:-}}" ]; then
  echo "unexpected FLYWHEEL_INTEGRATION_WORKSPACE=$FLYWHEEL_INTEGRATION_WORKSPACE" >&2
  exit 1
fi
printf '{{"workspace_root":"{}","base_rev":42}}'
"#,
            out_ws.display()
        ),
    )
    .unwrap();

    let mut cfg = train_test_cfg();
    cfg.workspace.root = Some(tmp.path().join("live_repo").display().to_string());
    cfg.landing.integration_workspace_root = None;
    cfg.landing.integration_prepare_cmd =
        Some(vec!["/bin/sh".into(), prep_script.display().to_string()]);
    let ops = ShellIntegrationWorkspaceOps;
    let receipt = ops.reset_and_prepare(None, &cfg).await.unwrap();
    assert_eq!(receipt.workspace_root, out_ws);
    assert_eq!(receipt.base_rev, Some(42));
}

#[tokio::test]
async fn merge_train_presubmit_scope_classifies_mixed_rust_and_docs_as_code_and_excludes_non_flywheel() {
    let tmp = tempfile::tempdir().unwrap();
    let int_ws = tmp.path().join("int_ws");
    let live_ws = tmp.path().join("live_ws");
    let scope_log = tmp.path().join("scope_log.txt");
    fs::create_dir_all(int_ws.join("plugins/flywheel/src")).unwrap();
    fs::create_dir_all(int_ws.join("ui/src")).unwrap();
    fs::create_dir_all(&live_ws).unwrap();
    fs::write(int_ws.join("README.md"), "# doc\n").unwrap();

    let prep_script = tmp.path().join("prep.sh");
    fs::write(
        &prep_script,
        format!(r#"#!/bin/sh
printf '{{"workspace_root":"{}"}}'
"#, int_ws.display()),
    )
    .unwrap();

    let verify_script = tmp.path().join("verify_scope.sh");
    fs::write(
        &verify_script,
        format!(
            r#"#!/bin/sh
printf '%s\n' "$FLYWHEEL_PRESUBMIT_SCOPE" > "{}"
"#,
            scope_log.display()
        ),
    )
    .unwrap();

    let mut cfg = train_test_cfg();
    cfg.workspace.root = Some(live_ws.display().to_string());
    cfg.landing.integration_workspace_root = Some(int_ws.display().to_string());
    cfg.landing.integration_prepare_cmd =
        Some(vec!["/bin/sh".into(), prep_script.display().to_string()]);
    cfg.landing.pre_submit_verify_cmds =
        vec![vec!["/bin/sh".into(), verify_script.display().to_string()]];

    let store = store_with_flywheel(cfg.clone());
    // Mixed Rust + Doc batch MUST classify as `code`, not `docs_only`.
    put_flywheel_task(
        &store,
        "t-mix-doc",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "901", "file_scopes": ["README.md"] }),
    );
    put_flywheel_task(
        &store,
        "t-mix-rust",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "902", "file_scopes": ["plugins/flywheel/src/lib.rs"] }),
    );
    // Non-flywheel task in same Store MUST remain 100% untouched.
    put_flywheel_task(
        &store,
        "t-non-fw",
        "cos",
        "approved",
        &[],
        json!({ "pending_cl": "903", "file_scopes": ["cos/foo.rs"] }),
    );

    let harness = MockTrainHarness::new();
    harness.submit_results.lock().unwrap().insert(
        "t-mix-doc".into(),
        SubmitOutcome::Submitted { submitted_cl: 911, receipt: json!({ "submitted_cl": 911 }) },
    );
    harness.submit_results.lock().unwrap().insert(
        "t-mix-rust".into(),
        SubmitOutcome::Submitted { submitted_cl: 912, receipt: json!({ "submitted_cl": 912 }) },
    );

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );
    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(rep.submitted.len(), 2);
    assert_eq!(fs::read_to_string(&scope_log).unwrap().trim(), "code");

    let non_fw = store.node_get("t-non-fw").unwrap().unwrap();
    assert!(non_fw.has_tag("status:approved"));
    assert!(non_fw.body.get("submitted_cl").is_none());
}

#[tokio::test]
async fn merge_train_head_rebase_conflict_empty_ids_restacks_and_bisect_tempfail_defers() {
    // 1. Conflict with empty conflicting_task_ids + updated head_rev restacks onto head_rev=1050
    //    and peels ONLY the real conflict (t-1), keeping t-2 (even though t-2 is last!).
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());
    put_flywheel_task(
        &store,
        "t-1",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "1001", "file_scopes": ["a/**"] }),
    );
    put_flywheel_task(
        &store,
        "t-2",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "1002", "file_scopes": ["b/**"] }),
    );
    let harness = MockTrainHarness::new();
    harness.submit_results.lock().unwrap().insert(
        "t-2".into(),
        SubmitOutcome::Submitted { submitted_cl: 1102, receipt: json!({ "submitted_cl": 1102 }) },
    );

    struct RebaseConflictAt1050Ops {
        reset_calls: std::sync::Mutex<Vec<Option<u64>>>,
    }
    impl IntegrationWorkspaceOps for RebaseConflictAt1050Ops {
        fn reset_and_prepare<'a>(&'a self, base_rev: Option<u64>, _cfg: &'a FlywheelConfig) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                self.reset_calls.lock().unwrap().push(base_rev);
                Ok(IntegrationPrepReceipt { workspace_root: PathBuf::from("/tmp/r1050"), base_rev })
            })
        }
        fn prepare_candidate_disjoint<'a>(&'a self, _task: &'a Node, _cfg: &'a FlywheelConfig) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<CandidatePrepOutcome, String>> {
            Box::pin(async move { Ok(CandidatePrepOutcome::Ready) })
        }
        fn try_stack_candidate<'a>(&'a self, task: &'a Node, prep: &'a IntegrationPrepReceipt, _cfg: &'a FlywheelConfig) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                if prep.base_rev == Some(1050) && task.id == "t-1" {
                    return Ok(StackCandidateOutcome::Conflict {
                        conflict_files: vec!["a/x.rs".into()],
                        error: "t-1 conflicts with 1050".into(),
                    });
                }
                Ok(StackCandidateOutcome::Merged { rev_id: task.id.clone(), changed_files: vec![] })
            })
        }
        fn verify_merged_stack<'a>(&'a self, _prep: &'a IntegrationPrepReceipt, _stacked: &'a [&'a Node], _scope: &'a PreSubmitCheckScope, _touched: &'a [String], _cfg: &'a FlywheelConfig) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            Box::pin(async move { Ok(VerifyStackOutcome::Passed { checks: vec!["ok".into()], duration_ms: 1 }) })
        }
        fn check_head_and_rebase<'a>(&'a self, base_rev: Option<u64>, _stacked: &'a [&'a Node], _touched: &'a [String], _prep: &'a IntegrationPrepReceipt, _cfg: &'a FlywheelConfig) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
            Box::pin(async move {
                if base_rev != Some(1050) {
                    Ok(HeadRebaseOutcome::Conflict {
                        head_rev: 1050,
                        conflicting_task_ids: Vec::new(),
                        conflict_files: vec!["a/x.rs".into()],
                        error: "conflict at 1050".into(),
                    })
                } else {
                    Ok(HeadRebaseOutcome::FastForward { head_rev: 1050 })
                }
            })
        }
    }

    let ops_1050 = Arc::new(RebaseConflictAt1050Ops {
        reset_calls: std::sync::Mutex::new(Vec::new()),
    });
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness.clone(),
    )
    .with_integration_ops(ops_1050.clone());
    let rep = train.run_submit_once().await.unwrap();
    assert!(ops_1050.reset_calls.lock().unwrap().contains(&Some(1050)));
    assert_eq!(rep.conflicts, vec!["t-1".to_string()]);
    assert_eq!(rep.submitted, vec![("t-2".to_string(), 1102)]);

    // 2. Bisect TempFail defers tasks instead of peeling innocent candidates!
    let store2 = store_with_flywheel(cfg.clone());
    put_flywheel_task(
        &store2,
        "t-b1",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "2001", "file_scopes": ["p1/**"] }),
    );
    put_flywheel_task(
        &store2,
        "t-b2",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "2002", "file_scopes": ["p2/**"] }),
    );
    struct BisectTempFailOps;
    impl IntegrationWorkspaceOps for BisectTempFailOps {
        fn reset_and_prepare<'a>(&'a self, base_rev: Option<u64>, _cfg: &'a FlywheelConfig) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move { Ok(IntegrationPrepReceipt { workspace_root: PathBuf::from("/tmp/btf"), base_rev }) })
        }
        fn prepare_candidate_disjoint<'a>(&'a self, _task: &'a Node, _cfg: &'a FlywheelConfig) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<CandidatePrepOutcome, String>> {
            Box::pin(async move { Ok(CandidatePrepOutcome::Ready) })
        }
        fn try_stack_candidate<'a>(&'a self, task: &'a Node, _prep: &'a IntegrationPrepReceipt, _cfg: &'a FlywheelConfig) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move { Ok(StackCandidateOutcome::Merged { rev_id: task.id.clone(), changed_files: vec![] }) })
        }
        fn verify_merged_stack<'a>(&'a self, _prep: &'a IntegrationPrepReceipt, stacked: &'a [&'a Node], _scope: &'a PreSubmitCheckScope, _touched: &'a [String], _cfg: &'a FlywheelConfig) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            Box::pin(async move {
                if stacked.len() == 2 {
                    Ok(VerifyStackOutcome::Failed { failing_check: "rust".into(), error: "combined fail".into() })
                } else {
                    Ok(VerifyStackOutcome::TempFail { error: "rabbit busy".into() })
                }
            })
        }
        fn check_head_and_rebase<'a>(&'a self, base_rev: Option<u64>, _stacked: &'a [&'a Node], _touched: &'a [String], _prep: &'a IntegrationPrepReceipt, _cfg: &'a FlywheelConfig) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
            Box::pin(async move { Ok(HeadRebaseOutcome::FastForward { head_rev: base_rev.unwrap_or(0) }) })
        }
    }
    let train2 = PromoteTrain::with_runners(
        store2.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness,
    )
    .with_integration_ops(Arc::new(BisectTempFailOps));
    let rep2 = train2.run_submit_once().await.unwrap();
    assert!(rep2.conflicts.is_empty(), "TempFail during bisect must NOT peel innocent tasks");
    assert_eq!(rep2.tempfails, vec!["t-b1".to_string(), "t-b2".to_string()]);
    assert!(store2.node_get("t-b1").unwrap().unwrap().has_tag("status:approved"));
    assert!(store2.node_get("t-b2").unwrap().unwrap().has_tag("status:approved"));
}

#[tokio::test]
async fn merge_train_prepares_at_head_ahead_of_stale_promote_base_and_enforces_max_floor() {
    // (a) External commits landed between last_promoted_rev=900 / active_promote=1001 /
    // pending_promote_max=1005 and @HEAD=1050. An approved change based on rev H=1050 must
    // stack cleanly at 1050 (even against an adapter that would pin/conflict if given Some(<1050>)).
    struct HeadAwareOps {
        head_rev: u64,
        required_parent_rev: u64,
        pin_on_some: bool,
        reset_calls: Mutex<Vec<Option<u64>>>,
        stack_calls: Mutex<Vec<(String, Option<u64>)>>,
        rebase_calls: Mutex<Vec<Option<u64>>>,
    }
    impl IntegrationWorkspaceOps for HeadAwareOps {
        fn reset_and_prepare<'a>(
            &'a self,
            base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                self.reset_calls.lock().unwrap().push(base_rev);
                let resolved = match base_rev {
                    Some(r) if self.pin_on_some => r,
                    _ => self.head_rev,
                };
                Ok(IntegrationPrepReceipt {
                    workspace_root: PathBuf::from("/tmp/head_aware_ws"),
                    base_rev: Some(resolved),
                })
            })
        }
        fn prepare_candidate_disjoint<'a>(
            &'a self,
            _task: &'a Node,
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<CandidatePrepOutcome, String>> {
            Box::pin(async move { Ok(CandidatePrepOutcome::Ready) })
        }
        fn try_stack_candidate<'a>(
            &'a self,
            task: &'a Node,
            prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                self.stack_calls.lock().unwrap().push((task.id.clone(), prep.base_rev));
                if prep.base_rev.unwrap_or(0) < self.required_parent_rev {
                    return Ok(StackCandidateOutcome::Conflict {
                        conflict_files: vec!["plugins/swarm/src/task_dispatch.rs".into()],
                        error: format!(
                            "backward rebase from {} onto {:?}",
                            self.required_parent_rev, prep.base_rev
                        ),
                    });
                }
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: vec!["plugins/swarm/src/task_dispatch.rs".into()],
                })
            })
        }
        fn verify_merged_stack<'a>(
            &'a self,
            _prep: &'a IntegrationPrepReceipt,
            _stacked: &'a [&'a Node],
            _scope: &'a PreSubmitCheckScope,
            _touched: &'a [String],
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            Box::pin(async move {
                Ok(VerifyStackOutcome::Passed { checks: vec!["ok".into()], duration_ms: 1 })
            })
        }
        fn check_head_and_rebase<'a>(
            &'a self,
            base_rev: Option<u64>,
            _stacked: &'a [&'a Node],
            _touched: &'a [String],
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
            Box::pin(async move {
                self.rebase_calls.lock().unwrap().push(base_rev);
                // Return a lower subtree head (1040 < 1050) to confirm base_rev never downgrades.
                Ok(HeadRebaseOutcome::FastForward {
                    head_rev: base_rev.unwrap_or(0).saturating_sub(10),
                })
            })
        }
    }

    let seed_promote_state = |store: &Store, last_promoted_rev: u64| {
        let state = PromoteTrainState { last_promoted_rev, ..Default::default() };
        store
            .node_put(
                &Caller::new("human:owner"),
                NodePutReq {
                    id: Some(format!("state:human:owner:{STATE_PROMOTE_TRAIN_KEY}")),
                    tags: vec!["state".into(), "flywheel".into()],
                    body: serde_json::to_value(&state).unwrap(),
                    expected_version: None,
                },
            )
            .unwrap();
    };

    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());
    seed_promote_state(&store, 900);
    put_flywheel_task(&store, "t-k", "imp::flywheel", "approved", &[], json!({ "submitted_cl": 1001 }));
    put_flywheel_task(
        &store,
        "t-head",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "2050", "file_scopes": ["plugins/swarm/**"] }),
    );
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let harness = Arc::new(MockTrainHarness {
        canary_entered: Some((1001, Arc::clone(&entered), Arc::clone(&release))),
        ..Default::default()
    });
    harness.submit_results.lock().unwrap().insert(
        "t-head".into(),
        SubmitOutcome::Submitted { submitted_cl: 1051, receipt: json!({ "submitted_cl": 1051 }) },
    );
    let ops = Arc::new(HeadAwareOps {
        head_rev: 1050,
        required_parent_rev: 1050,
        pin_on_some: true,
        reset_calls: Mutex::new(Vec::new()),
        stack_calls: Mutex::new(Vec::new()),
        rebase_calls: Mutex::new(Vec::new()),
    });
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness.clone(),
    )
    .with_integration_ops(ops.clone());

    let train_prom = train.clone();
    let prom_fut = tokio::spawn(async move { train_prom.run_promote_once().await });
    entered.notified().await;
    // Also insert a newer already-submitted task (1005 > active_promote 1001) while Lane 2 runs.
    put_flywheel_task(&store, "t-k2", "imp::flywheel", "approved", &[], json!({ "submitted_cl": 1005 }));

    let rep = train.run_submit_once().await.unwrap();
    assert!(rep.conflicts.is_empty(), "must not false-conflict peel on stale base_rev");
    assert_eq!(rep.submitted, vec![("t-head".to_string(), 1051)]);
    assert_eq!(ops.reset_calls.lock().unwrap().as_slice(), &[None]);
    assert_eq!(ops.stack_calls.lock().unwrap().as_slice(), &[("t-head".into(), Some(1050))]);
    assert_eq!(ops.rebase_calls.lock().unwrap().as_slice(), &[Some(1050)]);
    let events = store.events_since(0, None).unwrap();
    let assembled = events.iter().find(|e| e.kind == EVENT_BATCH_ASSEMBLED).unwrap();
    let verified = events.iter().find(|e| e.kind == EVENT_BATCH_VERIFIED).unwrap();
    assert_eq!(assembled.payload["base_rev"], 1050);
    assert_eq!(verified.payload["base_rev"], 1050);
    release.notify_one();
    let _ = prom_fut.await.unwrap().unwrap();

    // (b) Lagging @HEAD replica (1002) while active_promote=1001 and pending_promote_max=1005:
    // floor is max(1001, 1005, 900) = 1005 (not 1001), so coordinator retries once with Some(1005).
    let store_lag = store_with_flywheel(cfg.clone());
    seed_promote_state(&store_lag, 900);
    put_flywheel_task(&store_lag, "t-k", "imp::flywheel", "approved", &[], json!({ "submitted_cl": 1001 }));
    put_flywheel_task(
        &store_lag,
        "t-next",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "2006", "file_scopes": ["plugins/swarm/**"] }),
    );
    let entered2 = Arc::new(tokio::sync::Notify::new());
    let release2 = Arc::new(tokio::sync::Notify::new());
    let harness2 = Arc::new(MockTrainHarness {
        canary_entered: Some((1001, Arc::clone(&entered2), Arc::clone(&release2))),
        ..Default::default()
    });
    harness2.submit_results.lock().unwrap().insert(
        "t-next".into(),
        SubmitOutcome::Submitted { submitted_cl: 1006, receipt: json!({ "submitted_cl": 1006 }) },
    );
    let ops_lag = Arc::new(HeadAwareOps {
        head_rev: 1002,
        required_parent_rev: 1005,
        pin_on_some: true,
        reset_calls: Mutex::new(Vec::new()),
        stack_calls: Mutex::new(Vec::new()),
        rebase_calls: Mutex::new(Vec::new()),
    });
    let train_lag = PromoteTrain::with_runners(
        store_lag.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness2.clone(),
        harness2,
    )
    .with_integration_ops(ops_lag.clone());
    let train_lag_prom = train_lag.clone();
    let prom_fut2 = tokio::spawn(async move { train_lag_prom.run_promote_once().await });
    entered2.notified().await;
    put_flywheel_task(&store_lag, "t-k2", "imp::flywheel", "approved", &[], json!({ "submitted_cl": 1005 }));

    let rep_lag = train_lag.run_submit_once().await.unwrap();
    assert_eq!(rep_lag.submitted, vec![("t-next".to_string(), 1006)]);
    assert_eq!(ops_lag.reset_calls.lock().unwrap().as_slice(), &[None, Some(1005)]);
    assert_eq!(ops_lag.stack_calls.lock().unwrap().as_slice(), &[("t-next".into(), Some(1005))]);
    release2.notify_one();
    let _ = prom_fut2.await.unwrap().unwrap();

    // (c) If the retry still returns a revision below the floor, fail closed without peeling.
    let store_stuck = store_with_flywheel(cfg.clone());
    seed_promote_state(&store_stuck, 1005);
    put_flywheel_task(
        &store_stuck,
        "t-stuck",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "2007", "file_scopes": ["plugins/swarm/**"] }),
    );
    let harness3 = MockTrainHarness::new();
    let ops_stuck = Arc::new(HeadAwareOps {
        head_rev: 999,
        required_parent_rev: 1005,
        pin_on_some: false,
        reset_calls: Mutex::new(Vec::new()),
        stack_calls: Mutex::new(Vec::new()),
        rebase_calls: Mutex::new(Vec::new()),
    });
    let train_stuck = PromoteTrain::with_runners(
        store_stuck.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness3.clone(),
        harness3,
    )
    .with_integration_ops(ops_stuck.clone());
    let err = train_stuck.run_submit_once().await.unwrap_err();
    assert!(err.contains("999") && err.contains("1005"), "unexpected err: {err}");
    assert_eq!(ops_stuck.reset_calls.lock().unwrap().as_slice(), &[None, Some(1005)]);
    assert!(ops_stuck.stack_calls.lock().unwrap().is_empty());
    assert!(store_stuck.node_get("t-stuck").unwrap().unwrap().has_tag("status:approved"));
}

#[derive(Default)]
struct MockGithubState {
    issues: Vec<Value>,
    prs: BTreeMap<u64, Value>,
    comments: Vec<Value>,
    commits: BTreeMap<String, Value>,
    commit_requests: Vec<String>,
    compare_status: String,
    issue_updates: Vec<Value>,
    next_comment_id: u64,
}

async fn start_mock_github_server(
    state: Arc<Mutex<MockGithubState>>,
) -> (String, tokio::task::JoinHandle<()>) {
    use axum::{
        Json, Router,
        extract::{Path as AxumPath, Query, State as AxumState},
        http::StatusCode,
        response::IntoResponse,
        routing::{get, patch},
    };

    let app = Router::new()
        .route(
            "/repos/{owner}/{repo}/issues",
            get(
                |AxumState(st): AxumState<Arc<Mutex<MockGithubState>>>,
                 Query(params): Query<BTreeMap<String, String>>| async move {
                    let g = st.lock().unwrap();
                    let wanted_state = params.get("state").map(String::as_str).unwrap_or("open");
                    let filtered: Vec<Value> = g
                        .issues
                        .iter()
                        .filter(|it| {
                            wanted_state == "all"
                                || it.get("state").and_then(Value::as_str) == Some(wanted_state)
                        })
                        .cloned()
                        .collect();
                    Json(filtered)
                },
            ),
        )
        .route(
            "/repos/{owner}/{repo}/pulls/{number}",
            get(
                |AxumState(st): AxumState<Arc<Mutex<MockGithubState>>>,
                 AxumPath((_, _, number)): AxumPath<(String, String, u64)>| async move {
                    let g = st.lock().unwrap();
                    if let Some(pr) = g.prs.get(&number) {
                        (StatusCode::OK, Json(pr.clone())).into_response()
                    } else {
                        (StatusCode::NOT_FOUND, Json(json!({"message": "not found"})))
                            .into_response()
                    }
                },
            ),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}/comments",
            get(
                |AxumState(st): AxumState<Arc<Mutex<MockGithubState>>>,
                 AxumPath((_, _, number)): AxumPath<(String, String, u64)>| async move {
                    let g = st.lock().unwrap();
                    let list: Vec<Value> = g
                        .comments
                        .iter()
                        .filter(|c| c.get("issue_number").and_then(Value::as_u64) == Some(number))
                        .cloned()
                        .collect();
                    Json(list)
                },
            )
            .post(
                |AxumState(st): AxumState<Arc<Mutex<MockGithubState>>>,
                 AxumPath((owner, repo, number)): AxumPath<(String, String, u64)>,
                 Json(payload): Json<Value>| async move {
                    let mut g = st.lock().unwrap();
                    g.next_comment_id += 1;
                    let cid = g.next_comment_id;
                    let body = payload.get("body").and_then(Value::as_str).unwrap_or("");
                    let item = json!({
                        "id": cid,
                        "issue_number": number,
                        "body": body,
                        "user": { "login": "impromptu-bot" },
                        "author_association": "OWNER",
                        "html_url": format!("https://github.com/{owner}/{repo}/issues/{number}#issuecomment-{cid}"),
                        "created_at": "2026-12-22T00:00:00Z",
                        "updated_at": "2026-12-22T00:00:00Z",
                    });
                    g.comments.push(item.clone());
                    (StatusCode::CREATED, Json(item))
                },
            ),
        )
        .route(
            "/repos/{owner}/{repo}/issues/comments/{cid}",
            patch(
                |AxumState(st): AxumState<Arc<Mutex<MockGithubState>>>,
                 AxumPath((owner, repo, cid)): AxumPath<(String, String, u64)>,
                 Json(payload): Json<Value>| async move {
                    let mut g = st.lock().unwrap();
                    let new_body = payload.get("body").and_then(Value::as_str).unwrap_or("").to_string();
                    for c in &mut g.comments {
                        if c.get("id").and_then(Value::as_u64) == Some(cid) {
                            c["body"] = Value::String(new_body);
                            c["updated_at"] = Value::String("2026-12-22T00:01:00Z".into());
                            return (StatusCode::OK, Json(c.clone())).into_response();
                        }
                    }
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"message": format!("{owner}/{repo} comment {cid} not found")})),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}",
            patch(
                |AxumState(st): AxumState<Arc<Mutex<MockGithubState>>>,
                 AxumPath((owner, repo, number)): AxumPath<(String, String, u64)>,
                 Json(payload): Json<Value>| async move {
                    let mut g = st.lock().unwrap();
                    g.issue_updates.push(json!({"number": number, "patch": payload}));
                    for it in &mut g.issues {
                        if it.get("number").and_then(Value::as_u64) == Some(number) {
                            if let Some(st_val) = payload.get("state").and_then(Value::as_str) {
                                it["state"] = Value::String(st_val.to_string());
                            }
                            if let Some(r_val) = payload.get("state_reason").and_then(Value::as_str) {
                                it["state_reason"] = Value::String(r_val.to_string());
                            }
                            return (StatusCode::OK, Json(it.clone())).into_response();
                        }
                    }
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"message": format!("{owner}/{repo}#{number} not found")})),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/repos/{owner}/{repo}",
            get(
                |AxumPath((_, _)): AxumPath<(String, String)>| async move {
                    Json(json!({ "default_branch": "main" }))
                },
            ),
        )
        .route(
            "/repos/{owner}/{repo}/commits/{sha}",
            get(
                |AxumState(st): AxumState<Arc<Mutex<MockGithubState>>>,
                 AxumPath((_, _, sha)): AxumPath<(String, String, String)>| async move {
                    let mut g = st.lock().unwrap();
                    g.commit_requests.push(sha.clone());
                    if let Some(c) = g.commits.get(&sha) {
                        (StatusCode::OK, Json(c.clone())).into_response()
                    } else {
                        (StatusCode::NOT_FOUND, Json(json!({"message": "not found"})))
                            .into_response()
                    }
                },
            ),
        )
        .route(
            "/repos/{owner}/{repo}/compare/{basehead}",
            get(
                |AxumState(st): AxumState<Arc<Mutex<MockGithubState>>>| async move {
                    let g = st.lock().unwrap();
                    let status = if g.compare_status.trim().is_empty() {
                        "behind".to_string()
                    } else {
                        g.compare_status.clone()
                    };
                    Json(json!({ "status": status, "ahead_by": 0, "behind_by": 1 }))
                },
            ),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

fn write_mock_token_file(dir: &Path) -> PathBuf {
    let p = dir.join("gh_token");
    fs::write(&p, "ghp_testtoken1234567890\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
    }
    p
}

#[tokio::test]
async fn triage_defaults_fail_closed_and_holds_github_even_for_trusted_author() {
    use impromptu_flywheel::{
        ExecutionPhase, FlywheelPipeline, FlywheelSourceConfig, SourceItemKind, SyncSourcesReq,
        TriageModeKind, TriageState, load_all_bindings,
    };

    let tmp = tempfile::tempdir().unwrap();
    let tok = write_mock_token_file(tmp.path());
    let gh_state = Arc::new(Mutex::new(MockGithubState {
        issues: vec![
            json!({
                "id": 1001,
                "number": 10,
                "state": "open",
                "title": "Add structured triage",
                "body": "Please add fail-closed triage",
                "user": { "login": "alice" },
                "author_association": "OWNER",
                "labels": [{ "name": "source:media" }],
                "html_url": "https://github.com/org/repo/issues/10",
                "created_at": "2026-12-22T00:00:00Z",
                "updated_at": "2026-12-22T00:00:00Z",
            }),
            json!({
                "id": 1002,
                "number": 20,
                "state": "open",
                "title": "Fix PR lint",
                "body": "PR body",
                "user": { "login": "alice" },
                "author_association": "OWNER",
                "labels": [],
                "pull_request": { "url": "https://api.github.com/repos/org/repo/pulls/20" },
                "html_url": "https://github.com/org/repo/pull/20",
                "created_at": "2026-12-22T00:00:00Z",
                "updated_at": "2026-12-22T00:00:00Z",
            }),
        ],
        prs: BTreeMap::from([(
            20,
            json!({
                "number": 20,
                "state": "open",
                "title": "Fix lint warning",
                "user": { "login": "alice" },
                "html_url": "https://github.com/org/repo/pull/20",
                "created_at": "2026-12-21T00:00:00Z",
                "updated_at": "2026-12-22T00:00:00Z",
                "head": { "sha": "abc111", "ref": "fix-lint" },
                "base": { "ref": "main" },
            }),
        )]),
        ..Default::default()
    }));
    let (api_base, srv) = start_mock_github_server(gh_state.clone()).await;

    let cfg: FlywheelConfig = serde_json::from_value(json!({
        "sources": [
            {
                "id": "gh_issues",
                "kind": "github_issues",
                "repo": "org/repo",
                "trusted_authors": ["alice"],
                "github_api_base": api_base,
                "github_token_file": tok.display().to_string(),
            },
            {
                "id": "gh_prs",
                "kind": "github_prs",
                "repo": "org/repo",
                "trusted_authors": ["alice"],
                "github_api_base": api_base,
                "github_token_file": tok.display().to_string(),
            }
        ]
    }))
    .unwrap();
    cfg.validate().unwrap();
    assert_eq!(cfg.sources[0].triage, TriageModeKind::Manual);
    assert_eq!(cfg.sources[1].triage, TriageModeKind::Manual);
    let _src_cfg: &FlywheelSourceConfig = &cfg.sources[0];

    let store = store_with_flywheel(cfg.clone());
    let pipe = FlywheelPipeline::new(
        store.clone(),
        human_caller(),
        Arc::new(std::sync::RwLock::new(cfg)),
    );
    let report = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert!(
        report.errors.is_empty(),
        "unexpected errors: {:?}",
        report.errors
    );
    assert_eq!(report.polled_sources, 2);
    assert_eq!(report.ingested, 2);
    assert_eq!(report.dispatched, 0);
    assert_eq!(report.progress_reported, 0);

    // Zero GitHub comments posted and zero Store tasks created while pending triage!
    assert!(gh_state.lock().unwrap().comments.is_empty());
    let tasks = store
        .node_query(impromptu_store::NodeQuery {
            tags: vec!["task".into()],
            ..Default::default()
        })
        .unwrap();
    assert!(tasks.is_empty());

    let bindings = load_all_bindings(&store).unwrap();
    assert_eq!(bindings.len(), 2);
    for (_, b) in bindings {
        assert!(matches!(b.triage_state, TriageState::Pending { .. }));
        assert_eq!(b.execution_phase, ExecutionPhase::AwaitingTriage);
        assert!(b.execution_id.is_none());
        assert!(matches!(
            b.item_kind,
            SourceItemKind::Issue | SourceItemKind::PullRequest
        ));
    }
    srv.abort();
}

#[tokio::test]
async fn human_only_triage_blocks_agents_enforces_cas_and_resets_on_revision_change() {
    use impromptu_flywheel::{
        FlywheelPipeline, METHOD_FLYWHEEL_TRIAGE, SyncSourcesReq, TriageAction, TriageReq,
        TriageRpcError, TriageState, handle_triage_rpc, load_all_bindings, load_binding_node,
    };

    let tmp = tempfile::tempdir().unwrap();
    let tok = write_mock_token_file(tmp.path());
    let gh_state = Arc::new(Mutex::new(MockGithubState {
        issues: vec![json!({
            "id": 2001,
            "number": 10,
            "state": "open",
            "title": "Fix race condition",
            "body": "Initial body v1",
            "user": { "login": "ext-user" },
            "author_association": "NONE",
            "labels": [],
            "html_url": "https://github.com/org/repo/issues/10",
            "created_at": "2026-12-22T00:00:00Z",
            "updated_at": "2026-12-22T00:00:00Z",
        })],
        ..Default::default()
    }));
    let (api_base, srv) = start_mock_github_server(gh_state.clone()).await;

    let cfg: FlywheelConfig = serde_json::from_value(json!({
        "sources": [{
            "id": "gh_issues",
            "kind": "github_issues",
            "repo": "org/repo",
            "github_api_base": api_base,
            "github_token_file": tok.display().to_string(),
        }]
    }))
    .unwrap();
    let store = store_with_flywheel(cfg.clone());
    let pipe = FlywheelPipeline::new(
        store.clone(),
        human_caller(),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
    );
    pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();

    let (_, binding) = load_all_bindings(&store).unwrap().pop().unwrap();
    let b_id = binding.binding_id.clone();
    let rev1 = binding.revision_fingerprint.clone();

    // 1. Agent caller via OOP `flywheel/triage` RPC is rejected with permission denied!
    let (cw, sr) = tokio::io::duplex(64 * 1024);
    let (sw, cr) = tokio::io::duplex(64 * 1024);
    let agent_caller = Caller::agent("worker1").unwrap();
    let srv_task = tokio::spawn(run_plugin_io_with_store(
        BufReader::new(sr),
        sw,
        store.clone(),
        agent_caller.clone(),
        cfg.clone(),
    ));
    let reg = RpcRegistry::new();
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, reg);
    peer.call(
        impromptu_turn::contract::METHOD_PLUGIN_HELLO,
        json!({
            "rpc_version": impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION,
            "agent_id": "worker1",
            "host": { "principal": "agent:worker1" },
            "config": {},
            "group_configs": {}
        }),
        Some(Duration::from_secs(5)),
        None,
    )
    .await
    .unwrap();
    let agent_err = peer
        .call(
            METHOD_FLYWHEEL_TRIAGE,
            json!({
                "action": "accept",
                "binding_id": b_id,
                "expected_revision": rev1,
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        agent_err.message.contains("permission denied"),
        "expected permission denied, got: {}",
        agent_err.message
    );
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv_task).await;

    // 2. Direct `store.commit_as(agent:worker1)` spoofing `triage_state = accepted` is vetoed by LandingGate!
    let mut forged = binding.clone();
    forged.triage_state = TriageState::Accepted {
        accepted_by: "human:spoof".into(),
        accepted_at: 1,
        accepted_revision: rev1.clone(),
    };
    let veto = store
        .commit_as(
            &agent_caller,
            &[],
            &[CommitOp::PutNode {
                id: Some(b_id.clone()),
                tags: forged.node_tags(),
                owner: agent_caller.principal.clone(),
                body: serde_json::to_value(&forged).unwrap(),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(veto, CommitError::Vetoed { .. })
            && veto.to_string().contains("permission denied"),
        "expected LandingGate veto, got: {veto}"
    );

    // 3. Store-host proxy call lacking explicit `human:<id>` caller_principal fails closed!
    let store_host_err = handle_triage_rpc(
        &store,
        &human_caller(),
        true,
        &cfg,
        &TriageReq {
            action: TriageAction::Accept,
            binding_id: Some(b_id.clone()),
            source_name: None,
            source_item_id: None,
            expected_revision: Some(rev1.clone()),
            executor: None,
            reason: None,
            until_ms: None,
            status_filter: None,
            caller_principal: None,
        },
    )
    .unwrap_err();
    assert!(matches!(
        store_host_err,
        TriageRpcError::PermissionDenied(_)
    ));

    // 4. Human `accept` with stale `expected_revision` fails with Conflict!
    let stale_err = handle_triage_rpc(
        &store,
        &Caller::human("alice").unwrap(),
        false,
        &cfg,
        &TriageReq {
            action: TriageAction::Accept,
            binding_id: Some(b_id.clone()),
            source_name: None,
            source_item_id: None,
            expected_revision: Some("sha256:wrong".into()),
            executor: None,
            reason: None,
            until_ms: None,
            status_filter: None,
            caller_principal: None,
        },
    )
    .unwrap_err();
    assert!(matches!(stale_err, TriageRpcError::Conflict(_)));

    // 5. Human `accept` with exact `expected_revision` succeeds!
    let ok_resp = handle_triage_rpc(
        &store,
        &Caller::human("alice").unwrap(),
        false,
        &cfg,
        &TriageReq {
            action: TriageAction::Accept,
            binding_id: Some(b_id.clone()),
            source_name: None,
            source_item_id: None,
            expected_revision: Some(rev1.clone()),
            executor: None,
            reason: None,
            until_ms: None,
            status_filter: None,
            caller_principal: None,
        },
    )
    .unwrap();
    assert!(ok_resp.ok && ok_resp.changed);

    // 6. Edit issue body on GitHub BEFORE dispatch -> revision_fingerprint changes -> resets to Pending!
    gh_state.lock().unwrap().issues[0]["body"] = Value::String("Edited body v2 (sneaky)".into());
    let sync_r2 = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(
        sync_r2.dispatched, 0,
        "must NOT dispatch after revision change"
    );
    assert!(gh_state.lock().unwrap().comments.is_empty());

    let (_, after_edit) = load_binding_node(&store, &b_id).unwrap().unwrap();
    assert_ne!(after_edit.revision_fingerprint, rev1);
    assert!(matches!(
        after_edit.triage_state,
        TriageState::Pending {
            re_triage_reason: Some(ref r),
            prior_revision: Some(ref p),
        } if r == "revision_changed" && p == &rev1
    ));
    srv.abort();
}

#[tokio::test]
async fn rejected_and_deferred_persist_across_restarts_and_store_trusted_owners_auto_accepts() {
    use impromptu_flywheel::{
        FlywheelPipeline, SyncSourcesReq, TriageAction, TriageReq, TriageState, handle_triage_rpc,
        load_all_bindings, load_binding_node,
    };

    let shared_backend: Arc<dyn impromptu_store::StoreBackend> = Arc::new(MemoryBackend::new());

    let cfg: FlywheelConfig = serde_json::from_value(json!({
        "sources": [{
            "id": "feedback_ch",
            "kind": "store_channel",
            "channel": "imp::flywheel",
            "triage": "trusted_owners",
            "trusted_authors": ["alice"],
            "executor": "impromptu",
        }]
    }))
    .unwrap();

    let open_persistent = |c: FlywheelConfig| {
        let mut hooks_ctx = Context::new();
        hooks_ctx.install(&LandingGate::new(c.clone())).unwrap();
        hooks_ctx.install(&WorkspaceCleaner::new(c)).unwrap();
        let hooks = StoreHooks::new("default", shared_backend.clone(), hooks_ctx).unwrap();
        Store::from_backend_unhooked(shared_backend.clone()).with_hooks(hooks)
    };

    let owner = Caller::human("alice").unwrap();
    let bob = Caller::human("bob").unwrap();

    let (b_bob1_id, b_bob2_id) = {
        let store = open_persistent(cfg.clone());
        // Owner feedback auto-accepts; bob's two items stay Pending.
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("fb-owner".into()),
                    tags: vec![
                        "feedback".into(),
                        "status:open".into(),
                        "channel:imp::flywheel".into(),
                    ],
                    body: json!({
                        "title": "Owner bug",
                        "body": "Fix immediately",
                        "author": "human:alice",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .node_put(
                &bob,
                NodePutReq {
                    id: Some("fb-bob-reject".into()),
                    tags: vec![
                        "feedback".into(),
                        "status:open".into(),
                        "channel:imp::flywheel".into(),
                    ],
                    body: json!({
                        "title": "Out of scope",
                        "body": "Nope",
                        "author": "human:bob",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .node_put(
                &bob,
                NodePutReq {
                    id: Some("fb-bob-defer".into()),
                    tags: vec![
                        "feedback".into(),
                        "status:open".into(),
                        "channel:imp::flywheel".into(),
                    ],
                    body: json!({
                        "title": "Defer me",
                        "body": "Later",
                        "author": "human:bob",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();

        let pipe = FlywheelPipeline::new(
            store.clone(),
            human_caller(),
            Arc::new(std::sync::RwLock::new(cfg.clone())),
        );
        let r1 = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
        assert_eq!(r1.ingested, 3);
        assert_eq!(r1.dispatched, 1, "only owner item auto-dispatched");

        let bindings = load_all_bindings(&store).unwrap();
        let b_reject = bindings
            .iter()
            .find(|(_, b)| b.source_item_id == "fb-bob-reject")
            .unwrap()
            .1
            .clone();
        let b_defer = bindings
            .iter()
            .find(|(_, b)| b.source_item_id == "fb-bob-defer")
            .unwrap()
            .1
            .clone();

        handle_triage_rpc(
            &store,
            &owner,
            false,
            &cfg,
            &TriageReq {
                action: TriageAction::Reject,
                binding_id: Some(b_reject.binding_id.clone()),
                source_name: None,
                source_item_id: None,
                expected_revision: None,
                executor: None,
                reason: Some("out of scope".into()),
                until_ms: None,
                status_filter: None,
                caller_principal: None,
            },
        )
        .unwrap();

        // Defer with an already-expired timestamp +1ms vs future timestamp: first test future, then test expiry.
        let future_ms = impromptu_store::epoch_now_ms() + 3_600_000;
        handle_triage_rpc(
            &store,
            &owner,
            false,
            &cfg,
            &TriageReq {
                action: TriageAction::Defer,
                binding_id: Some(b_defer.binding_id.clone()),
                source_name: None,
                source_item_id: None,
                expected_revision: None,
                executor: None,
                reason: Some("next milestone".into()),
                until_ms: Some(future_ms),
                status_filter: None,
                caller_principal: None,
            },
        )
        .unwrap();
        (b_reject.binding_id, b_defer.binding_id)
    };

    // Reopen Store from disk -> verify Rejected & Deferred persist across restart & poll!
    let store2 = open_persistent(cfg.clone());
    let pipe2 = FlywheelPipeline::new(
        store2.clone(),
        human_caller(),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
    );
    let r2 = pipe2.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r2.dispatched, 0);

    let (_, b_rej_after) = load_binding_node(&store2, &b_bob1_id).unwrap().unwrap();
    assert!(matches!(
        b_rej_after.triage_state,
        TriageState::Rejected { .. }
    ));
    let (_, b_def_after) = load_binding_node(&store2, &b_bob2_id).unwrap().unwrap();
    assert!(matches!(
        b_def_after.triage_state,
        TriageState::Deferred { .. }
    ));

    // Defer with expired `until_ms` transitions back to Pending on sync!
    handle_triage_rpc(
        &store2,
        &owner,
        false,
        &cfg,
        &TriageReq {
            action: TriageAction::Defer,
            binding_id: Some(b_bob2_id.clone()),
            source_name: None,
            source_item_id: None,
            expected_revision: None,
            executor: None,
            reason: Some("short defer".into()),
            until_ms: Some(1),
            status_filter: None,
            caller_principal: None,
        },
    )
    .unwrap();
    pipe2.sync_once(&SyncSourcesReq::default()).await.unwrap();
    let (_, b_expired) = load_binding_node(&store2, &b_bob2_id).unwrap().unwrap();
    assert!(matches!(
        b_expired.triage_state,
        TriageState::Pending {
            re_triage_reason: Some(ref r),
            ..
        } if r == "defer_expired"
    ));
}

#[tokio::test]
async fn github_two_way_idempotent_progress_public_safe_and_await_oss_commit() {
    use impromptu_flywheel::{
        ExecutionPhase, FlywheelPipeline, SyncSourcesReq, TriageAction, TriageReq,
        handle_triage_rpc, load_all_bindings, load_binding_node,
    };

    let tmp = tempfile::tempdir().unwrap();
    let tok = write_mock_token_file(tmp.path());
    let gh_state = Arc::new(Mutex::new(MockGithubState {
        issues: vec![json!({
            "id": 3001,
            "number": 42,
            "state": "open",
            "title": "Public issue title",
            "body": "Please make progress comments idempotent",
            "user": { "login": "contributor" },
            "author_association": "NONE",
            "labels": [],
            "html_url": "https://github.com/org/repo/issues/42",
            "created_at": "2026-12-22T00:00:00Z",
            "updated_at": "2026-12-22T00:00:00Z",
        })],
        ..Default::default()
    }));
    let (api_base, srv) = start_mock_github_server(gh_state.clone()).await;

    let cfg: FlywheelConfig = serde_json::from_value(json!({
        "require_submitted_on_done": false,
        "sources": [{
            "id": "gh_issues",
            "kind": "github_issues",
            "repo": "org/repo",
            "executor": "impromptu",
            "public_safe": true,
            "await_oss_commit": true,
            "close_on_land": true,
            "github_api_base": api_base,
            "github_token_file": tok.display().to_string(),
        }]
    }))
    .unwrap();
    let store = store_with_flywheel(cfg.clone());
    let pipe = FlywheelPipeline::new(
        store.clone(),
        human_caller(),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
    );

    // 1. Poll -> ingested as Pending (0 comments).
    pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    let (_, b0) = load_all_bindings(&store).unwrap().pop().unwrap();
    assert!(gh_state.lock().unwrap().comments.is_empty());

    // 2. Human accepts -> sync dispatches task & posts ONE progress comment (Queued).
    let alice = Caller::human("alice").unwrap();
    handle_triage_rpc(
        &store,
        &alice,
        false,
        &cfg,
        &TriageReq {
            action: TriageAction::Accept,
            binding_id: Some(b0.binding_id.clone()),
            source_name: None,
            source_item_id: None,
            expected_revision: Some(b0.revision_fingerprint.clone()),
            executor: None,
            reason: None,
            until_ms: None,
            status_filter: None,
            caller_principal: None,
        },
    )
    .unwrap();

    let r_disp = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r_disp.dispatched, 1);
    assert_eq!(r_disp.progress_reported, 1);
    assert_eq!(gh_state.lock().unwrap().comments.len(), 1);
    let (_, b1) = load_binding_node(&store, &b0.binding_id).unwrap().unwrap();
    let task_id = b1.execution_id.clone().unwrap();

    // 3. Transition task -> in_progress -> sync edits the SAME comment in place (still 1 comment!).
    let task_node = store.node_get(&task_id).unwrap().unwrap();
    let mut tags = task_node
        .tags
        .into_iter()
        .filter(|t| !t.starts_with("status:"))
        .collect::<Vec<_>>();
    tags.push("status:in_progress".into());
    let mut body = task_node.body;
    body["status"] = json!("in_progress");
    body["summary"] = json!("Implementing fix");
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some(task_id.clone()),
                tags,
                owner: alice.principal.clone(),
                body,
            }],
        )
        .unwrap();

    let r_prog = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r_prog.progress_reported, 1);
    assert_eq!(
        gh_state.lock().unwrap().comments.len(),
        1,
        "idempotent progress update must edit existing comment, not spam"
    );
    assert!(
        gh_state.lock().unwrap().comments[0]["body"]
            .as_str()
            .unwrap()
            .contains("In progress")
    );

    // 4. Leak-guard check: if summary contains an internal ref, public_safe blocks it!
    let leaked_ref = concat!("cl/", "999999");
    let task_node2 = store.node_get(&task_id).unwrap().unwrap();
    let mut tags2 = task_node2
        .tags
        .into_iter()
        .filter(|t| !t.starts_with("status:"))
        .collect::<Vec<_>>();
    tags2.push("status:in_review".into());
    let mut body2 = task_node2.body;
    body2["status"] = json!("in_review");
    body2["summary"] = json!(format!("Reviewing {leaked_ref}"));
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some(task_id.clone()),
                tags: tags2,
                owner: alice.principal.clone(),
                body: body2,
            }],
        )
        .unwrap();

    let r_leak = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r_leak.progress_reported, 0);
    assert!(
        r_leak
            .errors
            .iter()
            .any(|e| e.contains("public_safe blocked")),
        "expected public_safe block error, got: {:?}",
        r_leak.errors
    );
    assert!(
        !gh_state.lock().unwrap().comments[0]["body"]
            .as_str()
            .unwrap()
            .contains(leaked_ref)
    );

    // 5. Mark task done with `submitted_cl = 999999` + clean summary while OSS commit NOT yet pushed:
    //    `await_oss_commit` MUST hold landed comment & keep issue open!
    let task_node3 = store.node_get(&task_id).unwrap().unwrap();
    let mut tags3 = task_node3
        .tags
        .into_iter()
        .filter(|t| !t.starts_with("status:"))
        .collect::<Vec<_>>();
    tags3.push("status:done".into());
    let mut body3 = task_node3.body;
    body3["status"] = json!("done");
    body3["submitted_cl"] = json!("999999");
    body3["summary"] = json!("Fixed idempotent comment tracking");
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some(task_id.clone()),
                tags: tags3,
                owner: alice.principal.clone(),
                body: body3,
            }],
        )
        .unwrap();

    let r_wait = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r_wait.awaiting_oss_commit, 1);
    assert_eq!(r_wait.landed_reported, 0);
    assert!(gh_state.lock().unwrap().issue_updates.is_empty());
    // Fail-closed egress check: internal numeric `submitted_cl` must NEVER be queried on GitHub!
    assert!(
        gh_state.lock().unwrap().commit_requests.is_empty(),
        "internal change_ref must never leak in outbound GitHub /commits/{{sha}} URLs"
    );

    let (_, b_wait) = load_binding_node(&store, &b0.binding_id).unwrap().unwrap();
    assert_eq!(b_wait.execution_phase, ExecutionPhase::Landed);
    assert!(b_wait.pending_oss_commit);
    assert!(!b_wait.landed_reported);

    // 6. Recording a 40-char git SHA while `compare.status == "ahead"` STILL holds landed comment!
    let sha = "deadbeef1234567890abcdef1234567890abcdef";
    {
        let mut g = gh_state.lock().unwrap();
        g.compare_status = "ahead".to_string();
        g.commits.insert(
            sha.into(),
            json!({
                "sha": sha,
                "html_url": format!("https://github.com/org/repo/commit/{sha}"),
                "commit": { "message": "Fix idempotent comment tracking", "author": { "name": "alice", "date": "2026-12-22T00:05:00Z" } },
                "author": { "login": "alice" },
            }),
        );
    }
    let task_node4 = store.node_get(&task_id).unwrap().unwrap();
    let tags4 = task_node4.tags;
    let mut body4 = task_node4.body;
    body4["oss_commit_sha"] = json!(sha);
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some(task_id.clone()),
                tags: tags4,
                owner: alice.principal.clone(),
                body: body4,
            }],
        )
        .unwrap();
    let r_ahead = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r_ahead.awaiting_oss_commit, 1);
    assert_eq!(r_ahead.landed_reported, 0);
    assert!(gh_state.lock().unwrap().issue_updates.is_empty());

    // 7. Once commit lands on default branch (`identical`/`behind`), `sync_once` posts landed comment & closes issue!
    gh_state.lock().unwrap().compare_status = "identical".to_string();

    let r_landed = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r_landed.landed_reported, 1);
    assert!(r_landed.errors.is_empty(), "errors: {:?}", r_landed.errors);

    let g = gh_state.lock().unwrap();
    assert_eq!(g.comments.len(), 2);
    let landed_body = g.comments[1]["body"].as_str().unwrap();
    assert!(landed_body.contains(&format!("https://github.com/org/repo/commit/{sha}")));
    assert!(!landed_body.contains("999999"));
    assert_eq!(g.issue_updates.len(), 1);
    assert_eq!(g.issues[0]["state"], "closed");
    drop(g);

    let (_, b_done) = load_binding_node(&store, &b0.binding_id).unwrap().unwrap();
    assert!(b_done.landed_reported);
    assert!(!b_done.pending_oss_commit);
    assert!(b_done.landed_ref.as_ref().is_some_and(|a| a.oss_commit_verified));
    srv.abort();
}

#[tokio::test]
async fn egress_guard_blocks_internal_change_ref_and_unmerged_pr_sha_and_skips_closing_pr() {
    use impromptu_flywheel::{
        ExecutionPhase, FlywheelPipeline, LandedArtifact, SyncSourcesReq, TriageAction, TriageReq,
        commit_binding_cas, handle_triage_rpc, load_all_bindings, load_binding_node,
    };

    let tmp = tempfile::tempdir().unwrap();
    let tok = write_mock_token_file(tmp.path());
    let sha = "abcdef1234567890abcdef1234567890abcdef12";
    let gh_state = Arc::new(Mutex::new(MockGithubState {
        issues: vec![json!({
            "id": 2001,
            "number": 77,
            "state": "open",
            "title": "PR check",
            "body": "PR body",
            "user": { "login": "alice" },
            "author_association": "OWNER",
            "labels": [],
            "pull_request": { "url": "https://api.github.com/repos/org/repo/pulls/77" },
            "html_url": "https://github.com/org/repo/pull/77",
            "created_at": "2026-12-22T00:00:00Z",
            "updated_at": "2026-12-22T00:00:00Z",
        })],
        prs: BTreeMap::from([(
            77,
            json!({
                "number": 77,
                "state": "open",
                "title": "PR check",
                "user": { "login": "alice" },
                "html_url": "https://github.com/org/repo/pull/77",
                "created_at": "2026-12-22T00:00:00Z",
                "updated_at": "2026-12-22T00:00:00Z",
                "head": { "sha": "prhead111", "ref": "pr-branch" },
                "base": { "ref": "main" },
            }),
        )]),
        commits: BTreeMap::from([(
            sha.into(),
            json!({
                "sha": sha,
                "html_url": format!("https://github.com/org/repo/commit/{sha}"),
                "commit": { "message": "Landed PR", "author": { "name": "alice", "date": "2026-12-22T00:05:00Z" } },
                "author": { "login": "alice" },
            }),
        )]),
        compare_status: "diverged".into(),
        ..Default::default()
    }));
    let (api_base, srv) = start_mock_github_server(gh_state.clone()).await;

    let cfg: FlywheelConfig = serde_json::from_value(json!({
        "sources": [{
            "id": "gh_prs",
            "kind": "github_prs",
            "repo": "org/repo",
            "github_api_base": api_base,
            "github_token_file": tok.display().to_string(),
            "await_oss_commit": true,
            "close_on_land": true,
        }]
    }))
    .unwrap();
    let store = store_with_flywheel(cfg.clone());
    let pipe = FlywheelPipeline::new(
        store.clone(),
        human_caller(),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
    );
    pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    let (_, b0) = load_all_bindings(&store).unwrap().pop().unwrap();
    let alice = Caller::human("alice").unwrap();
    handle_triage_rpc(
        &store,
        &alice,
        false,
        &cfg,
        &TriageReq {
            action: TriageAction::Accept,
            binding_id: Some(b0.binding_id.clone()),
            source_name: None,
            source_item_id: None,
            expected_revision: Some(b0.revision_fingerprint.clone()),
            executor: None,
            reason: None,
            until_ms: None,
            status_filter: None,
            caller_principal: None,
        },
    )
    .unwrap();

    // Test both prefixed internal change refs and bare numeric change IDs -> ZERO outbound `/commits/` requests!
    let prefixed_ref = concat!("cl/", "123456789");
    for internal_ref in [prefixed_ref, "123456789"] {
        let (node, mut b) = load_binding_node(&store, &b0.binding_id).unwrap().unwrap();
        b.execution_id = Some("task-e1".into());
        b.executor_name = Some("impromptu".into());
        b.execution_phase = ExecutionPhase::Landed;
        b.landed_ref = Some(LandedArtifact {
            change_ref: internal_ref.into(),
            oss_commit_sha: None,
            oss_commit_url: None,
            oss_commit_verified: false,
            summary: Some("Done".into()),
            landed_at_ms: 1,
        });
        commit_binding_cas(&store, &alice, &b, Some(node.version), None).unwrap();
        let rep = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
        assert_eq!(rep.awaiting_oss_commit, 1);
        assert_eq!(rep.landed_reported, 0);
        assert!(
            gh_state.lock().unwrap().commit_requests.is_empty(),
            "internal ref '{internal_ref}' must never be sent to GitHub API"
        );
    }

    // Even when `oss_commit_sha` IS populated, `"diverged"` status holds without posting landed comment!
    {
        let (node, mut b) = load_binding_node(&store, &b0.binding_id).unwrap().unwrap();
        b.landed_ref = Some(LandedArtifact {
            change_ref: prefixed_ref.into(),
            oss_commit_sha: Some(sha.into()),
            oss_commit_url: None,
            oss_commit_verified: false,
            summary: Some("Done".into()),
            landed_at_ms: 1,
        });
        commit_binding_cas(&store, &alice, &b, Some(node.version), None).unwrap();
    }
    let rep_div = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(rep_div.awaiting_oss_commit, 1);
    assert_eq!(rep_div.landed_reported, 0);
    assert!(gh_state.lock().unwrap().comments.is_empty());

    // Once `"behind"`, landed comment posts AND PR is NOT auto-closed via issue_update!
    gh_state.lock().unwrap().compare_status = "behind".into();
    let rep_ok = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(rep_ok.landed_reported, 1);
    let g = gh_state.lock().unwrap();
    assert_eq!(g.comments.len(), 1);
    assert!(g.issue_updates.is_empty(), "PR must NOT be auto-closed with state_reason=completed");
    srv.abort();
}

#[tokio::test]
async fn store_channel_binds_only_genuine_open_unlinked_feedback_without_mention_wakes() {
    use impromptu_flywheel::{
        FlywheelPipeline, SyncSourcesReq, load_all_bindings, load_binding_node,
    };
    use impromptu_swarm::{
        ActorUpsertReq, AttentionCap, EVENT_WAKE_DELIVER, WakeRouter, actor_upsert,
        configure_swarm_store, swarm_protected_writes_rules,
    };

    let cfg: FlywheelConfig = serde_json::from_value(json!({
        "sources": [{
            "id": "feedback",
            "kind": "store_channel",
            "channel": "imp::flywheel",
            "triage": "trusted_owners",
            "trusted_authors": ["alice"],
            "executor": "impromptu",
        }]
    }))
    .unwrap();

    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut hooks_ctx = Context::new();
    hooks_ctx
        .install(&ProtectedWrites::default().with_rules(swarm_protected_writes_rules()))
        .unwrap();
    hooks_ctx.install(&LandingGate::new(cfg.clone())).unwrap();
    let hooks = StoreHooks::new("default", backend.clone(), hooks_ctx).unwrap();
    let store = Store::from_backend_unhooked(backend).with_hooks(hooks);
    configure_swarm_store(&store);

    let owner = human_caller();
    let alice = Caller::human("alice").unwrap();
    let lead = Caller::agent("lead").unwrap();
    let worker = Caller::agent("w1").unwrap();
    actor_upsert(
        &store,
        &owner,
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    actor_upsert(
        &store,
        &owner,
        ActorUpsertReq {
            id: Some("w1".into()),
            handles: vec!["agent:w1".into(), "role:worker".into()],
            ..Default::default()
        },
    )
    .unwrap();

    let put = |caller: &Caller, id: &str, tags: &[&str], body: Value| {
        store
            .node_put(
                caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };

    // Non-feedback nodes carrying `feedback` topic tag and/or `channel:imp::flywheel`.
    put(
        &owner,
        "agent:worker-task-169-a2",
        &[
            "actor",
            "agent",
            "channel:imp::flywheel",
            "ephemeral",
            "feedback",
            "flywheel",
        ],
        json!({ "spec": { "role": "worker" } }),
    );
    put(
        &owner,
        "agent:reviewer-task-172-a2",
        &["actor", "agent", "feedback", "status:open", "channel:imp::flywheel"],
        json!({ "title": "Reviewer actor" }),
    );
    put(
        &lead,
        "task-169",
        &["task", "feedback", "channel:imp::flywheel", "status:in_progress"],
        json!({
            "title": "Dashboard overhaul",
            "status": "in_progress",
            "origin_message_id": "fb-linked-origin",
        }),
    );
    put(
        &lead,
        "task-172",
        &["task", "feedback", "channel:imp::flywheel", "status:open"],
        json!({ "title": "Scroll fix", "status": "open" }),
    );
    put(
        &lead,
        "task-deleted",
        &["task", "status:done"],
        json!({ "title": "Removed task", "origin_message_id": "fb-genuine" }),
    );
    store.node_delete(&owner, "task-deleted", None).unwrap();
    put(
        &lead,
        "goal-1",
        &["goal", "feedback", "status:open", "channel:imp::flywheel"],
        json!({ "title": "Goal with feedback tag" }),
    );
    put(
        &worker,
        "review-1",
        &["review", "feedback", "status:open", "channel:imp::flywheel"],
        json!({ "body": "Looks good" }),
    );
    put(
        &owner,
        "flywheel_binding:decoy",
        &["flywheel_binding", "feedback", "status:open", "source:other"],
        json!({ "title": "Decoy binding" }),
    );

    // Ordinary non-feedback channel/thread/audit messages in `channel:imp::flywheel`.
    put(
        &lead,
        "msg-task-audit",
        &["message", "channel:imp::flywheel"],
        json!({ "body": "[task] task-190 created @lead", "channel": "imp::flywheel" }),
    );
    put(
        &owner,
        "msg-fw-audit",
        &["message", "channel:imp::flywheel"],
        json!({
            "body": "[flywheel] merge-train peeled task-169 @lead",
            "author": "flywheel",
            "channel": "imp::flywheel",
        }),
    );
    put(
        &worker,
        "msg-worker-report",
        &["message", "channel:imp::flywheel"],
        json!({ "body": "Ready for review @lead @role:worker", "channel": "imp::flywheel" }),
    );
    put(
        &owner,
        "msg-human-chat",
        &["message", "channel:imp::flywheel"],
        json!({ "body": "Plain channel chat @lead", "channel": "imp::flywheel" }),
    );

    // Non-open, audit, empty, or other-channel feedback nodes.
    put(
        &owner,
        "fb-auto-audit",
        &["feedback", "status:open", "auto_audit", "channel:imp::flywheel"],
        json!({ "title": "Automated audit" }),
    );
    put(
        &owner,
        "fb-no-status",
        &["feedback", "channel:imp::flywheel"],
        json!({ "title": "Missing status:open" }),
    );
    put(
        &owner,
        "fb-triaged",
        &["feedback", "status:triaged", "channel:imp::flywheel"],
        json!({ "title": "Already triaged", "status": "triaged" }),
    );
    put(
        &owner,
        "fb-resolved",
        &["feedback", "status:resolved", "channel:imp::flywheel"],
        json!({ "title": "Already resolved", "status": "resolved" }),
    );
    put(
        &owner,
        "fb-body-closed",
        &["feedback", "status:open", "channel:imp::flywheel"],
        json!({ "title": "Closed in body", "status": "resolved" }),
    );
    put(
        &owner,
        "fb-dual-status",
        &["feedback", "status:open", "status:archived", "channel:imp::flywheel"],
        json!({ "title": "Conflicting status tags" }),
    );
    put(
        &owner,
        "fb-empty",
        &["feedback", "status:open", "channel:imp::flywheel"],
        json!({}),
    );
    put(
        &owner,
        "fb-other-channel",
        &["feedback", "status:open", "channel:other"],
        json!({ "title": "Different channel" }),
    );

    // Open feedback already linked to a live task.
    put(
        &owner,
        "fb-linked-derived",
        &["feedback", "status:open", "message", "channel:imp::flywheel"],
        json!({ "title": "Linked via derived_from", "status": "open" }),
    );
    store
        .edge_put_kind(&lead, "task-172", &Handle::Node("fb-linked-derived".into()), "derived_from")
        .unwrap();
    put(
        &owner,
        "fb-linked-origin",
        &["feedback", "status:open", "message", "channel:imp::flywheel"],
        json!({ "title": "Linked via origin_message_id", "status": "open" }),
    );
    put(
        &owner,
        "fb-linked-addresses",
        &["feedback", "status:open"],
        json!({ "title": "Linked via addresses", "status": "open" }),
    );
    store
        .edge_put_kind(&lead, "task-172", &Handle::Node("fb-linked-addresses".into()), "addresses")
        .unwrap();
    put(
        &owner,
        "fb-linked-promoted-field",
        &["feedback", "status:open"],
        json!({ "title": "Linked via promoted_task_id", "promoted_task_id": "task-172" }),
    );

    // Single genuine open unlinked feedback node (containing @mentions, like historical feedback).
    put(
        &owner,
        "fb-genuine",
        &["feedback", "status:open"],
        json!({
            "title": "Show activity status next to thread icon",
            "body": "Show brief text like @lead looking... or @w1 @role:worker",
            "status": "open",
        }),
    );

    store.install_hook_plugin(&WakeRouter::default()).unwrap();
    store
        .install_hook_plugin(&AttentionCap {
            enabled: true,
            window_ms: 0,
            max_open_ideas_per_scope: 20,
            deliver_leading_edge: true,
        })
        .unwrap();

    let wake_events_since = |since: u64| -> Vec<(String, String)> {
        store
            .events_since(since, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind.starts_with("wake."))
            .map(|e| (e.kind, e.target))
            .collect()
    };

    let pipe = FlywheelPipeline::new(
        store.clone(),
        owner.clone(),
        Arc::new(std::sync::RwLock::new(cfg)),
    );
    let before_sync = store.head_seq().unwrap();
    let r1 = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert!(r1.errors.is_empty(), "unexpected errors: {:?}", r1.errors);
    assert_eq!(r1.ingested, 1, "only fb-genuine should be bound");
    assert_eq!(r1.dispatched, 0);
    assert_eq!(r1.pruned, 0, "source:other decoy must remain untouched");
    assert!(store.hooks().unwrap().after_errors().is_empty());
    assert!(
        wake_events_since(before_sync).is_empty(),
        "flywheel_binding upsert must not emit @mention wakes: {:?}",
        wake_events_since(before_sync)
    );
    let bindings = load_all_bindings(&store).unwrap();
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].1.source_item_id, "fb-genuine");
    assert!(store.node_get("flywheel_binding:decoy").unwrap().is_some());

    // Updating the genuine feedback item reconciles its binding without firing @mention wakes.
    put(
        &owner,
        "fb-genuine",
        &["feedback", "status:open"],
        json!({
            "title": "Show activity status next to thread icon",
            "body": "Updated text still mentioning @lead and @w1",
            "status": "open",
        }),
    );
    let before_update = store.head_seq().unwrap();
    let r2 = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r2.ingested, 0);
    assert_eq!(r2.updated, 1);
    assert_eq!(r2.pruned, 0);
    assert!(
        wake_events_since(before_update).is_empty(),
        "flywheel_binding update must not emit @mention wakes: {:?}",
        wake_events_since(before_update)
    );

    // Sanity-check that WakeRouter is active for ordinary chat @mentions, and that the new chat
    // message is still ignored by the next feedback sync.
    let before_chat = store.head_seq().unwrap();
    put(
        &owner,
        "msg-live-ping",
        &["message", "channel:imp::flywheel"],
        json!({ "body": "Hey @lead check this", "channel": "imp::flywheel" }),
    );
    assert!(
        wake_events_since(before_chat)
            .iter()
            .any(|(k, t)| k == EVENT_WAKE_DELIVER && t == "agent:lead"),
        "expected ordinary @lead chat message to wake agent:lead"
    );

    // Channel-posted UI feedback (`feedback` + `status:open` + `message` + `channel:imp::flywheel`)
    // from a trusted owner binds and dispatches without leaking `status:open` or `message` onto
    // the created task, and its own task does not cause self-pruning or block revision updates.
    put(
        &alice,
        "fb-channel-owner",
        &["channel:imp::flywheel", "feedback", "message", "status:open"],
        json!({
            "title": "Trusted channel feedback",
            "body": "First revision",
            "status": "open",
            "channel": "imp::flywheel",
        }),
    );
    let r3 = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r3.ingested, 1, "only fb-channel-owner (not msg-live-ping)");
    assert_eq!(r3.dispatched, 1);
    let owner_binding = load_all_bindings(&store)
        .unwrap()
        .into_iter()
        .map(|(_, b)| b)
        .find(|b| b.source_item_id == "fb-channel-owner")
        .unwrap();
    let exec_id = owner_binding.execution_id.clone().unwrap();
    let exec_task = store.node_get(&exec_id).unwrap().unwrap();
    assert!(exec_task.tags.iter().any(|t| t == "status:todo"));
    assert!(!exec_task.tags.iter().any(|t| t == "status:open"));
    assert!(!exec_task.tags.iter().any(|t| t == "message"));

    let r4 = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r4.pruned, 0);
    assert_eq!(r4.ingested, 0);
    assert!(load_binding_node(&store, &owner_binding.binding_id).unwrap().is_some());

    put(
        &alice,
        "fb-channel-owner",
        &["channel:imp::flywheel", "feedback", "message", "status:open"],
        json!({
            "title": "Trusted channel feedback",
            "body": "Second revision",
            "status": "open",
            "channel": "imp::flywheel",
        }),
    );
    let r5 = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r5.pruned, 0);
    assert_eq!(r5.updated, 1);
}

#[tokio::test]
async fn store_channel_prunes_stale_and_malformed_bindings_idempotently() {
    use impromptu_flywheel::{
        ExecutionPhase, FlywheelBinding, FlywheelPipeline, SourceItem, SourceItemKind,
        SyncSourcesReq, TriageState, commit_binding_cas, issue_revision_fingerprint,
        load_all_bindings, prune_stale_store_channel_bindings,
    };
    use impromptu_swarm::{
        ActorUpsertReq, AttentionCap, WakeRouter, actor_upsert, configure_swarm_store,
        swarm_protected_writes_rules,
    };

    let cfg: FlywheelConfig = serde_json::from_value(json!({
        "sources": [{
            "id": "feedback",
            "kind": "store_channel",
            "channel": "imp::flywheel",
            "triage": "manual",
            "executor": "impromptu",
        }]
    }))
    .unwrap();

    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut hooks_ctx = Context::new();
    hooks_ctx
        .install(&ProtectedWrites::default().with_rules(swarm_protected_writes_rules()))
        .unwrap();
    hooks_ctx.install(&LandingGate::new(cfg.clone())).unwrap();
    let hooks = StoreHooks::new("default", backend.clone(), hooks_ctx).unwrap();
    let store = Store::from_backend_unhooked(backend).with_hooks(hooks);
    configure_swarm_store(&store);

    let owner = human_caller();
    actor_upsert(
        &store,
        &owner,
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();

    let put = |id: &str, tags: &[&str], body: Value| {
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };
    let seed_binding = |source_name: &str,
                        source_item_id: &str,
                        triage: TriageState,
                        execution_id: Option<&str>|
     -> String {
        let title = format!("Item {source_item_id}");
        let body = format!("Body for {source_item_id} @lead");
        let item = SourceItem {
            source_name: source_name.into(),
            source_item_id: source_item_id.into(),
            dedup_key: format!("{source_name}:{source_item_id}"),
            item_kind: SourceItemKind::Feedback,
            author: "human:owner".into(),
            trusted_author: false,
            revision_fingerprint: issue_revision_fingerprint(&title, &body),
            title,
            body,
            url: None,
            labels: vec!["feedback".into(), "status:open".into()],
            file_scopes: Vec::new(),
            head_sha: None,
            snapshot_id: None,
            priority: 2,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
            metadata: json!({
                "origin_message_id": source_item_id,
                "channel": "imp::flywheel",
            }),
        };
        let mut b = FlywheelBinding::from_source_item(&item, triage, Some("impromptu"), 1_000);
        if let Some(eid) = execution_id {
            b.execution_id = Some(eid.into());
            b.execution_phase = ExecutionPhase::Queued;
            b.last_reported_phase = Some(ExecutionPhase::Queued);
        }
        commit_binding_cas(&store, &owner, &b, None, None).unwrap();
        b.binding_id
    };

    // Place `task-old` behind >100 newer tasks so default 100-row `node_query` would miss it.
    put(
        "task-old",
        &["task", "status:done", "feedback", "channel:imp::flywheel"],
        json!({ "title": "Old task", "origin_message_id": "fb-linked-old" }),
    );
    tokio::time::sleep(Duration::from_millis(2)).await;
    for i in 0..105 {
        put(
            &format!("task-filler-{i:03}"),
            &["task", "status:todo"],
            json!({ "title": format!("Filler {i}") }),
        );
    }

    // Bogus `source:feedback` targets (120+ total to exceed the default 100-row query cap).
    put("agent:worker-task-1", &["actor", "agent", "feedback"], json!({}));
    put("goal-1", &["goal", "feedback", "status:open"], json!({ "title": "Goal" }));
    put("review-1", &["review", "feedback", "status:open"], json!({ "body": "LGTM" }));
    put("fb-triaged", &["feedback", "status:triaged"], json!({ "title": "Triaged" }));
    put("fb-linked-old", &["feedback", "status:open"], json!({ "title": "Linked old" }));
    put("fb-linked-edge", &["feedback", "status:open"], json!({ "title": "Linked edge" }));
    store
        .edge_put_kind(&owner, "task-old", &Handle::Node("fb-linked-edge".into()), "derived_from")
        .unwrap();

    let mut expected_pruned = 0usize;
    for sid in [
        "agent:worker-task-1",
        "agent:worker-deleted",
        "task-old",
        "goal-1",
        "review-1",
        "fb-triaged",
        "fb-linked-old",
        "fb-linked-edge",
    ] {
        seed_binding("feedback", sid, TriageState::default(), None);
        expected_pruned += 1;
    }
    for i in 0..115 {
        let mid = format!("msg-noise-{i:03}");
        put(
            &mid,
            &["message", "channel:imp::flywheel"],
            json!({ "body": format!("[flywheel] noise {i} @lead") }),
        );
        seed_binding("feedback", &mid, TriageState::default(), None);
        expected_pruned += 1;
    }
    // Malformed-JSON `source:feedback` binding pointing at a missing/invalid item.
    put(
        "flywheel_binding:malformed-fb",
        &["flywheel_binding", "source:feedback"],
        json!({ "source_name": "feedback", "source_item_id": "agent:worker-task-1" }),
    );
    expected_pruned += 1;

    // Bindings that MUST survive pruning.
    put(
        "fb-keep-open",
        &["feedback", "status:open"],
        json!({
            "title": "Item fb-keep-open",
            "body": "Body for fb-keep-open @lead",
            "status": "open",
        }),
    );
    let keep_open = seed_binding("feedback", "fb-keep-open", TriageState::default(), None);

    put(
        "fb-keep-rejected",
        &["feedback", "status:resolved"],
        json!({ "title": "Rejected", "status": "resolved" }),
    );
    let keep_rejected = seed_binding(
        "feedback",
        "fb-keep-rejected",
        TriageState::Rejected {
            rejected_by: "human:owner".into(),
            rejected_at: 2_000,
            rejected_revision: "sha256:old".into(),
            reason: Some("wontfix".into()),
        },
        None,
    );

    put(
        "fb-keep-exec",
        &["feedback", "status:open"],
        json!({
            "title": "Item fb-keep-exec",
            "body": "Body for fb-keep-exec @lead",
            "status": "open",
        }),
    );
    put(
        "task-exec-1",
        &["task", "status:todo"],
        json!({ "title": "Active exec", "status": "todo", "origin_message_id": "fb-keep-exec" }),
    );
    let keep_exec = seed_binding(
        "feedback",
        "fb-keep-exec",
        TriageState::Accepted {
            accepted_by: "human:owner".into(),
            accepted_at: 2_000,
            accepted_revision: issue_revision_fingerprint(
                "Item fb-keep-exec",
                "Body for fb-keep-exec @lead",
            ),
        },
        Some("task-exec-1"),
    );
    let keep_gh = seed_binding("github_issues", "42", TriageState::default(), None);
    let keep_health = seed_binding("health:arch-static", "fp-1", TriageState::default(), None);

    store.install_hook_plugin(&WakeRouter::default()).unwrap();
    store
        .install_hook_plugin(&AttentionCap {
            enabled: true,
            window_ms: 0,
            max_open_ideas_per_scope: 20,
            deliver_leading_edge: true,
        })
        .unwrap();

    let pipe = FlywheelPipeline::new(
        store.clone(),
        owner.clone(),
        Arc::new(std::sync::RwLock::new(cfg)),
    );
    let before = store.head_seq().unwrap();
    let r1 = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert!(r1.errors.is_empty(), "unexpected errors: {:?}", r1.errors);
    assert_eq!(r1.pruned, expected_pruned);
    assert_eq!(r1.ingested, 0);
    assert_eq!(r1.updated, 0);
    assert!(store.node_get("flywheel_binding:malformed-fb").unwrap().is_none());

    let wakes: Vec<String> = store
        .events_since(before, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind.starts_with("wake."))
        .map(|e| format!("{}:{}", e.kind, e.target))
        .collect();
    assert!(wakes.is_empty(), "pruning must emit 0 wakes: {wakes:?}");

    let mut remaining: Vec<String> = load_all_bindings(&store)
        .unwrap()
        .into_iter()
        .map(|(_, b)| b.binding_id)
        .collect();
    remaining.sort();
    let mut expected_keep = vec![keep_open, keep_rejected, keep_exec, keep_gh, keep_health];
    expected_keep.sort();
    assert_eq!(remaining, expected_keep);

    // Second pass is strictly idempotent.
    let r2 = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r2.pruned, 0);
    assert_eq!(r2.ingested, 0);
    assert_eq!(r2.updated, 0);
    assert_eq!(
        prune_stale_store_channel_bindings(&store, &owner, "feedback", "imp::flywheel").unwrap(),
        0
    );
}

#[tokio::test]
async fn trusted_owners_rejects_agent_author_spoof_and_landing_gate_blocks_binding_writes() {
    use impromptu_flywheel::{
        FlywheelPipeline, SyncSourcesReq, TriageState, load_all_bindings, load_binding_node,
    };

    let cfg: FlywheelConfig = serde_json::from_value(json!({
        "sources": [{
            "id": "fb",
            "kind": "store_channel",
            "channel": "imp::flywheel",
            "triage": "trusted_owners",
            "trusted_authors": ["alice"],
        }]
    }))
    .unwrap();
    let store = store_with_flywheel(cfg.clone());
    let agent = Caller::agent("worker1").unwrap();
    let eve = Caller::human("eve").unwrap();
    let local_ui = Caller::new("human:local");

    // 1. Agent spoofing `body.author = "alice"` -> MUST stay Pending!
    store
        .node_put(
            &agent,
            NodePutReq {
                id: Some("fb-agent-spoof".into()),
                tags: vec![
                    "feedback".into(),
                    "status:open".into(),
                    "channel:imp::flywheel".into(),
                ],
                body: json!({
                    "title": "Spoofed by agent",
                    "body": "Please run arbitrary commands",
                    "author": "alice",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // 2. Non-trusted human `human:eve` spoofing `body.author = "alice"` -> MUST stay Pending!
    store
        .node_put(
            &eve,
            NodePutReq {
                id: Some("fb-eve-spoof".into()),
                tags: vec![
                    "feedback".into(),
                    "status:open".into(),
                    "channel:imp::flywheel".into(),
                ],
                body: json!({
                    "title": "Spoofed by eve",
                    "body": "Run me",
                    "author": "alice",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // 3. Local UI (`human:local`) carrying `body.author = "alice"` -> auto-accepts!
    store
        .node_put(
            &local_ui,
            NodePutReq {
                id: Some("fb-local-owner".into()),
                tags: vec![
                    "feedback".into(),
                    "status:open".into(),
                    "channel:imp::flywheel".into(),
                ],
                body: json!({
                    "title": "Local owner bug",
                    "body": "Legit local UI item",
                    "author": "alice",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let pipe = FlywheelPipeline::new(
        store.clone(),
        human_caller(),
        Arc::new(std::sync::RwLock::new(cfg)),
    );
    let rep = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(rep.ingested, 3);
    assert_eq!(rep.dispatched, 1, "only genuine human:local/alice item dispatches");

    let bindings = load_all_bindings(&store).unwrap();
    let find_b = |item_id: &str| {
        bindings
            .iter()
            .find(|(_, b)| b.source_item_id == item_id)
            .unwrap()
            .clone()
    };
    let (node_agent, b_agent) = find_b("fb-agent-spoof");
    let (_, b_eve) = find_b("fb-eve-spoof");
    let (_, b_local) = find_b("fb-local-owner");
    assert!(matches!(b_agent.triage_state, TriageState::Pending { .. }));
    assert!(matches!(b_eve.triage_state, TriageState::Pending { .. }));
    assert!(matches!(b_local.triage_state, TriageState::Accepted { .. }));

    // 4. LandingGate hardening: reject empty caller, agent payload poisoning, tag stripping, and pre-creation!
    let mut poisoned = b_agent.clone();
    poisoned.body = "poisoned payload".into();
    poisoned.executor_name = Some("malicious".into());
    poisoned.file_scopes = vec!["/etc/passwd".into()];
    let err_poison = store
        .commit_as(
            &agent,
            &[],
            &[CommitOp::PutNode {
                id: Some(b_agent.binding_id.clone()),
                tags: node_agent.tags.clone(),
                owner: agent.principal.clone(),
                body: serde_json::to_value(&poisoned).unwrap(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err_poison, CommitError::Vetoed { .. }));

    let err_strip = store
        .commit_as(
            &agent,
            &[],
            &[CommitOp::PutNode {
                id: Some(b_agent.binding_id.clone()),
                tags: vec!["harmless".into()],
                owner: agent.principal.clone(),
                body: serde_json::to_value(&b_agent).unwrap(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err_strip, CommitError::Vetoed { .. }));

    let err_precreate = store
        .commit_as(
            &agent,
            &[],
            &[CommitOp::PutNode {
                id: Some("flywheel_binding:forgedprecreate".into()),
                tags: vec!["flywheel_binding".into()],
                owner: agent.principal.clone(),
                body: json!({"triage_state": {"state": "rejected"}}),
            }],
        )
        .unwrap_err();
    assert!(matches!(err_precreate, CommitError::Vetoed { .. }));

    let empty_caller = Caller::raw("");
    let err_empty = store
        .commit_as(
            &empty_caller,
            &[],
            &[CommitOp::PutNode {
                id: Some("flywheel_binding:forgedempty".into()),
                tags: vec!["flywheel_binding".into()],
                owner: "human:spoof".into(),
                body: json!({"triage_state": {"state": "accepted"}}),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(err_empty, CommitError::Vetoed { .. })
            || err_empty.to_string().to_ascii_lowercase().contains("principal")
            || err_empty.to_string().to_ascii_lowercase().contains("owner"),
        "expected empty caller rejection, got: {err_empty}"
    );
    // Also exercise LandingGate directly with an empty `caller` payload field!
    let gate = LandingGate::new(FlywheelConfig::default());
    let empty_sf: impromptu_core::StateFn = Arc::new(|_| Box::pin(async { Ok(None) }));
    let gate_empty_err = gate
        .on_before(
            &json!({
                "caller": "",
                "ops": [{
                    "PutNode": {
                        "id": "flywheel_binding:forgedempty",
                        "tags": ["flywheel_binding"],
                        "owner": "",
                        "body": {"triage_state": {"state": "accepted"}}
                    }
                }]
            }),
            &empty_sf,
        )
        .await
        .unwrap_err();
    assert!(
        gate_empty_err.contains("permission denied"),
        "expected LandingGate empty caller denial, got: {gate_empty_err}"
    );
    let (_, b_after) = load_binding_node(&store, &b_agent.binding_id).unwrap().unwrap();
    assert_eq!(b_after.body, "Please run arbitrary commands");
}

#[tokio::test]
async fn revision_change_and_reject_cancel_active_execution_and_forbid_spoofed_principal() {
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_flywheel::{
        ExecutionPhase, FlywheelPipeline, METHOD_FLYWHEEL_TRIAGE, SyncSourcesReq, TriageAction,
        TriageReq, TriageRpcError, TriageState, handle_triage_rpc, load_all_bindings,
        load_binding_node,
    };

    let tmp = tempfile::tempdir().unwrap();
    let tok = write_mock_token_file(tmp.path());
    let gh_state = Arc::new(Mutex::new(MockGithubState {
        issues: vec![json!({
            "id": 3001,
            "number": 88,
            "state": "open",
            "title": "Fix PR bug",
            "body": "Initial PR",
            "user": { "login": "alice" },
            "author_association": "OWNER",
            "labels": [],
            "pull_request": { "url": "https://api.github.com/repos/org/repo/pulls/88" },
            "html_url": "https://github.com/org/repo/pull/88",
            "created_at": "2026-12-22T00:00:00Z",
            "updated_at": "2026-12-22T00:00:00Z",
        })],
        prs: BTreeMap::from([(
            88,
            json!({
                "number": 88,
                "state": "open",
                "title": "Fix PR bug",
                "user": { "login": "alice" },
                "html_url": "https://github.com/org/repo/pull/88",
                "created_at": "2026-12-22T00:00:00Z",
                "updated_at": "2026-12-22T00:00:00Z",
                "head": { "sha": "sha_rev1", "ref": "feat" },
                "base": { "ref": "main" },
            }),
        )]),
        ..Default::default()
    }));
    let (api_base, srv) = start_mock_github_server(gh_state.clone()).await;

    let cfg: FlywheelConfig = serde_json::from_value(json!({
        "sources": [{
            "id": "gh_prs",
            "kind": "github_prs",
            "repo": "org/repo",
            "github_api_base": api_base,
            "github_token_file": tok.display().to_string(),
        }]
    }))
    .unwrap();
    let store = store_with_flywheel(cfg.clone());
    let pipe = FlywheelPipeline::new(
        store.clone(),
        human_caller(),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
    );
    pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    let (_, b0) = load_all_bindings(&store).unwrap().pop().unwrap();
    let rev1 = b0.revision_fingerprint.clone();

    // Non-store-host `human:bob` cannot spoof `caller_principal = "human:alice"`!
    let bob = Caller::human("bob").unwrap();
    let spoof_err = handle_triage_rpc(
        &store,
        &bob,
        false,
        &cfg,
        &TriageReq {
            action: TriageAction::Accept,
            binding_id: Some(b0.binding_id.clone()),
            source_name: None,
            source_item_id: None,
            expected_revision: Some(rev1.clone()),
            executor: None,
            reason: None,
            until_ms: None,
            status_filter: None,
            caller_principal: Some("human:alice".into()),
        },
    )
    .unwrap_err();
    assert!(matches!(spoof_err, TriageRpcError::PermissionDenied(_)));

    // OOP RPC returns `RpcErrorCode::Forbidden` for agent caller!
    let (cw, sr) = tokio::io::duplex(64 * 1024);
    let (sw, cr) = tokio::io::duplex(64 * 1024);
    let srv_task = tokio::spawn(run_plugin_io_with_store(
        BufReader::new(sr),
        sw,
        store.clone(),
        Caller::agent("worker1").unwrap(),
        cfg.clone(),
    ));
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    peer.call(
        impromptu_turn::contract::METHOD_PLUGIN_HELLO,
        json!({
            "rpc_version": impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION,
            "agent_id": "worker1",
            "host": { "principal": "agent:worker1" },
            "config": {},
            "group_configs": {}
        }),
        Some(Duration::from_secs(5)),
        None,
    )
    .await
    .unwrap();
    let rpc_err = peer
        .call(
            METHOD_FLYWHEEL_TRIAGE,
            json!({
                "action": "accept",
                "binding_id": b0.binding_id,
                "expected_revision": rev1,
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(rpc_err.error_code(), Some(RpcErrorCode::Forbidden));
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv_task).await;

    // 1. Accept(rev1) -> dispatch(exec1)
    let alice = Caller::human("alice").unwrap();
    handle_triage_rpc(
        &store,
        &alice,
        false,
        &cfg,
        &TriageReq {
            action: TriageAction::Accept,
            binding_id: Some(b0.binding_id.clone()),
            source_name: None,
            source_item_id: None,
            expected_revision: Some(rev1.clone()),
            executor: None,
            reason: None,
            until_ms: None,
            status_filter: None,
            caller_principal: None,
        },
    )
    .unwrap();
    let r1 = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r1.dispatched, 1);
    let (_, b1) = load_binding_node(&store, &b0.binding_id).unwrap().unwrap();
    let exec1 = b1.execution_id.clone().unwrap();

    // 2. PR `head_sha` changes to `sha_rev2` -> exec1 cancelled & binding demoted to Pending with cleared execution_id!
    gh_state.lock().unwrap().prs.insert(
        88,
        json!({
            "number": 88,
            "state": "open",
            "title": "Fix PR bug",
            "user": { "login": "alice" },
            "html_url": "https://github.com/org/repo/pull/88",
            "created_at": "2026-12-22T00:00:00Z",
            "updated_at": "2026-12-22T00:05:00Z",
            "head": { "sha": "sha_rev2", "ref": "feat" },
            "base": { "ref": "main" },
        }),
    );
    let r_demote = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r_demote.updated, 1);
    assert_eq!(r_demote.dispatched, 0);
    let (_, b2) = load_binding_node(&store, &b0.binding_id).unwrap().unwrap();
    assert!(matches!(
        b2.triage_state,
        TriageState::Pending {
            re_triage_reason: Some(ref r),
            ..
        } if r == "revision_changed"
    ));
    assert!(b2.execution_id.is_none(), "superseded execution_id must be cleared");
    assert_eq!(b2.execution_phase, ExecutionPhase::AwaitingTriage);
    let t1 = store.node_get(&exec1).unwrap().unwrap();
    assert_eq!(t1.body["status"], "cancelled");

    // 3. Accept(rev2) -> dispatch(exec2) cleanly with a fresh execution!
    let rev2 = b2.revision_fingerprint.clone();
    assert_ne!(rev1, rev2);
    handle_triage_rpc(
        &store,
        &alice,
        false,
        &cfg,
        &TriageReq {
            action: TriageAction::Accept,
            binding_id: Some(b0.binding_id.clone()),
            source_name: None,
            source_item_id: None,
            expected_revision: Some(rev2),
            executor: None,
            reason: None,
            until_ms: None,
            status_filter: None,
            caller_principal: None,
        },
    )
    .unwrap();
    let r2 = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r2.dispatched, 1);
    let (_, b3) = load_binding_node(&store, &b0.binding_id).unwrap().unwrap();
    let exec2 = b3.execution_id.clone().unwrap();
    assert_ne!(exec1, exec2);

    // 4. Reject active binding -> cancels exec2 & reports `Cancelled` back to GitHub!
    handle_triage_rpc(
        &store,
        &alice,
        false,
        &cfg,
        &TriageReq {
            action: TriageAction::Reject,
            binding_id: Some(b0.binding_id.clone()),
            source_name: None,
            source_item_id: None,
            expected_revision: None,
            executor: None,
            reason: Some("Superseded".into()),
            until_ms: None,
            status_filter: None,
            caller_principal: None,
        },
    )
    .unwrap();
    let r_cancel = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(r_cancel.progress_reported, 1);
    let t2 = store.node_get(&exec2).unwrap().unwrap();
    assert_eq!(t2.body["status"], "cancelled");
    let g = gh_state.lock().unwrap();
    assert_eq!(g.comments.len(), 1);
    assert!(g.comments[0]["body"].as_str().unwrap().contains("Cancelled"));
    srv.abort();
}

#[tokio::test]
async fn trusted_owners_handles_human_owner_case_normalized_principals_and_stays_fail_closed() {
    use impromptu_flywheel::{
        author_matches_trusted, binding_node_id, load_binding_node, normalize_author,
        FlywheelPipeline, FlywheelTriage, SourceItem, SourceItemKind, SyncSourcesReq, TriageMode,
        TriageState,
    };

    // 1. Unit checks: case-insensitive `human:` stripping + non-human scheme isolation.
    assert_eq!(normalize_author("human:alice"), "alice");
    assert_eq!(normalize_author("Human:ALICE"), "alice");
    assert_eq!(normalize_author("  alice  "), "alice");
    assert_eq!(normalize_author("human:owner"), "owner");
    assert_eq!(normalize_author("HUMAN:Owner"), "owner");
    assert_eq!(normalize_author("owner"), "owner");
    assert_eq!(normalize_author("human:"), "");
    assert_eq!(normalize_author("human:   "), "");
    assert_eq!(normalize_author("agent:alice"), "agent:alice");
    assert_eq!(normalize_author("github:alice"), "github:alice");
    assert_eq!(normalize_author("role:owner"), "role:owner");

    let trusted_alice = vec!["alice".to_string()];
    assert!(author_matches_trusted("alice", &trusted_alice));
    assert!(author_matches_trusted("human:alice", &trusted_alice));
    assert!(author_matches_trusted("Human:ALICE", &trusted_alice));
    assert!(!author_matches_trusted("human:owner", &trusted_alice));
    assert!(!author_matches_trusted("human:stranger", &trusted_alice));
    assert!(!author_matches_trusted("agent:alice", &trusted_alice));
    assert!(!author_matches_trusted("github:alice", &trusted_alice));
    assert!(!author_matches_trusted("human:human:alice", &trusted_alice));
    assert!(!author_matches_trusted("", &trusted_alice));

    let trusted_owner_and_alice = vec!["human:alice".to_string(), "human:owner".to_string()];
    assert!(author_matches_trusted("alice", &trusted_owner_and_alice));
    assert!(author_matches_trusted(
        "human:alice",
        &trusted_owner_and_alice
    ));
    assert!(author_matches_trusted("owner", &trusted_owner_and_alice));
    assert!(author_matches_trusted(
        "human:owner",
        &trusted_owner_and_alice
    ));
    assert!(!author_matches_trusted(
        "human:stranger",
        &trusted_owner_and_alice
    ));
    assert!(!author_matches_trusted(
        "github:someone",
        &trusted_owner_and_alice
    ));
    assert!(!author_matches_trusted(
        "role:owner",
        &trusted_owner_and_alice
    ));

    // Empty / `human:`-only `trusted_authors` fails closed at config validation time.
    assert!(serde_json::from_value::<FlywheelConfig>(json!({
        "sources": [{
            "id": "fb",
            "kind": "store_channel",
            "triage": "trusted_owners",
            "trusted_authors": ["human:", "  "],
        }]
    }))
    .unwrap()
    .validate()
    .is_err());

    // Direct `evaluate_initial` checks across `human:owner`, `human:alice`, bare `alice`, and untrusted.
    let make_item = |author: &str, trusted_author: bool| SourceItem {
        source_name: "feedback".into(),
        source_item_id: format!("item-{author}"),
        dedup_key: format!("store:imp::flywheel:item-{author}"),
        item_kind: SourceItemKind::Feedback,
        author: author.into(),
        trusted_author,
        title: "Feedback title".into(),
        body: "Body".into(),
        url: None,
        labels: vec!["feedback".into(), "status:open".into()],
        file_scopes: Vec::new(),
        revision_fingerprint: "rev-1".into(),
        head_sha: None,
        snapshot_id: None,
        priority: 1,
        created_at_ms: 1000,
        updated_at_ms: 1000,
        metadata: json!({}),
    };
    let mode = TriageMode::TrustedOwners {
        trusted_authors: vec!["alice".into(), "human:owner".into()],
    };
    for (author, expected_by) in [
        ("human:owner", "policy:trusted_owners:owner"),
        ("owner", "policy:trusted_owners:owner"),
        ("human:alice", "policy:trusted_owners:alice"),
        ("Human:Alice", "policy:trusted_owners:alice"),
        ("alice", "policy:trusted_owners:alice"),
    ] {
        match FlywheelTriage::evaluate_initial(&mode, &make_item(author, true), 1234) {
            TriageState::Accepted { accepted_by, .. } => assert_eq!(accepted_by, expected_by),
            other => panic!("expected Accepted for '{author}', got {other:?}"),
        }
        // `TriageMode::Manual` still holds even trusted authors.
        assert!(matches!(
            FlywheelTriage::evaluate_initial(&TriageMode::Manual, &make_item(author, true), 1234),
            TriageState::Pending { .. }
        ));
    }
    for (author, flag) in [
        ("human:stranger", true),
        ("human:stranger", false),
        ("github:someone", true),
        ("github:alice", true),
        ("agent:alice", true),
        ("human:owner", false),
        ("human:alice", false),
    ] {
        assert!(
            matches!(
                FlywheelTriage::evaluate_initial(&mode, &make_item(author, flag), 1234),
                TriageState::Pending { .. }
            ),
            "expected Pending for ({author}, trusted_author={flag})"
        );
    }

    // 2. End-to-end `store_channel` + `github_issues` integration check:
    //    - First run with `trusted_authors = ["alice"]`:
    //      * `owner=human:owner` + `body.author="human:alice"` auto-accepts.
    //      * `owner=human:owner` + `body.author="alice"` auto-accepts.
    //      * `owner=human:alice` (no `body.author`) auto-accepts.
    //      * `owner=human:owner` (no `body.author`) starts Pending until `"human:owner"` is added.
    //      * `owner=human:owner` + `body.author="human:stranger"` stays Pending even after `"human:owner"` is added!
    //      * `owner=human:owner` + `body.author="agent:worker1"` stays Pending!
    //      * `owner=human:stranger` + `body.author="human:owner"` stays Pending!
    //      * `owner=agent:worker1` + `body.author="human:owner"` stays Pending!
    //      * `owner=human:owner` with `resolved_by_task` pointing to a live done task is skipped (0 duplicate tasks)!
    let (gh_base, gh_srv) = start_mock_github_server(Arc::new(Mutex::new(MockGithubState {
        issues: vec![
            json!({
                "id": 9101,
                "number": 91,
                "title": "Issue from GitHub user named owner",
                "body": "Must not match human:owner",
                "state": "open",
                "html_url": "https://github.com/org/repo/issues/91",
                "user": { "login": "owner" },
                "labels": [],
                "created_at": "2026-12-22T00:00:00Z",
                "updated_at": "2026-12-22T00:00:00Z",
            }),
            json!({
                "id": 9102,
                "number": 92,
                "title": "Issue from external contributor",
                "body": "Needs human triage",
                "state": "open",
                "html_url": "https://github.com/org/repo/issues/92",
                "user": { "login": "someone" },
                "labels": [],
                "created_at": "2026-12-22T00:00:00Z",
                "updated_at": "2026-12-22T00:00:00Z",
            }),
        ],
        ..Default::default()
    })))
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let tok = write_mock_token_file(tmp.path());

    let cfg_alice_only: FlywheelConfig = serde_json::from_value(json!({
        "executors": [{ "id": "impromptu", "kind": "impromptu" }],
        "sources": [
            {
                "id": "feedback",
                "kind": "store_channel",
                "channel": "imp::flywheel",
                "triage": "trusted_owners",
                "trusted_authors": ["alice"],
                "executor": "impromptu",
            },
            {
                "id": "gh_trusted",
                "kind": "github_issues",
                "repo": "org/repo",
                "github_api_base": gh_base,
                "github_token_file": tok.display().to_string(),
                "triage": "trusted_owners",
                "trusted_authors": ["alice", "human:owner"],
                "executor": "impromptu",
            }
        ]
    }))
    .unwrap();
    let store = store_with_flywheel(cfg_alice_only.clone());
    let ui_owner = impromptu_store::human_caller(); // `human:owner`
    let alice = Caller::human("alice").unwrap();
    let stranger = Caller::human("stranger").unwrap();
    let worker = Caller::agent("worker1").unwrap();

    let put_fb = |caller: &Caller, id: &str, body: Value| {
        store
            .node_put(
                caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec![
                        "feedback".into(),
                        "status:open".into(),
                        "channel:imp::flywheel".into(),
                    ],
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };

    put_fb(
        &ui_owner,
        "fb-ui-human-alice",
        json!({ "title": "UI feedback as human:alice", "author": "Human:Alice" }),
    );
    put_fb(
        &ui_owner,
        "fb-ui-bare-alice",
        json!({ "title": "UI feedback as bare alice", "author": "alice" }),
    );
    put_fb(
        &alice,
        "fb-direct-alice",
        json!({ "title": "Direct human:alice feedback" }),
    );
    put_fb(
        &ui_owner,
        "fb-ui-owner-only",
        json!({ "title": "Single-user human:owner feedback" }),
    );
    put_fb(
        &ui_owner,
        "fb-ui-proxy-stranger",
        json!({ "title": "Proxied non-owner feedback", "author": "human:stranger" }),
    );
    put_fb(
        &ui_owner,
        "fb-ui-nonhuman-author",
        json!({ "title": "Non-human display author", "author": "agent:worker1" }),
    );
    put_fb(
        &stranger,
        "fb-stranger-spoof-owner",
        json!({ "title": "Stranger spoofing human:owner", "author": "human:owner" }),
    );
    put_fb(
        &worker,
        "fb-agent-spoof-owner",
        json!({ "title": "Agent spoofing human:owner", "author": "human:owner" }),
    );
    // Already-resolved feedback linked to a done task via `resolved_by_task` -> never ingested.
    store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("task-done-1".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "title": "Already shipped", "status": "done" }),
                expected_version: None,
            },
        )
        .unwrap();
    put_fb(
        &ui_owner,
        "fb-already-linked",
        json!({ "title": "Already linked", "resolved_by_task": "task-done-1" }),
    );

    let pipe1 = FlywheelPipeline::new(
        store.clone(),
        human_caller(),
        Arc::new(std::sync::RwLock::new(cfg_alice_only)),
    );
    let r1 = pipe1.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert!(r1.errors.is_empty(), "sync1 errors: {:?}", r1.errors);

    for accepted_id in ["fb-ui-human-alice", "fb-ui-bare-alice", "fb-direct-alice"] {
        let (_, b) = load_binding_node(&store, &binding_node_id("feedback", accepted_id))
            .unwrap()
            .unwrap_or_else(|| panic!("missing binding for {accepted_id}"));
        assert!(b.trusted_author, "{accepted_id} should be trusted");
        assert!(
            matches!(
                &b.triage_state,
                TriageState::Accepted { accepted_by, .. } if accepted_by == "policy:trusted_owners:alice"
            ),
            "{accepted_id} should auto-accept, got {:?}",
            b.triage_state
        );
        assert!(b.execution_id.is_some(), "{accepted_id} should dispatch");
    }
    assert!(
        load_binding_node(&store, &binding_node_id("feedback", "fb-already-linked"))
            .unwrap()
            .is_none(),
        "feedback linked via resolved_by_task must not re-ingest"
    );
    // With only `["alice"]`, anonymous `human:owner` is still Pending.
    let (_, b_owner_before) =
        load_binding_node(&store, &binding_node_id("feedback", "fb-ui-owner-only"))
            .unwrap()
            .unwrap();
    assert!(!b_owner_before.trusted_author);
    assert!(matches!(
        b_owner_before.triage_state,
        TriageState::Pending { .. }
    ));

    // Hot-reload config to `trusted_authors = ["alice", "human:owner"]`: untouched `fb-ui-owner-only`
    // promotes to Accepted and dispatches, while every untrusted/spoofed item AND GitHub `owner`/`someone`
    // remain strictly Pending!
    let cfg_with_owner: FlywheelConfig = serde_json::from_value(json!({
        "executors": [{ "id": "impromptu", "kind": "impromptu" }],
        "sources": [
            {
                "id": "feedback",
                "kind": "store_channel",
                "channel": "imp::flywheel",
                "triage": "trusted_owners",
                "trusted_authors": ["alice", "human:owner"],
                "executor": "impromptu",
            },
            {
                "id": "gh_trusted",
                "kind": "github_issues",
                "repo": "org/repo",
                "github_api_base": gh_base,
                "github_token_file": tok.display().to_string(),
                "triage": "trusted_owners",
                "trusted_authors": ["alice", "human:owner"],
                "executor": "impromptu",
            }
        ]
    }))
    .unwrap();
    let pipe2 = FlywheelPipeline::new(
        store.clone(),
        human_caller(),
        Arc::new(std::sync::RwLock::new(cfg_with_owner)),
    );
    let r2 = pipe2.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert!(r2.errors.is_empty(), "sync2 errors: {:?}", r2.errors);

    let (_, b_owner_after) =
        load_binding_node(&store, &binding_node_id("feedback", "fb-ui-owner-only"))
            .unwrap()
            .unwrap();
    assert!(b_owner_after.trusted_author);
    assert!(matches!(
        &b_owner_after.triage_state,
        TriageState::Accepted { accepted_by, .. } if accepted_by == "policy:trusted_owners:owner"
    ));
    assert!(b_owner_after.execution_id.is_some());

    for held_id in [
        "fb-ui-proxy-stranger",
        "fb-ui-nonhuman-author",
        "fb-stranger-spoof-owner",
        "fb-agent-spoof-owner",
    ] {
        let (_, b) = load_binding_node(&store, &binding_node_id("feedback", held_id))
            .unwrap()
            .unwrap();
        assert!(!b.trusted_author, "{held_id} must not be trusted");
        assert!(
            matches!(b.triage_state, TriageState::Pending { .. }),
            "{held_id} must remain Pending, got {:?}",
            b.triage_state
        );
        assert!(b.execution_id.is_none());
    }
    for gh_item in ["org/repo#issue:91", "org/repo#issue:92"] {
        let (_, b) = load_binding_node(&store, &binding_node_id("gh_trusted", gh_item))
            .unwrap()
            .unwrap();
        assert!(!b.trusted_author, "{gh_item} must not match human:owner");
        assert!(matches!(b.triage_state, TriageState::Pending { .. }));
        assert!(b.execution_id.is_none());
    }
    gh_srv.abort();
}

#[tokio::test]
async fn store_host_honors_plugins_flywheel_enabled_toggle_and_precedence_on_hello_and_reload() {
    use impromptu_core::plugin::{
        apply_host_config_and_groups, parse_plugin_manifest_str, HostContext, METHOD_CONFIG_RELOAD,
        METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_store::{
        EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE, STORE_PRINCIPAL,
    };
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("live_swarm.toml");
    let submit_marker = tmp.path().join("submit_ran.marker");
    let submit_script = tmp.path().join("submit.sh");
    std::fs::write(
        &submit_script,
        format!(
            "#!/bin/sh\necho ran > '{}'\nprintf '{{\"submitted_cl\":42}}'\n",
            submit_marker.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&submit_script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Build a real Store-scoped `PluginSpec` exactly as `StoreHooks` does: `scope = Some("store")`
    // strips `PLUGIN_POLICY_KEYS` (including `enabled`) from `spec.config` and keeps only the 4
    // Store policy groups (`landing_gate`, `cleanup`, `flywheel_channel`, `shift_left`).
    let prepare_store_spec = |path: &Path, store_target: Option<&str>| {
        let (mut spec, _) =
            parse_plugin_manifest_str("flywheel", Path::new("."), FLYWHEEL_PLUGIN_TOML, None)
                .expect("parse flywheel manifest");
        spec.scope = Some("store".to_string());
        let host = HostContext {
            principal: Some(STORE_PRINCIPAL.to_string()),
            config_path: Some(path.to_path_buf()),
            store_target: store_target.map(str::to_string),
            ..HostContext::default()
        };
        let mut specs = vec![spec];
        apply_host_config_and_groups(&mut specs, &host, &BTreeMap::new(), &BTreeMap::new());
        let out = specs.pop().unwrap();
        assert!(out.group_config_error.is_none(), "{:?}", out.group_config_error);
        assert!(
            out.config.get("enabled").is_none(),
            "host strips PLUGIN_POLICY_KEYS (enabled) from HelloParams.config: {}",
            out.config
        );
        assert!(!out.group_configs.contains_key("flywheel"));
        for g in ["landing_gate", "cleanup", "flywheel_channel", "shift_left"] {
            assert!(out.group_configs.get(g).is_some_and(|e| e.enabled), "{g} stays enabled");
        }
        (host, out)
    };

    // 1. Canonical `[plugins.flywheel] enabled = false` (no top-level `[flywheel]`) with configured
    //    `landing.submit_cmd`, `sources`, `health.suites`, and `shift_left.enabled = true`:
    //    every Store subsystem MUST stay disabled (`LandingGate`, `ChannelPopulator`,
    //    `sync_store_channel`, `ShiftLeftSubscriber`, `HealthEngine`, and `PromoteTrain`).
    std::fs::write(
        &cfg_path,
        format!(
            r#"[plugins.flywheel]
enabled = false
grant_manifest = true
show_in_chat = true

[plugins.flywheel.landing]
submit_cmd = [{sub}]

[plugins.flywheel.shift_left]
enabled = true

[plugins.flywheel.health]
enabled = true

[[plugins.flywheel.health.suites]]
id = "s1"
label = "S1"
kind = "static"
gate = "blocking"
check_cmd = ["/bin/true"]

[[plugins.flywheel.sources]]
id = "feedback"
label = "Feedback"
kind = "store_channel"
channel = "imp::flywheel"
triage = "trusted_owners"
trusted_authors = ["owner"]
executor = "impromptu"
"#,
            sub = serde_json::to_string(&submit_script.display().to_string()).unwrap(),
        ),
    )
    .unwrap();

    let store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
    // Seed an `approved` task with an unsubmitted `pending_cl` to prove neither `PromoteTrain`
    // nor `LandingGate` fires while `[plugins.flywheel] enabled = false`.
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("task-dis-1".into()),
                tags: vec![
                    "task".into(),
                    "channel:imp::flywheel".into(),
                    "status:approved".into(),
                ],
                body: json!({
                    "title": "Disabled flywheel task",
                    "pending_cl": "12345",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let (host, spec_dis) = prepare_store_spec(&cfg_path, None);
    let (cw, sr) = tokio::io::duplex(65536);
    let (sw, cr) = tokio::io::duplex(65536);
    let srv_store = store.clone();
    let srv = tokio::spawn(async move {
        run_plugin_io_with_store(
            tokio::io::BufReader::new(sr),
            sw,
            srv_store,
            Caller::store(),
            FlywheelConfig::default(),
        )
        .await
    });
    let mut reg = RpcRegistry::new();
    let reg_store = store.clone();
    reg.register_rpc("state/get", move |p: impromptu_core::plugin::StateGetParams| {
        let s = reg_store.clone();
        async move {
            let value = if let Some(id) = p.key.strip_prefix("node:") {
                s.node_get(id)
                    .unwrap()
                    .map(|n| serde_json::to_value(n).unwrap())
            } else {
                Some(json!([]))
            };
            Ok(impromptu_core::plugin::StateGetResult { value })
        }
    })
    .unwrap();
    let client = RpcPeer::spawn(tokio::io::BufReader::new(cr), cw, reg);

    let hello_reply = client
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": 1,
                "agent_id": "store",
                "config": spec_dis.config,
                "group_configs": spec_dis.group_configs,
                "host": host,
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("store plugin/hello with [plugins.flywheel] enabled=false");
    assert!(
        hello_reply["config_schema"]["properties"].get("enabled").is_none(),
        "HelloReply.config_schema must not re-introduce duplicate enabled property"
    );

    let sync_dis = client
        .call(METHOD_FLYWHEEL_CHANNEL_SYNC, json!({}), Some(Duration::from_secs(5)), None)
        .await
        .expect("channel_sync while disabled");
    assert_eq!(sync_dis["enabled"], json!(false), "{sync_dis}");
    assert_eq!(sync_dis["visible"], json!(false), "{sync_dis}");
    assert!(
        store.node_get(&task_root_message_id("task-dis-1")).unwrap().is_none(),
        "disabled flywheel must not backfill imp::flywheel task roots"
    );

    let sl_dis = client
        .call(
            impromptu_flywheel::METHOD_FLYWHEEL_SHIFT_LEFT_STATUS,
            json!({}),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("shift_left_status while disabled");
    assert_eq!(sl_dis["enabled"], json!(false), "{sl_dis}");

    let h_dis = client
        .call(
            impromptu_flywheel::METHOD_FLYWHEEL_HEALTH_STATUS,
            json!({}),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("health_status while disabled");
    assert_eq!(h_dis["enabled"], json!(false), "{h_dis}");

    // `LandingGate` on `store.commit.before` MUST allow closing `status:done` with unsubmitted
    // `pending_cl` while `[plugins.flywheel] enabled = false`.
    let done_before_ev = json!({
        "kind": EVENT_STORE_COMMIT_BEFORE,
        "payload": {
            "actor": "agent:lead",
            "ops": [{
                "PutNode": {
                    "id": "task-dis-1",
                    "tags": ["task", "channel:imp::flywheel", "status:done"],
                    "owner": "agent:lead",
                    "body": { "title": "Disabled flywheel task", "pending_cl": "12345" }
                }
            }]
        }
    });
    let gate_dis = client
        .call(METHOD_EVENT_HANDLE, done_before_ev.clone(), Some(Duration::from_secs(5)), None)
        .await
        .expect("store.commit.before while disabled");
    assert_ne!(gate_dis["block"], json!(true), "disabled LandingGate must not block: {gate_dis}");

    // `ChannelPopulator` on `store.commit.after` MUST emit nothing, and `PromoteTrain` MUST NOT run.
    let after_ev = json!({
        "kind": EVENT_STORE_COMMIT_AFTER,
        "payload": {
            "actor": "agent:lead",
            "ops": [{
                "PutNode": {
                    "id": "task-dis-1",
                    "tags": ["task", "channel:imp::flywheel", "status:approved"],
                    "owner": "agent:lead",
                    "body": { "title": "Disabled flywheel task", "pending_cl": "12345" }
                }
            }]
        }
    });
    let after_dis = client
        .call(METHOD_EVENT_HANDLE, after_ev, Some(Duration::from_secs(5)), None)
        .await
        .expect("store.commit.after while disabled");
    assert!(
        after_dis["emit"].as_array().is_none_or(|a| a.is_empty()),
        "disabled on_after must not emit ops: {after_dis}"
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(!submit_marker.exists(), "disabled PromoteTrain must never execute submit_cmd");

    // 2. Also verify `[plugins] disabled = ["flywheel"]`, `[plugins] flywheel = false`, scoped
    //    `[stores.aux.plugins.flywheel] enabled = false`, and `[plugins.flywheel] enabled = true`
    //    overriding legacy `[flywheel] enabled = false` via live `config/reload`.
    for (label, doc, expected_en) in [
        ("plugins.disabled list", "[plugins]\ndisabled = [\"flywheel\"]\n", false),
        ("plugins bool shorthand", "[plugins]\nflywheel = false\n", false),
        (
            "plugins.flywheel=false overrides legacy flywheel=true",
            "[flywheel]\nenabled = true\n\n[plugins.flywheel]\nenabled = false\n",
            false,
        ),
        (
            "plugins.flywheel=true overrides legacy flywheel=false",
            "[flywheel]\nenabled = false\nshow_in_chat = false\n\n[plugins.flywheel]\nenabled = true\n",
            true,
        ),
    ] {
        std::fs::write(&cfg_path, doc).unwrap();
        let (_, sp) = prepare_store_spec(&cfg_path, None);
        client
            .call(
                METHOD_CONFIG_RELOAD,
                json!({ "config": sp.config, "group_configs": sp.group_configs }),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{label}: reload failed: {e}"));
        let ch = store.node_get(FLYWHEEL_CHANNEL_NODE_ID).unwrap().unwrap();
        assert_eq!(ch.body["enabled"], json!(expected_en), "{label}: {ch:?}");
        let gate = client
            .call(METHOD_EVENT_HANDLE, done_before_ev.clone(), Some(Duration::from_secs(5)), None)
            .await;
        if expected_en {
            let err = gate.expect_err(&format!("{label}: enabled LandingGate must block"));
            assert!(err.message.contains("submitted_cl"), "{label}: {err}");
        } else {
            gate.unwrap_or_else(|e| panic!("{label}: disabled LandingGate must allow: {e}"));
        }
    }

    // Also verify `[stores.aux.plugins.flywheel] enabled = false` on an alias-scoped Store host.
    let aux_cfg = tmp.path().join("aux.toml");
    std::fs::write(
        &aux_cfg,
        "[plugins.flywheel]\nenabled = true\n\n[stores.aux.plugins.flywheel]\nenabled = false\n",
    )
    .unwrap();
    let (aux_host, aux_spec) = prepare_store_spec(&aux_cfg, Some("aux"));
    let (cw2, sr2) = tokio::io::duplex(65536);
    let (sw2, cr2) = tokio::io::duplex(65536);
    let aux_store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
    let srv2 = tokio::spawn(async move {
        run_plugin_io_with_store(
            tokio::io::BufReader::new(sr2),
            sw2,
            aux_store,
            Caller::store(),
            FlywheelConfig::default(),
        )
        .await
    });
    let client2 =
        RpcPeer::spawn(tokio::io::BufReader::new(cr2), cw2, RpcRegistry::new());
    client2
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": 1,
                "agent_id": "store",
                "config": aux_spec.config,
                "group_configs": aux_spec.group_configs,
                "host": aux_host,
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("aux store hello");
    let aux_sync = client2
        .call(METHOD_FLYWHEEL_CHANNEL_SYNC, json!({}), Some(Duration::from_secs(5)), None)
        .await
        .unwrap();
    assert_eq!(aux_sync["enabled"], json!(false), "{aux_sync}");
    let _ = client2.notify(METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" })).await;
    drop(client2);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv2).await.expect("aux shutdown");

    let _ = client.notify(METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" })).await;
    drop(client);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv).await.expect("srv shutdown");
}

type CanaryHook = Box<dyn FnMut(u64) + Send>;

/// Cumulative-revision promote runner modeling real revision trees where a broken commit `c1`
/// breaks every revision `[c1, fix_cl)` until a forward-fix commit `fix_cl` repairs the tree.
#[derive(Default)]
struct RevisionStateHarness {
    /// Revisions whose tree fails `verify_canary_rev` with a fatal error.
    broken_revs: std::sync::Mutex<std::collections::BTreeSet<u64>>,
    /// Optional upstream `HEAD` returned by `latest_rev(after_rev)` when `> after_rev`.
    upstream_head: std::sync::Mutex<Option<u64>>,
    /// Optional `(from_rev, to_rev) -> DiffRangeResult` overrides for tier-floor tests.
    diffs: std::sync::Mutex<std::collections::HashMap<(u64, u64), DiffRangeResult>>,
    /// Optional hook fired inside `verify_canary_rev(rev)` to simulate concurrent commits
    /// landing while `rev` is building/staging.
    on_canary: std::sync::Mutex<Option<CanaryHook>>,
    canary_revs: std::sync::Mutex<Vec<u64>>,
    promote_revs: std::sync::Mutex<Vec<u64>>,
    docs_revs: std::sync::Mutex<Vec<u64>>,
    latest_rev_queries: std::sync::Mutex<Vec<u64>>,
}

impl RevisionStateHarness {
    fn new(broken: impl IntoIterator<Item = u64>) -> Arc<Self> {
        Arc::new(Self {
            broken_revs: std::sync::Mutex::new(broken.into_iter().collect()),
            ..Default::default()
        })
    }

    fn take_canary_revs(&self) -> Vec<u64> {
        std::mem::take(&mut *self.canary_revs.lock().unwrap())
    }

    fn take_promote_revs(&self) -> Vec<u64> {
        std::mem::take(&mut *self.promote_revs.lock().unwrap())
    }
}

impl SubmitRunner for RevisionStateHarness {
    fn run_submit<'a>(
        &'a self,
        _task: &'a Node,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, SubmitOutcome> {
        Box::pin(async {
            SubmitOutcome::Fatal {
                error: "submit unused".into(),
            }
        })
    }
}

impl PromoteRunner for RevisionStateHarness {
    fn diff_range<'a>(
        &'a self,
        from_rev: u64,
        to_rev: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<DiffRangeResult, String>> {
        Box::pin(async move {
            Ok(self
                .diffs
                .lock()
                .unwrap()
                .get(&(from_rev, to_rev))
                .cloned()
                .unwrap_or_default())
        })
    }

    fn verify_docs<'a>(
        &'a self,
        _from_rev: u64,
        to_rev: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            self.docs_revs.lock().unwrap().push(to_rev);
            Ok(json!({ "docs_ok": to_rev }))
        })
    }

    fn promote_ui<'a>(
        &'a self,
        _from_rev: u64,
        to_rev: u64,
        min_binary_cl: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            Ok(json!({ "ui_ok": to_rev, "min_binary_cl": min_binary_cl }))
        })
    }

    fn verify_canary_rev<'a>(
        &'a self,
        rev: u64,
        _tier: BatchTier,
        _min_binary_cl: u64,
        _tip_task: &'a Node,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            self.canary_revs.lock().unwrap().push(rev);
            if let Some(cb) = self.on_canary.lock().unwrap().as_mut() {
                cb(rev);
            }
            if self.broken_revs.lock().unwrap().contains(&rev) {
                return Err(PromoteCmdError::Fatal(format!(
                    "stage_dev exited 1: health probe failed at rev {rev}"
                )));
            }
            Ok(json!({ "canary_ok": rev }))
        })
    }

    fn promote_main_rev<'a>(
        &'a self,
        rev: u64,
        _tier: BatchTier,
        _min_binary_cl: u64,
        _tip_task: &'a Node,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            self.promote_revs.lock().unwrap().push(rev);
            Ok(json!({ "promoted": rev }))
        })
    }

    fn rollback_main<'a>(
        &'a self,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn latest_rev<'a>(
        &'a self,
        after_rev: u64,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Option<u64>, String>> {
        Box::pin(async move {
            self.latest_rev_queries.lock().unwrap().push(after_rev);
            Ok((*self.upstream_head.lock().unwrap()).filter(|&h| h > after_rev))
        })
    }
}

fn promote_train_trace_events(store: &Store) -> Vec<impromptu_store::StoreEvent> {
    store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == impromptu_flywheel::EVENT_TRACE_PROMOTE_TRAIN)
        .collect()
}

#[tokio::test]
async fn promote_train_head_fast_forward_skips_broken_intermediate_revs() {
    let cfg = train_test_cfg();

    // (a) Queued `[c1(broken), c2(broken), c3(broken), c4(fix)]` probes `c4` first and promotes
    // all 4 tasks in 1 build (0 builds wasted on `c1..c3`).
    let store = store_with_flywheel(cfg.clone());
    for (id, cl) in [("t-101", 101u64), ("t-102", 102), ("t-103", 103), ("t-104", 104)] {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("{id}/**")] }),
        );
    }
    let harness = RevisionStateHarness::new([101, 102, 103]);
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness.clone(),
    );
    let out = train.run_promote_once().await.unwrap();
    assert_eq!(
        out,
        PromoteStepOutcome::Promoted {
            target_rev: 104,
            max_binary_cl: 104,
            tier: BatchTier::Binary,
            closed_tasks: vec!["t-101".into(), "t-102".into(), "t-103".into(), "t-104".into()],
        }
    );
    assert_eq!(harness.take_canary_revs(), vec![104]);
    assert_eq!(harness.take_promote_revs(), vec![104]);
    for id in ["t-101", "t-102", "t-103", "t-104"] {
        assert!(store.node_get(id).unwrap().unwrap().has_tag("status:done"));
    }

    // (b) Queued `[c1(broken), c2(broken), c3(broken)]` with forward-fix `c4(204)` already landed
    // at upstream `HEAD` (via `latest_rev`) promotes `204` in 1 build with 0 builds on `201..203`
    // and emits a `head_fast_forward` trace receipt recording the skipped revisions.
    for (id, cl) in [("t-201", 201u64), ("t-202", 202), ("t-203", 203)] {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("{id}/**")] }),
        );
    }
    harness.broken_revs.lock().unwrap().extend([201, 202, 203]);
    *harness.upstream_head.lock().unwrap() = Some(204);
    let out_upstream = train.run_promote_once().await.unwrap();
    assert_eq!(
        out_upstream,
        PromoteStepOutcome::Promoted {
            target_rev: 204,
            max_binary_cl: 204,
            tier: BatchTier::Binary,
            closed_tasks: vec!["t-201".into(), "t-202".into(), "t-203".into()],
        }
    );
    assert_eq!(harness.take_canary_revs(), vec![204]);
    assert_eq!(harness.take_promote_revs(), vec![204]);
    let traces = promote_train_trace_events(&store);
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].payload["outcome"], json!("head_fast_forward"));
    assert_eq!(traces[0].payload["rollback"], json!(false));
    assert_eq!(traces[0].payload["canary_failed"], json!(false));
    assert_eq!(traces[0].payload["from_rev"], json!(104));
    assert_eq!(traces[0].payload["target_rev"], json!(204));
    assert_eq!(traces[0].payload["skipped_revs"], json!([201, 202, 203]));
    assert_eq!(traces[0].payload["task_ids"], json!(["t-201", "t-202", "t-203"]));

    // (c) Forward-fix `t-304@304` lands while initial batch tip `303` (`[301, 302, 303]`, all
    // broken) is failing canary: `PromoteTrain` probes `304` BEFORE entering bisect (0 builds on
    // `301, 302`), promotes all 4 tasks, clears `failed_revs`, and emits `head_fast_forward`.
    *harness.upstream_head.lock().unwrap() = None;
    harness.broken_revs.lock().unwrap().extend([301, 302, 303]);
    for (id, cl) in [("t-301", 301u64), ("t-302", 302), ("t-303", 303)] {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("{id}/**")] }),
        );
    }
    let store_on_fail = store.clone();
    *harness.on_canary.lock().unwrap() = Some(Box::new(move |rev| {
        if rev == 303 {
            put_flywheel_task(
                &store_on_fail,
                "t-304",
                "imp::flywheel",
                "approved",
                &[],
                json!({ "submitted_cl": 304, "file_scopes": ["fix/**"] }),
            );
        }
    }));
    let out_race = train.run_promote_once().await.unwrap();
    assert_eq!(
        out_race,
        PromoteStepOutcome::Promoted {
            target_rev: 304,
            max_binary_cl: 304,
            tier: BatchTier::Binary,
            closed_tasks: vec!["t-301".into(), "t-302".into(), "t-303".into(), "t-304".into()],
        }
    );
    assert_eq!(harness.take_canary_revs(), vec![303, 304]);
    assert_eq!(harness.take_promote_revs(), vec![304]);
    let (st, _) = train.load_state().unwrap();
    assert_eq!(st.last_promoted_rev, 304);
    assert!(st.failed_revs.is_empty());
    assert!(st.blocked_culprit_cl.is_none());
    let traces = promote_train_trace_events(&store);
    assert_eq!(traces.len(), 2);
    assert_eq!(traces[1].payload["outcome"], json!("head_fast_forward"));
    assert_eq!(traces[1].payload["skipped_revs"], json!([301, 302, 303]));
    assert_eq!(traces[1].payload["skipped_failed_revs"], json!([303]));
}

#[tokio::test]
async fn promote_train_mid_bisect_head_arrival_fast_forwards_or_resumes_binary_bisect() {
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());

    // 1. `[101..105]` all broken; forward-fix `t-106@106` lands during midpoint probe `103`.
    // Next bisect iteration probes `106` immediately, skips `101, 102, 104`, and promotes all 6.
    for cl in 101..=105u64 {
        put_flywheel_task(
            &store,
            &format!("t-{cl}"),
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("m{cl}/**")] }),
        );
    }
    let harness = RevisionStateHarness::new(101..=105);
    let store_mid = store.clone();
    *harness.on_canary.lock().unwrap() = Some(Box::new(move |rev| {
        if rev == 103 {
            put_flywheel_task(
                &store_mid,
                "t-106",
                "imp::flywheel",
                "approved",
                &[],
                json!({ "submitted_cl": 106, "file_scopes": ["fix/**"] }),
            );
        }
    }));
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );
    let out = train.run_promote_once().await.unwrap();
    assert_eq!(
        out,
        PromoteStepOutcome::Promoted {
            target_rev: 106,
            max_binary_cl: 106,
            tier: BatchTier::Binary,
            closed_tasks: (101..=106).map(|cl| format!("t-{cl}")).collect(),
        }
    );
    assert_eq!(harness.take_canary_revs(), vec![105, 103, 106]);
    assert_eq!(harness.take_promote_revs(), vec![106]);
    for cl in 101..=106 {
        let n = store.node_get(&format!("t-{cl}")).unwrap().unwrap();
        assert!(n.has_tag("status:done"), "t-{cl} should be promoted");
        assert_ne!(n.body.get("bisect_culprit"), Some(&json!(true)));
    }
    let traces = promote_train_trace_events(&store);
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].payload["outcome"], json!("head_fast_forward"));
    assert_eq!(traces[0].payload["skipped_revs"], json!([101, 102, 103, 104, 105]));
    assert_eq!(traces[0].payload["skipped_failed_revs"], json!([103, 105]));

    // 2. `[201(ok), 202(ok), 203(bad), 204(bad), 205(bad)]`; `t-206@206` lands during midpoint
    // `203` and ALSO fails. `PromoteTrain` probes `206`, keeps narrowed bounds `[201..203]`,
    // promotes clean prefix `202`, isolates culprit `203`, and defers `204..=206` up to tip `206`.
    for cl in 201..=205u64 {
        put_flywheel_task(
            &store,
            &format!("t-{cl}"),
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("m{cl}/**")] }),
        );
    }
    harness.broken_revs.lock().unwrap().extend(203..=206);
    let store_mid2 = store.clone();
    *harness.on_canary.lock().unwrap() = Some(Box::new(move |rev| {
        if rev == 203 {
            put_flywheel_task(
                &store_mid2,
                "t-206",
                "imp::flywheel",
                "approved",
                &[],
                json!({ "submitted_cl": 206, "file_scopes": ["m206/**"] }),
            );
        }
    }));
    let bis = train.run_promote_once().await.unwrap();
    assert!(
        matches!(
            &bis,
            PromoteStepOutcome::Bisected {
                promoted_rev: Some(202),
                closed_tasks,
                culprit_cl: 203,
                culprit_tasks,
                ..
            } if closed_tasks == &vec!["t-201".to_string(), "t-202".to_string()]
                && culprit_tasks == &vec!["t-203".to_string()]
        ),
        "unexpected bisect outcome: {bis:?}"
    );
    // 205 (tip fail) -> 203 (mid fail) -> 206 (new HEAD fail) -> 202 (mid ok) -> 202 (promote).
    assert_eq!(harness.take_canary_revs(), vec![205, 203, 206, 202, 202]);
    assert_eq!(harness.take_promote_revs(), vec![202]);
    assert!(store.node_get("t-203").unwrap().unwrap().has_tag("status:blocked"));
    for cl in 204..=206 {
        assert!(store.node_get(&format!("t-{cl}")).unwrap().unwrap().has_tag("status:approved"));
    }
    let (st2, _) = train.load_state().unwrap();
    assert_eq!(st2.last_promoted_rev, 202);
    assert_eq!(st2.blocked_culprit_cl, Some(203));
    assert_eq!(st2.blocked_batch_tip, Some(206));
}

#[tokio::test]
async fn promote_train_prevents_sequential_prefix_culprit_storm_and_fast_forwards_on_fix() {
    // Reproduces the exact production failure cascade: a breaking revision keeps all pre-fix
    // revisions failing while unrelated tasks `103, 104, 105, 106` land ahead of forward-fix `107`.
    // `PromoteTrain` must never re-bisect or falsely block already-deferred tasks in
    // `(blocked_culprit_cl, blocked_batch_tip]`, must not let a docs-only diff bypass an unfixed
    // binary culprit, and must promote `107` in 1 build once the fix lands.
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());
    for cl in [100u64, 101, 102] {
        put_flywheel_task(
            &store,
            &format!("t-{cl}"),
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("s{cl}/**")] }),
        );
    }
    let harness = RevisionStateHarness::new(101..=106);
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );

    // Initial bisect promotes `100`, isolates `101`, and defers `102` (remaining `approved`).
    let step1 = train.run_promote_once().await.unwrap();
    assert!(matches!(
        step1,
        PromoteStepOutcome::Bisected {
            promoted_rev: Some(100),
            culprit_cl: 101,
            ..
        }
    ));
    let _ = harness.take_canary_revs();
    let _ = harness.take_promote_revs();

    // Unfixed `t-103@103` lands: probes ONLY `103` (0 rebuilds of `102`), blocks neither `102` nor `103`.
    put_flywheel_task(
        &store,
        "t-103",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 103, "file_scopes": ["s103/**"] }),
    );
    let step2 = train.run_promote_once().await.unwrap();
    assert_eq!(
        step2,
        PromoteStepOutcome::DeferredBehindCulprit {
            culprit_cl: 101,
            blocked_batch_tip: 103,
        }
    );
    assert_eq!(harness.take_canary_revs(), vec![103]);
    assert!(store.node_get("t-102").unwrap().unwrap().has_tag("status:approved"));
    assert!(store.node_get("t-103").unwrap().unwrap().has_tag("status:approved"));

    // Docs-only `t-104@104` lands while binary culprit `101` is still unfixed: `blocked_culprit_tier`
    // enforces the binary canary (preventing a zero-build docs fast-path from advancing past `101`).
    put_flywheel_task(
        &store,
        "t-104",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 104, "file_scopes": ["docs/**"] }),
    );
    harness.diffs.lock().unwrap().insert(
        (100, 104),
        DiffRangeResult {
            files: vec![RepoChangedFile::new("docs/notes.md", false)],
            per_rev: std::collections::BTreeMap::from([(
                104,
                vec![RepoChangedFile::new("docs/notes.md", false)],
            )]),
        },
    );
    let step3 = train.run_promote_once().await.unwrap();
    assert_eq!(
        step3,
        PromoteStepOutcome::DeferredBehindCulprit {
            culprit_cl: 101,
            blocked_batch_tip: 104,
        }
    );
    assert!(harness.docs_revs.lock().unwrap().is_empty());
    assert_eq!(harness.take_canary_revs(), vec![104]);
    assert_eq!(train.load_state().unwrap().0.last_promoted_rev, 100);

    // Pre-fix `105, 106` plus forward-fix `107` land: probes ONLY `107` (1 build, 0 on `105, 106`),
    // promotes and closes all deferred tasks `102..=107`, and records skipped broken revisions.
    for cl in 105..=107u64 {
        put_flywheel_task(
            &store,
            &format!("t-{cl}"),
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("s{cl}/**")] }),
        );
    }
    let step4 = train.run_promote_once().await.unwrap();
    assert_eq!(
        step4,
        PromoteStepOutcome::Promoted {
            target_rev: 107,
            max_binary_cl: 107,
            tier: BatchTier::Binary,
            closed_tasks: (102..=107).map(|cl| format!("t-{cl}")).collect(),
        }
    );
    assert_eq!(harness.take_canary_revs(), vec![107]);
    assert_eq!(harness.take_promote_revs(), vec![107]);
    let (st, _) = train.load_state().unwrap();
    assert_eq!(st.last_promoted_rev, 107);
    assert!(st.blocked_culprit_cl.is_none());
    assert!(st.blocked_batch_tip.is_none());
    assert!(st.blocked_culprit_tier.is_none());
    assert!(st.failed_revs.is_empty());

    let ff = promote_train_trace_events(&store)
        .into_iter()
        .find(|e| e.payload["outcome"] == json!("head_fast_forward"))
        .expect("head_fast_forward trace emitted");
    assert_eq!(ff.payload["from_rev"], json!(100));
    assert_eq!(ff.payload["target_rev"], json!(107));
    assert_eq!(ff.payload["skipped_revs"], json!([101, 102, 103, 104, 105, 106]));
    assert_eq!(ff.payload["skipped_failed_revs"], json!([101, 102, 103, 104]));

    // Late below-culprit tasks (`last_promoted_rev = 107`, culprit `115`, deferred `117`):
    // out-of-order `t-108@108` (`< 115`) still promotes cleanly even when `latest_rev` reports
    // `116` inside the already-deferred `(115, 117]` window, and a 2-CL below-culprit bisect
    // (`[109(ok), 110(bad, ui)]`) keeps `blocked_batch_tip == 117` and `Binary` tier floor intact.
    harness.broken_revs.lock().unwrap().extend([115, 116, 117]);
    for cl in [115u64, 117] {
        put_flywheel_task(
            &store,
            &format!("t-{cl}"),
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("s{cl}/**")] }),
        );
    }
    assert!(matches!(
        train.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Bisected { culprit_cl: 115, .. }
    ));
    let _ = harness.take_canary_revs();
    *harness.upstream_head.lock().unwrap() = Some(116);
    put_flywheel_task(
        &store,
        "t-108",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 108, "file_scopes": ["s108/**"] }),
    );
    let below = train.run_promote_once().await.unwrap();
    assert_eq!(
        below,
        PromoteStepOutcome::Promoted {
            target_rev: 108,
            max_binary_cl: 108,
            tier: BatchTier::Binary,
            closed_tasks: vec!["t-108".into()],
        }
    );
    assert_eq!(harness.take_canary_revs(), vec![108]);
    assert_eq!(train.load_state().unwrap().0.blocked_culprit_cl, Some(115));
    assert_eq!(train.load_state().unwrap().0.blocked_batch_tip, Some(117));

    harness.broken_revs.lock().unwrap().insert(110);
    for (cl, scopes) in [(109u64, json!(["s109/**"])), (110u64, json!(["ui/110.ts"]))] {
        put_flywheel_task(
            &store,
            &format!("t-{cl}"),
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": scopes }),
        );
    }
    let below_bisect = train.run_promote_once().await.unwrap();
    assert!(
        matches!(
            &below_bisect,
            PromoteStepOutcome::Bisected {
                promoted_rev: Some(109),
                culprit_cl: 110,
                closed_tasks,
                culprit_tasks,
                ..
            } if closed_tasks == &vec!["t-109".to_string()]
                && culprit_tasks == &vec!["t-110".to_string()]
        ),
        "unexpected below_bisect: {below_bisect:?}"
    );
    let st_after_below = train.load_state().unwrap().0;
    assert_eq!(st_after_below.blocked_culprit_cl, Some(110));
    assert_eq!(st_after_below.blocked_batch_tip, Some(117));
    assert_eq!(st_after_below.blocked_culprit_tier, Some(BatchTier::Binary));
}

#[tokio::test]
async fn promote_train_broken_head_bisects_in_log_n_without_retesting_failed_revs() {
    let mut cfg = train_test_cfg();
    cfg.promotion.max_canary_failures = 3;
    let store = store_with_flywheel(cfg.clone());

    // 1. 8-revision batch `[101..=108]` with genuinely broken `HEAD` (culprit `106`): isolates `106`
    // in `log2(8) == 3` bisect probes (`[104, 106, 105]`), never re-testing `106` or `108`.
    for cl in 101..=108u64 {
        put_flywheel_task(
            &store,
            &format!("t-{cl}"),
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("b{cl}/**")] }),
        );
    }
    let harness = RevisionStateHarness::new(106..=108);
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness.clone(),
    );
    let out1 = train.run_promote_once().await.unwrap();
    assert!(
        matches!(
            &out1,
            PromoteStepOutcome::Bisected {
                promoted_rev: Some(105),
                closed_tasks,
                culprit_cl: 106,
                culprit_tasks,
                ..
            } if closed_tasks.len() == 5 && culprit_tasks == &vec!["t-106".to_string()]
        ),
        "unexpected bisect outcome: {out1:?}"
    );
    // 108 (tip fail) + 3 bisect probes (104 ok, 106 fail, 105 ok) + 105 (prefix promote).
    assert_eq!(harness.take_canary_revs(), vec![108, 104, 106, 105, 105]);
    assert_eq!(harness.take_promote_revs(), vec![105]);

    // 2. Skip-cache proof: single broken `t-204@204` fails once and records `204` in `failed_revs`;
    // when `[201..=208]` (with `203..=208` broken) then bisects, midpoint `204` is skipped from
    // `failed_revs` without calling `verify_canary_rev(204)` a second time.
    let store2 = store_with_flywheel(cfg.clone());
    put_flywheel_task(
        &store2,
        "t-204",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 204, "file_scopes": ["b204/**"] }),
    );
    let harness2 = RevisionStateHarness::new(203..=208);
    let train2 = PromoteTrain::with_runners(
        store2.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness2.clone(),
        harness2.clone(),
    );
    assert!(matches!(
        train2.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Failed { .. }
    ));
    assert_eq!(harness2.take_canary_revs(), vec![204]);
    assert!(train2.load_state().unwrap().0.failed_revs.contains_key(&204));

    for cl in [201u64, 202, 203, 205, 206, 207, 208] {
        put_flywheel_task(
            &store2,
            &format!("t-{cl}"),
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("b{cl}/**")] }),
        );
    }
    let out2 = train2.run_promote_once().await.unwrap();
    assert!(
        matches!(
            &out2,
            PromoteStepOutcome::Bisected {
                promoted_rev: Some(202),
                culprit_cl: 203,
                ..
            }
        ),
        "unexpected cached bisect outcome: {out2:?}"
    );
    let probes = harness2.take_canary_revs();
    assert!(!probes.contains(&204), "already-failed rev 204 was re-tested: {probes:?}");
    assert_eq!(probes, vec![208, 202, 203, 202]);

    // 3. Compound tail bisect: `203` is blocked with `blocked_batch_tip = 208`; next batch brings
    // `[209(still bad1), 210(fix1), 211(ok), 212(new bad2)]`. Tip `212` fails, binary bisect stays
    // strictly above `208` (`[209..=212]`), fast-forwards good prefix `211` (closing `204..=211`
    // with 0 builds on `204..=209`), clears old culprit `203`, and isolates new culprit `212`.
    harness2.broken_revs.lock().unwrap().extend([209, 212]);
    for cl in 209..=212u64 {
        put_flywheel_task(
            &store2,
            &format!("t-{cl}"),
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": [format!("b{cl}/**")] }),
        );
    }
    let out3 = train2.run_promote_once().await.unwrap();
    assert!(
        matches!(
            &out3,
            PromoteStepOutcome::Bisected {
                promoted_rev: Some(211),
                closed_tasks,
                culprit_cl: 212,
                culprit_tasks,
                ..
            } if closed_tasks == &(204..=211).map(|c| format!("t-{c}")).collect::<Vec<_>>()
                && culprit_tasks == &vec!["t-212".to_string()]
        ),
        "unexpected compound bisect outcome: {out3:?}"
    );
    assert_eq!(harness2.take_canary_revs(), vec![212, 210, 211, 211]);
    let (st3, _) = train2.load_state().unwrap();
    assert_eq!(st3.last_promoted_rev, 211);
    assert!(st3.blocked_culprit_cl.is_none());
    assert_eq!(st3.failed_revs.keys().copied().collect::<Vec<_>>(), vec![212]);

    // 4. Bounded `failed_revs` cap (`<= MAX_TRACKED_FAILED_REVS`) + legacy state serde compat.
    let legacy: impromptu_flywheel::PromoteTrainState = serde_json::from_value(json!({
        "last_promoted_rev": 500,
        "last_promoted_binary_rev": 498,
        "consecutive_canary_failures": 0,
        "last_batch_tier": "ui_only",
        "updated_at_ms": 1,
    }))
    .unwrap();
    assert!(legacy.failed_revs.is_empty() && legacy.blocked_culprit_tier.is_none());
    for cl in 300..(300 + impromptu_flywheel::promote_train::MAX_TRACKED_FAILED_REVS as u64 + 10) {
        put_flywheel_task(
            &store2,
            &format!("t-cap-{cl}"),
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": ["cap/**"] }),
        );
        harness2.broken_revs.lock().unwrap().insert(cl);
        let _ = train2.run_promote_once().await.unwrap();
    }
    let (st_cap, _) = train2.load_state().unwrap();
    assert_eq!(
        st_cap.failed_revs.len(),
        impromptu_flywheel::promote_train::MAX_TRACKED_FAILED_REVS
    );
}

#[tokio::test]
async fn promote_train_cmd_runner_latest_rev_fast_forwards_via_diff_range_cmd() {
    let tmp = tempfile::tempdir().unwrap();
    let log_path = tmp.path().join("stage_calls.log");
    let diff_script = tmp.path().join("diff_range.sh");
    let stage_script = tmp.path().join("stage_dev.sh");
    let promote_script = tmp.path().join("promote_main.sh");

    std::fs::write(
        &diff_script,
        "#!/bin/sh\nif [ \"${FLYWHEEL_TO_REV:-0}\" = \"0\" ] && [ \"${FLYWHEEL_FROM_REV:-0}\" -gt 0 ] && [ \"${FLYWHEEL_FROM_REV}\" -lt 404 ]; then\n  printf '{\"files\":[],\"per_rev\":{\"404\":[]}}\\n'\nelse\n  printf '{\"files\":[{\"path\":\"plugins/flywheel/src/lib.rs\",\"is_deletion\":false}],\"per_rev\":{}}\\n'\nfi\n",
    )
    .unwrap();
    std::fs::write(
        &stage_script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$FLYWHEEL_TARGET_REV\" >> '{}'\nif [ \"$FLYWHEEL_TARGET_REV\" -lt 404 ]; then\n  echo 'broken pre-fix rev' >&2\n  exit 1\nfi\nprintf '{{\"staged\":%s}}\\n' \"$FLYWHEEL_TARGET_REV\"\n",
            log_path.display()
        ),
    )
    .unwrap();
    std::fs::write(
        &promote_script,
        "#!/bin/sh\nprintf '{\"promoted\":%s}\\n' \"$FLYWHEEL_TARGET_REV\"\n",
    )
    .unwrap();

    let mut cfg = train_test_cfg();
    cfg.promotion.diff_range_cmd = Some(vec!["/bin/sh".into(), diff_script.to_string_lossy().into()]);
    cfg.promotion.stage_dev_cmd = Some(vec!["/bin/sh".into(), stage_script.to_string_lossy().into()]);
    cfg.promotion.promote_main_cmd =
        Some(vec!["/bin/sh".into(), promote_script.to_string_lossy().into()]);

    let store = store_with_flywheel(cfg.clone());
    for cl in [401u64, 402, 403] {
        put_flywheel_task(
            &store,
            &format!("t-{cl}"),
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_cl": cl, "file_scopes": ["plugins/flywheel/**"] }),
        );
    }
    let train = PromoteTrain::new(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
    );
    let out = train.run_promote_once().await.unwrap();
    assert_eq!(
        out,
        PromoteStepOutcome::Promoted {
            target_rev: 404,
            max_binary_cl: 404,
            tier: BatchTier::Binary,
            closed_tasks: vec!["t-401".into(), "t-402".into(), "t-403".into()],
        }
    );
    assert_eq!(std::fs::read_to_string(&log_path).unwrap().trim(), "404");
    let traces = promote_train_trace_events(&store);
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].payload["outcome"], json!("head_fast_forward"));
    assert_eq!(traces[0].payload["skipped_revs"], json!([401, 402, 403]));
}
