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
    sync_store_channel, task_root_message_id, ChannelPopulator, ChannelSyncReq, CleanupReq,
    FlywheelConfig, LandingGate, WorkspaceCleaner, WorkspaceMode, DEFAULT_REQUIRED_APPROVALS,
    DEFAULT_STALE_TTL_SECS, FLYWHEEL_CHANNEL, FLYWHEEL_CHANNEL_NODE_ID, FLYWHEEL_CHANNEL_TAG,
    FLYWHEEL_PLUGIN_TOML, METHOD_FLYWHEEL_CHANNEL_SYNC, METHOD_FLYWHEEL_CLEANUP,
    TAG_FLYWHEEL_TASK_ROOT, TAG_PLUGIN_CHANNEL,
};
use impromptu_store::{
    human_caller, Caller, CommitError, CommitOp, Handle, MemoryBackend, NodePutReq,
    ProtectedWrites, Store, StoreBackend, StoreHooks,
};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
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
            "<= 100",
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
                "](../../ui/",
                "](../../skills/",
                "](../../../docs/",
                "](../../../ui/",
                "](../../../skills/",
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
    assert_eq!(schema["x-section"], json!("flywheel"));
    assert_eq!(schema["x-category"], json!("plugins"));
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
    assert_eq!(new_edges.len(), 1, "expected reply_to edge to detached root: {new_edges:?}");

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
