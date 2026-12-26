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
    store_with_flywheel_backend(config, Arc::new(MemoryBackend::new()))
}

fn store_with_flywheel_backend(
    config: FlywheelConfig,
    backend: Arc<dyn StoreBackend>,
) -> Store {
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

    // 3. `resolution = "already_shipped"`, `"superseded"`, and `"duplicate"` cleanly bypass both
    //    gates even with an abandoned draft `pending_cl`, while a bare `superseded` tag without an
    //    explicit resolution still fails closed.
    for (id, res) in [
        ("task-shipped", "already_shipped"),
        ("task-superseded", "superseded"),
        ("task-duplicate", "duplicate"),
    ] {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({
                        "title": format!("Closed {res}"),
                        "pending_cl": "888",
                        "resolution": res,
                    }),
                    expected_version: None,
                },
            )
            .unwrap_or_else(|e| panic!("{res} must pass landing_gate: {e}"));
    }
    let err_bare_sup = store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-bare-sup".into()),
                tags: vec!["task".into(), "status:done".into(), "superseded".into()],
                body: json!({ "title": "Missing resolution", "pending_cl": "889", "superseded_by": "task-3" }),
                expected_version: None,
            },
        )
        .expect_err("bare superseded tag without explicit resolution must fail closed");
    assert!(err_bare_sup.to_string().contains("no verified submitted_cl"), "{err_bare_sup}");

    // Stripping an exempt resolution from an already-done task with unsubmitted pending_cl fails closed.
    let err_strip_res = store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-superseded".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "title": "Stripped resolution", "pending_cl": "888" }),
                expected_version: None,
            },
        )
        .expect_err("stripping exempt resolution while done must fail closed");
    assert!(err_strip_res.to_string().contains("no verified submitted_cl"), "{err_strip_res}");

    // Stripping `submitted_cl` from a landed task via `resolution = "superseded"` fails closed
    // (both with and without `pending_cl`).
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-landed-only".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({
                    "title": "Landed",
                    "submitted_cl": 10050u64,
                    "dev_verified": { "build_cl": 10050u64, "ok": true },
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let err_strip_sub = store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-landed-only".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "title": "Landed", "resolution": "superseded" }),
                expected_version: None,
            },
        )
        .expect_err("stripping submitted_cl with superseded resolution must fail closed");
    assert!(err_strip_sub.to_string().contains("no verified submitted_cl"), "{err_strip_sub}");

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
async fn cleanup_prunes_all_ephemeral_prefixes_and_guards_attempts_markers_fds_and_nested_mtime() {
    let tmp = tempfile::tempdir().unwrap();
    let agents_root = tmp.path().join("agents");
    fs::create_dir_all(&agents_root).unwrap();

    // Eligible dead orphan dirs across all ephemeral prefixes (including nested blobs/dev_stage_bin).
    let eligible: Vec<_> = ["w-task-9-a1", "worker-task-9-a2", "reviewer-task-9", "pm-task-9", "lead-f-00c0c1"]
        .into_iter()
        .map(|name| {
            let d = agents_root.join(name);
            fs::create_dir_all(d.join("impromptu/blobs")).unwrap();
            fs::write(d.join("impromptu/blobs/aa.json"), "{}").unwrap();
            d
        })
        .collect();

    // Active-task attempt-suffixed dirs (task-88 active) — must all survive.
    let active_dirs: Vec<_> = ["worker-task-88-a6", "reviewer-task-88-a2", "pm-task-88", "w-task-88-a1"]
        .into_iter()
        .map(|name| {
            let d = agents_root.join(name);
            fs::create_dir_all(&d).unwrap();
            d
        })
        .collect();

    // Standing dirs (including worker and cos) — must survive.
    let standing_dirs: Vec<_> = ["lead", "reviewer", "worker", "worker1", "cos"]
        .into_iter()
        .map(|name| {
            let d = agents_root.join(name);
            fs::create_dir_all(&d).unwrap();
            d
        })
        .collect();

    // Protected markers (store.db, .git, pause_checkpoint.json) — must survive.
    let has_store = agents_root.join("worker-task-store");
    fs::create_dir_all(has_store.join("impromptu")).unwrap();
    fs::write(has_store.join("impromptu/store.db"), "db").unwrap();
    let has_git = agents_root.join("worker-task-git");
    fs::create_dir_all(has_git.join("impromptu/.git")).unwrap();
    let has_ckpt = agents_root.join("reviewer-task-ckpt");
    fs::create_dir_all(has_ckpt.join("impromptu")).unwrap();
    fs::write(has_ckpt.join("impromptu/pause_checkpoint.json"), "{}").unwrap();

    // Nested live PID file under impromptu/ — must survive.
    let nested_pid = agents_root.join("worker-task-pid");
    fs::create_dir_all(nested_pid.join("impromptu")).unwrap();
    fs::write(nested_pid.join("impromptu/agent.pid"), format!("{}\n", std::process::id())).unwrap();

    // Live open file descriptor (Linux /proc scan) — must survive while held.
    let open_fd_dir = agents_root.join("lead-f-openfd");
    fs::create_dir_all(&open_fd_dir).unwrap();
    let open_fd_log = open_fd_dir.join("agent.stderr.log");
    fs::write(&open_fd_log, "running\n").unwrap();
    let _held_file = fs::File::open(&open_fd_log).unwrap();

    // Nested fresh activity despite older top-level dir mtime.
    let fresh_nested = agents_root.join("pm-task-fresh");
    fs::create_dir_all(fresh_nested.join("impromptu")).unwrap();
    let fresh_log = fresh_nested.join("impromptu/telemetry.jsonl");
    fs::write(&fresh_log, "old\n").unwrap();

    // Backdate every fixture entry instead of sleeping against a 1s grace
    // window, which expires mid-test when three /proc scans run under load.
    fn backdate_tree(path: &std::path::Path, when: std::time::SystemTime) {
        if path.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                backdate_tree(&entry.unwrap().path(), when);
            }
        }
        fs::File::open(path).unwrap().set_modified(when).unwrap();
    }
    let stale_mtime = std::time::SystemTime::now() - std::time::Duration::from_secs(3_600);
    backdate_tree(&agents_root, stale_mtime);
    fs::write(&fresh_log, "fresh\n").unwrap();
    assert!(
        fs::metadata(&fresh_nested).unwrap().modified().unwrap()
            <= stale_mtime + std::time::Duration::from_secs(1),
        "top-level dir mtime must stay stale while nested file is fresh"
    );

    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("lead");
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-88".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({ "title": "active task" }),
                expected_version: None,
            },
        )
        .unwrap();

    let mut cfg = FlywheelConfig::default();
    cfg.cleanup.agent_state_root = Some(agents_root.to_string_lossy().into_owned());
    cfg.cleanup.tmp_grace_secs = 300;
    cfg.cleanup.prune_tmp_dirs = false;
    cfg.cleanup.remove_clean_workspaces = false;

    let dry = run_store_cleanup(
        &store,
        &caller,
        &cfg,
        &CleanupReq { task_id: None, dry_run: true },
    )
    .await
    .unwrap();
    for d in &eligible {
        assert!(d.exists(), "dry_run must not delete {}: {dry:?}", d.display());
    }

    let report = run_store_cleanup(&store, &caller, &cfg, &CleanupReq::default()).await.unwrap();
    for d in &eligible {
        assert!(!d.exists(), "expected pruned {}: {report:?}", d.display());
    }
    for d in active_dirs
        .iter()
        .chain(standing_dirs.iter())
        .chain([&has_store, &has_git, &has_ckpt, &nested_pid, &fresh_nested])
    {
        assert!(d.exists(), "expected preserved {}: {report:?}", d.display());
    }
    #[cfg(target_os = "linux")]
    assert!(open_fd_dir.exists(), "open-fd agent state dir must survive: {report:?}");

    let second = run_store_cleanup(&store, &caller, &cfg, &CleanupReq::default()).await.unwrap();
    assert!(second.removed_agent_state_dirs.is_empty(), "expected idempotent: {second:?}");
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
    diff_calls: Mutex<Vec<(u64, u64)>>,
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
            self.diff_calls.lock().unwrap().push((from_rev, to_rev));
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
    cfg.promotion.binary_promote_cooldown_secs = 0;
    cfg.promotion.pre_promote_drain_grace_secs = 0;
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
async fn promote_train_closes_exempt_resolutions_with_abandoned_pending_cl_without_submit_or_promote() {
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());

    put_flywheel_task(
        &store,
        "t-sup",
        "imp::flywheel",
        "approved",
        &["parked", "circuit-open"],
        json!({
            "pending_cl": "701",
            "resolution": "superseded",
            "superseded_by": "t-new",
            "parked_reason": "stale",
            "parked_stage": "submit",
            "circuit_open": true,
            "file_scopes": ["ui/**"],
        }),
    );
    put_flywheel_task(
        &store,
        "t-ship",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_cl": "702",
            "resolution": "already_shipped",
            "file_scopes": ["ui/**"],
        }),
    );
    put_flywheel_task(
        &store,
        "t-dup",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_cl": "703",
            "resolution": "duplicate",
            "file_scopes": ["ui/**"],
        }),
    );
    put_flywheel_task(
        &store,
        "t-sup-canon",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_change": "cl/707",
            "resolution": "superseded",
            "file_scopes": ["ui/**"],
        }),
    );
    put_flywheel_task(
        &store,
        "t-sup-bad-sub",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "submitted_change": "not-a-cl",
            "resolution": "superseded",
            "file_scopes": ["ui/**"],
        }),
    );
    put_flywheel_task(
        &store,
        "t-hold",
        "imp::flywheel",
        "approved",
        &["hold_pending"],
        json!({ "pending_cl": "704", "file_scopes": ["ui/**"] }),
    );
    put_flywheel_task(
        &store,
        "t-hold-bad-pending",
        "imp::flywheel",
        "approved",
        &["hold_pending"],
        json!({ "pending_change": false, "file_scopes": ["ui/**"] }),
    );
    put_flywheel_task(
        &store,
        "t-unres",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "705", "file_scopes": ["ui/**"] }),
    );

    let harness = MockTrainHarness::new();
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );

    let prom = train.run_promote_once().await.unwrap();
    match prom {
        PromoteStepOutcome::AlreadyPromotedClosed { mut closed_tasks } => {
            closed_tasks.sort();
            assert_eq!(closed_tasks, vec!["t-dup", "t-ship", "t-sup", "t-sup-canon"]);
        }
        other => panic!("expected AlreadyPromotedClosed, got {other:?}"),
    }
    assert!(harness.canary_calls.lock().unwrap().is_empty());
    assert!(harness.promote_calls.lock().unwrap().is_empty());

    let sup = store.node_get("t-sup").unwrap().unwrap();
    assert!(sup.has_tag("status:done") && sup.has_tag("superseded"));
    assert!(!sup.has_tag("parked") && !sup.has_tag("circuit-open"));
    assert!(sup.body.get("promoted_at_ms").is_none());
    assert!(sup.body.get("completed_at_ms").and_then(Value::as_i64).is_some());
    assert!(sup.body.get("parked_reason").is_none() && sup.body.get("circuit_open").is_none());
    assert_eq!(sup.body["superseded_by"], json!("t-new"));

    for id in ["t-ship", "t-dup", "t-sup-canon"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(n.has_tag("status:done"), "{id}");
        assert!(n.body.get("promoted_at_ms").is_none(), "{id}");
    }
    assert!(store.node_get("t-sup-canon").unwrap().unwrap().has_tag("superseded"));
    for id in ["t-hold", "t-hold-bad-pending", "t-sup-bad-sub", "t-unres"] {
        assert!(store.node_get(id).unwrap().unwrap().has_tag("status:approved"), "{id}");
    }

    // Submit lane also skips approved superseded tasks before promote runs.
    put_flywheel_task(
        &store,
        "t-sup-sub",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "706", "resolution": "superseded", "file_scopes": ["ui/**"] }),
    );
    harness.submit_results.lock().unwrap().insert(
        "t-unres".into(),
        SubmitOutcome::Submitted { submitted_cl: 705, receipt: json!({ "submitted_cl": 705 }) },
    );
    let sub = train.run_submit_once().await.unwrap();
    assert_eq!(sub.submitted, vec![("t-unres".into(), 705)]);
    assert_eq!(harness.submit_calls.lock().unwrap().as_slice(), &["t-unres".to_string()]);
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
    reset_errors: Mutex<std::collections::VecDeque<String>>,
    prep_outcomes: Mutex<std::collections::VecDeque<Result<CandidatePrepOutcome, String>>>,
    verify_errors: Mutex<std::collections::VecDeque<String>>,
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
            if let Some(err) = self.reset_errors.lock().unwrap().pop_front() {
                return Err(err);
            }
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
        Box::pin(async move {
            self.prep_outcomes
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(CandidatePrepOutcome::Ready))
        })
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
            if let Some(err) = self.verify_errors.lock().unwrap().pop_front() {
                return Err(err);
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
    assert!(
        vcalls.iter().all(|c| !c.is_empty()),
        "culprit at index > 0 must not run an extra clean base_rev check: {vcalls:?}"
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordedVerifyCall {
    base_rev: Option<u64>,
    task_ids: Vec<String>,
    touched_files: Vec<String>,
}

#[derive(Default)]
struct BaselineVerifyOps {
    head_rev: Mutex<Option<u64>>,
    next_head_revs: Mutex<std::collections::VecDeque<Option<u64>>>,
    fail_reset_at_call: Mutex<Option<(usize, String)>>,
    reset_calls: Mutex<Vec<Option<u64>>>,
    stack_calls: Mutex<Vec<(String, Option<u64>)>>,
    verify_calls: Mutex<Vec<RecordedVerifyCall>>,
    /// `(gate, error, fixed_at_rev)` — fails unless a `repair_task` is stacked or `rev >= fixed_at_rev`.
    baseline_failure: Mutex<Option<(String, String, Option<u64>)>>,
    repair_task: Mutex<Option<String>>,
    /// Per-task `(gate, error)` failure injected whenever that task is stacked.
    task_failures: Mutex<BTreeMap<String, (String, String)>>,
    /// Optional override returned when verifying an empty (`stacked.is_empty()`) clean baseline.
    empty_verify_override: Mutex<Option<Result<VerifyStackOutcome, String>>>,
    /// Optional `(task_id, error)` conflict triggered on the second+ stack attempt of `task_id`.
    conflict_on_restack: Mutex<Option<(String, String)>>,
    /// Optional non-empty stack-size threshold above which verify returns a timeout `TempFail`
    /// (evaluated after `baseline_failure` / `task_failures`, matching `run_shell_verify`).
    timeout_above: Mutex<Option<usize>>,
    /// Optional per-stack-length override evaluated before failure checks (for non-empty stacks).
    len_overrides: Mutex<BTreeMap<usize, VerifyStackOutcome>>,
    /// Optional store observed during `verify_merged_stack` to snapshot `active_prep.candidate_task_ids`.
    observe_store: Mutex<Option<Store>>,
    observed_active_prep: Mutex<Vec<Option<Vec<String>>>>,
}

impl BaselineVerifyOps {
    fn at_rev(rev: u64) -> Arc<Self> {
        let ops = Self::default();
        *ops.head_rev.lock().unwrap() = Some(rev);
        Arc::new(ops)
    }

    fn verified_stacks(&self) -> Vec<Vec<String>> {
        self.verify_calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| call.task_ids.clone())
            .collect()
    }
}

impl IntegrationWorkspaceOps for BaselineVerifyOps {
    fn reset_and_prepare<'a>(
        &'a self,
        base_rev: Option<u64>,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
        Box::pin(async move {
            let call_idx = {
                let mut calls = self.reset_calls.lock().unwrap();
                calls.push(base_rev);
                calls.len()
            };
            if let Some((target_idx, ref err)) = *self.fail_reset_at_call.lock().unwrap() {
                if call_idx == target_idx {
                    return Err(err.clone());
                }
            }
            let resolved = self
                .next_head_revs
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| *self.head_rev.lock().unwrap())
                .or(base_rev);
            Ok(IntegrationPrepReceipt {
                workspace_root: PathBuf::from("/tmp/baseline_verify_ws"),
                base_rev: resolved,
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
            let prior = {
                let mut calls = self.stack_calls.lock().unwrap();
                let count = calls.iter().filter(|(id, _)| id == &task.id).count();
                calls.push((task.id.clone(), prep.base_rev));
                count
            };
            if prior >= 1 {
                if let Some((ref target, ref err)) = *self.conflict_on_restack.lock().unwrap() {
                    if target == &task.id {
                        return Ok(StackCandidateOutcome::Conflict {
                            conflict_files: vec![format!("plugins/{}/src/lib.rs", task.id)],
                            error: err.clone(),
                        });
                    }
                }
            }
            Ok(StackCandidateOutcome::Merged {
                rev_id: format!("rev/{}", task.id),
                changed_files: vec![format!("plugins/{}/src/lib.rs", task.id)],
            })
        })
    }

    fn verify_merged_stack<'a>(
        &'a self,
        prep: &'a IntegrationPrepReceipt,
        stacked: &'a [&'a Node],
        _scope: &'a PreSubmitCheckScope,
        touched_files: &'a [String],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<VerifyStackOutcome, String>> {
        Box::pin(async move {
            let ids: Vec<String> = stacked.iter().map(|n| n.id.clone()).collect();
            self.verify_calls.lock().unwrap().push(RecordedVerifyCall {
                base_rev: prep.base_rev,
                task_ids: ids.clone(),
                touched_files: touched_files.to_vec(),
            });
            if let Some(store) = self.observe_store.lock().unwrap().clone() {
                let state_id = format!("state:human:owner:{STATE_MERGE_TRAIN_KEY}");
                let active = store
                    .node_get(&state_id)
                    .ok()
                    .flatten()
                    .and_then(|n| serde_json::from_value::<MergeTrainState>(n.body).ok())
                    .and_then(|s| s.active_prep)
                    .map(|p| p.candidate_task_ids);
                self.observed_active_prep.lock().unwrap().push(active);
            }
            if ids.is_empty() {
                if let Some(override_res) = self.empty_verify_override.lock().unwrap().take() {
                    return override_res;
                }
            } else if let Some(outcome) = self.len_overrides.lock().unwrap().get(&ids.len()).cloned()
            {
                return Ok(outcome);
            }
            let has_repair = self
                .repair_task
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|rep| ids.iter().any(|id| id == rep));
            if !has_repair {
                if let Some((ref gate, ref err, fixed_at)) = *self.baseline_failure.lock().unwrap() {
                    let healed = fixed_at.is_some_and(|fix| prep.base_rev.is_some_and(|r| r >= fix));
                    if !healed {
                        return Ok(VerifyStackOutcome::Failed {
                            failing_check: gate.clone(),
                            error: err.clone(),
                        });
                    }
                }
            }
            let failures = self.task_failures.lock().unwrap();
            for id in &ids {
                if let Some((gate, err)) = failures.get(id) {
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: gate.clone(),
                        error: err.clone(),
                    });
                }
            }
            drop(failures);
            if let Some(limit) = *self.timeout_above.lock().unwrap() {
                if !ids.is_empty() && ids.len() > limit {
                    return Ok(VerifyStackOutcome::TempFail {
                        error: format!("verify#2: verify#2 timed out after 300s (n={})", ids.len()),
                        timed_out: true,
                    });
                }
            }
            Ok(VerifyStackOutcome::Passed {
                checks: vec!["doctor".into()],
                duration_ms: 1,
            })
        })
    }

    fn check_head_and_rebase<'a>(
        &'a self,
        base_rev: Option<u64>,
        _stacked: &'a [&'a Node],
        _touched_files: &'a [String],
        _prep: &'a IntegrationPrepReceipt,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
        Box::pin(async move {
            Ok(HeadRebaseOutcome::FastForward {
                head_rev: base_rev.unwrap_or(0),
            })
        })
    }
}

fn seed_approved_batch(
    store: &Store,
    harness: &MockTrainHarness,
    specs: &[(&str, i64, u64)],
) {
    for (idx, &(id, priority, pending)) in specs.iter().enumerate() {
        put_flywheel_task(
            store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({
                "pending_change": pending.to_string(),
                "priority": priority,
                "file_scopes": [format!("plugins/{id}/**")],
                "created_at": 1_000 + idx as i64,
            }),
        );
        harness.submit_results.lock().unwrap().insert(
            id.into(),
            SubmitOutcome::Submitted {
                submitted_cl: pending + 100,
                receipt: json!({ "submitted_cl": pending + 100 }),
            },
        );
    }
}

#[tokio::test]
async fn merge_train_baseline_red_aborts_three_task_batch_without_peeling_and_picks_up_p0_fix() {
    use std::sync::atomic::{AtomicI64, Ordering};

    let mut cfg = train_test_cfg();
    cfg.landing.retry_backoff_ms = 30_000;
    let now = Arc::new(AtomicI64::new(1_000_000));
    let clock = Arc::clone(&now);
    let backend: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || clock.load(Ordering::SeqCst))));
    let store = store_with_flywheel_backend(cfg.clone(), backend);
    let harness = MockTrainHarness::new();
    seed_approved_batch(&store, &harness, &[("t1", 1, 401), ("t2", 1, 402), ("t3", 2, 403)]);

    let ops = BaselineVerifyOps::at_rev(900);
    let huge_err = format!("arch ratchet exceeded baseline\n{}\ntail-end", "x".repeat(5_000));
    *ops.baseline_failure.lock().unwrap() = Some(("doctor".into(), huge_err, None));
    *ops.repair_task.lock().unwrap() = Some("t-p0".into());

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    )
    .with_integration_ops(ops.clone());

    let rep = train.run_submit_once().await.unwrap();
    assert!(rep.conflicts.is_empty(), "healthy tasks must not be peeled: {rep:?}");
    assert!(rep.submitted.is_empty(), "red batch must not submit: {rep:?}");
    assert!(rep.tempfails.is_empty(), "healthy tasks must not be marked tempfail: {rep:?}");
    assert!(rep.failed.is_empty(), "healthy tasks must not be marked failed: {rep:?}");
    let diag: impromptu_flywheel::BaselineRedDiagnostic =
        rep.baseline_red.expect("typed baseline_red diagnostic recorded");
    assert_eq!(diag.batch_id, 1);
    assert_eq!(diag.base_rev, Some(900));
    assert_eq!(diag.failing_check, "doctor");
    assert_eq!(diag.deferred_task_ids, vec!["t1", "t2", "t3"]);
    assert_eq!(diag.detected_at_ms, 1_000_000);
    assert!(diag.error.len() <= impromptu_flywheel::promote_train::MAX_CACHED_FAILURE_ERROR_BYTES);
    assert!(diag.error.contains("arch ratchet exceeded baseline") && diag.error.contains("tail-end"));
    assert_eq!(
        ops.verified_stacks(),
        vec![vec!["t1", "t2", "t3"], vec!["t1", "t2"], vec!["t1"], vec![]],
        "bisection must probe clean base_rev once at index 0 and stop"
    );
    let baseline_call = ops.verify_calls.lock().unwrap().last().unwrap().clone();
    assert_eq!(
        baseline_call,
        RecordedVerifyCall {
            base_rev: Some(900),
            task_ids: vec![],
            touched_files: vec!["plugins/t1/src/lib.rs".to_string()],
        }
    );

    for id in ["t1", "t2", "t3"] {
        let node = store.node_get(id).unwrap().unwrap();
        assert!(node.has_tag("status:approved"), "{id} must stay approved: {node:?}");
        assert!(!node.has_tag("status:in_progress"), "{id} must not be demoted: {node:?}");
        assert!(node.body.get("last_submit_error").is_none(), "{id} must stay untouched: {node:?}");
    }

    let (mt_state, _) = train.load_merge_train_state().unwrap();
    assert!(mt_state.active_prep.is_none());
    assert_eq!(mt_state.baseline_red.as_ref(), Some(&diag));
    assert_eq!(mt_state.last_error_phase.as_deref(), Some("verifying"));
    assert_eq!(mt_state.last_error_at_ms, Some(1_000_000));
    assert_eq!(mt_state.consecutive_errors, 1);
    assert_eq!(mt_state.backoff_until_ms, Some(1_030_000));
    let saved_err = mt_state.last_error.as_deref().expect("last_error persisted");
    assert!(diag.summary().starts_with(impromptu_flywheel::REASON_BASELINE_RED));
    assert!(saved_err.starts_with(impromptu_flywheel::REASON_BASELINE_RED));
    assert!(saved_err.len() <= impromptu_flywheel::promote_train::MAX_CACHED_FAILURE_ERROR_BYTES);

    let events = store.events_since(0, None).unwrap();
    assert!(events.iter().all(|e| {
        e.kind != EVENT_BATCH_PEELED
            && e.kind != EVENT_BATCH_VERIFIED
            && e.kind != EVENT_BATCH_SUBMITTED
    }));
    let baseline_events: Vec<_> = events
        .iter()
        .filter(|e| {
            e.kind == impromptu_flywheel::EVENT_TRACE_PROMOTE_TRAIN
                && e.payload["action"] == impromptu_flywheel::ACTION_MERGE_TRAIN_BASELINE_RED
        })
        .collect();
    assert_eq!(baseline_events.len(), 1, "expected single baseline-red event: {events:?}");
    assert!(events.iter().all(|e| {
        !(e.kind == impromptu_flywheel::EVENT_TRACE_PROMOTE_TRAIN
            && e.payload["action"] == impromptu_flywheel::ACTION_MERGE_TRAIN_FAILED)
    }));
    let ev = &baseline_events[0].payload;
    assert_eq!(ev["batch_id"], 1);
    assert_eq!(ev["phase"], "verifying");
    assert_eq!(ev["reason"], impromptu_flywheel::REASON_BASELINE_RED);
    assert_eq!(ev["base_rev"], 900);
    assert_eq!(ev["failing_check"], "doctor");
    assert_eq!(ev["deferred_task_ids"], json!(["t1", "t2", "t3"]));
    assert_eq!(ev["candidate_task_ids"], json!(["t1", "t2", "t3"]));
    assert_eq!(ev["backoff_until_ms"], 1_030_000);
    for forbidden in ["rev", "last_promoted_rev", "rollback", "canary_failed", "outcome", "status"]
    {
        assert!(ev.get(forbidden).is_none(), "unexpected key `{forbidden}` in {ev}");
    }

    // Unchanged queue stays backed off without churning batches or resetting the workspace.
    let resets_after_abort = ops.reset_calls.lock().unwrap().len();
    now.store(1_005_000, Ordering::SeqCst);
    let skipped = train.run_submit_once().await.unwrap();
    assert_eq!(skipped, impromptu_flywheel::SubmitRunReport::default());
    assert_eq!(ops.reset_calls.lock().unwrap().len(), resets_after_abort);
    assert_eq!(train.load_merge_train_state().unwrap().0.next_batch_seq, 1);

    // Newly approved P0 repair bypasses baseline-red backoff immediately and lands the full stack.
    seed_approved_batch(&store, &harness, &[("t-p0", 0, 400)]);
    ops.verify_calls.lock().unwrap().clear();
    let rep2 = train.run_submit_once().await.unwrap();
    assert!(rep2.conflicts.is_empty() && rep2.baseline_red.is_none(), "{rep2:?}");
    assert_eq!(rep2.submitted.len(), 4, "{rep2:?}");
    assert_eq!(
        ops.verified_stacks(),
        vec![vec!["t-p0", "t1", "t2", "t3"]],
        "passing full stack with P0 repair must pay zero extra baseline check"
    );
    let (healed, _) = train.load_merge_train_state().unwrap();
    assert!(healed.active_prep.is_none());
    assert!(healed.baseline_red.is_none());
    assert!(healed.last_error.is_none());
    assert_eq!(healed.consecutive_errors, 0);
    assert!(healed.backoff_until_ms.is_none());
}

#[tokio::test]
async fn merge_train_baseline_red_single_task_avoids_peeling() {
    use std::sync::atomic::{AtomicI64, Ordering};

    let mut cfg = train_test_cfg();
    cfg.landing.retry_backoff_ms = 10_000;
    let now = Arc::new(AtomicI64::new(2_000_000));
    let clock = Arc::clone(&now);
    let backend: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || clock.load(Ordering::SeqCst))));
    let store = store_with_flywheel_backend(cfg.clone(), backend);
    let harness = MockTrainHarness::new();
    seed_approved_batch(&store, &harness, &[("t-solo", 2, 601)]);

    let ops = BaselineVerifyOps::at_rev(910);
    *ops.baseline_failure.lock().unwrap() =
        Some(("doctor".into(), "arch ratchet exceeded baseline".into(), None));

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness,
    )
    .with_integration_ops(ops.clone());

    let rep = train.run_submit_once().await.unwrap();
    assert!(rep.conflicts.is_empty(), "single healthy task must not be peeled: {rep:?}");
    let diag = rep.baseline_red.expect("single-task baseline_red diagnostic");
    assert_eq!(diag.base_rev, Some(910));
    assert_eq!(diag.failing_check, "doctor");
    assert_eq!(diag.deferred_task_ids, vec!["t-solo"]);
    assert!(store.node_get("t-solo").unwrap().unwrap().has_tag("status:approved"));
    assert_eq!(ops.verified_stacks(), vec![vec!["t-solo".to_string()], vec![]]);
    assert!(store.events_since(0, None).unwrap().iter().all(|e| e.kind != EVENT_BATCH_PEELED));

    // Once backoff expires and baseline heals externally, the single task lands cleanly.
    *ops.baseline_failure.lock().unwrap() = None;
    *ops.head_rev.lock().unwrap() = Some(911);
    now.store(2_010_000, Ordering::SeqCst);
    let rep2 = train.run_submit_once().await.unwrap();
    assert_eq!(rep2.submitted, vec![("t-solo".to_string(), 701)]);
    assert!(train.load_merge_train_state().unwrap().0.baseline_red.is_none());
}

#[tokio::test]
async fn merge_train_green_baseline_peels_index_zero_culprit_and_lands_rest() {
    let cfg = train_test_cfg();

    // Multi-task batch: culprit at index 0 is peeled after clean base_rev passes; [1..] land.
    let store = store_with_flywheel(cfg.clone());
    let harness = MockTrainHarness::new();
    seed_approved_batch(&store, &harness, &[("t0", 1, 701), ("t1", 1, 702), ("t2", 1, 703)]);
    let ops = BaselineVerifyOps::at_rev(920);
    ops.task_failures
        .lock()
        .unwrap()
        .insert("t0".into(), ("doctor".into(), "t0 broke ratchet".into()));
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness.clone(),
    )
    .with_integration_ops(ops.clone());

    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(rep.conflicts, vec!["t0".to_string()]);
    assert!(rep.baseline_red.is_none());
    let mut landed: Vec<String> = rep.submitted.into_iter().map(|(id, _)| id).collect();
    landed.sort();
    assert_eq!(landed, vec!["t1", "t2"]);
    assert!(store.node_get("t0").unwrap().unwrap().has_tag("status:in_progress"));
    assert_eq!(
        ops.verified_stacks(),
        vec![vec!["t0", "t1", "t2"], vec!["t0", "t1"], vec!["t0"], vec![], vec!["t1", "t2"]]
    );

    // Single-task batch on green base_rev still peels the genuine culprit.
    let store_solo = store_with_flywheel(cfg.clone());
    let harness_solo = MockTrainHarness::new();
    seed_approved_batch(&store_solo, &harness_solo, &[("t-bad", 1, 710)]);
    let ops_solo = BaselineVerifyOps::at_rev(920);
    ops_solo
        .task_failures
        .lock()
        .unwrap()
        .insert("t-bad".into(), ("rust".into(), "compile error".into()));
    let train_solo = PromoteTrain::with_runners(
        store_solo.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness_solo.clone(),
        harness_solo,
    )
    .with_integration_ops(ops_solo.clone());
    let rep_solo = train_solo.run_submit_once().await.unwrap();
    assert_eq!(rep_solo.conflicts, vec!["t-bad".to_string()]);
    assert!(rep_solo.baseline_red.is_none());
    assert!(store_solo.node_get("t-bad").unwrap().unwrap().has_tag("status:in_progress"));
    assert_eq!(ops_solo.verified_stacks(), vec![vec!["t-bad".to_string()], vec![]]);

    // Stack conflict at index 0 during bisection skips the baseline probe and peels t0 directly.
    let store_cf = store_with_flywheel(cfg.clone());
    let harness_cf = MockTrainHarness::new();
    seed_approved_batch(&store_cf, &harness_cf, &[("t0", 1, 720), ("t1", 1, 721)]);
    let ops_cf = BaselineVerifyOps::at_rev(920);
    ops_cf
        .task_failures
        .lock()
        .unwrap()
        .insert("t0".into(), ("doctor".into(), "initial fail".into()));
    *ops_cf.conflict_on_restack.lock().unwrap() = Some(("t0".into(), "rebase conflict".into()));
    let train_cf = PromoteTrain::with_runners(
        store_cf,
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness_cf.clone(),
        harness_cf,
    )
    .with_integration_ops(ops_cf.clone());
    let rep_cf = train_cf.run_submit_once().await.unwrap();
    assert_eq!(rep_cf.conflicts, vec!["t0".to_string()]);
    assert_eq!(rep_cf.submitted, vec![("t1".to_string(), 821)]);
    assert!(ops_cf.verified_stacks().iter().all(|s| !s.is_empty()));
}

#[tokio::test]
async fn merge_train_red_baseline_with_p0_repair_at_index_zero_lands_and_isolates_bad_sibling() {
    let cfg = train_test_cfg();

    // Fresh batch with P0 repair at index 0 on red base_rev lands with zero baseline overhead.
    let store = store_with_flywheel(cfg.clone());
    let harness = MockTrainHarness::new();
    seed_approved_batch(&store, &harness, &[("t-fix", 0, 800), ("t1", 1, 801), ("t2", 2, 802)]);
    let ops = BaselineVerifyOps::at_rev(930);
    *ops.baseline_failure.lock().unwrap() =
        Some(("doctor".into(), "arch ratchet exceeded baseline".into(), None));
    *ops.repair_task.lock().unwrap() = Some("t-fix".into());
    let train = PromoteTrain::with_runners(
        store,
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness,
    )
    .with_integration_ops(ops.clone());
    let rep = train.run_submit_once().await.unwrap();
    assert!(rep.conflicts.is_empty() && rep.baseline_red.is_none(), "{rep:?}");
    assert_eq!(rep.submitted.len(), 3);
    assert_eq!(ops.reset_calls.lock().unwrap().len(), 1);
    assert_eq!(ops.verified_stacks(), vec![vec!["t-fix", "t1", "t2"]]);

    // P0 repair at index 0 + genuine culprit at index 1 peels only index 1 and lands [t-fix, t2].
    let store2 = store_with_flywheel(cfg.clone());
    let harness2 = MockTrainHarness::new();
    seed_approved_batch(&store2, &harness2, &[("t-fix", 0, 810), ("t-bad", 1, 811), ("t2", 2, 812)]);
    let ops2 = BaselineVerifyOps::at_rev(930);
    *ops2.baseline_failure.lock().unwrap() =
        Some(("doctor".into(), "arch ratchet exceeded baseline".into(), None));
    *ops2.repair_task.lock().unwrap() = Some("t-fix".into());
    ops2.task_failures
        .lock()
        .unwrap()
        .insert("t-bad".into(), ("doctor".into(), "t-bad re-broke ratchet".into()));
    let train2 = PromoteTrain::with_runners(
        store2,
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness2.clone(),
        harness2,
    )
    .with_integration_ops(ops2.clone());
    let rep2 = train2.run_submit_once().await.unwrap();
    assert_eq!(rep2.conflicts, vec!["t-bad".to_string()]);
    assert!(rep2.baseline_red.is_none());
    let mut landed: Vec<String> = rep2.submitted.into_iter().map(|(id, _)| id).collect();
    landed.sort();
    assert_eq!(landed, vec!["t-fix", "t2"]);
    assert!(ops2.verified_stacks().iter().all(|s| !s.is_empty()));
}

#[tokio::test]
async fn merge_train_baseline_probe_errors_fail_closed_and_advanced_base_rechecks() {
    let mut cfg = train_test_cfg();
    cfg.landing.retry_backoff_ms = 20_000;

    // 1. Reset failure on the clean base_rev probe (call #3: assemble, [t1], clean base) fails
    //    closed without peeling and enforces global backoff even if a new task arrives.
    let store1 = store_with_flywheel(cfg.clone());
    let harness1 = MockTrainHarness::new();
    seed_approved_batch(&store1, &harness1, &[("t1", 1, 901), ("t2", 1, 902)]);
    let ops1 = BaselineVerifyOps::at_rev(940);
    *ops1.baseline_failure.lock().unwrap() = Some(("doctor".into(), "red".into(), None));
    *ops1.fail_reset_at_call.lock().unwrap() = Some((3, "checkout lock busy".into()));
    let train1 = PromoteTrain::with_runners(
        store1.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness1.clone(),
        harness1.clone(),
    )
    .with_integration_ops(ops1.clone());
    let err1 = train1.run_submit_once().await.unwrap_err();
    assert!(err1.contains("checkout lock busy") && err1.contains("before peeling `t1`"), "{err1}");
    assert!(store1.node_get("t1").unwrap().unwrap().has_tag("status:approved"));
    assert!(store1.node_get("t2").unwrap().unwrap().has_tag("status:approved"));
    assert!(train1.load_merge_train_state().unwrap().0.baseline_red.is_none());
    seed_approved_batch(&store1, &harness1, &[("t-new", 0, 900)]);
    assert_eq!(train1.run_submit_once().await.unwrap(), impromptu_flywheel::SubmitRunReport::default());
    assert_eq!(ops1.reset_calls.lock().unwrap().len(), 3);

    // 2. Verify Err and mismatched failing gate on clean base_rev both abort without peeling.
    for (override_res, needle) in [
        (Err("probe runner crashed".to_string()), "probe runner crashed"),
        (
            Ok(VerifyStackOutcome::Failed {
                failing_check: "frontend".into(),
                error: "other gate red".into(),
            }),
            "failed `frontend` while probing `doctor`",
        ),
    ] {
        let store = store_with_flywheel(cfg.clone());
        let harness = MockTrainHarness::new();
        seed_approved_batch(&store, &harness, &[("t1", 1, 911), ("t2", 1, 912)]);
        let ops = BaselineVerifyOps::at_rev(940);
        *ops.baseline_failure.lock().unwrap() = Some(("doctor".into(), "red".into(), None));
        *ops.empty_verify_override.lock().unwrap() = Some(override_res);
        let train = PromoteTrain::with_runners(
            store.clone(),
            Caller::new("human:owner"),
            Arc::new(std::sync::RwLock::new(cfg.clone())),
            harness.clone(),
            harness,
        )
        .with_integration_ops(ops);
        let err = train.run_submit_once().await.unwrap_err();
        assert!(err.contains(needle), "expected `{needle}` in `{err}`");
        assert!(store.node_get("t1").unwrap().unwrap().has_tag("status:approved"));
        assert!(store.node_get("t2").unwrap().unwrap().has_tag("status:approved"));
        assert!(train.load_merge_train_state().unwrap().0.baseline_red.is_none());
    }

    // 3. Transient TempFail on clean base_rev defers all tasks as approved without peeling.
    let store3 = store_with_flywheel(cfg.clone());
    let harness3 = MockTrainHarness::new();
    seed_approved_batch(&store3, &harness3, &[("t1", 1, 921), ("t2", 1, 922)]);
    let ops3 = BaselineVerifyOps::at_rev(940);
    *ops3.baseline_failure.lock().unwrap() = Some(("doctor".into(), "red".into(), None));
    *ops3.empty_verify_override.lock().unwrap() = Some(Ok(VerifyStackOutcome::TempFail {
        error: "runner busy".into(),
        timed_out: false,
    }));
    let train3 = PromoteTrain::with_runners(
        store3.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness3.clone(),
        harness3,
    )
    .with_integration_ops(ops3);
    let rep3 = train3.run_submit_once().await.unwrap();
    assert!(rep3.conflicts.is_empty() && rep3.baseline_red.is_none());
    assert_eq!(rep3.tempfails, vec!["t1", "t2"]);
    assert!(store3.node_get("t1").unwrap().unwrap().has_tag("status:approved"));
    assert!(store3.node_get("t2").unwrap().unwrap().has_tag("status:approved"));

    // 4. External repair advances base_rev (940 -> 941) during the baseline probe: re-checking
    //    t1 on 941 avoids falsely peeling t1, rebuilds the batch on 941, and lands both tasks.
    let store4 = store_with_flywheel(cfg.clone());
    let harness4 = MockTrainHarness::new();
    seed_approved_batch(&store4, &harness4, &[("t1", 1, 931), ("t2", 1, 932)]);
    let ops4 = BaselineVerifyOps::at_rev(941);
    *ops4.next_head_revs.lock().unwrap() = [Some(940), Some(940), Some(941)].into();
    *ops4.baseline_failure.lock().unwrap() =
        Some(("doctor".into(), "red at 940".into(), Some(941)));
    let train4 = PromoteTrain::with_runners(
        store4,
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness4.clone(),
        harness4,
    )
    .with_integration_ops(ops4.clone());
    let rep4 = train4.run_submit_once().await.unwrap();
    assert!(rep4.conflicts.is_empty() && rep4.baseline_red.is_none(), "{rep4:?}");
    assert_eq!(rep4.submitted.len(), 2);
    assert_eq!(
        ops4.verified_stacks(),
        vec![vec!["t1", "t2"], vec!["t1"], vec![], vec!["t1"], vec!["t1", "t2"]]
    );

    // 5. Genuine culprit at index 0 is still peeled when base_rev advances (940 -> 941).
    let store5 = store_with_flywheel(cfg.clone());
    let harness5 = MockTrainHarness::new();
    seed_approved_batch(&store5, &harness5, &[("t1", 1, 941), ("t2", 1, 942)]);
    let ops5 = BaselineVerifyOps::at_rev(941);
    *ops5.next_head_revs.lock().unwrap() = [Some(940), Some(940), Some(941)].into();
    ops5.task_failures
        .lock()
        .unwrap()
        .insert("t1".into(), ("doctor".into(), "t1 still broken".into()));
    let train5 = PromoteTrain::with_runners(
        store5,
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness5.clone(),
        harness5,
    )
    .with_integration_ops(ops5);
    let rep5 = train5.run_submit_once().await.unwrap();
    assert_eq!(rep5.conflicts, vec!["t1".to_string()]);
    assert_eq!(rep5.submitted, vec![("t2".to_string(), 1042)]);
}

#[tokio::test]
async fn merge_train_shell_ops_probes_only_failing_gate_preserving_label_and_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let int_ws = tmp.path().join("int_ws");
    let live_ws = tmp.path().join("live_ws");
    fs::create_dir_all(int_ws.join("plugins/a/src")).unwrap();
    fs::create_dir_all(&live_ws).unwrap();

    let v0_log = tmp.path().join("v0.log");
    let v1_log = tmp.path().join("v1.log");
    let v0_script = tmp.path().join("v0.sh");
    let v1_script = tmp.path().join("v1.sh");
    fs::write(
        &v0_script,
        format!("#!/bin/sh\nprintf '%s\\n' \"$FLYWHEEL_BATCH_TASKS\" >> \"{}\"\n", v0_log.display()),
    )
    .unwrap();
    fs::write(
        &v1_script,
        format!(
            "#!/bin/sh\nprintf '%s|%s|%s\\n' \"$FLYWHEEL_BATCH_TASKS\" \"$FLYWHEEL_PRESUBMIT_SCOPE\" \"$FLYWHEEL_TOUCHED_FILES\" >> \"{}\"\necho 'gate1 red' >&2\nexit 1\n",
            v1_log.display()
        ),
    )
    .unwrap();

    let mut cfg = train_test_cfg();
    cfg.workspace.root = Some(live_ws.display().to_string());
    cfg.landing.integration_workspace_root = Some(int_ws.display().to_string());
    cfg.landing.pre_submit_verify_cmds = vec![
        vec!["/bin/sh".into(), v0_script.display().to_string()],
        vec!["/bin/sh".into(), v1_script.display().to_string()],
    ];

    let store = store_with_flywheel(cfg.clone());
    let harness = MockTrainHarness::new();
    seed_approved_batch(&store, &harness, &[("t-shell", 1, 951)]);
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness,
    );

    let rep = train.run_submit_once().await.unwrap();
    assert!(rep.conflicts.is_empty(), "{rep:?}");
    let diag = rep.baseline_red.expect("shell ops must preserve /bin/sh#1 label on baseline probe");
    assert_eq!(diag.failing_check, "/bin/sh#1");
    assert!(diag.error.contains("gate1 red"), "{}", diag.error);
    assert!(store.node_get("t-shell").unwrap().unwrap().has_tag("status:approved"));
    assert_eq!(
        fs::read_to_string(&v0_log).unwrap().lines().collect::<Vec<_>>(),
        vec!["t-shell"],
        "unrelated passing gate #0 must not re-run during baseline probe"
    );
    assert_eq!(
        fs::read_to_string(&v1_log).unwrap().lines().collect::<Vec<_>>(),
        vec!["t-shell|code|plugins/t-shell", "|code|plugins/t-shell"]
    );

    // `doc_hygiene` probe runs only the doc-hygiene check without invoking shell verify commands.
    fs::write(int_ws.join("EMPTY.md"), "").unwrap();
    let prep = IntegrationPrepReceipt { workspace_root: int_ws, base_rev: Some(1) };
    let doc_touched = vec!["EMPTY.md".to_string()];
    let doc_scope = impromptu_flywheel::classify_presubmit_scope(&doc_touched);
    let doc_out = ShellIntegrationWorkspaceOps
        .verify_stack_check(&prep, &[], &doc_scope, &doc_touched, "doc_hygiene", &cfg)
        .await
        .unwrap();
    assert!(
        matches!(doc_out, VerifyStackOutcome::Failed { ref failing_check, .. } if failing_check == "doc_hygiene"),
        "{doc_out:?}"
    );
    assert_eq!(fs::read_to_string(&v0_log).unwrap().lines().count(), 1);
    assert_eq!(fs::read_to_string(&v1_log).unwrap().lines().count(), 2);

    // Unknown/synthetic labels (such as `verify_join`) fail closed instead of returning Passed.
    let err = ShellIntegrationWorkspaceOps
        .verify_stack_check(&prep, &[], &PreSubmitCheckScope::default(), &[], "verify_join", &cfg)
        .await
        .unwrap_err();
    assert!(err.contains("verify_join"), "{err}");
}

#[tokio::test]
async fn merge_train_shell_ops_14_task_timeout_shrinks_to_p0_prefix_without_penalizing_tail() {
    let tmp = tempfile::tempdir().unwrap();
    let int_ws = tmp.path().join("int_ws");
    let live_ws = tmp.path().join("live_ws");
    fs::create_dir_all(&int_ws).unwrap();
    fs::create_dir_all(&live_ws).unwrap();

    let log_path = tmp.path().join("verify.log");
    let script_path = tmp.path().join("verify.sh");
    fs::write(
        &script_path,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$FLYWHEEL_BATCH_TASKS\" >> \"{}\"\nIFS=,\nset -- $FLYWHEEL_BATCH_TASKS\nif [ \"$#\" -gt 7 ]; then\n  exec sleep 10\nfi\nexit 0\n",
            log_path.display()
        ),
    )
    .unwrap();

    let mut cfg = train_test_cfg();
    cfg.workspace.root = Some(live_ws.display().to_string());
    cfg.landing.integration_workspace_root = Some(int_ws.display().to_string());
    cfg.landing.submit_timeout_secs = 1;
    cfg.landing.retry_backoff_ms = 30_000;
    cfg.landing.pre_submit_verify_cmds =
        vec![vec!["/bin/sh".into(), script_path.display().to_string()]];

    let store = store_with_flywheel(cfg.clone());
    let harness = MockTrainHarness::new();
    // Seed 13 P1/P2 tasks with earlier created_ms, then a P0 repair with a later created_ms and
    // higher lexicographical ID so priority + created_ms ordering puts `t-z-p0` at index 0.
    let mut expected_order = vec!["t-z-p0".to_string()];
    for idx in 1..=13u64 {
        let id = format!("t-{:02}", 14 - idx);
        let priority = if idx <= 10 { 1 } else { 2 };
        let mut body = json!({
            "pending_change": (1_000 + idx).to_string(),
            "priority": priority,
            "file_scopes": [format!("plugins/{id}/**")],
            "created_ms": 1_000 + idx as i64,
        });
        if idx == 10 {
            body["submit_consecutive_failures"] = json!(1);
        }
        put_flywheel_task(&store, &id, "imp::flywheel", "approved", &[], body);
        harness.submit_results.lock().unwrap().insert(
            id.clone(),
            SubmitOutcome::Submitted {
                submitted_cl: 2_000 + idx,
                receipt: json!({ "submitted_cl": 2_000 + idx }),
            },
        );
        expected_order.push(id);
    }
    put_flywheel_task(
        &store,
        "t-z-p0",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_change": "1099",
            "priority": 0,
            "file_scopes": ["plugins/t-z-p0/**"],
            "created_ms": 9_000,
        }),
    );
    harness.submit_results.lock().unwrap().insert(
        "t-z-p0".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 2_099,
            receipt: json!({ "submitted_cl": 2_099 }),
        },
    );

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness,
    );

    let rep = train.run_submit_once().await.unwrap();
    let expected_prefix = &expected_order[..7];
    let expected_tail = &expected_order[7..];
    let submitted_ids: BTreeSet<String> = rep.submitted.iter().map(|(id, _)| id.clone()).collect();
    assert_eq!(
        submitted_ids,
        expected_prefix.iter().cloned().collect::<BTreeSet<_>>(),
        "timed-out 14-task stack must shrink to leading P0-led prefix and submit: {rep:?}"
    );
    assert!(rep.conflicts.is_empty(), "no task may be peeled on timeout: {rep:?}");
    assert!(rep.tempfails.is_empty(), "trimmed tail must not enter tempfail backoff: {rep:?}");
    assert_eq!(rep.deferred, expected_tail, "trimmed tail must be reported deferred: {rep:?}");
    assert!(rep.failed.is_empty(), "no task may fail on timeout shrink: {rep:?}");
    assert_eq!(
        fs::read_to_string(&log_path).unwrap().lines().collect::<Vec<_>>(),
        vec![expected_order.join(","), expected_prefix.join(",")]
    );
    for id in expected_tail {
        let node = store.node_get(id).unwrap().unwrap();
        assert!(node.has_tag("status:approved"), "{id} must stay approved: {node:?}");
        assert!(!node.has_tag("status:in_progress"), "{id} must not be peeled: {node:?}");
        assert!(node.body.get("last_submit_error").is_none(), "{id} must stay clean: {node:?}");
        assert!(
            node.body.get("submit_next_retry_at_ms").is_none(),
            "{id} must not get backoff: {node:?}"
        );
        let expected_failures = if id == &expected_order[10] { Some(1) } else { None };
        assert_eq!(
            node.body.get("submit_consecutive_failures").and_then(Value::as_u64),
            expected_failures,
            "{id} must not increment submit_consecutive_failures: {node:?}"
        );
    }

    let events = store.events_since(0, None).unwrap();
    assert!(events.iter().all(|e| e.kind != EVENT_BATCH_PEELED));
    let shrink_events: Vec<_> = events
        .iter()
        .filter(|e| {
            e.kind == impromptu_flywheel::EVENT_TRACE_PROMOTE_TRAIN
                && e.payload["action"] == impromptu_flywheel::ACTION_MERGE_TRAIN_SHRUNK
        })
        .collect();
    assert_eq!(shrink_events.len(), 1, "expected single shrink trace event: {events:?}");
    let sev = &shrink_events[0].payload;
    assert_eq!(sev["reason"], impromptu_flywheel::REASON_VERIFY_TIMEOUT);
    assert_eq!(sev["batch_id"], 1);
    assert_eq!(sev["phase"], "verifying");
    assert_eq!(sev["kept_task_ids"], json!(expected_prefix));
    assert_eq!(sev["deferred_task_ids"], json!(expected_tail));
    assert!(sev["error"].as_str().is_some_and(|s| s.contains("timed out after 1s")), "{sev}");
    for forbidden in ["rev", "last_promoted_rev", "rollback", "canary_failed", "outcome", "status"]
    {
        assert!(sev.get(forbidden).is_none(), "unexpected key `{forbidden}` in {sev}");
    }
    let verified_ev = events.iter().find(|e| e.kind == EVENT_BATCH_VERIFIED).unwrap();
    assert_eq!(verified_ev.payload["tasks"], json!(expected_prefix));

    // Next submit pass immediately drains the unpenalized 7-task tail without waiting for backoff.
    let rep2 = train.run_submit_once().await.unwrap();
    let submitted2: BTreeSet<String> = rep2.submitted.iter().map(|(id, _)| id.clone()).collect();
    assert_eq!(submitted2, expected_tail.iter().cloned().collect::<BTreeSet<_>>());
    assert!(rep2.deferred.is_empty() && rep2.tempfails.is_empty() && rep2.conflicts.is_empty());
}

#[tokio::test]
async fn merge_train_timeout_shrink_multistep_single_task_and_non_timeout_tempfail() {
    use std::sync::atomic::{AtomicI64, Ordering};

    let mut cfg = train_test_cfg();
    cfg.landing.retry_backoff_ms = 30_000;

    // 1. Multi-step 14 -> 7 -> 3 shrink on a red baseline with P0 repair at index 0:
    //    rebuilds the workspace strictly to each kept prefix and refreshes active_prep.
    let store1 = store_with_flywheel(cfg.clone());
    let harness1 = MockTrainHarness::new();
    let mut specs: Vec<(String, i64, u64)> = vec![("t-p0".into(), 0, 500)];
    for i in 1..=13u64 {
        specs.push((format!("t-{i:02}"), if i <= 8 { 1 } else { 2 }, 500 + i));
    }
    let spec_refs: Vec<(&str, i64, u64)> =
        specs.iter().map(|(id, p, cl)| (id.as_str(), *p, *cl)).collect();
    seed_approved_batch(&store1, &harness1, &spec_refs);
    let ids: Vec<String> = specs.iter().map(|(id, _, _)| id.clone()).collect();

    let ops1 = BaselineVerifyOps::at_rev(900);
    *ops1.baseline_failure.lock().unwrap() = Some(("doctor".into(), "ratchet red".into(), None));
    *ops1.repair_task.lock().unwrap() = Some("t-p0".into());
    *ops1.timeout_above.lock().unwrap() = Some(3);
    *ops1.observe_store.lock().unwrap() = Some(store1.clone());

    let train1 = PromoteTrain::with_runners(
        store1.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness1.clone(),
        harness1,
    )
    .with_integration_ops(ops1.clone());
    let rep1 = train1.run_submit_once().await.unwrap();
    assert_eq!(
        ops1.verified_stacks(),
        vec![ids[..14].to_vec(), ids[..7].to_vec(), ids[..3].to_vec()]
    );
    assert_eq!(
        *ops1.observed_active_prep.lock().unwrap(),
        vec![Some(ids[..14].to_vec()), Some(ids[..7].to_vec()), Some(ids[..3].to_vec())]
    );
    assert_eq!(*ops1.reset_calls.lock().unwrap(), vec![None, Some(900), Some(900)]);
    let expected_stacks: Vec<String> =
        ids[..14].iter().chain(&ids[..7]).chain(&ids[..3]).cloned().collect();
    let actual_stacks: Vec<String> =
        ops1.stack_calls.lock().unwrap().iter().map(|(id, _)| id.clone()).collect();
    assert_eq!(actual_stacks, expected_stacks, "workspace must be rebuilt to each kept prefix");
    assert_eq!(
        rep1.submitted.iter().map(|(id, _)| id.clone()).collect::<BTreeSet<_>>(),
        ids[..3].iter().cloned().collect::<BTreeSet<_>>()
    );
    let mut expected_deferred = ids[7..14].to_vec();
    expected_deferred.extend_from_slice(&ids[3..7]);
    assert_eq!(rep1.deferred, expected_deferred);
    assert!(rep1.tempfails.is_empty() && rep1.conflicts.is_empty() && rep1.baseline_red.is_none());
    for id in &ids[3..] {
        let node = store1.node_get(id).unwrap().unwrap();
        assert!(node.has_tag("status:approved"));
        assert!(node.body.get("submit_next_retry_at_ms").is_none());
        assert!(node.body.get("last_submit_error").is_none());
        assert!(node.body.get("submit_consecutive_failures").is_none());
    }
    assert!(train1.load_merge_train_state().unwrap().0.active_prep.is_none());

    // 2. Single-task timeout records normal TempFail backoff and stops (no shrink event).
    let now = Arc::new(AtomicI64::new(2_000_000));
    let clock = Arc::clone(&now);
    let backend: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || clock.load(Ordering::SeqCst))));
    let store2 = store_with_flywheel_backend(cfg.clone(), backend);
    let harness2 = MockTrainHarness::new();
    seed_approved_batch(&store2, &harness2, &[("t-solo", 0, 601)]);
    let ops2 = BaselineVerifyOps::at_rev(910);
    *ops2.timeout_above.lock().unwrap() = Some(0);
    let train2 = PromoteTrain::with_runners(
        store2.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness2.clone(),
        harness2,
    )
    .with_integration_ops(ops2.clone());

    let rep2 = train2.run_submit_once().await.unwrap();
    assert!(rep2.submitted.is_empty() && rep2.conflicts.is_empty() && rep2.deferred.is_empty());
    assert_eq!(rep2.tempfails, vec!["t-solo"]);
    assert_eq!(ops2.verified_stacks(), vec![vec!["t-solo"]]);
    let solo = store2.node_get("t-solo").unwrap().unwrap();
    assert!(solo.has_tag("status:approved"));
    assert_eq!(solo.body["submit_next_retry_at_ms"], json!(2_030_000));
    assert!(solo.body["last_submit_error"].as_str().unwrap().contains("timed out after 300s"));
    assert!(solo.body.get("submit_consecutive_failures").is_none());
    assert!(store2
        .events_since(0, None)
        .unwrap()
        .iter()
        .all(|e| e.payload["action"] != impromptu_flywheel::ACTION_MERGE_TRAIN_SHRUNK));
    now.store(2_029_999, Ordering::SeqCst);
    assert_eq!(
        train2.run_submit_once().await.unwrap(),
        impromptu_flywheel::SubmitRunReport::default()
    );
    assert_eq!(ops2.verified_stacks().len(), 1);
    *ops2.timeout_above.lock().unwrap() = None;
    now.store(2_030_000, Ordering::SeqCst);
    assert_eq!(train2.run_submit_once().await.unwrap().submitted, vec![("t-solo".into(), 701)]);

    // 3. Multi-task stack timing out all the way down (4 -> 2 -> 1) backs off only index 0.
    let store3 = store_with_flywheel(cfg.clone());
    let harness3 = MockTrainHarness::new();
    seed_approved_batch(
        &store3,
        &harness3,
        &[("t1", 0, 701), ("t2", 1, 702), ("t3", 1, 703), ("t4", 2, 704)],
    );
    let ops3 = BaselineVerifyOps::at_rev(920);
    *ops3.timeout_above.lock().unwrap() = Some(0);
    let train3 = PromoteTrain::with_runners(
        store3.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness3.clone(),
        harness3,
    )
    .with_integration_ops(ops3.clone());
    let rep3 = train3.run_submit_once().await.unwrap();
    assert_eq!(
        ops3.verified_stacks(),
        vec![vec!["t1", "t2", "t3", "t4"], vec!["t1", "t2"], vec!["t1"]]
    );
    assert_eq!(rep3.tempfails, vec!["t1"]);
    assert_eq!(rep3.deferred, vec!["t3", "t4", "t2"]);
    assert!(rep3.conflicts.is_empty() && rep3.submitted.is_empty());
    assert!(store3.node_get("t1").unwrap().unwrap().body.get("submit_next_retry_at_ms").is_some());
    for id in ["t2", "t3", "t4"] {
        let node = store3.node_get(id).unwrap().unwrap();
        assert!(node.has_tag("status:approved"));
        assert!(node.body.get("submit_next_retry_at_ms").is_none());
        assert!(node.body.get("submit_consecutive_failures").is_none());
    }

    // 4. Non-timeout TempFail on a 14-task stack defers once without O(log N) re-runs.
    let store4 = store_with_flywheel(cfg.clone());
    let harness4 = MockTrainHarness::new();
    seed_approved_batch(&store4, &harness4, &spec_refs);
    let ops4 = BaselineVerifyOps::at_rev(930);
    ops4.len_overrides.lock().unwrap().insert(
        14,
        VerifyStackOutcome::TempFail {
            error: "workspace unavailable (timed out acquiring lock)".into(),
            timed_out: false,
        },
    );
    let train4 = PromoteTrain::with_runners(
        store4.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness4.clone(),
        harness4,
    )
    .with_integration_ops(ops4.clone());
    let rep4 = train4.run_submit_once().await.unwrap();
    assert_eq!(ops4.verified_stacks(), vec![ids.clone()], "must not shrink non-timeout TempFail");
    assert_eq!(rep4.tempfails, ids);
    assert!(rep4.deferred.is_empty() && rep4.conflicts.is_empty() && rep4.submitted.is_empty());
    for id in &ids {
        let node = store4.node_get(id).unwrap().unwrap();
        assert!(node.has_tag("status:approved"));
        assert!(node.body.get("submit_next_retry_at_ms").is_some());
        assert!(node.body.get("submit_consecutive_failures").is_none());
    }
    assert!(store4
        .events_since(0, None)
        .unwrap()
        .iter()
        .all(|e| e.payload["action"] != impromptu_flywheel::ACTION_MERGE_TRAIN_SHRUNK));
}

#[tokio::test]
async fn merge_train_timeout_shrink_preserves_bisect_and_baseline_red_protection() {
    use std::sync::atomic::{AtomicI64, Ordering};

    let mut cfg = train_test_cfg();
    cfg.landing.retry_backoff_ms = 30_000;
    let six = [
        ("t1", 0, 801),
        ("t2", 1, 802),
        ("t3", 1, 803),
        ("t4", 1, 804),
        ("t5", 1, 805),
        ("t6", 2, 806),
    ];

    // 1. Bisection prefix timeout with lo == 0 (len 3 times out -> shrinks to 1) and lo == 3
    //    (len 3 passes, len 5 times out -> shrinks to already-passing prefix len 3).
    for (timeout_above, expected_kept, expected_deferred) in [
        (2usize, vec!["t1"], vec!["t2", "t3", "t4", "t5", "t6"]),
        (3usize, vec!["t1", "t2", "t3"], vec!["t4", "t5", "t6"]),
    ] {
        let store = store_with_flywheel(cfg.clone());
        let harness = MockTrainHarness::new();
        seed_approved_batch(&store, &harness, &six);
        let ops = BaselineVerifyOps::at_rev(950);
        ops.task_failures
            .lock()
            .unwrap()
            .insert("t6".into(), ("doctor".into(), "t6 lint fail".into()));
        *ops.timeout_above.lock().unwrap() = Some(timeout_above);
        let train = PromoteTrain::with_runners(
            store.clone(),
            Caller::new("human:owner"),
            Arc::new(std::sync::RwLock::new(cfg.clone())),
            harness.clone(),
            harness,
        )
        .with_integration_ops(ops);
        let rep = train.run_submit_once().await.unwrap();
        assert_eq!(
            rep.submitted.iter().map(|(id, _)| id.as_str()).collect::<BTreeSet<_>>(),
            expected_kept.into_iter().collect::<BTreeSet<_>>(),
            "timeout_above={timeout_above}: {rep:?}"
        );
        assert_eq!(rep.deferred, expected_deferred);
        assert!(rep.conflicts.is_empty() && rep.tempfails.is_empty());
    }

    // 2. Clean base_rev probe timeout defers the whole batch without peeling or shrinking.
    let store_probe = store_with_flywheel(cfg.clone());
    let harness_probe = MockTrainHarness::new();
    seed_approved_batch(&store_probe, &harness_probe, &[("t1", 1, 811), ("t2", 1, 812)]);
    let ops_probe = BaselineVerifyOps::at_rev(955);
    *ops_probe.baseline_failure.lock().unwrap() = Some(("doctor".into(), "red".into(), None));
    *ops_probe.empty_verify_override.lock().unwrap() = Some(Ok(VerifyStackOutcome::TempFail {
        error: "doctor timed out after 300s".into(),
        timed_out: true,
    }));
    let train_probe = PromoteTrain::with_runners(
        store_probe,
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness_probe.clone(),
        harness_probe,
    )
    .with_integration_ops(ops_probe);
    let rep_probe = train_probe.run_submit_once().await.unwrap();
    assert!(rep_probe.conflicts.is_empty() && rep_probe.deferred.is_empty());
    assert_eq!(rep_probe.tempfails, vec!["t1", "t2"]);

    // 3. Timeout shrink followed by baseline_red folds trimmed tail into deferred_task_ids so
    //    the unchanged queue stays backed off while a newly approved P0 repair bypasses backoff.
    let now = Arc::new(AtomicI64::new(3_000_000));
    let clock = Arc::clone(&now);
    let backend: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || clock.load(Ordering::SeqCst))));
    let store_red = store_with_flywheel_backend(cfg.clone(), backend);
    let harness_red = MockTrainHarness::new();
    seed_approved_batch(
        &store_red,
        &harness_red,
        &[("t1", 1, 821), ("t2", 1, 822), ("t3", 1, 823), ("t4", 2, 824)],
    );
    let ops_red = BaselineVerifyOps::at_rev(960);
    *ops_red.baseline_failure.lock().unwrap() = Some(("doctor".into(), "base red".into(), None));
    *ops_red.repair_task.lock().unwrap() = Some("t-p0".into());
    ops_red.len_overrides.lock().unwrap().insert(
        4,
        VerifyStackOutcome::TempFail {
            error: "doctor timed out after 300s".into(),
            timed_out: true,
        },
    );
    let train_red = PromoteTrain::with_runners(
        store_red.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness_red.clone(),
        harness_red.clone(),
    )
    .with_integration_ops(ops_red);
    let rep_red = train_red.run_submit_once().await.unwrap();
    assert!(
        rep_red.conflicts.is_empty()
            && rep_red.submitted.is_empty()
            && rep_red.tempfails.is_empty()
    );
    let diag = rep_red.baseline_red.expect("baseline_red recorded after shrink");
    assert_eq!(diag.deferred_task_ids, vec!["t1", "t2", "t3", "t4"]);
    now.store(3_005_000, Ordering::SeqCst);
    assert_eq!(
        train_red.run_submit_once().await.unwrap(),
        impromptu_flywheel::SubmitRunReport::default(),
        "trimmed tail must not falsely bypass baseline-red backoff"
    );
    seed_approved_batch(&store_red, &harness_red, &[("t-p0", 0, 820)]);
    let rep_fix = train_red.run_submit_once().await.unwrap();
    assert!(rep_fix.baseline_red.is_none() && rep_fix.conflicts.is_empty());
    assert_eq!(rep_fix.submitted.len(), 5);
}

#[tokio::test]
async fn merge_train_shell_ops_decouples_verify_timeout_and_prefers_non_timeout_tempfail() {
    let tmp = tempfile::tempdir().unwrap();
    let int_ws = tmp.path().join("int_ws");
    let live_ws = tmp.path().join("live_ws");
    fs::create_dir_all(&int_ws).unwrap();
    fs::create_dir_all(&live_ws).unwrap();
    let prep = IntegrationPrepReceipt { workspace_root: int_ws.clone(), base_rev: Some(10) };

    let slow_script = tmp.path().join("slow.sh");
    fs::write(&slow_script, "#!/bin/sh\nexec sleep 2\n").unwrap();
    let mut cfg = train_test_cfg();
    cfg.workspace.root = Some(live_ws.display().to_string());
    cfg.landing.integration_workspace_root = Some(int_ws.display().to_string());
    cfg.landing.submit_timeout_secs = 1;
    cfg.landing.pre_submit_verify_cmds =
        vec![vec!["/bin/sh".into(), slow_script.display().to_string()]];

    // Unset verify_timeout_secs inherits submit_timeout_secs = 1s and returns timed_out = true.
    let timed_out = ShellIntegrationWorkspaceOps
        .verify_merged_stack(&prep, &[], &PreSubmitCheckScope::default(), &[], &cfg)
        .await
        .unwrap();
    assert!(
        matches!(timed_out, VerifyStackOutcome::TempFail { timed_out: true, ref error } if error.contains("timed out after 1s")),
        "{timed_out:?}"
    );

    // Configured verify_timeout_secs = 10s lets the 2s check pass despite submit_timeout_secs = 1s.
    cfg.landing.verify_timeout_secs = Some(10);
    let passed = ShellIntegrationWorkspaceOps
        .verify_merged_stack(&prep, &[], &PreSubmitCheckScope::default(), &[], &cfg)
        .await
        .unwrap();
    assert!(matches!(passed, VerifyStackOutcome::Passed { .. }), "{passed:?}");

    // EX_TEMPFAIL (exit 75) mentioning "timed out" sets timed_out = false and takes precedence
    // over a concurrent wall-clock timeout, so a multi-task stack defers in a single verify pass.
    let busy_log = tmp.path().join("busy.log");
    let busy_script = tmp.path().join("busy.sh");
    fs::write(
        &busy_script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$FLYWHEEL_BATCH_TASKS\" >> \"{}\"\necho 'timed out acquiring workspace lock' >&2\nexit 75\n",
            busy_log.display()
        ),
    )
    .unwrap();
    cfg.landing.verify_timeout_secs = None;
    cfg.landing.pre_submit_verify_cmds = vec![
        vec!["/bin/sh".into(), slow_script.display().to_string()],
        vec!["/bin/sh".into(), busy_script.display().to_string()],
    ];
    let store = store_with_flywheel(cfg.clone());
    let harness = MockTrainHarness::new();
    seed_approved_batch(&store, &harness, &[("t1", 0, 961), ("t2", 1, 962), ("t3", 1, 963)]);
    let train = PromoteTrain::with_runners(
        store,
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness,
    );
    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(rep.tempfails, vec!["t1", "t2", "t3"]);
    assert!(rep.deferred.is_empty() && rep.conflicts.is_empty() && rep.submitted.is_empty());
    assert_eq!(
        fs::read_to_string(&busy_log).unwrap().lines().collect::<Vec<_>>(),
        vec!["t1,t2,t3"]
    );
}

#[tokio::test]
async fn merge_train_max_batch_size_caps_assembly_preemption_and_preserves_baseline_backoff() {
    use std::sync::atomic::{AtomicI64, Ordering};

    // 1. 10 approved tasks with max_batch_size = 4 drain in priority + created_ms chunks.
    let mut cfg = train_test_cfg();
    cfg.landing.max_batch_size = Some(4);
    let store = store_with_flywheel(cfg.clone());
    let harness = MockTrainHarness::new();
    let specs: Vec<(String, i64, u64)> = (0..10u64)
        .map(|i| (format!("t-{i:02}"), if i == 0 { 0 } else { 1 }, 1_100 + i))
        .collect();
    let spec_refs: Vec<(&str, i64, u64)> =
        specs.iter().map(|(id, p, cl)| (id.as_str(), *p, *cl)).collect();
    seed_approved_batch(&store, &harness, &spec_refs);
    let ops = BaselineVerifyOps::at_rev(2_000);
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness,
    )
    .with_integration_ops(ops.clone());
    let r1 = train.run_submit_once().await.unwrap();
    assert_eq!(
        r1.submitted.iter().map(|(id, _)| id.as_str()).collect::<BTreeSet<_>>(),
        BTreeSet::from(["t-00", "t-01", "t-02", "t-03"])
    );
    for (id, _, _) in &specs[4..] {
        let node = store.node_get(id).unwrap().unwrap();
        assert!(node.has_tag("status:approved"));
        assert!(node.body.get("submit_next_retry_at_ms").is_none());
    }
    let r2 = train.run_submit_once().await.unwrap();
    assert_eq!(
        r2.submitted.iter().map(|(id, _)| id.as_str()).collect::<BTreeSet<_>>(),
        BTreeSet::from(["t-04", "t-05", "t-06", "t-07"])
    );
    assert_eq!(
        ops.verified_stacks(),
        vec![
            vec!["t-00", "t-01", "t-02", "t-03"],
            vec!["t-04", "t-05", "t-06", "t-07"],
        ]
    );

    // 2. P0 preemption respects max_batch_size = 2 and leaves the displaced tail untouched.
    let mut cfg2 = train_test_cfg();
    cfg2.landing.max_batch_size = Some(2);
    let store2 = store_with_flywheel(cfg2.clone());
    let harness2 = MockTrainHarness::new();
    seed_approved_batch(&store2, &harness2, &[("t-p1", 1, 1_201), ("t-p2", 2, 1_202)]);
    harness2.submit_results.lock().unwrap().insert(
        "t-p0".into(),
        SubmitOutcome::Submitted { submitted_cl: 1_300, receipt: json!({ "submitted_cl": 1_300 }) },
    );
    let int_ops = MockIntegrationOps::new();
    let store_hook = store2.clone();
    *int_ops.on_verify_hook.lock().unwrap() = Some(Box::new(move || {
        put_flywheel_task(
            &store_hook,
            "t-p0",
            "imp::flywheel",
            "approved",
            &[],
            json!({ "pending_change": "1200", "priority": 0, "file_scopes": ["plugins/t-p0/**"] }),
        );
    }));
    let train2 = PromoteTrain::with_runners(
        store2.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg2.clone())),
        harness2.clone(),
        harness2,
    )
    .with_integration_ops(int_ops.clone());
    let rep2 = train2.run_submit_once().await.unwrap();
    assert_eq!(
        rep2.submitted.iter().map(|(id, _)| id.as_str()).collect::<BTreeSet<_>>(),
        BTreeSet::from(["t-p0", "t-p1"])
    );
    assert_eq!(
        *int_ops.verify_calls.lock().unwrap(),
        vec![vec!["t-p1", "t-p2"], vec!["t-p0", "t-p1"]]
    );
    let displaced = store2.node_get("t-p2").unwrap().unwrap();
    assert!(displaced.has_tag("status:approved"));
    assert!(displaced.body.get("submit_next_retry_at_ms").is_none());

    // 3. Capped batch on red base_rev stays backed off until a higher-priority P0 repair arrives.
    cfg2.landing.retry_backoff_ms = 30_000;
    let now = Arc::new(AtomicI64::new(4_000_000));
    let clock = Arc::clone(&now);
    let backend: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || clock.load(Ordering::SeqCst))));
    let store3 = store_with_flywheel_backend(cfg2.clone(), backend);
    let harness3 = MockTrainHarness::new();
    seed_approved_batch(
        &store3,
        &harness3,
        &[("t1", 1, 1_401), ("t2", 1, 1_402), ("t3", 1, 1_403), ("t4", 2, 1_404)],
    );
    let ops3 = BaselineVerifyOps::at_rev(2_000);
    *ops3.baseline_failure.lock().unwrap() = Some(("doctor".into(), "base red".into(), None));
    *ops3.repair_task.lock().unwrap() = Some("t-p0".into());
    let train3 = PromoteTrain::with_runners(
        store3.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg2)),
        harness3.clone(),
        harness3.clone(),
    )
    .with_integration_ops(ops3);
    let rep3 = train3.run_submit_once().await.unwrap();
    assert_eq!(rep3.baseline_red.unwrap().deferred_task_ids, vec!["t1", "t2"]);
    now.store(4_005_000, Ordering::SeqCst);
    assert_eq!(
        train3.run_submit_once().await.unwrap(),
        impromptu_flywheel::SubmitRunReport::default()
    );
    seed_approved_batch(&store3, &harness3, &[("t-p0", 0, 1_400)]);
    let rep_fix = train3.run_submit_once().await.unwrap();
    assert_eq!(
        rep_fix.submitted.iter().map(|(id, _)| id.as_str()).collect::<BTreeSet<_>>(),
        BTreeSet::from(["t-p0", "t1"])
    );
}

#[test]
fn landing_config_verify_timeout_and_max_batch_size_validation_and_schema_parity() {
    use impromptu_core::rpc::validate_json_schema;
    use impromptu_flywheel::config::{MAX_BATCH_SIZE, MAX_VERIFY_TIMEOUT_SECS};

    // Existing TOML omitting the new keys parses cleanly under #[serde(default, deny_unknown_fields)].
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("legacy.toml");
    fs::write(
        &cfg_path,
        "[plugins.flywheel.landing]\nmerge_train_enabled = true\nmax_concurrent_submits = 4\nsubmit_timeout_secs = 300\nretry_backoff_ms = 30000\nmax_consecutive_failures = 3\n",
    )
    .unwrap();
    let raw: Value = impromptu_core::config::try_load_config(&cfg_path).unwrap();
    let parsed = FlywheelConfig::from_value(&raw["plugins"]["flywheel"]).unwrap();
    assert_eq!(parsed.landing.verify_timeout_secs, None);
    assert_eq!(parsed.landing.max_batch_size, None);
    assert_eq!(parsed.landing.effective_verify_timeout_secs(), 300);

    // Valid boundary values (including explicit null, == submit_timeout_secs, and maxima).
    for (landing, expected_verify, expected_batch) in [
        (json!({ "verify_timeout_secs": null, "max_batch_size": null }), 300, None),
        (
            json!({ "submit_timeout_secs": 300, "verify_timeout_secs": 300, "max_batch_size": 1 }),
            300,
            Some(1),
        ),
        (
            json!({
                "submit_timeout_secs": 300,
                "verify_timeout_secs": MAX_VERIFY_TIMEOUT_SECS,
                "max_batch_size": MAX_BATCH_SIZE,
            }),
            MAX_VERIFY_TIMEOUT_SECS,
            Some(MAX_BATCH_SIZE),
        ),
    ] {
        let cfg = FlywheelConfig::from_value(&json!({ "landing": landing })).unwrap();
        assert_eq!(cfg.landing.effective_verify_timeout_secs(), expected_verify);
        assert_eq!(cfg.landing.max_batch_size, expected_batch);
    }

    // Invalid bounds, verify_timeout_secs < submit_timeout_secs, and unknown fields fail closed.
    for bad in [
        json!({ "verify_timeout_secs": 0 }),
        json!({ "submit_timeout_secs": 300, "verify_timeout_secs": 299 }),
        json!({ "verify_timeout_secs": MAX_VERIFY_TIMEOUT_SECS + 1 }),
        json!({ "max_batch_size": 0 }),
        json!({ "max_batch_size": MAX_BATCH_SIZE + 1 }),
        json!({ "unknown_landing_key": 1 }),
    ] {
        assert!(
            FlywheelConfig::from_value(&json!({ "landing": bad })).is_err(),
            "expected landing config {bad} to fail closed"
        );
    }

    // plugin.toml `plugins.flywheel.landing` schema parity and JSON Schema validation.
    let (spec, _) = impromptu_core::plugin::parse_plugin_manifest_str(
        "flywheel",
        Path::new("."),
        FLYWHEEL_PLUGIN_TOML,
        None,
    )
    .unwrap();
    let schema = spec.config_schema.expect("config_schema");
    let landing_schema = schema["x-sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["x-section"] == "plugins.flywheel.landing")
        .expect("plugins.flywheel.landing x-section");
    let vt = &landing_schema["properties"]["verify_timeout_secs"];
    assert_eq!(vt["type"], json!(["integer", "null"]));
    assert_eq!(vt["minimum"], json!(1));
    assert_eq!(vt["maximum"], json!(MAX_VERIFY_TIMEOUT_SECS));
    assert_eq!(vt["x-reload"], json!("hot"));
    assert!(vt.get("default").is_none());

    let mb = &landing_schema["properties"]["max_batch_size"];
    assert_eq!(mb["type"], json!(["integer", "null"]));
    assert_eq!(mb["minimum"], json!(1));
    assert_eq!(mb["maximum"], json!(MAX_BATCH_SIZE));
    assert_eq!(mb["x-reload"], json!("hot"));
    assert!(mb.get("default").is_none());

    let default_val = serde_json::to_value(&parsed.landing).unwrap();
    assert_eq!(default_val["verify_timeout_secs"], Value::Null);
    assert_eq!(default_val["max_batch_size"], Value::Null);
    validate_json_schema(landing_schema, &default_val).expect("default landing matches schema");
    validate_json_schema(
        landing_schema,
        &json!({ "verify_timeout_secs": 900, "max_batch_size": 6 }),
    )
    .expect("valid landing limits match schema");
    assert!(validate_json_schema(vt, &json!(0)).is_err());
    assert!(validate_json_schema(vt, &json!(MAX_VERIFY_TIMEOUT_SECS + 1)).is_err());
    assert!(validate_json_schema(mb, &json!(0)).is_err());
    assert!(validate_json_schema(mb, &json!(MAX_BATCH_SIZE + 1)).is_err());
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
    assert!(non_fw.body.get("submitted_change").is_none());
}

#[tokio::test]
async fn merge_and_promote_train_handle_canonical_pending_and_submitted_change() {
    use impromptu_flywheel::promote_train::CmdSubmitRunner;
    use impromptu_flywheel::triage::ExecutionHandle;
    use impromptu_flywheel::{FlywheelExecutor, ImpromptuExecutor};

    let tmp = tempfile::tempdir().unwrap();
    let seen_dir = tmp.path().join("seen");
    fs::create_dir_all(&seen_dir).unwrap();
    let submit_script = tmp.path().join("submit.sh");
    fs::write(
        &submit_script,
        format!(
            r#"#!/bin/sh
set -eu
cat >/dev/null
printf '%s' "${{FLYWHEEL_PENDING_CL:-}}" > "{}/$FLYWHEEL_TASK_ID"
case "${{FLYWHEEL_PENDING_CL:-}}" in
  82937) printf '{{"submitted_cl":83001}}\n' ;;
  cl/82938) printf '{{"submitted_change":"cl/83002"}}\n' ;;
  82939) printf '{{"submitted_cl":83003}}\n' ;;
  cl/82940) printf '{{"submitted_change":{{"id":83004}}}}\n' ;;
  cl/82941) printf '{{"submitted_cl":83005}}\n' ;;
  *) echo "unexpected pending: ${{FLYWHEEL_PENDING_CL:-}}" >&2; exit 1 ;;
esac
"#,
            seen_dir.display()
        ),
    )
    .unwrap();
    let stack_script = tmp.path().join("stack.sh");
    fs::write(
        &stack_script,
        format!(
            r#"#!/bin/sh
set -eu
cat >/dev/null
printf '%s' "${{FLYWHEEL_PENDING_CL:-}}" > "{}/stack-$FLYWHEEL_TASK_ID"
printf '{{"rev_id":"%s","changed_files":["pkg_%s/lib.rs"]}}\n' "${{FLYWHEEL_PENDING_CL:-}}" "$FLYWHEEL_TASK_ID"
"#,
            seen_dir.display()
        ),
    )
    .unwrap();
    let int_ws = tmp.path().join("int-ws");
    fs::create_dir_all(&int_ws).unwrap();
    let prep_script = tmp.path().join("prep.sh");
    fs::write(
        &prep_script,
        format!("#!/bin/sh\nprintf '{{\"workspace_root\":\"{}\"}}'\n", int_ws.display()),
    )
    .unwrap();

    let mut cfg = train_test_cfg();
    cfg.landing.submit_cmd = Some(vec!["/bin/sh".into(), submit_script.display().to_string()]);
    cfg.landing.integration_workspace_root = Some(int_ws.display().to_string());
    cfg.landing.integration_prepare_cmd =
        Some(vec!["/bin/sh".into(), prep_script.display().to_string()]);
    cfg.landing.integration_stack_cmd =
        Some(vec!["/bin/sh".into(), stack_script.display().to_string()]);
    let store = store_with_flywheel(cfg.clone());
    let caller = Caller::new("human:owner");
    let tcfg = impromptu_tasks::TasksConfig::default();

    // 1. Tasks updated solely via impromptu_tasks::update_task_in_store (zero pending_cl key).
    for (id, pc) in [
        ("t-str", json!("82937")),
        ("t-pref", json!("cl/82938")),
        ("t-num", json!(82939)),
        ("t-obj", json!({ "id": "cl/82940", "url": "https://example.invalid/82940" })),
    ] {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({ "file_scopes": [format!("pkg_{id}/**")], "pending_cl": "111" }),
        );
        let upd = impromptu_tasks::update_task_in_store(
            &store,
            &caller,
            &tcfg,
            impromptu_tasks::TaskUpdateReq {
                task_id: id.into(),
                pending_change: Some(pc),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(upd.node.body.get("pending_cl").is_none(), "{id} must strip legacy pending_cl");
    }

    // 2. Dual-key task: canonical pending_change must win over stale legacy pending_cl,
    //    and submit must clear both keys.
    put_flywheel_task(
        &store,
        "t-dual",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "file_scopes": ["pkg_t-dual/**"],
            "pending_change": "cl/82941",
            "pending_cl": "100",
        }),
    );

    // 3. Pre-submitted task carrying ONLY submitted_change (via task_update) + ghost pending_change
    //    and a pre-cutover task carrying legacy submitted_cl + ghost pending_change.
    put_flywheel_task(
        &store,
        "t-sub-only",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "file_scopes": ["pkg_sub/**"], "submitted_cl": 12 }),
    );
    let sub_upd = impromptu_tasks::update_task_in_store(
        &store,
        &caller,
        &tcfg,
        impromptu_tasks::TaskUpdateReq {
            task_id: "t-sub-only".into(),
            pending_change: Some(json!("82000")),
            submitted_change: Some(json!("cl/83006")),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(sub_upd.node.body.get("submitted_cl").is_none());
    put_flywheel_task(
        &store,
        "t-legacy-ghost",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "file_scopes": ["pkg_ghost/**"],
            "pending_change": "82001",
            "submitted_cl": 83007,
        }),
    );

    // 4. Non-numeric OSS git/jj submitted_change must not panic, re-submit, or exempt-close.
    put_flywheel_task(
        &store,
        "t-oss-sub",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_change": "ssyqwrsx", "submitted_change": "deadbeef1234" }),
    );
    put_flywheel_task(
        &store,
        "t-oss-sub-only",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_change": "cafebabe99" }),
    );

    let harness = MockTrainHarness::new();
    let train = PromoteTrain::with_runners(
        store.clone(),
        caller.clone(),
        Arc::new(std::sync::RwLock::new(cfg)),
        Arc::new(CmdSubmitRunner),
        harness.clone(),
    );

    let sub_rep = train.run_submit_once().await.unwrap();
    assert!(sub_rep.conflicts.is_empty() && sub_rep.failed.is_empty(), "sub_rep={sub_rep:?}");
    assert_eq!(sub_rep.submitted.len(), 5, "sub_rep={sub_rep:?}");
    for (id, expected_pending, expected_sub) in [
        ("t-str", "82937", 83001u64),
        ("t-pref", "cl/82938", 83002),
        ("t-num", "82939", 83003),
        ("t-obj", "cl/82940", 83004),
        ("t-dual", "cl/82941", 83005),
    ] {
        assert_eq!(fs::read_to_string(seen_dir.join(id)).unwrap(), expected_pending);
        assert_eq!(
            fs::read_to_string(seen_dir.join(format!("stack-{id}"))).unwrap(),
            expected_pending
        );
        let n = store.node_get(id).unwrap().unwrap();
        assert!(n.has_tag("status:approved"));
        assert_eq!(n.body.get("submitted_change"), Some(&json!(expected_sub)), "{id}");
        assert_eq!(n.body.get("submitted_cl"), Some(&json!(expected_sub)), "{id}");
        assert!(n.body.get("pending_change").is_none(), "{id} ghost pending_change");
        assert!(n.body.get("pending_cl").is_none(), "{id} ghost pending_cl");
    }
    assert!(!seen_dir.join("t-sub-only").exists());
    assert!(!seen_dir.join("t-legacy-ghost").exists());
    assert!(!seen_dir.join("t-oss-sub").exists());

    // PromoteTrain promotes all 7 numeric-submitted tasks to status:done and clears ghost pending keys.
    let prom = train.run_promote_once().await.unwrap();
    assert!(
        matches!(prom, PromoteStepOutcome::Promoted { target_rev: 83007, .. }),
        "prom={prom:?}"
    );
    for id in ["t-str", "t-pref", "t-num", "t-obj", "t-dual", "t-sub-only", "t-legacy-ghost"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(n.has_tag("status:done"), "{id} stranded: {:?}", n.tags);
        assert!(n.body.get("pending_change").is_none(), "{id} ghost pending_change after promote");
        assert!(n.body.get("pending_cl").is_none(), "{id} ghost pending_cl after promote");
    }
    assert!(store.node_get("t-oss-sub").unwrap().unwrap().has_tag("status:approved"));
    assert!(store.node_get("t-oss-sub-only").unwrap().unwrap().has_tag("status:approved"));

    // ImpromptuExecutor::poll surfaces canonical submitted_change (numeric and OSS token).
    let exec = ImpromptuExecutor::new("impromptu");
    let poll_str = exec
        .poll(
            &store,
            &ExecutionHandle {
                executor_name: "impromptu".into(),
                execution_id: "t-str".into(),
                url: None,
                dispatched_at_ms: 1,
            },
        )
        .await
        .unwrap();
    assert_eq!(poll_str.change_ref.as_deref(), Some("83001"));
    assert_eq!(poll_str.landed_artifact.unwrap().change_ref, "83001");
    let poll_oss = exec
        .poll(
            &store,
            &ExecutionHandle {
                executor_name: "impromptu".into(),
                execution_id: "t-oss-sub".into(),
                url: None,
                dispatched_at_ms: 1,
            },
        )
        .await
        .unwrap();
    assert_eq!(poll_oss.change_ref.as_deref(), Some("deadbeef1234"));

    // LandingGate: structured pending_change blocks done without submitted_change; OSS token and
    // cl/<n> submitted_change pass verify_submitted_cmd cleanly (normalizing cl/<n> to digits).
    let verify_script = tmp.path().join("verify_sub.sh");
    fs::write(
        &verify_script,
        "#!/bin/sh\n[ \"$FLYWHEEL_SUBMITTED_CL\" = \"54321\" ] || [ \"$FLYWHEEL_SUBMITTED_CL\" = \"deadbeef1234\" ]\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&verify_script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut vcfg = FlywheelConfig::default();
    vcfg.landing.verify_submitted_cmd = Some(vec![verify_script.to_string_lossy().into_owned()]);
    let vstore = store_with_flywheel(vcfg);
    assert!(vstore
        .node_put(
            &caller,
            NodePutReq {
                id: Some("t-v-obj".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "pending_change": { "change_id": "ssyqwrsx" } }),
                expected_version: None,
            },
        )
        .is_err());
    for (id, sub) in [("t-v-cl", json!("cl/54321")), ("t-v-oss", json!({ "commit": "deadbeef1234" }))]
    {
        vstore
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({ "submitted_change": sub }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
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
                    Ok(VerifyStackOutcome::TempFail {
                        error: "runner busy".into(),
                        timed_out: false,
                    })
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

#[tokio::test]
async fn merge_train_prepare_failure_records_bounded_error_backs_off_and_clears_on_recovery() {
    use std::sync::atomic::{AtomicI64, Ordering};

    let mut cfg = train_test_cfg();
    cfg.landing.retry_backoff_ms = 10_000;

    let now = Arc::new(AtomicI64::new(1_000_000));
    let now_clock = Arc::clone(&now);
    let backend: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || now_clock.load(Ordering::SeqCst))));
    let store = store_with_flywheel_backend(cfg.clone(), backend);

    put_flywheel_task(
        &store,
        "t-prep",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_change": "3001", "file_scopes": ["plugins/flywheel/**"] }),
    );

    let harness = MockTrainHarness::new();
    harness.submit_results.lock().unwrap().insert(
        "t-prep".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 3002,
            receipt: json!({ "submitted_cl": 3002 }),
        },
    );

    let huge_err = format!(
        "integration_prepare exited 1: stale working copy\n{}\ntail-marker-end",
        "é".repeat(4000)
    );
    let int_ops = MockIntegrationOps::new();
    {
        let mut errs = int_ops.reset_errors.lock().unwrap();
        errs.push_back(huge_err.clone());
        errs.push_back("integration_prepare exited 1: workspace lock busy".into());
    }

    // Verify `last_error` is already cleared once assembly succeeds (while verifying is running).
    let merge_id = format!("state:human:owner:{STATE_MERGE_TRAIN_KEY}");
    let store_hook = store.clone();
    let merge_id_hook = merge_id.clone();
    let cleared_during_verify = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cleared_flag = Arc::clone(&cleared_during_verify);
    *int_ops.on_verify_hook.lock().unwrap() = Some(Box::new(move || {
        let body = store_hook.node_get(&merge_id_hook).unwrap().unwrap().body;
        let is_clear = body.get("last_error").is_none()
            && body.get("last_error_phase").is_none()
            && body.get("last_error_at_ms").is_none()
            && body.get("consecutive_errors").is_none()
            && body.get("backoff_until_ms").is_none()
            && body["active_prep"]["phase"] == "verifying";
        cleared_flag.store(is_clear, Ordering::SeqCst);
    }));

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    )
    .with_integration_ops(int_ops.clone());

    // 1. First failure at t=1_000_000: persists bounded diagnostic, clears active_prep, emits event.
    let err1 = train.run_submit_once().await.unwrap_err();
    assert_eq!(err1, huge_err);
    assert_eq!(int_ops.reset_calls.lock().unwrap().len(), 1);
    let body1 = store.node_get(&merge_id).unwrap().unwrap().body;
    assert!(body1.get("active_prep").is_none(), "active_prep must clear: {body1}");
    let seq_after_1 = body1["next_batch_seq"].as_u64().unwrap();
    assert_eq!(seq_after_1, 1);
    let saved_err1 = body1["last_error"].as_str().expect("last_error persisted");
    assert!(
        saved_err1.len() <= impromptu_flywheel::promote_train::MAX_CACHED_FAILURE_ERROR_BYTES,
        "expected bounded last_error, got {} bytes",
        saved_err1.len()
    );
    assert!(saved_err1.contains("stale working copy") && saved_err1.contains("tail-marker-end"));
    assert_eq!(body1["last_error_phase"], "assembling");
    assert_eq!(body1["last_error_at_ms"], 1_000_000);
    assert_eq!(body1["consecutive_errors"], 1);
    assert_eq!(body1["backoff_until_ms"], 1_010_000);

    // 2. Repeated polls inside the 10s backoff window must not retry or burn `next_batch_seq`.
    for ts in [1_002_000, 1_005_000, 1_009_999] {
        now.store(ts, Ordering::SeqCst);
        let skipped = train.run_submit_once().await.unwrap();
        assert!(skipped.submitted.is_empty() && skipped.failed.is_empty());
    }
    assert_eq!(int_ops.reset_calls.lock().unwrap().len(), 1);
    assert_eq!(train.load_merge_train_state().unwrap().0.next_batch_seq, seq_after_1);

    // 3. At t=1_010_000 (exact deadline), retry runs and fails again -> count=2, backoff doubles (20s).
    now.store(1_010_000, Ordering::SeqCst);
    let err2 = train.run_submit_once().await.unwrap_err();
    assert!(err2.contains("workspace lock busy"));
    assert_eq!(int_ops.reset_calls.lock().unwrap().len(), 2);
    let body2 = store.node_get(&merge_id).unwrap().unwrap().body;
    assert_eq!(body2["next_batch_seq"], 2);
    assert_eq!(body2["last_error"], "integration_prepare exited 1: workspace lock busy");
    assert_eq!(body2["last_error_phase"], "assembling");
    assert_eq!(body2["last_error_at_ms"], 1_010_000);
    assert_eq!(body2["consecutive_errors"], 2);
    assert_eq!(body2["backoff_until_ms"], 1_030_000);

    // Still backed off at t=1_029_999.
    now.store(1_029_999, Ordering::SeqCst);
    let _ = train.run_submit_once().await.unwrap();
    assert_eq!(int_ops.reset_calls.lock().unwrap().len(), 2);
    assert_eq!(train.load_merge_train_state().unwrap().0.next_batch_seq, 2);

    let fail_events: Vec<_> = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.kind == impromptu_flywheel::EVENT_TRACE_PROMOTE_TRAIN
                && e.payload["action"] == impromptu_flywheel::ACTION_MERGE_TRAIN_FAILED
        })
        .collect();
    assert_eq!(fail_events.len(), 2, "only actual failed attempts emit events");
    assert_eq!(fail_events[0].payload["batch_id"], 1);
    assert_eq!(fail_events[0].payload["phase"], "assembling");
    assert_eq!(fail_events[0].payload["failed_at_ms"], 1_000_000);
    assert_eq!(fail_events[0].payload["consecutive_errors"], 1);
    assert_eq!(fail_events[0].payload["backoff_ms"], 10_000);
    assert_eq!(fail_events[0].payload["backoff_until_ms"], 1_010_000);
    assert_eq!(fail_events[0].payload["candidate_task_ids"], json!(["t-prep"]));
    assert!(fail_events[0].payload.get("rev").is_none());
    assert_eq!(fail_events[1].payload["batch_id"], 2);
    assert_eq!(fail_events[1].payload["failed_at_ms"], 1_010_000);
    assert_eq!(fail_events[1].payload["consecutive_errors"], 2);
    assert_eq!(fail_events[1].payload["backoff_ms"], 20_000);
    assert_eq!(fail_events[1].payload["backoff_until_ms"], 1_030_000);
    assert!(store
        .events_since(0, None)
        .unwrap()
        .iter()
        .all(|e| e.kind != EVENT_BATCH_ASSEMBLED));

    // 4. At t=1_030_000, prepare succeeds -> clears error on assembly & completion, submits cleanly.
    now.store(1_030_000, Ordering::SeqCst);
    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(rep.submitted, vec![("t-prep".to_string(), 3002)]);
    assert!(cleared_during_verify.load(Ordering::SeqCst), "error must clear once assembled");
    let body3 = store.node_get(&merge_id).unwrap().unwrap().body;
    assert!(body3.get("active_prep").is_none());
    assert!(body3.get("last_error").is_none());
    assert!(body3.get("last_error_phase").is_none());
    assert!(body3.get("last_error_at_ms").is_none());
    assert!(body3.get("consecutive_errors").is_none());
    assert!(body3.get("backoff_until_ms").is_none());
    assert_eq!(body3["next_batch_seq"], 3);
    let (typed_state, _) = train.load_merge_train_state().unwrap();
    assert_eq!(typed_state.last_error, None);
    assert_eq!(typed_state.last_error_phase, None);
    assert_eq!(typed_state.last_error_at_ms, None);
    assert_eq!(typed_state.consecutive_errors, 0);
    assert_eq!(typed_state.backoff_until_ms, None);

    // 5. Disjoint prep error records `assembling` failure; a subsequent candidate-only TempFail
    //    (skipping workspace prepare) does not prematurely clear `last_error`.
    put_flywheel_task(
        &store,
        "t-phase",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_change": "3003", "file_scopes": ["plugins/flywheel/**"] }),
    );
    harness.submit_results.lock().unwrap().insert(
        "t-phase".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 3004,
            receipt: json!({ "submitted_cl": 3004 }),
        },
    );
    int_ops
        .prep_outcomes
        .lock()
        .unwrap()
        .push_back(Err("guard transport failure".into()));
    now.store(2_000_000, Ordering::SeqCst);
    assert_eq!(train.run_submit_once().await.unwrap_err(), "guard transport failure");
    let (st_prep_err, _) = train.load_merge_train_state().unwrap();
    assert_eq!(st_prep_err.last_error.as_deref(), Some("guard transport failure"));
    assert_eq!(st_prep_err.last_error_phase.as_deref(), Some("assembling"));
    assert_eq!(st_prep_err.consecutive_errors, 1);
    assert_eq!(st_prep_err.backoff_until_ms, Some(2_010_000));

    int_ops
        .prep_outcomes
        .lock()
        .unwrap()
        .push_back(Ok(CandidatePrepOutcome::TempFail {
            error: "transient guard".into(),
        }));
    now.store(2_010_000, Ordering::SeqCst);
    let rep_tf = train.run_submit_once().await.unwrap();
    assert_eq!(rep_tf.tempfails, vec!["t-phase".to_string()]);
    let (st_after_tf, _) = train.load_merge_train_state().unwrap();
    assert_eq!(st_after_tf.last_error.as_deref(), Some("guard transport failure"));
    assert_eq!(st_after_tf.consecutive_errors, 1);

    // 6. Once assembly succeeds, prior `assembling` error clears; repeated `verifying` errors
    //    keep incrementing `consecutive_errors` across clean assembly until a batch finishes.
    {
        let mut verrs = int_ops.verify_errors.lock().unwrap();
        verrs.push_back("verify runner crashed 1".into());
        verrs.push_back("verify runner crashed 2".into());
    }
    now.store(2_020_000, Ordering::SeqCst);
    assert_eq!(train.run_submit_once().await.unwrap_err(), "verify runner crashed 1");
    let (st_v1, _) = train.load_merge_train_state().unwrap();
    assert_eq!(st_v1.last_error_phase.as_deref(), Some("verifying"));
    assert_eq!(st_v1.consecutive_errors, 1);
    assert_eq!(st_v1.backoff_until_ms, Some(2_030_000));

    now.store(2_030_000, Ordering::SeqCst);
    assert_eq!(train.run_submit_once().await.unwrap_err(), "verify runner crashed 2");
    let (st_v2, _) = train.load_merge_train_state().unwrap();
    assert_eq!(st_v2.last_error_phase.as_deref(), Some("verifying"));
    assert_eq!(st_v2.consecutive_errors, 2);
    assert_eq!(st_v2.backoff_until_ms, Some(2_050_000));

    now.store(2_050_000, Ordering::SeqCst);
    let rep_ok = train.run_submit_once().await.unwrap();
    assert_eq!(rep_ok.submitted, vec![("t-phase".to_string(), 3004)]);
    let (st_done, _) = train.load_merge_train_state().unwrap();
    assert_eq!(st_done.last_error, None);
    assert_eq!(st_done.consecutive_errors, 0);
    assert_eq!(st_done.backoff_until_ms, None);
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

#[tokio::test]
async fn flywheel_and_github_reply_edges_pass_live_swarm_before_commit_hook() {
    use impromptu_flywheel::{build_cleanup_reply_commit, CleanupReport};
    use impromptu_github::{
        comment_node_id, issue_node_id, upsert_comment_in_store, upsert_issue_in_store,
        EffectiveRepoConfig, GithubComment, GithubIssue, RepoSlug,
    };
    use impromptu_swarm::{
        require_canonical_write_edge_kind, swarm_protected_writes_rules, Swarm,
    };

    assert!(require_canonical_write_edge_kind(Some("reply_to")).is_err());
    assert_eq!(require_canonical_write_edge_kind(Some("replies_to")).unwrap(), "replies_to");

    let cfg = train_test_cfg();
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let alice = Caller::new("human:alice");
    let owner = Caller::new("human:owner");

    // Seed pre-migration legacy `reply_to` + `replies_to` + `parent` edges directly
    // on the unhooked backend before arming `Swarm`'s `store.commit.before` gate.
    let seed = Store::from_backend_unhooked(backend.clone());
    seed.commit_as(
        &alice,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("msg-human-root".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: alice.principal.clone(),
                body: json!({ "body": "Please fix reply edges", "channel": "main" }),
            },
            CommitOp::PutNode {
                id: Some("task-detach-canon".into()),
                tags: vec!["task".into(), "status:todo".into(), "channel:main".into()],
                owner: alice.principal.clone(),
                body: json!({
                    "title": "Fix reply edges",
                    "status": "todo",
                    "channel": "main",
                    "thread_id": "msg-human-root",
                }),
            },
            CommitOp::PutNode {
                id: Some("msg-detach-reply".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: alice.principal.clone(),
                body: json!({
                    "body": "Plan note",
                    "node_id": "task-detach-canon",
                    "thread_id": "msg-human-root",
                    "reply_to": "msg-human-root",
                    "channel": "main",
                }),
            },
            CommitOp::PutEdge {
                actor: alice.principal.clone(),
                src: "msg-detach-reply".into(),
                dst: Handle::Node("task-detach-canon".into()),
                kind: Some("about".into()),
            },
            CommitOp::PutEdge {
                actor: alice.principal.clone(),
                src: "msg-detach-reply".into(),
                dst: Handle::Node("msg-human-root".into()),
                kind: Some("reply_to".into()),
            },
            CommitOp::PutEdge {
                actor: alice.principal.clone(),
                src: "msg-detach-reply".into(),
                dst: Handle::Node("msg-human-root".into()),
                kind: Some("replies_to".into()),
            },
            CommitOp::PutEdge {
                actor: alice.principal.clone(),
                src: "msg-detach-reply".into(),
                dst: Handle::Node("msg-human-root".into()),
                kind: Some("parent".into()),
            },
        ],
    )
    .unwrap();

    let mut hooks_ctx = Context::new();
    hooks_ctx
        .install(&ProtectedWrites::default().with_rules(swarm_protected_writes_rules()))
        .unwrap();
    hooks_ctx.install(&Swarm::default()).unwrap();
    hooks_ctx.install(&LandingGate::new(cfg.clone())).unwrap();
    let hooks = StoreHooks::new("default", backend.clone(), hooks_ctx).unwrap();
    let store = Store::from_backend_unhooked(backend).with_hooks(hooks);

    // Confirm live `Swarm` `store.commit.before` vetoes retired `reply_to` PutEdge writes.
    let veto = store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutEdge {
                actor: alice.principal.clone(),
                src: "msg-detach-reply".into(),
                dst: Handle::Node("msg-human-root".into()),
                kind: Some("reply_to".into()),
            }],
        )
        .expect_err("Swarm before-commit hook must veto retired reply_to edge");
    assert!(veto.to_string().contains("legacy edge kind 'reply_to' is retired"), "got {veto}");

    // 1. `sync_store_channel` deletes stale legacy `reply_to`/`replies_to`/`parent` edges
    //    and writes a canonical `replies_to` edge while preserving `body.reply_to`.
    sync_store_channel(&store, &human_caller(), &FlywheelConfig::default(), &ChannelSyncReq::default())
        .expect("sync_store_channel must pass Swarm before-commit hook");
    assert!(
        store.edge_list(Some("msg-detach-reply"), Some("node:msg-human-root")).unwrap().is_empty(),
        "stale legacy reply edges to human root must still be deleted"
    );
    let det_root = task_root_message_id("task-detach-canon");
    let det_edges =
        store.edge_list(Some("msg-detach-reply"), Some(&format!("node:{det_root}"))).unwrap();
    assert_eq!(det_edges.len(), 1);
    assert_eq!(det_edges[0].kind, "replies_to");
    let det_msg = store.node_get("msg-detach-reply").unwrap().unwrap();
    assert_eq!(det_msg.body["reply_to"], json!(det_root));

    // 2. `build_cleanup_reply_commit` writes a canonical `replies_to` edge + `body.reply_to`.
    let det_task = store.node_get("task-detach-canon").unwrap().unwrap();
    let report = CleanupReport {
        reaped_workers: vec!["worker-task-detach-canon".into()],
        ..Default::default()
    };
    let cleanup = build_cleanup_reply_commit(&det_task, &det_root, &report, None, &owner.principal, 5_000)
        .unwrap()
        .expect("cleanup reply commit");
    store
        .commit_as(&owner, &cleanup.preconditions, &cleanup.ops)
        .expect("cleanup reply commit must pass Swarm before-commit hook");
    let cleanup_id = impromptu_flywheel::cleanup_reply_message_id(&det_task.id, &report);
    let cleanup_edges =
        store.edge_list(Some(&cleanup_id), Some(&format!("node:{det_root}"))).unwrap();
    assert_eq!(cleanup_edges.len(), 1);
    assert_eq!(cleanup_edges[0].kind, "replies_to");
    assert_eq!(store.node_get(&cleanup_id).unwrap().unwrap().body["reply_to"], json!(det_root));

    // 3. `PromoteTrain::run_promote_once` closes a task with `thread_id` and posts its
    //    promotion note using canonical `replies_to` (no veto on `append_task_note_ops`).
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("fw-thread-t-promo".into()),
                tags: vec!["message".into(), FLYWHEEL_CHANNEL_TAG.into()],
                body: json!({ "body": "[task] t-promo", "channel": FLYWHEEL_CHANNEL }),
                expected_version: None,
            },
        )
        .unwrap();
    let reviewer = Caller::new("agent:reviewer-1");
    store
        .edge_put_kind(&reviewer, "agent:reviewer-1", &Handle::Node("t-promo".into()), "approves")
        .unwrap();
    put_flywheel_task(
        &store,
        "t-promo",
        FLYWHEEL_CHANNEL,
        "approved",
        &[],
        json!({
            "submitted_cl": 501,
            "thread_id": "fw-thread-t-promo",
            "file_scopes": ["plugins/flywheel/**"],
        }),
    );
    let harness = MockTrainHarness::new();
    let train = PromoteTrain::with_runners(
        store.clone(),
        owner.clone(),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness,
    );
    let outcome = train
        .run_promote_once()
        .await
        .expect("PromoteTrain closeout note must pass Swarm before-commit hook");
    assert_eq!(
        outcome,
        PromoteStepOutcome::Promoted {
            target_rev: 501,
            max_binary_cl: 501,
            tier: BatchTier::Binary,
            closed_tasks: vec!["t-promo".into()],
        }
    );
    assert!(store.node_get("t-promo").unwrap().unwrap().has_tag("status:done"));
    let promo_edges = store.edge_list(None, Some("node:fw-thread-t-promo")).unwrap();
    assert_eq!(promo_edges.len(), 1);
    assert_eq!(promo_edges[0].kind, "replies_to");

    // 4. `plugins/github` `upsert_comment_in_store` writes a canonical `replies_to` edge.
    let gh_cfg = EffectiveRepoConfig {
        slug: RepoSlug { owner: "octo".into(), repo: "impromptu".into() },
        enabled: true,
        api_base: "https://api.github.com".into(),
        poll_interval_secs: 60,
        token_env: "GITHUB_TOKEN".into(),
        token_file: None,
        allow_unauthenticated_read: false,
        public_safe: true,
        trusted_authors: vec!["octo".into()],
        trust_collaborators: false,
        labels: vec![],
        allowed_issue_labels: vec![],
        state: Default::default(),
        include_pull_requests: false,
        bot_login: Some("octo".into()),
        max_pages_per_poll: 1,
        blocked_hosts: vec![],
        blocked_patterns: vec![],
    };
    let issue: GithubIssue = serde_json::from_value(json!({
        "id": 1,
        "number": 1,
        "state": "open",
        "title": "Issue 1",
        "body": "body",
        "user": { "login": "octo" },
        "author_association": "OWNER",
        "labels": [],
        "comments": 1,
        "html_url": "https://github.com/octo/impromptu/issues/1",
        "created_at": "2026-12-22T00:00:00Z",
        "updated_at": "2026-12-22T00:00:00Z",
    }))
    .unwrap();
    let comment: GithubComment = serde_json::from_value(json!({
        "id": 101,
        "body": "Comment 101",
        "user": { "login": "octo" },
        "author_association": "OWNER",
        "html_url": "https://github.com/octo/impromptu/issues/1#issuecomment-101",
        "created_at": "2026-12-22T00:01:00Z",
        "updated_at": "2026-12-22T00:01:00Z",
    }))
    .unwrap();
    upsert_issue_in_store(&store, &owner, &gh_cfg, &issue).unwrap();
    upsert_comment_in_store(&store, &owner, &gh_cfg, 1, &comment, None)
        .expect("upsert_comment_in_store must pass Swarm before-commit hook");
    let cid = comment_node_id(&gh_cfg.slug, 101);
    let iid = issue_node_id(&gh_cfg.slug, 1);
    let gh_edges = store.edge_list(Some(&cid), Some(&format!("node:{iid}"))).unwrap();
    assert_eq!(gh_edges.len(), 1);
    assert_eq!(gh_edges[0].kind, "replies_to");
    assert!(store.edge_list_kind(None, None, Some("reply_to")).unwrap().is_empty());
}

struct CommitVetoPlugin {
    veto_messages: bool,
    veto_task_ids: BTreeSet<String>,
}

impl impromptu_core::Plugin for CommitVetoPlugin {
    fn name(&self) -> &str {
        "test-commit-veto"
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        let veto_messages = self.veto_messages;
        let veto_task_ids = self.veto_task_ids.clone();
        ctx.func(impromptu_core::annotate_contract(
            impromptu_core::Func::on(
                "test-commit-veto",
                [impromptu_store::EVENT_STORE_COMMIT_BEFORE],
                move |inp: impromptu_core::Input, _state: Option<impromptu_core::StateFn>| {
                    let veto_ids = veto_task_ids.clone();
                    async move {
                        if let Some(ops) = inp.event.payload.get("ops").and_then(Value::as_array) {
                            for op in ops {
                                if veto_messages {
                                    if let Some(put) = op.get("PutNode") {
                                        if put.get("tags").and_then(Value::as_array).is_some_and(
                                            |ts| ts.iter().any(|t| t.as_str() == Some("message")),
                                        ) {
                                            return Err(
                                                "message writes vetoed by channel policy".into()
                                            );
                                        }
                                    }
                                }
                                for key in ["PutNode", "PatchNode", "AddTags", "RemoveTags", "DeleteNode"] {
                                    if let Some(id) = op
                                        .get(key)
                                        .and_then(|inner| inner.get("id"))
                                        .and_then(Value::as_str)
                                    {
                                        if veto_ids.contains(id) {
                                            return Err(format!(
                                                "policy veto on poisoned task '{id}'"
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                        Ok(impromptu_core::Output::default())
                    }
                },
            ),
            "Test veto hook for message writes and specific poisoned task IDs.",
            &[],
            &[],
            &[],
            &["store"],
        ));
        Ok(())
    }
}

#[tokio::test]
async fn merge_train_peels_and_lands_siblings_with_dangling_or_deleted_thread_id() {
    let mut cfg = train_test_cfg();
    cfg.require_submitted_on_done = true;
    cfg.require_dev_gate = Some(true);
    let store = store_with_flywheel(cfg.clone());
    let caller = Caller::new("human:owner");

    // Create and then delete a root thread message to exercise soft-deleted `thread_id` targets
    // alongside completely nonexistent `thread_id` targets (exact live `task-238` / `task-253`
    // reproduction where `edge replies_to endpoint not found` wedged 1,285 batches).
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("msg-deleted-root".into()),
                tags: vec!["message".into(), "channel:impromptu".into()],
                body: json!({ "body": "old root", "author": "owner" }),
                expected_version: None,
            },
        )
        .unwrap();
    store.node_delete(&caller, "msg-deleted-root", None).unwrap();

    // Task A: dangling `thread_id`, conflicts during `try_stack_candidate`.
    put_flywheel_task(
        &store,
        "t-dangling-stack",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_cl": "1001",
            "thread_id": "msg-nonexistent-root",
            "channel": "impromptu",
            "file_scopes": ["plugins/a/**"],
        }),
    );
    // Task B: soft-deleted `thread_id`, fails combined verification and is isolated by bisection.
    put_flywheel_task(
        &store,
        "t-deleted-verify",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_cl": "1002",
            "thread_id": "msg-deleted-root",
            "channel": "impromptu",
            "file_scopes": ["plugins/b/**"],
        }),
    );
    // Task C: dangling `thread_id`, clean CL -> stacks, verifies, submits, and promotes to done.
    put_flywheel_task(
        &store,
        "t-dangling-clean",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_cl": "1003",
            "thread_id": "msg-nonexistent-close",
            "channel": "impromptu",
            "file_scopes": ["plugins/c/**"],
        }),
    );

    let harness = MockTrainHarness::new();
    harness.submit_results.lock().unwrap().insert(
        "t-dangling-clean".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 2003,
            receipt: json!({ "submitted_cl": 2003 }),
        },
    );
    harness.diff_result.lock().unwrap().insert(
        (0, 2003),
        DiffRangeResult {
            files: vec![RepoChangedFile::new("plugins/c/src/lib.rs", false)],
            per_rev: BTreeMap::from([(
                2003,
                vec![RepoChangedFile::new("plugins/c/src/lib.rs", false)],
            )]),
        },
    );

    let int_ops = MockIntegrationOps::new();
    int_ops.stack_outcomes.lock().unwrap().insert(
        "t-dangling-stack".into(),
        StackCandidateOutcome::Conflict {
            conflict_files: vec!["plugins/a/src/lib.rs".into()],
            error: "jj conflict stacking cl/1001".into(),
        },
    );
    *int_ops.failing_task_in_verify.lock().unwrap() = Some("t-deleted-verify".into());

    let train = PromoteTrain::with_runners(
        store.clone(),
        caller,
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    )
    .with_integration_ops(int_ops);

    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(
        rep.conflicts,
        vec![
            "t-dangling-stack".to_string(),
            "t-deleted-verify".to_string(),
        ]
    );
    assert_eq!(rep.submitted, vec![("t-dangling-clean".to_string(), 2003)]);
    assert!(rep.failed.is_empty(), "{rep:?}");

    for peeled_id in ["t-dangling-stack", "t-deleted-verify"] {
        let n = store.node_get(peeled_id).unwrap().unwrap();
        assert!(n.tags.iter().any(|t| t == "status:in_progress"), "{n:?}");
        assert!(!n.tags.iter().any(|t| t == "status:approved"), "{n:?}");
        assert!(n.body["last_submit_error"].as_str().is_some(), "{n:?}");
    }

    let clean = store.node_get("t-dangling-clean").unwrap().unwrap();
    assert_eq!(clean.body["submitted_cl"], json!(2003));
    assert_eq!(clean.body["submitted_change"], json!(2003));

    let (mt_state, _) = train.load_merge_train_state().unwrap();
    assert!(mt_state.active_prep.is_none(), "{mt_state:?}");
    assert!(mt_state.last_error.is_none(), "{mt_state:?}");
    assert_eq!(mt_state.consecutive_errors, 0);

    // Promote closes `t-dangling-clean` cleanly despite its dangling `thread_id`.
    let prom = train.run_promote_once().await.unwrap();
    assert!(
        matches!(prom, PromoteStepOutcome::Promoted { target_rev: 2003, ref closed_tasks, .. }
            if closed_tasks == &vec!["t-dangling-clean".to_string()]),
        "{prom:?}"
    );
    let closed = store.node_get("t-dangling-clean").unwrap().unwrap();
    assert!(closed.tags.iter().any(|t| t == "status:done"), "{closed:?}");
    assert!(closed.tags.iter().any(|t| t == "dev_verified:2003"), "{closed:?}");

    // Zero stray unthreaded messages were posted to `channel:impromptu`.
    let live_msgs = store
        .node_query(impromptu_store::NodeQuery {
            tags: vec!["message".into()],
            ..Default::default()
        })
        .unwrap();
    assert!(live_msgs.is_empty(), "unexpected orphan messages: {live_msgs:?}");
}

#[tokio::test]
async fn merge_train_decouples_vetoed_thread_note_from_task_transitions() {
    let cfg = train_test_cfg();
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let unhooked = Store::from_backend_unhooked(backend.clone());
    unhooked
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("msg-live-root".into()),
                tags: vec!["message".into(), "channel:impromptu".into()],
                body: json!({ "body": "live root", "author": "owner" }),
                expected_version: None,
            },
        )
        .unwrap();
    let mut hooks_ctx = Context::new();
    hooks_ctx.install(&LandingGate::new(cfg.clone())).unwrap();
    hooks_ctx
        .install(&CommitVetoPlugin {
            veto_messages: true,
            veto_task_ids: BTreeSet::new(),
        })
        .unwrap();
    let hooked = unhooked.with_hooks(StoreHooks::new("default", backend, hooks_ctx).unwrap());

    put_flywheel_task(
        &hooked,
        "t-note-veto-peel",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_cl": "1101",
            "thread_id": "msg-live-root",
            "channel": "impromptu",
            "file_scopes": ["plugins/a/**"],
        }),
    );
    put_flywheel_task(
        &hooked,
        "t-note-veto-land",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_cl": "1102",
            "thread_id": "msg-live-root",
            "channel": "impromptu",
            "file_scopes": ["plugins/b/**"],
        }),
    );

    let harness = MockTrainHarness::new();
    harness.submit_results.lock().unwrap().insert(
        "t-note-veto-land".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 2102,
            receipt: json!({ "submitted_cl": 2102 }),
        },
    );
    harness.diff_result.lock().unwrap().insert(
        (0, 2102),
        DiffRangeResult {
            files: vec![RepoChangedFile::new("README.md", false)],
            per_rev: BTreeMap::from([(2102, vec![RepoChangedFile::new("README.md", false)])]),
        },
    );
    let int_ops = MockIntegrationOps::new();
    int_ops.stack_outcomes.lock().unwrap().insert(
        "t-note-veto-peel".into(),
        StackCandidateOutcome::Conflict {
            conflict_files: vec!["plugins/a/lib.rs".into()],
            error: "conflict".into(),
        },
    );

    let train = PromoteTrain::with_runners(
        hooked.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    )
    .with_integration_ops(int_ops);

    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(rep.conflicts, vec!["t-note-veto-peel".to_string()]);
    assert_eq!(rep.submitted, vec![("t-note-veto-land".to_string(), 2102)]);

    let peeled = hooked.node_get("t-note-veto-peel").unwrap().unwrap();
    assert!(peeled.tags.iter().any(|t| t == "status:in_progress"));

    let prom = train.run_promote_once().await.unwrap();
    assert!(matches!(prom, PromoteStepOutcome::Promoted { target_rev: 2102, .. }), "{prom:?}");
    let done = hooked.node_get("t-note-veto-land").unwrap().unwrap();
    assert!(done.tags.iter().any(|t| t == "status:done"));
    // Prove the message veto hook actually fired on both peel and close notes without blocking either.
    let msgs = hooked
        .node_query(impromptu_store::NodeQuery {
            tags: vec!["message".into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(msgs.len(), 1, "only msg-live-root should exist: {msgs:?}");
    assert_eq!(msgs[0].id, "msg-live-root");
}

#[tokio::test]
async fn merge_train_isolates_poison_candidate_commit_without_wedging_or_churning() {
    let mut cfg = train_test_cfg();
    cfg.landing.retry_backoff_ms = 60_000;
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let unhooked = Store::from_backend_unhooked(backend.clone());
    put_flywheel_task(
        &unhooked,
        "t-poison",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "1201", "file_scopes": ["plugins/poison/**"] }),
    );
    put_flywheel_task(
        &unhooked,
        "t-good-1",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "1202", "file_scopes": ["plugins/good1/**"] }),
    );

    let mut hooks_ctx = Context::new();
    hooks_ctx.install(&LandingGate::new(cfg.clone())).unwrap();
    hooks_ctx
        .install(&CommitVetoPlugin {
            veto_messages: false,
            veto_task_ids: BTreeSet::from(["t-poison".to_string()]),
        })
        .unwrap();
    let hooked = unhooked.with_hooks(StoreHooks::new("default", backend, hooks_ctx).unwrap());

    let harness = MockTrainHarness::new();
    harness.submit_results.lock().unwrap().insert(
        "t-good-1".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 2202,
            receipt: json!({ "submitted_cl": 2202 }),
        },
    );
    harness.submit_results.lock().unwrap().insert(
        "t-good-p0".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 2203,
            receipt: json!({ "submitted_cl": 2203 }),
        },
    );

    let int_ops = MockIntegrationOps::new();
    int_ops.stack_outcomes.lock().unwrap().insert(
        "t-poison".into(),
        StackCandidateOutcome::Conflict {
            conflict_files: vec!["plugins/poison/lib.rs".into()],
            error: "poison conflict".into(),
        },
    );

    let train = PromoteTrain::with_runners(
        hooked.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    )
    .with_integration_ops(int_ops.clone());

    // Batch #1: `t-poison` peel is vetoed, yet `t-good-1` STILL stacks, verifies, and submits!
    let rep1 = train.run_submit_once().await.unwrap();
    assert_eq!(rep1.failed, vec!["t-poison".to_string()]);
    assert_eq!(rep1.submitted, vec![("t-good-1".to_string(), 2202)]);
    let (mt1, _) = train.load_merge_train_state().unwrap();
    assert!(mt1.active_prep.is_none(), "active_prep must clear: {mt1:?}");
    assert!(
        mt1.last_error.as_deref().is_some_and(|e| e.contains("t-poison")),
        "{mt1:?}"
    );
    assert!(
        mt1.backoff_until_ms.is_none(),
        "isolated poison task must not impose global backoff: {mt1:?}"
    );
    let seq_after_1 = mt1.next_batch_seq;
    let resets_after_1 = int_ops.reset_calls.lock().unwrap().len();

    // Immediate retry with no new tasks: `t-poison` is cooled down -> zero batch_id churn!
    let rep2 = train.run_submit_once().await.unwrap();
    assert_eq!(rep2, impromptu_flywheel::promote_train::SubmitRunReport::default());
    let (mt2, _) = train.load_merge_train_state().unwrap();
    assert_eq!(mt2.next_batch_seq, seq_after_1, "batch_id must not churn on cooled-down task");
    assert_eq!(int_ops.reset_calls.lock().unwrap().len(), resets_after_1);

    // Newly arrived P0 task lands IMMEDIATELY without waiting on `t-poison`'s cooldown!
    put_flywheel_task(
        &hooked,
        "t-good-p0",
        "imp::flywheel",
        "approved",
        &["priority:p0"],
        json!({ "pending_cl": "1203", "priority": 0, "file_scopes": ["plugins/good2/**"] }),
    );
    let rep3 = train.run_submit_once().await.unwrap();
    assert_eq!(rep3.submitted, vec![("t-good-p0".to_string(), 2203)]);
    assert!(rep3.failed.is_empty(), "t-poison must remain cooled down: {rep3:?}");
    let (mt3, _) = train.load_merge_train_state().unwrap();
    assert!(mt3.active_prep.is_none());
    assert!(mt3.last_error.is_none(), "clean batch clears prior warning: {mt3:?}");
}

#[tokio::test]
async fn merge_train_global_failure_clears_active_prep_and_enforces_durable_backoff() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct FlakyPrepareOps {
        calls: AtomicUsize,
        fail_next: std::sync::atomic::AtomicBool,
        resolved_head: u64,
        observed_prep_base_on_stack: Mutex<Option<Option<u64>>>,
        store: Store,
    }

    impl IntegrationWorkspaceOps for FlakyPrepareOps {
        fn reset_and_prepare<'a>(
            &'a self,
            _base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<IntegrationPrepReceipt, String>>
        {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if self.fail_next.load(Ordering::SeqCst) {
                    return Err("integration workspace sync temporary outage".into());
                }
                Ok(IntegrationPrepReceipt {
                    workspace_root: PathBuf::from("/tmp/mock_ws"),
                    base_rev: Some(self.resolved_head),
                })
            })
        }

        fn prepare_candidate_disjoint<'a>(
            &'a self,
            _task: &'a Node,
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<CandidatePrepOutcome, String>>
        {
            Box::pin(async move { Ok(CandidatePrepOutcome::Ready) })
        }

        fn try_stack_candidate<'a>(
            &'a self,
            task: &'a Node,
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<StackCandidateOutcome, String>>
        {
            Box::pin(async move {
                let state_id = format!("state:human:owner:{STATE_MERGE_TRAIN_KEY}");
                let base = self
                    .store
                    .node_get(&state_id)
                    .unwrap()
                    .and_then(|n| n.body["active_prep"]["base_rev"].as_u64());
                *self.observed_prep_base_on_stack.lock().unwrap() = Some(base);
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: vec!["plugins/x/lib.rs".into()],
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
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<VerifyStackOutcome, String>>
        {
            Box::pin(async move {
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["mock".into()],
                    duration_ms: 1,
                })
            })
        }

        fn check_head_and_rebase<'a>(
            &'a self,
            base_rev: Option<u64>,
            _stacked: &'a [&'a Node],
            _touched: &'a [String],
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<HeadRebaseOutcome, String>>
        {
            Box::pin(async move {
                Ok(HeadRebaseOutcome::FastForward {
                    head_rev: base_rev.unwrap_or(self.resolved_head),
                })
            })
        }
    }

    let mut cfg = train_test_cfg();
    cfg.landing.retry_backoff_ms = 60_000;
    let store = store_with_flywheel(cfg.clone());

    // Seed old `last_promoted_rev = 100` while real `@HEAD` is `950`.
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(format!("state:human:owner:{STATE_PROMOTE_TRAIN_KEY}")),
                tags: vec!["state".into(), "flywheel".into()],
                body: serde_json::to_value(PromoteTrainState {
                    last_promoted_rev: 100,
                    ..Default::default()
                })
                .unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    put_flywheel_task(
        &store,
        "t-backoff",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "951", "file_scopes": ["plugins/x/**"] }),
    );

    let harness = MockTrainHarness::new();
    harness.submit_results.lock().unwrap().insert(
        "t-backoff".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 952,
            receipt: json!({ "submitted_cl": 952 }),
        },
    );
    let ops = Arc::new(FlakyPrepareOps {
        calls: AtomicUsize::new(0),
        fail_next: std::sync::atomic::AtomicBool::new(true),
        resolved_head: 950,
        observed_prep_base_on_stack: Mutex::new(None),
        store: store.clone(),
    });
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    )
    .with_integration_ops(ops.clone());

    let err = train.run_submit_once().await.unwrap_err();
    assert!(err.contains("temporary outage"), "{err}");
    assert_eq!(ops.calls.load(Ordering::SeqCst), 1);

    let (failed_state, ver) = train.load_merge_train_state().unwrap();
    assert!(failed_state.active_prep.is_none(), "active_prep must clear on Err");
    assert_eq!(failed_state.consecutive_errors, 1);
    assert_eq!(failed_state.last_error_phase.as_deref(), Some("assembling"));
    assert!(failed_state.backoff_until_ms.is_some());
    let seq_after_fail = failed_state.next_batch_seq;

    // During backoff window: zero workspace calls, zero batch_id increments (even across a fresh
    // PromoteTrain instance reading durable Store state!).
    let noop = train.run_submit_once().await.unwrap();
    assert_eq!(noop, impromptu_flywheel::promote_train::SubmitRunReport::default());
    assert_eq!(ops.calls.load(Ordering::SeqCst), 1);
    assert_eq!(train.load_merge_train_state().unwrap().0.next_batch_seq, seq_after_fail);

    // Expire backoff and heal workspace -> refreshes `active_prep.base_rev` to 950 and clears error!
    let mut expired = failed_state;
    expired.backoff_until_ms = Some(0);
    train.save_merge_train_state(&expired, ver).unwrap();
    ops.fail_next.store(false, Ordering::SeqCst);

    let ok = train.run_submit_once().await.unwrap();
    assert_eq!(ok.submitted, vec![("t-backoff".to_string(), 952)]);
    assert_eq!(
        *ops.observed_prep_base_on_stack.lock().unwrap(),
        Some(Some(950)),
        "active_prep.base_rev must refresh to resolved @HEAD (950), not stay stuck at 100"
    );
    let (healed, _) = train.load_merge_train_state().unwrap();
    assert!(healed.active_prep.is_none());
    assert_eq!(healed.consecutive_errors, 0);
    assert!(healed.last_error.is_none());
    assert!(healed.backoff_until_ms.is_none());
}

#[tokio::test]
async fn merge_train_promote_train_and_landing_gate_support_canonical_change_fields() {
    let mut cfg = train_test_cfg();
    cfg.require_submitted_on_done = true;
    cfg.require_dev_gate = Some(true);
    let store = store_with_flywheel(cfg.clone());
    let caller = Caller::new("human:owner");

    // 1. Task with ONLY `pending_change` (no legacy `pending_cl`) cannot close unsubmitted.
    put_flywheel_task(
        &store,
        "t-canon-pending",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_change": "cl/3001", "file_scopes": ["plugins/canon/**"] }),
    );
    let premature = store.commit_as(
        &caller,
        &[],
        &[
            CommitOp::RemoveTags {
                id: "t-canon-pending".into(),
                tags: vec!["status:approved".into()],
                actor: caller.principal.clone(),
            },
            CommitOp::AddTags {
                id: "t-canon-pending".into(),
                tags: vec!["status:done".into()],
                actor: caller.principal.clone(),
            },
            CommitOp::PatchNode {
                id: "t-canon-pending".into(),
                patch: json!({ "status": "done" }),
                actor: caller.principal.clone(),
            },
        ],
    );
    assert!(premature.is_err(), "LandingGate must block unsubmitted pending_change");

    // 2. Task with malformed `pending_change: false` (no `pending_cl`) also fails closed on done.
    put_flywheel_task(
        &store,
        "t-canon-malformed",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_change": false, "file_scopes": ["plugins/bad/**"] }),
    );
    let bad_close = store.commit_as(
        &caller,
        &[],
        &[
            CommitOp::AddTags {
                id: "t-canon-malformed".into(),
                tags: vec!["status:done".into()],
                actor: caller.principal.clone(),
            },
            CommitOp::PatchNode {
                id: "t-canon-malformed".into(),
                patch: json!({ "status": "done" }),
                actor: caller.principal.clone(),
            },
        ],
    );
    assert!(bad_close.is_err(), "LandingGate must fail closed on malformed pending_change");

    // 3. Task with ONLY `submitted_change` (no legacy `submitted_cl`) skips Lane 1 and promotes on Lane 2.
    put_flywheel_task(
        &store,
        "t-canon-submitted",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_change": "3000",
            "submitted_change": 4000,
            "file_scopes": ["plugins/sub/**"],
        }),
    );

    let harness = MockTrainHarness::new();
    harness.submit_results.lock().unwrap().insert(
        "t-canon-pending".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 4001,
            receipt: json!({ "submitted_cl": 4001 }),
        },
    );
    harness.diff_result.lock().unwrap().insert(
        (0, 4001),
        DiffRangeResult {
            files: vec![
                RepoChangedFile::new("plugins/sub/lib.rs", false),
                RepoChangedFile::new("plugins/canon/lib.rs", false),
            ],
            per_rev: BTreeMap::from([
                (4000, vec![RepoChangedFile::new("plugins/sub/lib.rs", false)]),
                (4001, vec![RepoChangedFile::new("plugins/canon/lib.rs", false)]),
            ]),
        },
    );

    let int_ops = MockIntegrationOps::new();
    let train = PromoteTrain::with_runners(
        store.clone(),
        caller,
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    )
    .with_integration_ops(int_ops);

    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(rep.submitted, vec![("t-canon-pending".to_string(), 4001)]);
    assert_eq!(
        harness.submit_calls.lock().unwrap().as_slice(),
        &["t-canon-pending".to_string()],
        "already-submitted `submitted_change` task must not be re-submitted"
    );

    let prom = train.run_promote_once().await.unwrap();
    assert!(
        matches!(
            prom,
            PromoteStepOutcome::Promoted {
                target_rev: 4001,
                ref closed_tasks,
                ..
            } if closed_tasks == &vec![
                "t-canon-submitted".to_string(),
                "t-canon-pending".to_string(),
            ]
        ),
        "{prom:?}"
    );

    for (tid, expected_cl) in [("t-canon-submitted", 4000u64), ("t-canon-pending", 4001u64)] {
        let n = store.node_get(tid).unwrap().unwrap();
        assert!(n.tags.iter().any(|t| t == "status:done"), "{n:?}");
        assert_eq!(n.body["submitted_change"], json!(expected_cl), "{n:?}");
        assert_eq!(n.body["submitted_cl"], json!(expected_cl), "{n:?}");
        assert!(n.body.get("pending_change").is_none_or(Value::is_null), "{n:?}");
        assert!(n.body.get("pending_cl").is_none_or(Value::is_null), "{n:?}");
    }
}

type FullVerifyLog = Vec<(Option<u64>, Vec<String>)>;
type SingleCheckLog = Vec<(Option<u64>, String, Vec<String>)>;

#[derive(Clone)]
struct BaselineLabOps {
    head_rev: Arc<std::sync::Mutex<u64>>,
    /// When `Some((check, err))`, `check` fails on `base_rev <= red_through_rev` unless one of
    /// `repair_tasks` is present in `stacked`.
    red_gate: Arc<std::sync::Mutex<Option<(u64, String, String)>>>,
    repair_tasks: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    /// Per-task `(check, err)` failures independent of baseline health.
    culprit_tasks: Arc<std::sync::Mutex<std::collections::BTreeMap<String, (String, String)>>>,
    /// When `Some(max_ok)`, `verify_merged_stack` returns a timeout `TempFail` for `stacked.len() > max_ok`.
    timeout_above_len: Arc<std::sync::Mutex<Option<usize>>>,
    /// One-shot `TempFail` errors returned on the next `verify_merged_stack` call.
    queued_tempfails: Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
    /// Optional hook invoked right before the clean-baseline `verify_stack_check` probe (`stacked.is_empty()`).
    on_clean_probe_prepare: Arc<std::sync::Mutex<Option<u64>>>,
    full_verify_calls: Arc<std::sync::Mutex<FullVerifyLog>>,
    single_check_calls: Arc<std::sync::Mutex<SingleCheckLog>>,
}

impl BaselineLabOps {
    fn new(head_rev: u64) -> Self {
        Self {
            head_rev: Arc::new(std::sync::Mutex::new(head_rev)),
            red_gate: Arc::new(std::sync::Mutex::new(None)),
            repair_tasks: Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new())),
            culprit_tasks: Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new())),
            timeout_above_len: Arc::new(std::sync::Mutex::new(None)),
            queued_tempfails: Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new())),
            on_clean_probe_prepare: Arc::new(std::sync::Mutex::new(None)),
            full_verify_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            single_check_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    fn into_arc(self) -> Arc<dyn impromptu_flywheel::IntegrationWorkspaceOps> {
        Arc::new(self)
    }

    fn eval_check(&self, base_rev: Option<u64>, ids: &[String], only: Option<&str>) -> VerifyStackOutcome {
        let matches_filter = |chk: &str| only.is_none_or(|target| target == chk);
        let culprits = self.culprit_tasks.lock().unwrap().clone();
        for id in ids {
            if let Some((chk, err)) = culprits.get(id) {
                if matches_filter(chk) {
                    return VerifyStackOutcome::Failed {
                        failing_check: chk.clone(),
                        error: err.clone(),
                    };
                }
            }
        }
        if let Some((red_through, chk, err)) = self.red_gate.lock().unwrap().clone() {
            if matches_filter(&chk) && base_rev.unwrap_or(0) <= red_through {
                let repairs = self.repair_tasks.lock().unwrap();
                let healed = ids.iter().any(|id| repairs.contains(id));
                if !healed {
                    return VerifyStackOutcome::Failed {
                        failing_check: chk,
                        error: err,
                    };
                }
            }
        }
        let checks = match only {
            Some(c) => vec![c.to_string()],
            None => vec!["doctor".into(), "frontend".into(), "rust".into()],
        };
        VerifyStackOutcome::Passed {
            checks,
            duration_ms: 5,
        }
    }
}

impl impromptu_flywheel::IntegrationWorkspaceOps for BaselineLabOps {
    fn reset_and_prepare<'a>(
        &'a self,
        base_rev: Option<u64>,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<
        'a,
        Result<impromptu_flywheel::IntegrationPrepReceipt, String>,
    > {
        Box::pin(async move {
            if base_rev.is_some() {
                if let Some(next_head) = self.on_clean_probe_prepare.lock().unwrap().take() {
                    let mut h = self.head_rev.lock().unwrap();
                    if next_head > *h {
                        *h = next_head;
                    }
                }
            }
            let head = *self.head_rev.lock().unwrap();
            let resolved = base_rev.map_or(head, |floor| head.max(floor));
            Ok(impromptu_flywheel::IntegrationPrepReceipt {
                workspace_root: std::path::PathBuf::from("/tmp/merge-train-baseline-lab"),
                base_rev: Some(resolved),
            })
        })
    }

    fn prepare_candidate_disjoint<'a>(
        &'a self,
        _task: &'a Node,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<
        'a,
        Result<impromptu_flywheel::CandidatePrepOutcome, String>,
    > {
        Box::pin(async { Ok(impromptu_flywheel::CandidatePrepOutcome::Ready) })
    }

    fn try_stack_candidate<'a>(
        &'a self,
        task: &'a Node,
        _prep: &'a impromptu_flywheel::IntegrationPrepReceipt,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<
        'a,
        Result<impromptu_flywheel::StackCandidateOutcome, String>,
    > {
        Box::pin(async move {
            Ok(impromptu_flywheel::StackCandidateOutcome::Merged {
                rev_id: format!("rev-{}", task.id),
                changed_files: vec![format!("plugins/{}/src/lib.rs", task.id)],
            })
        })
    }

    fn verify_merged_stack<'a>(
        &'a self,
        prep: &'a impromptu_flywheel::IntegrationPrepReceipt,
        stacked: &'a [&'a Node],
        _scope: &'a impromptu_flywheel::PreSubmitCheckScope,
        _touched_files: &'a [String],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<VerifyStackOutcome, String>> {
        Box::pin(async move {
            let ids: Vec<String> = stacked.iter().map(|n| n.id.clone()).collect();
            self.full_verify_calls
                .lock()
                .unwrap()
                .push((prep.base_rev, ids.clone()));
            if let Some(err) = self.queued_tempfails.lock().unwrap().pop_front() {
                return Ok(VerifyStackOutcome::TempFail {
                    error: err,
                    timed_out: false,
                });
            }
            if let Some(max_ok) = *self.timeout_above_len.lock().unwrap() {
                if ids.len() > max_ok {
                    return Ok(VerifyStackOutcome::TempFail {
                        error: format!("verify_2: verify_2 timed out after 300s (stack={})", ids.len()),
                        timed_out: true,
                    });
                }
            }
            Ok(self.eval_check(prep.base_rev, &ids, None))
        })
    }

    fn verify_stack_check<'a>(
        &'a self,
        prep: &'a impromptu_flywheel::IntegrationPrepReceipt,
        stacked: &'a [&'a Node],
        _scope: &'a impromptu_flywheel::PreSubmitCheckScope,
        _touched_files: &'a [String],
        check: &'a str,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<VerifyStackOutcome, String>> {
        Box::pin(async move {
            let ids: Vec<String> = stacked.iter().map(|n| n.id.clone()).collect();
            self.single_check_calls
                .lock()
                .unwrap()
                .push((prep.base_rev, check.to_string(), ids.clone()));
            Ok(self.eval_check(prep.base_rev, &ids, Some(check)))
        })
    }

    fn check_head_and_rebase<'a>(
        &'a self,
        base_rev: Option<u64>,
        _stacked: &'a [&'a Node],
        _touched_files: &'a [String],
        _prep: &'a impromptu_flywheel::IntegrationPrepReceipt,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<
        'a,
        Result<impromptu_flywheel::HeadRebaseOutcome, String>,
    > {
        Box::pin(async move {
            let head = *self.head_rev.lock().unwrap();
            Ok(impromptu_flywheel::HeadRebaseOutcome::FastForward {
                head_rev: base_rev.unwrap_or(head).max(head),
            })
        })
    }
}

#[tokio::test]
async fn merge_train_baseline_red_never_peels_defers_and_p0_repair_unblocks_queue() {
    let mut cfg = train_test_cfg();
    cfg.landing.retry_backoff_ms = 60_000;
    let store = store_with_flywheel(cfg.clone());

    for (idx, id) in ["t-p2-a", "t-p2-b", "t-p2-c"].into_iter().enumerate() {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({
                "pending_change": format!("{}", 1000 + idx),
                "priority": 2,
                "file_scopes": [format!("plugins/{id}/**")],
                "created_at": 1000 + idx as i64,
            }),
        );
    }

    let harness = MockTrainHarness::new();
    for (cl, id) in [
        (101u64, "t-p0-fix"),
        (102, "t-p1-other"),
        (103, "t-p2-a"),
        (104, "t-p2-b"),
        (105, "t-p2-c"),
    ] {
        harness.submit_results.lock().unwrap().insert(
            id.into(),
            SubmitOutcome::Submitted {
                submitted_cl: cl,
                receipt: json!({ "submitted_cl": cl }),
            },
        );
    }

    let ops = BaselineLabOps::new(100);
    *ops.red_gate.lock().unwrap() = Some((
        100,
        "doctor".into(),
        "architecture ratchet check failed: ui_domain_api_loc exceeded baseline".into(),
    ));
    ops.repair_tasks.lock().unwrap().insert("t-p0-fix".into());

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness,
    )
    .with_integration_ops(ops.clone().into_arc());

    // 1. Multi-task batch on red base_rev=100 probes clean base_rev using ONLY `doctor`, records
    //    `baseline_red`, and peels ZERO healthy candidates.
    let rep1 = train.run_submit_once().await.unwrap();
    assert!(rep1.submitted.is_empty() && rep1.conflicts.is_empty() && rep1.failed.is_empty());
    let diag1 = rep1.baseline_red.expect("expected baseline_red diagnostic");
    assert_eq!(diag1.base_rev, Some(100));
    assert_eq!(diag1.failing_check, "doctor");
    assert_eq!(
        diag1.deferred_task_ids,
        vec!["t-p2-a".to_string(), "t-p2-b".to_string(), "t-p2-c".to_string()]
    );
    assert!(
        ops.single_check_calls
            .lock()
            .unwrap()
            .iter()
            .all(|(_, chk, _)| chk == "doctor"),
        "bisect and clean probe must run only the failing check"
    );
    assert!(
        ops.single_check_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(rev, chk, ids)| *rev == Some(100) && chk == "doctor" && ids.is_empty()),
        "clean base_rev=100 probe must run with empty candidate stack"
    );
    for id in ["t-p2-a", "t-p2-b", "t-p2-c"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(n.has_tag("status:approved"), "{id} must remain status:approved");
        assert_eq!(
            n.body
                .get("submit_consecutive_failures")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            0
        );
    }
    let (mt1, _) = train.load_merge_train_state().unwrap();
    assert!(mt1.active_prep.is_none());
    assert_eq!(mt1.baseline_red.as_ref().map(|d| d.base_rev), Some(Some(100)));
    assert!(mt1.backoff_until_ms.is_some());
    let seq1 = mt1.next_batch_seq;

    let events = store.events_since(0, None).unwrap();
    assert!(!events.iter().any(|e| e.kind == EVENT_BATCH_PEELED));
    assert!(events.iter().any(|e| {
        e.payload["action"] == impromptu_flywheel::ACTION_MERGE_TRAIN_BASELINE_RED
            && e.payload["reason"] == impromptu_flywheel::REASON_BASELINE_RED
            && e.payload["failing_check"] == "doctor"
    }));

    // 2. Repeated tick with only already-deferred tasks respects durable backoff (0 batch churn).
    let full_before = ops.full_verify_calls.lock().unwrap().len();
    let rep_idle = train.run_submit_once().await.unwrap();
    assert!(rep_idle.submitted.is_empty() && rep_idle.baseline_red.is_none());
    assert_eq!(ops.full_verify_calls.lock().unwrap().len(), full_before);
    assert_eq!(train.load_merge_train_state().unwrap().0.next_batch_seq, seq1);

    // 3. New non-fixing P1 candidate bypasses backoff, fails doctor, is deferred without peeling,
    //    and preserves all deferred IDs in priority order.
    put_flywheel_task(
        &store,
        "t-p1-other",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_change": "1010",
            "priority": 1,
            "file_scopes": ["plugins/t-p1-other/**"],
            "created_at": 1010,
        }),
    );
    let rep2 = train.run_submit_once().await.unwrap();
    assert!(rep2.conflicts.is_empty() && rep2.submitted.is_empty());
    let diag2 = rep2.baseline_red.expect("new candidate on red base_rev must not peel");
    assert_eq!(
        diag2.deferred_task_ids,
        vec![
            "t-p2-a".to_string(),
            "t-p2-b".to_string(),
            "t-p2-c".to_string(),
            "t-p1-other".to_string(),
        ]
    );
    assert!(store.node_get("t-p1-other").unwrap().unwrap().has_tag("status:approved"));

    // 4. P0 baseline-repair candidate arrives while backoff is active: immediately bypasses
    //    backoff at stack head, heals `doctor` for the full batch in one pass, clears
    //    `baseline_red`, and drains all 5 approved tasks with 0 peels.
    put_flywheel_task(
        &store,
        "t-p0-fix",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_change": "1020",
            "priority": 0,
            "file_scopes": ["plugins/t-p0-fix/**"],
            "created_at": 1020,
        }),
    );
    let rep3 = train.run_submit_once().await.unwrap();
    assert_eq!(
        rep3.submitted,
        vec![
            ("t-p0-fix".to_string(), 101),
            ("t-p1-other".to_string(), 102),
            ("t-p2-a".to_string(), 103),
            ("t-p2-b".to_string(), 104),
            ("t-p2-c".to_string(), 105),
        ]
    );
    assert!(rep3.conflicts.is_empty() && rep3.baseline_red.is_none());
    let (mt3, _) = train.load_merge_train_state().unwrap();
    assert!(mt3.baseline_red.is_none());
    assert!(mt3.last_error.is_none());
    assert!(mt3.backoff_until_ms.is_none());
    assert_eq!(mt3.consecutive_errors, 0);
}

#[tokio::test]
async fn merge_train_verify_timeout_shrinks_mega_stack_to_land_p0_and_drains_tail() {
    let mut cfg = train_test_cfg();
    cfg.landing.retry_backoff_ms = 60_000;
    let store = store_with_flywheel(cfg.clone());

    let specs = [
        ("t-p0-fix", 0, 2000i64, 201u64),
        ("t-p1-a", 1, 2001, 202),
        ("t-p1-b", 1, 2002, 203),
        ("t-p2-a", 2, 2003, 204),
        ("t-p2-b", 2, 2004, 205),
    ];
    let harness = MockTrainHarness::new();
    for (id, prio, created, cl) in specs {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({
                "pending_change": format!("{cl}"),
                "priority": prio,
                "file_scopes": [format!("plugins/{id}/**")],
                "created_at": created,
            }),
        );
        harness.submit_results.lock().unwrap().insert(
            id.into(),
            SubmitOutcome::Submitted {
                submitted_cl: cl,
                receipt: json!({ "submitted_cl": cl }),
            },
        );
    }

    let ops = BaselineLabOps::new(200);
    *ops.red_gate.lock().unwrap() = Some((200, "doctor".into(), "ratchet exceeded".into()));
    ops.repair_tasks.lock().unwrap().insert("t-p0-fix".into());
    *ops.timeout_above_len.lock().unwrap() = Some(2);

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness,
    )
    .with_integration_ops(ops.clone().into_arc());

    // Batch 1: 5-task stack hits verify timeout -> shrinks to leading [t-p0-fix, t-p1-a],
    // submits P0 repair + t-p1-a, and leaves the 3 shed tasks untouched (no retry cooldown).
    let r1 = train.run_submit_once().await.unwrap();
    assert_eq!(
        r1.submitted,
        vec![("t-p0-fix".to_string(), 201), ("t-p1-a".to_string(), 202)]
    );
    assert!(r1.tempfails.is_empty() && r1.conflicts.is_empty());
    for id in ["t-p1-b", "t-p2-a", "t-p2-b"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(n.has_tag("status:approved"));
        assert!(n.body.get("submit_next_retry_at_ms").is_none(), "shed task {id} must not be penalized");
    }
    let events = store.events_since(0, None).unwrap();
    assert!(events.iter().any(|e| {
        e.payload["action"] == impromptu_flywheel::ACTION_MERGE_TRAIN_SHRUNK
            && e.payload["kept_task_ids"] == json!(["t-p0-fix", "t-p1-a"])
    }));

    // Batch 2 & 3: remaining 3 tasks shrink 3 -> 1 [t-p1-b], then submit [t-p2-a, t-p2-b].
    *ops.head_rev.lock().unwrap() = 202;
    let r2 = train.run_submit_once().await.unwrap();
    assert_eq!(r2.submitted, vec![("t-p1-b".to_string(), 203)]);
    let r3 = train.run_submit_once().await.unwrap();
    assert_eq!(r3.submitted, vec![("t-p2-a".to_string(), 204), ("t-p2-b".to_string(), 205)]);
}

#[tokio::test]
async fn merge_train_holds_p2_for_first_imminent_p0_retry_without_starving_on_chronic_tempfail() {
    let mut cfg = train_test_cfg();
    cfg.landing.retry_backoff_ms = 20_000;
    let store = store_with_flywheel(cfg.clone());

    put_flywheel_task(
        &store,
        "t-p0",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_change": "301", "priority": 0, "file_scopes": ["plugins/p0/**"], "created_at": 1 }),
    );
    let harness = MockTrainHarness::new();
    for (id, cl) in [("t-p0", 301u64), ("t-p2", 302)] {
        harness.submit_results.lock().unwrap().insert(
            id.into(),
            SubmitOutcome::Submitted {
                submitted_cl: cl,
                receipt: json!({ "submitted_cl": cl }),
            },
        );
    }
    let ops = BaselineLabOps::new(300);
    ops.queued_tempfails
        .lock()
        .unwrap()
        .push_back("transient runner unavailable".into());
    ops.queued_tempfails
        .lock()
        .unwrap()
        .push_back("transient runner unavailable again".into());

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness,
    )
    .with_integration_ops(ops.clone().into_arc());

    // First P0 tempfail sets 1x retry_backoff_ms (20s).
    let r1 = train.run_submit_once().await.unwrap();
    assert_eq!(r1.tempfails, vec!["t-p0".to_string()]);
    let p0_after_1 = store.node_get("t-p0").unwrap().unwrap();
    let retry1 = p0_after_1.body["submit_next_retry_at_ms"].as_i64().unwrap();

    // Newly approved P2 arrives during P0's first short retry window -> held so P0 is not inverted.
    put_flywheel_task(
        &store,
        "t-p2",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_change": "302", "priority": 2, "file_scopes": ["plugins/p2/**"], "created_at": 2 }),
    );
    let r_held = train.run_submit_once().await.unwrap();
    assert!(r_held.submitted.is_empty() && r_held.tempfails.is_empty());

    // Expire P0's first retry window and trigger a 2nd consecutive tempfail on P0 (solo by gating P2 briefly).
    let now = store.now_ms();
    store
        .commit(&[], &[
            CommitOp::PatchNode {
                id: "t-p0".into(),
                patch: json!({ "submit_next_retry_at_ms": now - 1 }),
                actor: "human:owner".into(),
            },
            CommitOp::PatchNode {
                id: "t-p2".into(),
                patch: json!({ "submit_next_retry_at_ms": now + 60_000 }),
                actor: "human:owner".into(),
            },
        ])
        .unwrap();
    let r2 = train.run_submit_once().await.unwrap();
    assert_eq!(r2.tempfails, vec!["t-p0".to_string()]);
    let retry2 = store.node_get("t-p0").unwrap().unwrap().body["submit_next_retry_at_ms"]
        .as_i64()
        .unwrap();
    assert!(
        retry2 - store.now_ms() > 25_000,
        "2nd consecutive TempFail must back off exponentially (2x=40s): retry1={retry1}, retry2={retry2}"
    );

    // Ready P2 is no longer held behind a 2x-tempfailing P0 and lands cleanly.
    store
        .commit(&[], &[CommitOp::PatchNode {
            id: "t-p2".into(),
            patch: json!({ "submit_next_retry_at_ms": store.now_ms() - 1 }),
            actor: "human:owner".into(),
        }])
        .unwrap();
    let r3 = train.run_submit_once().await.unwrap();
    assert_eq!(r3.submitted, vec![("t-p2".to_string(), 302)]);

    // Once P0's retry window elapses, P0 lands cleanly too.
    store
        .commit(&[], &[CommitOp::PatchNode {
            id: "t-p0".into(),
            patch: json!({ "submit_next_retry_at_ms": store.now_ms() - 1 }),
            actor: "human:owner".into(),
        }])
        .unwrap();
    let r4 = train.run_submit_once().await.unwrap();
    assert_eq!(r4.submitted, vec![("t-p0".to_string(), 301)]);
}

#[tokio::test]
async fn merge_train_distinguishes_index0_culprit_advanced_base_and_stacked_p0_rescue() {
    // Case A: green base_rev + real index-0 culprit peels ONLY index 0 and submits index 1.
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());
    for (id, prio, cl) in [("t-bad0", 1, 401u64), ("t-ok1", 1, 402)] {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({ "pending_change": format!("{cl}"), "priority": prio, "file_scopes": [format!("plugins/{id}/**")], "created_at": cl }),
        );
    }
    let harness = MockTrainHarness::new();
    for (id, cl) in [("t-bad0", 401u64), ("t-ok1", 402)] {
        harness.submit_results.lock().unwrap().insert(
            id.into(),
            SubmitOutcome::Submitted { submitted_cl: cl, receipt: json!({ "submitted_cl": cl }) },
        );
    }
    let ops = BaselineLabOps::new(400);
    ops.culprit_tasks
        .lock()
        .unwrap()
        .insert("t-bad0".into(), ("rust".into(), "compile error in t-bad0".into()));
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness,
    )
    .with_integration_ops(ops.into_arc());
    let ra = train.run_submit_once().await.unwrap();
    assert_eq!(ra.conflicts, vec!["t-bad0".to_string()]);
    assert_eq!(ra.submitted, vec![("t-ok1".to_string(), 402)]);
    assert!(ra.baseline_red.is_none());
    assert!(store.node_get("t-bad0").unwrap().unwrap().has_tag("status:in_progress"));

    // Case B: base_rev=500 was red during initial verify, but external fix rev 505 landed before
    // the clean probe -> head rechecks green on 505 and the entire stack lands with 0 peels.
    let store_b = store_with_flywheel(cfg.clone());
    let harness_b = MockTrainHarness::new();
    for (id, cl) in [("t-b0", 506u64), ("t-b1", 507)] {
        put_flywheel_task(
            &store_b,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({ "pending_change": format!("{cl}"), "priority": 2, "file_scopes": [format!("plugins/{id}/**")], "created_at": cl }),
        );
        harness_b.submit_results.lock().unwrap().insert(
            id.into(),
            SubmitOutcome::Submitted { submitted_cl: cl, receipt: json!({ "submitted_cl": cl }) },
        );
    }
    let ops_b = BaselineLabOps::new(500);
    *ops_b.red_gate.lock().unwrap() = Some((500, "doctor".into(), "red at 500".into()));
    *ops_b.on_clean_probe_prepare.lock().unwrap() = Some(505);
    let train_b = PromoteTrain::with_runners(
        store_b.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness_b.clone(),
        harness_b,
    )
    .with_integration_ops(ops_b.into_arc());
    let rb = train_b.run_submit_once().await.unwrap();
    assert!(rb.conflicts.is_empty() && rb.baseline_red.is_none());
    assert_eq!(rb.submitted, vec![("t-b0".to_string(), 506), ("t-b1".to_string(), 507)]);

    // Case C: stacked P0 rescue — [t-p0-breaker, t-p0-repair, t-p2-tail] on red base_rev=600:
    // t-p0-breaker independently fails `doctor` while t-p0-repair (at index 1) heals `doctor` solo.
    // MergeTrain rescues and submits t-p0-repair immediately without peeling healthy t-p2-tail.
    let store_c = store_with_flywheel(cfg.clone());
    let harness_c = MockTrainHarness::new();
    for (id, prio, created, cl) in [
        ("t-p0-breaker", 0, 1i64, 601u64),
        ("t-p0-repair", 0, 2, 602),
        ("t-p2-tail", 2, 3, 603),
    ] {
        put_flywheel_task(
            &store_c,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({ "pending_change": format!("{cl}"), "priority": prio, "file_scopes": [format!("plugins/{id}/**")], "created_at": created }),
        );
        harness_c.submit_results.lock().unwrap().insert(
            id.into(),
            SubmitOutcome::Submitted { submitted_cl: cl, receipt: json!({ "submitted_cl": cl }) },
        );
    }
    let ops_c = BaselineLabOps::new(600);
    *ops_c.red_gate.lock().unwrap() = Some((600, "doctor".into(), "red at 600".into()));
    ops_c.repair_tasks.lock().unwrap().insert("t-p0-repair".into());
    ops_c
        .culprit_tasks
        .lock()
        .unwrap()
        .insert("t-p0-breaker".into(), ("doctor".into(), "regresses ratchet".into()));
    let train_c = PromoteTrain::with_runners(
        store_c.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness_c.clone(),
        harness_c,
    )
    .with_integration_ops(ops_c.into_arc());
    let rc = train_c.run_submit_once().await.unwrap();
    assert_eq!(rc.submitted, vec![("t-p0-repair".to_string(), 602)]);
    assert!(rc.conflicts.is_empty() && rc.baseline_red.is_none());
    assert!(store_c.node_get("t-p2-tail").unwrap().unwrap().has_tag("status:approved"));

    // Case D: persistent index-0 culprit that still fails on advanced base_rev (650 -> 655) is
    // peeled cleanly while its healthy sibling lands.
    let store_d = store_with_flywheel(cfg.clone());
    let harness_d = MockTrainHarness::new();
    for (id, cl) in [("t-d0-bad", 656u64), ("t-d1-ok", 657)] {
        put_flywheel_task(
            &store_d,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({ "pending_change": format!("{cl}"), "priority": 1, "file_scopes": [format!("plugins/{id}/**")], "created_at": cl }),
        );
        harness_d.submit_results.lock().unwrap().insert(
            id.into(),
            SubmitOutcome::Submitted { submitted_cl: cl, receipt: json!({ "submitted_cl": cl }) },
        );
    }
    let ops_d = BaselineLabOps::new(650);
    ops_d
        .culprit_tasks
        .lock()
        .unwrap()
        .insert("t-d0-bad".into(), ("doctor".into(), "still broken on 655".into()));
    *ops_d.on_clean_probe_prepare.lock().unwrap() = Some(655);
    let train_d = PromoteTrain::with_runners(
        store_d.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness_d.clone(),
        harness_d,
    )
    .with_integration_ops(ops_d.into_arc());
    let rd = train_d.run_submit_once().await.unwrap();
    assert_eq!(rd.conflicts, vec!["t-d0-bad".to_string()]);
    assert_eq!(rd.submitted, vec![("t-d1-ok".to_string(), 657)]);
    assert!(rd.baseline_red.is_none());

    // Case E: a deferred P0 candidate whose author pushes an updated pending_change (bumping
    // `updated_at > detected_at_ms`) bypasses baseline_red backoff and gets a fresh solo probe.
    let mut cfg_e = cfg;
    cfg_e.landing.retry_backoff_ms = 60_000;
    let store_e = store_with_flywheel(cfg_e.clone());
    let harness_e = MockTrainHarness::new();
    put_flywheel_task(
        &store_e,
        "t-p0-evolve",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_change": "680", "priority": 0, "file_scopes": ["ui/**"], "created_at": 1 }),
    );
    harness_e.submit_results.lock().unwrap().insert(
        "t-p0-evolve".into(),
        SubmitOutcome::Submitted { submitted_cl: 681, receipt: json!({ "submitted_cl": 681 }) },
    );
    let ops_e = BaselineLabOps::new(679);
    *ops_e.red_gate.lock().unwrap() = Some((679, "doctor".into(), "ratchet red".into()));
    let train_e = PromoteTrain::with_runners(
        store_e.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg_e)),
        harness_e.clone(),
        harness_e,
    )
    .with_integration_ops(ops_e.clone().into_arc());
    let re1 = train_e.run_submit_once().await.unwrap();
    assert!(re1.baseline_red.is_some() && re1.conflicts.is_empty());
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    ops_e.repair_tasks.lock().unwrap().insert("t-p0-evolve".into());
    store_e
        .commit(&[], &[CommitOp::PatchNode {
            id: "t-p0-evolve".into(),
            patch: json!({ "pending_change": "681" }),
            actor: "human:owner".into(),
        }])
        .unwrap();
    let re2 = train_e.run_submit_once().await.unwrap();
    assert_eq!(re2.submitted, vec![("t-p0-evolve".to_string(), 681)]);
    assert!(train_e.load_merge_train_state().unwrap().0.baseline_red.is_none());
}

#[tokio::test]
async fn merge_train_shell_ops_probes_only_failing_check_on_red_baseline_without_peeling() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("int-ws");
    fs::create_dir_all(&ws).unwrap();
    let log = tmp.path().join("invocations.log");

    let prep_sh = tmp.path().join("prep.sh");
    fs::write(
        &prep_sh,
        format!(
            "#!/usr/bin/env bash\nset -euo pipefail\nprintf '{{\"workspace_root\":\"{}\",\"base_rev\":777}}\\n'\n",
            ws.display()
        ),
    )
    .unwrap();
    let stack_sh = tmp.path().join("stack.sh");
    fs::write(
        &stack_sh,
        "#!/usr/bin/env bash\nset -euo pipefail\nprintf '{\"rev_id\":\"r1\",\"changed_files\":[\"plugins/flywheel/src/lib.rs\"]}\\n'\n",
    )
    .unwrap();
    let gate_sh = tmp.path().join("gate.sh");
    fs::write(
        &gate_sh,
        format!(
            "#!/usr/bin/env bash\nset -euo pipefail\nprintf '%s|tasks=%s\\n' \"$1\" \"${{FLYWHEEL_BATCH_TASKS:-}}\" >> '{}'\nif [[ \"$1\" == \"doctor\" ]]; then\n  echo 'arch-ratchet failed at base_rev 777' >&2\n  exit 1\nfi\nexit 0\n",
            log.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in [&prep_sh, &stack_sh, &gate_sh] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    let mut cfg = train_test_cfg();
    cfg.landing.merge_train_enabled = true;
    cfg.landing.integration_workspace_root = Some(ws.to_string_lossy().into_owned());
    cfg.landing.integration_prepare_cmd = Some(vec![prep_sh.to_string_lossy().into_owned()]);
    cfg.landing.integration_stack_cmd = Some(vec![stack_sh.to_string_lossy().into_owned()]);
    cfg.landing.pre_submit_verify_cmds = vec![
        vec![gate_sh.to_string_lossy().into_owned(), "doctor".into()],
        vec![gate_sh.to_string_lossy().into_owned(), "rust".into()],
    ];

    let store = store_with_flywheel(cfg.clone());
    for (id, cl) in [("t-s1", 701), ("t-s2", 702)] {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({ "pending_change": format!("{cl}"), "file_scopes": [format!("plugins/{id}/**")], "created_at": cl }),
        );
    }
    let harness = MockTrainHarness::new();
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness,
    );

    let rep = train.run_submit_once().await.unwrap();
    assert!(rep.submitted.is_empty() && rep.conflicts.is_empty());
    let diag = rep.baseline_red.expect("expected baseline_red from shell ops");
    assert_eq!(diag.base_rev, Some(777));
    assert_eq!(diag.deferred_task_ids, vec!["t-s1".to_string(), "t-s2".to_string()]);
    assert!(store.node_get("t-s1").unwrap().unwrap().has_tag("status:approved"));
    assert!(store.node_get("t-s2").unwrap().unwrap().has_tag("status:approved"));

    let lines: Vec<String> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    // `rust` may run at most once (during the initial full parallel verify), NEVER during
    // single-check bisection (`tasks=t-s1`) or clean baseline probe (`tasks=`).
    assert!(lines.iter().any(|l| l == "doctor|tasks=t-s1,t-s2"), "{lines:?}");
    assert!(lines.iter().any(|l| l == "doctor|tasks=t-s1"), "{lines:?}");
    assert!(lines.iter().any(|l| l == "doctor|tasks="), "{lines:?}");
    assert!(!lines.iter().any(|l| l == "rust|tasks=t-s1"), "bisect must skip rust: {lines:?}");
    assert!(!lines.iter().any(|l| l == "rust|tasks="), "clean probe must skip rust: {lines:?}");
}

#[tokio::test]
async fn merge_train_mixed_tier_red_baseline_does_not_false_peel_and_isolates_real_culprit() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(ws.join("ui/static")).unwrap();
    fs::write(ws.join("ui/static/app.css"), "body{}").unwrap();
    let state_file = tmp.path().join("head_state");
    fs::write(&state_file, "200|red").unwrap();

    let prep_sh = tmp.path().join("prep.sh");
    fs::write(
        &prep_sh,
        format!(
            "#!/usr/bin/env bash\nset -euo pipefail\nrev=$(cut -d'|' -f1 '{}')\nprintf '{{\"base_rev\":%s}}\\n' \"$rev\"\n",
            state_file.display()
        ),
    )
    .unwrap();
    let stack_sh = tmp.path().join("stack.sh");
    fs::write(
        &stack_sh,
        "#!/usr/bin/env bash\nset -euo pipefail\ntid=\"${FLYWHEEL_TASK_ID:-}\"\ncase \"$tid\" in\n  t-ui*)  f='ui/static/app.css' ;;\n  t-doc*) f='docs/notes.md' ;;\n  *)      f=\"plugins/${tid}/src/lib.rs\" ;;\nesac\nprintf '{\"rev_id\":\"r1\",\"changed_files\":[\"%s\"]}\\n' \"$f\"\n",
    )
    .unwrap();
    // Mirrors scoped pre-submit checks: `doctor` passes under `ui_only` (`--ui-only`) and
    // fails on code-tier ratchet violations when clean `base_rev` is red (unless `t-fix` is
    // stacked), `ui_red` passes under `docs_only` and fails under `ui_only` (like `frontend`),
    // while `t-bad` breaks `doctor` even on a green `base_rev`.
    let gate_sh = tmp.path().join("gate.sh");
    fs::write(
        &gate_sh,
        format!(
            "#!/usr/bin/env bash\nset -euo pipefail\nmode=$(cut -d'|' -f2 '{}')\nscope=\"${{FLYWHEEL_PRESUBMIT_SCOPE:-code}}\"\ntasks=\",${{FLYWHEEL_BATCH_TASKS:-}},\"\nif [[ \"$mode\" == \"ui_red\" ]]; then\n  [[ \"$scope\" == \"docs_only\" ]] && exit 0\n  echo 'frontend red at base_rev' >&2; exit 1\nfi\nif [[ \"$scope\" == \"ui_only\" ]]; then exit 0; fi\nif [[ \"$mode\" == \"red\" && \"$tasks\" != *\",t-fix,\"* ]]; then\n  echo 'code arch-ratchet red at base_rev' >&2\n  exit 1\nfi\nif [[ \"$tasks\" == *\",t-bad,\"* ]]; then\n  echo 't-bad introduced code ratchet violation' >&2\n  exit 1\nfi\nexit 0\n",
            state_file.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in [&prep_sh, &stack_sh, &gate_sh] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    let mut cfg = train_test_cfg();
    cfg.landing.merge_train_enabled = true;
    cfg.landing.integration_workspace_root = Some(ws.to_string_lossy().into_owned());
    cfg.landing.integration_prepare_cmd = Some(vec![prep_sh.to_string_lossy().into_owned()]);
    cfg.landing.integration_stack_cmd = Some(vec![stack_sh.to_string_lossy().into_owned()]);
    cfg.landing.pre_submit_verify_cmds =
        vec![vec![gate_sh.to_string_lossy().into_owned(), "doctor".into()]];

    let store = store_with_flywheel(cfg.clone());
    let harness = MockTrainHarness::new();
    for (id, prio, created, cl, scope) in [
        ("t-ui", 1, 1000i64, 801u64, "ui/static/app.css"),
        ("t-code-1", 1, 1001, 802, "plugins/t-code-1/src/lib.rs"),
        ("t-code-2", 1, 1002, 803, "plugins/t-code-2/src/lib.rs"),
    ] {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({
                "pending_change": format!("{cl}"),
                "priority": prio,
                "file_scopes": [scope],
                "created_at": created,
            }),
        );
        harness.submit_results.lock().unwrap().insert(
            id.into(),
            SubmitOutcome::Submitted {
                submitted_cl: cl,
                receipt: json!({ "submitted_cl": cl }),
            },
        );
    }
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness.clone(),
    );

    // 1. Mixed `[ui_only, code, code]` on red `base_rev=200` (live batch #1375 pattern):
    // `[t-ui]` passes under `ui_only` (`lo = 1`), clean `base_rev` is probed under `code` tier,
    // and ZERO healthy code tasks are falsely peeled.
    let r1 = train.run_submit_once().await.unwrap();
    assert!(r1.submitted.is_empty() && r1.conflicts.is_empty(), "{r1:?}");
    let diag = r1.baseline_red.expect("expected baseline_red on mixed-tier stack");
    assert_eq!(diag.base_rev, Some(200));
    assert_eq!(
        diag.deferred_task_ids,
        vec!["t-ui".to_string(), "t-code-1".to_string(), "t-code-2".to_string()]
    );
    for id in ["t-ui", "t-code-1", "t-code-2"] {
        assert!(
            store.node_get(id).unwrap().unwrap().has_tag("status:approved"),
            "{id} must not be falsely peeled on mixed-tier red baseline"
        );
    }

    // 2. Fresh P1 repair `t-fix` (created after `t-ui`/`t-code-*`) bypasses backoff, heals the red
    // baseline (rescued solo even when `t-bad` is not present, or stacked cleanly), and lands all 4.
    put_flywheel_task(
        &store,
        "t-fix",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_change": "804",
            "priority": 1,
            "file_scopes": ["plugins/t-fix/src/lib.rs"],
            "created_at": 1003,
        }),
    );
    harness.submit_results.lock().unwrap().insert(
        "t-fix".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 804,
            receipt: json!({ "submitted_cl": 804 }),
        },
    );
    let r2 = train.run_submit_once().await.unwrap();
    assert_eq!(r2.submitted.len(), 4, "{r2:?}");
    assert!(r2.baseline_red.is_none());

    // 3. On a GREEN `base_rev=900`, a genuinely broken `t-bad` at `lo = 1` behind `t-ui2` IS
    // isolated and peeled while `t-ui2` and `t-good` submit cleanly.
    fs::write(&state_file, "900|green").unwrap();
    for (id, created, cl, scope) in [
        ("t-ui2", 2000i64, 901u64, "ui/static/app.css"),
        ("t-bad", 2001, 902, "plugins/t-bad/src/lib.rs"),
        ("t-good", 2002, 903, "plugins/t-good/src/lib.rs"),
    ] {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({
                "pending_change": format!("{cl}"),
                "priority": 1,
                "file_scopes": [scope],
                "created_at": created,
            }),
        );
        harness.submit_results.lock().unwrap().insert(
            id.into(),
            SubmitOutcome::Submitted {
                submitted_cl: cl,
                receipt: json!({ "submitted_cl": cl }),
            },
        );
    }
    let r3 = train.run_submit_once().await.unwrap();
    assert_eq!(
        r3.submitted,
        vec![("t-ui2".to_string(), 901), ("t-good".to_string(), 903)]
    );
    assert!(store.node_get("t-bad").unwrap().unwrap().has_tag("status:in_progress"));

    // 4. Mixed `[docs_only, ui_only]` on red UI/frontend `base_rev=950` also probes clean
    // `base_rev` without falsely peeling `t-ui3`.
    fs::create_dir_all(ws.join("docs")).unwrap();
    fs::write(ws.join("docs/notes.md"), "# Notes\n").unwrap();
    fs::write(&state_file, "950|ui_red").unwrap();
    for (id, created, cl, scope) in [
        ("t-doc", 3000i64, 951u64, "docs/notes.md"),
        ("t-ui3", 3001, 952, "ui/static/app.css"),
    ] {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({
                "pending_change": format!("{cl}"),
                "priority": 1,
                "file_scopes": [scope],
                "created_at": created,
            }),
        );
    }
    let r4 = train.run_submit_once().await.unwrap();
    assert!(r4.submitted.is_empty() && r4.conflicts.is_empty(), "{r4:?}");
    assert_eq!(
        r4.baseline_red.as_ref().map(|d| d.deferred_task_ids.clone()),
        Some(vec!["t-doc".to_string(), "t-ui3".to_string()])
    );
    assert!(store.node_get("t-doc").unwrap().unwrap().has_tag("status:approved"));
    assert!(store.node_get("t-ui3").unwrap().unwrap().has_tag("status:approved"));
}

#[tokio::test]
async fn merge_train_timeout_shrink_retains_fresh_candidate_under_baseline_red_without_livelock() {
    // Sub-case A: Deferred P0 head `[d-p0-1, d-p0-2]` + fresh P0 repair `fix-p0` (created later)
    // under verify timeout above 2 -> sheds deferred P0s first, lands `fix-p0`, then drains both.
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());
    let harness = MockTrainHarness::new();
    for (id, created, cl) in [("d-p0-1", 100i64, 201u64), ("d-p0-2", 101, 202)] {
        put_flywheel_task(
            &store,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({
                "pending_change": format!("{cl}"),
                "priority": 0,
                "file_scopes": [format!("plugins/{id}/**")],
                "created_at": created,
            }),
        );
        harness.submit_results.lock().unwrap().insert(
            id.into(),
            SubmitOutcome::Submitted {
                submitted_cl: cl,
                receipt: json!({ "submitted_cl": cl }),
            },
        );
    }
    let ops = BaselineLabOps::new(200);
    *ops.red_gate.lock().unwrap() = Some((200, "doctor".into(), "ratchet red".into()));
    ops.repair_tasks.lock().unwrap().insert("fix-p0".into());
    *ops.timeout_above_len.lock().unwrap() = Some(2);

    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness.clone(),
    )
    .with_integration_ops(ops.clone().into_arc());

    let r1 = train.run_submit_once().await.unwrap();
    assert_eq!(
        r1.baseline_red.as_ref().map(|d| d.deferred_task_ids.clone()),
        Some(vec!["d-p0-1".to_string(), "d-p0-2".to_string()])
    );

    // Approve fresh P0 repair behind the 2 older deferred P0s (`[d-p0-1, d-p0-2, fix-p0]`).
    put_flywheel_task(
        &store,
        "fix-p0",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_change": "203",
            "priority": 0,
            "file_scopes": ["plugins/fix-p0/**"],
            "created_at": 102,
        }),
    );
    harness.submit_results.lock().unwrap().insert(
        "fix-p0".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 203,
            receipt: json!({ "submitted_cl": 203 }),
        },
    );
    let r2 = train.run_submit_once().await.unwrap();
    assert_eq!(r2.submitted, vec![("fix-p0".to_string(), 203)], "{r2:?}");
    assert!(r2.baseline_red.is_none());
    for id in ["d-p0-1", "d-p0-2"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(n.has_tag("status:approved"));
        assert!(n.body.get("submit_next_retry_at_ms").is_none());
    }
    *ops.head_rev.lock().unwrap() = 203;
    let r3 = train.run_submit_once().await.unwrap();
    assert_eq!(
        r3.submitted,
        vec![("d-p0-1".to_string(), 201), ("d-p0-2".to_string(), 202)]
    );

    // Sub-case B: Deferred P1s `[d-p1-1, d-p1-2]` + fresh non-repair P1 `fresh-p1` under timeout
    // shrinks to `[fresh-p1]`, records it in `deferred_task_ids`, and enters quiet backoff on the
    // very next tick (zero repeat timeout churn); then fresh P1 repair `fix-p1` (like task-266)
    // lands immediately and unblocks all 3 deferred P1s.
    let store_b = store_with_flywheel(cfg.clone());
    let harness_b = MockTrainHarness::new();
    for (id, created, cl) in [("d-p1-1", 300i64, 401u64), ("d-p1-2", 301, 402)] {
        put_flywheel_task(
            &store_b,
            id,
            "imp::flywheel",
            "approved",
            &[],
            json!({
                "pending_change": format!("{cl}"),
                "priority": 1,
                "file_scopes": [format!("plugins/{id}/**")],
                "created_at": created,
            }),
        );
        harness_b.submit_results.lock().unwrap().insert(
            id.into(),
            SubmitOutcome::Submitted {
                submitted_cl: cl,
                receipt: json!({ "submitted_cl": cl }),
            },
        );
    }
    let ops_b = BaselineLabOps::new(400);
    *ops_b.red_gate.lock().unwrap() = Some((400, "doctor".into(), "ratchet red".into()));
    ops_b.repair_tasks.lock().unwrap().insert("fix-p1".into());
    *ops_b.timeout_above_len.lock().unwrap() = Some(2);

    let train_b = PromoteTrain::with_runners(
        store_b.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness_b.clone(),
        harness_b.clone(),
    )
    .with_integration_ops(ops_b.clone().into_arc());

    let b1 = train_b.run_submit_once().await.unwrap();
    assert_eq!(
        b1.baseline_red.as_ref().map(|d| d.deferred_task_ids.clone()),
        Some(vec!["d-p1-1".to_string(), "d-p1-2".to_string()])
    );

    put_flywheel_task(
        &store_b,
        "fresh-p1",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_change": "403",
            "priority": 1,
            "file_scopes": ["plugins/fresh-p1/**"],
            "created_at": 302,
        }),
    );
    harness_b.submit_results.lock().unwrap().insert(
        "fresh-p1".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 403,
            receipt: json!({ "submitted_cl": 403 }),
        },
    );
    let b2 = train_b.run_submit_once().await.unwrap();
    assert!(b2.submitted.is_empty());
    assert_eq!(
        b2.baseline_red.as_ref().map(|d| d.deferred_task_ids.clone()),
        Some(vec![
            "d-p1-1".to_string(),
            "d-p1-2".to_string(),
            "fresh-p1".to_string(),
        ])
    );

    // Next tick MUST NOT re-run or livelock — all 3 candidates are now deferred.
    let calls_before_b3 = ops_b.full_verify_calls.lock().unwrap().len();
    let b3 = train_b.run_submit_once().await.unwrap();
    assert_eq!(b3, impromptu_flywheel::SubmitRunReport::default());
    assert_eq!(
        ops_b.full_verify_calls.lock().unwrap().len(),
        calls_before_b3,
        "must hold quiet baseline_red backoff with zero repeat timeout churn"
    );

    // Now fresh P1 repair `fix-p1` arrives at tail -> shrinks 4 -> `[fix-p1]`, submits, and clears red.
    put_flywheel_task(
        &store_b,
        "fix-p1",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "pending_change": "404",
            "priority": 1,
            "file_scopes": ["plugins/fix-p1/**"],
            "created_at": 303,
        }),
    );
    harness_b.submit_results.lock().unwrap().insert(
        "fix-p1".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 404,
            receipt: json!({ "submitted_cl": 404 }),
        },
    );
    let b4 = train_b.run_submit_once().await.unwrap();
    assert_eq!(b4.submitted, vec![("fix-p1".to_string(), 404)], "{b4:?}");
    assert!(b4.baseline_red.is_none());

    *ops_b.head_rev.lock().unwrap() = 404;
    let b5 = train_b.run_submit_once().await.unwrap();
    let b6 = train_b.run_submit_once().await.unwrap();
    assert_eq!(b5.submitted.len() + b6.submitted.len(), 3);
}

#[tokio::test]
async fn m2_1_mid_batch_pause_train_finishes_safe_checkpoint_on_submit_and_promote() {
    use impromptu_flywheel::control::{
        apply_train_follow_up, handle_control_rpc, ControlAction, ControlReq, DoorClass, TrainLane,
    };

    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());
    let empty_ledger = BTreeMap::new();

    // Two overlapping approved tasks so Wave 1 submits `t-sub-1` and Wave 2 would submit `t-sub-2`,
    // plus an already-submitted `t-prom-1` (rev 201).
    put_flywheel_task(
        &store,
        "t-prom-1",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 201, "file_scopes": ["core/**"] }),
    );
    put_flywheel_task(
        &store,
        "t-sub-1",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "901", "file_scopes": ["ui/**"], "created_at": 100 }),
    );
    put_flywheel_task(
        &store,
        "t-sub-2",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "pending_cl": "902", "file_scopes": ["ui/**"], "created_at": 200 }),
    );

    let sub_entered = Arc::new(tokio::sync::Notify::new());
    let sub_release = Arc::new(tokio::sync::Notify::new());
    let prom_entered = Arc::new(tokio::sync::Notify::new());
    let prom_release = Arc::new(tokio::sync::Notify::new());

    let inner = MockTrainHarness {
        submit_barrier: Some(("t-sub-1".into(), sub_entered.clone(), sub_release.clone())),
        canary_entered: Some((209, prom_entered.clone(), prom_release.clone())),
        ..Default::default()
    };
    inner.submit_results.lock().unwrap().insert(
        "t-sub-1".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 205,
            receipt: json!({ "submitted_cl": 205 }),
        },
    );
    inner.submit_results.lock().unwrap().insert(
        "t-sub-2".into(),
        SubmitOutcome::Submitted {
            submitted_cl: 209,
            receipt: json!({ "submitted_cl": 209 }),
        },
    );
    let harness = Arc::new(inner);
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness.clone(),
    );

    let ctl = |action: ControlAction, lane: TrainLane, reason: Option<&str>, op: &str| {
        let mut req: ControlReq = serde_json::from_value(json!({
            "action": action.as_str(),
            "lane": lane.as_str(),
            "reason": reason,
            "client_op_id": op,
            "caller_principal": "human:owner",
        }))
        .unwrap();
        req.http_envelope = true;
        let (resp, fu) = handle_control_rpc(
            &store,
            &Caller::new("human:owner"),
            true,
            &cfg,
            &req,
            &empty_ledger,
        )
        .unwrap();
        apply_train_follow_up(&train, &fu);
        resp
    };

    // 1. Mid-batch `pause_train(lane="submit")`: while `t-sub-1` is actively submitting, operator
    //    pauses the Submit lane. `t-sub-1` finishes its atomic submit cleanly, `t-sub-2` is NOT
    //    started, `paused: true` is preserved on `STATE_MERGE_TRAIN_KEY` without clobbering, and a
    //    subsequent `run_submit_once()` is a safe no-op until `resume_train(lane="submit")`.
    let sub_train = train.clone();
    let sub_fut = tokio::spawn(async move { sub_train.run_submit_once().await });
    tokio::time::timeout(Duration::from_secs(5), sub_entered.notified())
        .await
        .expect("t-sub-1 entered submit");

    let sub_pause = ctl(
        ControlAction::PauseTrain,
        TrainLane::Submit,
        Some("freeze submit mid-batch"),
        "op-mid-sub-pause",
    );
    assert_eq!(sub_pause.receipt.door, DoorClass::TwoWay);
    assert!(train.is_submit_paused().unwrap());

    sub_release.notify_one();
    let sub1 = sub_fut.await.unwrap().unwrap();
    assert_eq!(sub1.submitted, vec![("t-sub-1".to_string(), 205)]);
    assert_eq!(
        harness.submit_calls.lock().unwrap().as_slice(),
        &["t-sub-1".to_string()],
        "paused submit lane must not start Wave 2 (t-sub-2)"
    );
    assert!(train.is_submit_paused().unwrap(), "checkpoint must preserve paused=true");
    let eff_merge = train.effective_merge_train_state().unwrap();
    assert!(eff_merge.paused);
    assert_eq!(eff_merge.pause_reason.as_deref(), Some("freeze submit mid-batch"));
    assert_eq!(eff_merge.paused_by.as_deref(), Some("human:owner"));

    // Next tick refuses to submit while paused.
    let sub_while_paused = train.run_submit_once().await.unwrap();
    assert!(sub_while_paused.submitted.is_empty());
    assert!(store.node_get("t-sub-2").unwrap().unwrap().body.get("submitted_cl").is_none());

    // Resuming Submit lane cleanly drains `t-sub-2`.
    let sub_resume = ctl(
        ControlAction::ResumeTrain,
        TrainLane::Submit,
        None,
        "op-mid-sub-resume",
    );
    assert_eq!(sub_resume.receipt.door, DoorClass::TwoWay);
    assert!(!train.is_submit_paused().unwrap());
    let sub2 = train.run_submit_once().await.unwrap();
    assert_eq!(sub2.submitted, vec![("t-sub-2".to_string(), 209)]);

    // 2. Mid-batch `pause_train(lane="promote")`: while tip rev 209 is actively in canary (with a
    //    newer submitted batch `t-prom-2` @ rev 220 queued right behind it), operator pauses the
    //    Promote lane. Rev 209 finishes its atomic promote & checkpoint (`last_promoted_rev == 209`),
    //    `paused: true` is preserved via `merge_control_from`, and rev 220 is NOT started until
    //    `resume_train(lane="promote")`.
    let prom_train = train.clone();
    let prom_fut = tokio::spawn(async move { prom_train.run_promote_once().await });
    tokio::time::timeout(Duration::from_secs(5), prom_entered.notified())
        .await
        .expect("rev 209 entered canary");

    put_flywheel_task(
        &store,
        "t-prom-2",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 220, "file_scopes": ["plugins/flywheel/**"] }),
    );
    let prom_pause = ctl(
        ControlAction::PauseTrain,
        TrainLane::Promote,
        Some("hold promote after active batch"),
        "op-mid-prom-pause",
    );
    assert_eq!(prom_pause.receipt.door, DoorClass::TwoWay);
    assert!(train.is_promote_paused().unwrap());

    prom_release.notify_one();
    let out1 = prom_fut.await.unwrap().unwrap();
    match out1 {
        PromoteStepOutcome::Promoted {
            target_rev,
            max_binary_cl,
            tier,
            mut closed_tasks,
        } => {
            closed_tasks.sort();
            assert_eq!(target_rev, 209);
            assert_eq!(max_binary_cl, 209);
            assert_eq!(tier, BatchTier::Binary);
            assert_eq!(closed_tasks, vec!["t-prom-1", "t-sub-1", "t-sub-2"]);
        }
        other => panic!("expected Promoted(209), got {other:?}"),
    }
    assert!(train.is_promote_paused().unwrap(), "promote checkpoint must not clobber paused=true");
    let (pst, _) = train.load_state().unwrap();
    assert_eq!(pst.last_promoted_rev, 209);
    assert!(pst.paused);
    assert_eq!(pst.pause_reason.as_deref(), Some("hold promote after active batch"));
    assert_eq!(pst.paused_by.as_deref(), Some("human:owner"));
    assert!(store.node_get("t-prom-1").unwrap().unwrap().has_tag("status:done"));
    assert!(store.node_get("t-prom-2").unwrap().unwrap().has_tag("status:approved"));

    // Next promote tick refuses to advance past 209 while paused.
    let paused_out = train.run_promote_once().await.unwrap();
    assert_eq!(paused_out, PromoteStepOutcome::Idle);
    assert_eq!(train.load_state().unwrap().0.last_promoted_rev, 209);

    // Resuming Promote lane cleanly promotes queued rev 220 (`t-prom-2`) to `last_promoted_rev == 220`.
    let prom_resume = ctl(
        ControlAction::ResumeTrain,
        TrainLane::Promote,
        None,
        "op-mid-prom-resume",
    );
    assert_eq!(prom_resume.receipt.door, DoorClass::TwoWay);
    assert!(!train.is_promote_paused().unwrap());
    let out2 = train.run_promote_once().await.unwrap();
    assert_eq!(
        out2,
        PromoteStepOutcome::Promoted {
            target_rev: 220,
            max_binary_cl: 220,
            tier: BatchTier::Binary,
            closed_tasks: vec!["t-prom-2".to_string()],
        }
    );
    assert_eq!(train.load_state().unwrap().0.last_promoted_rev, 220);
}

#[test]
fn m2_1_direct_rpc_and_before_commit_guard_reject_non_human_unpark_epoch_forgery() {
    use impromptu_flywheel::control::{handle_control_rpc, ControlError, ControlReq};

    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());
    let empty_ledger = BTreeMap::new();

    put_flywheel_task(
        &store,
        "t-guard-1",
        "imp::flywheel",
        "blocked",
        &["parked", "circuit-open"],
        json!({
            "parked": true,
            "parked_stage": "dispatch",
            "parked_reason": "max failures",
            "blocked_kind": "parked",
        }),
    );

    // 1. Direct `handle_control_rpc` rejects non-human callers even if invoked outside HTTP relay.
    let unpark_req: ControlReq = serde_json::from_value(json!({
        "action": "unpark_task",
        "task_id": "t-guard-1",
        "client_op_id": "op-agent-direct",
    }))
    .unwrap();
    for bad_caller in ["agent:worker1", "agent:lead", "flywheel"] {
        let err = handle_control_rpc(
            &store,
            &Caller::new(bad_caller),
            false,
            &cfg,
            &unpark_req,
            &empty_ledger,
        )
        .unwrap_err();
        assert!(matches!(err, ControlError::PermissionDenied(_)), "{bad_caller}: {err:?}");
    }
    // Even with `is_trusted_host = true`, a non-human `caller_principal` is rejected (403).
    let mut forged_host_req = unpark_req.clone();
    forged_host_req.caller_principal = Some("agent:worker1".into());
    let err = handle_control_rpc(
        &store,
        &Caller::new("human:owner"),
        true,
        &cfg,
        &forged_host_req,
        &empty_ledger,
    )
    .unwrap_err();
    assert!(matches!(err, ControlError::PermissionDenied(_)), "{err:?}");

    // 2. Direct `Store.node_put` from `agent:worker1` or `agent:lead` attempting to forge
    //    `unpark_epoch`, `unpark_by`, `unpark_at_ms`, or `last_unpark` is blocked by the
    //    `store.commit.before` guard (`specs/flywheel.md`, Edge Case #8).
    for (agent, forged_field, forged_val) in [
        ("agent:worker1", "unpark_epoch", json!(1)),
        ("agent:lead", "unpark_epoch", json!(2)),
        ("agent:worker1", "unpark_by", json!("human:owner")),
        ("agent:worker1", "unpark_at_ms", json!(123_456)),
        ("agent:worker1", "last_unpark", json!({"unpark_by": "human:owner"})),
    ] {
        let cur = store.node_get("t-guard-1").unwrap().unwrap();
        let mut body = cur.body.clone();
        body[forged_field] = forged_val;
        let res = store.node_put(
            &Caller::new(agent),
            NodePutReq {
                id: Some("t-guard-1".into()),
                tags: cur.tags.clone(),
                body,
                expected_version: Some(cur.version),
            },
        );
        assert!(
            res.as_ref().is_err_and(|e| e.contains("permission denied")),
            "{agent} forging {forged_field} must fail with permission denied, got: {res:?}"
        );
    }

    // 3. Verified `human:owner` unparks cleanly (`unpark_epoch = 1`), and a subsequent legitimate
    //    `agent:worker1` status update that preserves the human `unpark_*` fields succeeds while an
    //    attempt to bump `unpark_epoch` to 2 or clear it is still rejected.
    let (ok, _) = handle_control_rpc(
        &store,
        &Caller::new("human:owner"),
        false,
        &cfg,
        &unpark_req,
        &empty_ledger,
    )
    .unwrap();
    assert!(ok.ok);
    let after = store.node_get("t-guard-1").unwrap().unwrap();
    assert_eq!(after.body["unpark_epoch"], 1);
    assert_eq!(after.body["unpark_by"], "human:owner");

    let mut legit_body = after.body.clone();
    legit_body["status"] = json!("in_progress");
    legit_body["owner"] = json!("agent:worker1");
    let mut legit_tags: Vec<String> = after
        .tags
        .iter()
        .filter(|t| !t.starts_with("status:"))
        .cloned()
        .collect();
    legit_tags.push("status:in_progress".into());
    let claimed = store
        .node_put(
            &Caller::new("agent:worker1"),
            NodePutReq {
                id: Some("t-guard-1".into()),
                tags: legit_tags.clone(),
                body: legit_body.clone(),
                expected_version: Some(after.version),
            },
        )
        .expect("agent claim preserving existing unpark_epoch must succeed");

    let mut bump_body = legit_body;
    bump_body["unpark_epoch"] = json!(2);
    let bump_err = store
        .node_put(
            &Caller::new("agent:worker1"),
            NodePutReq {
                id: Some("t-guard-1".into()),
                tags: legit_tags,
                body: bump_body,
                expected_version: Some(claimed.version),
            },
        )
        .unwrap_err();
    assert!(bump_err.contains("permission denied"), "{bump_err}");
}

#[test]
fn store_principal_promote_train_preserves_concurrent_owner_pause_and_rev() {
    use impromptu_flywheel::control::{handle_control_rpc, ControlReq};
    use impromptu_flywheel::{
        MergeTrainState, PromoteTrain, PromoteTrainState, STATE_PROMOTE_TRAIN_KEY,
    };
    use impromptu_store::format_state_node_id;

    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());
    let empty_ledger = BTreeMap::new();
    let train = PromoteTrain::new(
        store.clone(),
        Caller::store(),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
    );

    // 1. Daemon (`store` principal) starts an in-flight batch at rev 100 (unpaused, control_seq=0).
    let initial = PromoteTrainState {
        last_promoted_rev: 100,
        updated_at_ms: 1_000,
        ..Default::default()
    };
    let ver1 = train.save_state(&initial, 0).unwrap();

    let initial_mt = MergeTrainState {
        next_batch_seq: 3,
        updated_at_ms: 1_000,
        ..Default::default()
    };
    let mt_ver1 = train.save_merge_train_state(&initial_mt, 0).unwrap();

    // 2. Operator (`human:owner`) pauses both lanes while daemon holds stale in-flight snapshots.
    let pause: ControlReq = serde_json::from_value(json!({
        "action": "pause_train",
        "lane": "both",
        "reason": "deploy freeze",
        "caller_principal": "human:owner",
    }))
    .unwrap();
    let (pause_resp, _) = handle_control_rpc(
        &store,
        &Caller::new("human:owner"),
        true,
        &cfg,
        &pause,
        &empty_ledger,
    )
    .unwrap();
    assert!(pause_resp.ok);

    // 3. Daemon completes its in-flight batch at rev 400 and checkpoints `state:store:*`:
    //    MUST preserve `paused=true` + `pause_reason` + `control_seq` on `state:store:*`.
    let mut finished = initial;
    finished.last_promoted_rev = 400;
    finished.last_promoted_binary_rev = 400;
    finished.updated_at_ms = 2_000;
    let _ver2 = train.save_state(&finished, ver1).unwrap();

    let mut finished_mt = initial_mt;
    finished_mt.next_batch_seq = 4;
    finished_mt.updated_at_ms = 2_000;
    let _mt_ver2 = train.save_merge_train_state(&finished_mt, mt_ver1).unwrap();

    let store_pt: PromoteTrainState = serde_json::from_value(
        store
            .node_get(&format_state_node_id("store", STATE_PROMOTE_TRAIN_KEY).unwrap())
            .unwrap()
            .unwrap()
            .body,
    )
    .unwrap();
    assert!(store_pt.paused, "concurrent owner pause must survive store checkpoint");
    assert_eq!(store_pt.pause_reason.as_deref(), Some("deploy freeze"));
    assert_eq!(store_pt.last_promoted_rev, 400);
    assert!(train.is_promote_paused().unwrap());
    assert!(train.is_submit_paused().unwrap());

    let eff_mt = train.effective_merge_train_state().unwrap();
    assert!(eff_mt.paused);
    assert_eq!(eff_mt.next_batch_seq, 4);

    // 4. Subsequent operator `resume_train` on `state:human:owner:*` preserves rev 400 & seq 4.
    let resume: ControlReq = serde_json::from_value(json!({
        "action": "resume_train",
        "lane": "both",
        "caller_principal": "human:owner",
    }))
    .unwrap();
    let (resume_resp, _) = handle_control_rpc(
        &store,
        &Caller::new("human:owner"),
        true,
        &cfg,
        &resume,
        &empty_ledger,
    )
    .unwrap();
    assert!(resume_resp.ok);
    let owner_pt: PromoteTrainState = serde_json::from_value(
        store
            .node_get(&format_state_node_id("human:owner", STATE_PROMOTE_TRAIN_KEY).unwrap())
            .unwrap()
            .unwrap()
            .body,
    )
    .unwrap();
    assert!(!owner_pt.paused);
    assert_eq!(
        owner_pt.last_promoted_rev, 400,
        "owner train control must never regress newer daemon last_promoted_rev"
    );
    assert!(!train.is_promote_paused().unwrap());
    assert!(!train.is_submit_paused().unwrap());
}

#[test]
fn r2_train_merge_preserves_refailed_culprit_and_backoff_non_owner_operators_and_deleted_state_cas()
{
    use impromptu_flywheel::control::{handle_control_rpc, ControlReq};
    use impromptu_flywheel::executor::ImpromptuExecutor;
    use impromptu_flywheel::{
        BatchTier, LandingGate, MergeTrainCoordinator, MergeTrainState, PromoteTrain,
        PromoteTrainState, ShellIntegrationWorkspaceOps, STATE_MERGE_TRAIN_KEY,
        STATE_PROMOTE_TRAIN_KEY,
    };
    use impromptu_store::{format_state_node_id, ProtectedWrites};
    use impromptu_swarm::{configure_swarm_store, swarm_protected_writes_rules};

    let cfg = train_test_cfg();
    let empty_ledger = BTreeMap::new();

    // Build a policy-enforced Store registering BOTH `ProtectedWrites` (enforcing
    // `check_state_namespace` + `pinned_tags = ["human:*"]`) and `LandingGate`
    // (enforcing `store:before_write` landing gate).
    let policy_store = {
        let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        let mut hooks_ctx = Context::new();
        hooks_ctx
            .install(&ProtectedWrites::default().with_rules(swarm_protected_writes_rules()))
            .unwrap();
        hooks_ctx.install(&LandingGate::new(cfg.clone())).unwrap();
        let hooks = StoreHooks::new("default", backend.clone(), hooks_ctx).unwrap();
        let s = Store::from_backend_unhooked(backend).with_hooks(hooks);
        configure_swarm_store(&s);
        s
    };

    // --- P1-3a: Re-failed overridden culprit rev R survives concurrent `pause_train`. ---
    let train = PromoteTrain::new(
        policy_store.clone(),
        Caller::store(),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
    );
    let mut s0 = PromoteTrainState {
        last_promoted_rev: 700,
        blocked_culprit_cl: Some(777),
        blocked_batch_tip: Some(777),
        blocked_culprit_tier: Some(BatchTier::Binary),
        updated_at_ms: 1_000,
        ..Default::default()
    };
    s0.failed_revs.insert(777, "canary_gate_failed".into());
    let pv1 = train.save_state(&s0, 0).unwrap();

    // Override culprit 777 via canonical `human:owner` control state (control_seq=1, override_seq=1).
    let kick_override: ControlReq = serde_json::from_value(json!({
        "action": "kick_train",
        "lane": "promote",
        "override_culprit_rev": 777,
        "reason": "suspected infra flake",
    }))
    .unwrap();
    handle_control_rpc(
        &policy_store,
        &Caller::new("human:owner"),
        false,
        &cfg,
        &kick_override,
        &empty_ledger,
    )
    .unwrap();

    // Daemon absorbs override (override_culprit_seq=1), re-runs rev 777, and 777 fails AGAIN.
    let owner_after_override: PromoteTrainState = serde_json::from_value(
        policy_store
            .node_get(&format_state_node_id("human:owner", STATE_PROMOTE_TRAIN_KEY).unwrap())
            .unwrap()
            .unwrap()
            .body,
    )
    .unwrap();
    assert_eq!(owner_after_override.overridden_culprit_rev, Some(777));
    assert_eq!(owner_after_override.override_culprit_seq, 1);
    assert!(owner_after_override.blocked_culprit_cl.is_none());

    let mut refailed = owner_after_override.clone();
    refailed.blocked_culprit_cl = Some(777);
    refailed.blocked_batch_tip = Some(777);
    refailed.blocked_culprit_tier = Some(BatchTier::Binary);
    refailed
        .failed_revs
        .insert(777, "canary_gate_failed_again".into());
    refailed.updated_at_ms = 2_000;

    // Before daemon saves `refailed`, operator concurrently issues `pause_train(promote)`
    // (bumping `control_seq` to 2 with stale `overridden_culprit_rev = Some(777)` and `blocked = None`).
    let pause_promote: ControlReq = serde_json::from_value(json!({
        "action": "pause_train",
        "lane": "promote",
        "reason": "hold while investigating 777",
    }))
    .unwrap();
    handle_control_rpc(
        &policy_store,
        &Caller::new("human:owner"),
        false,
        &cfg,
        &pause_promote,
        &empty_ledger,
    )
    .unwrap();

    // Daemon finishes saving `refailed`: MUST keep BOTH `paused = true` AND fresh culprit block 777!
    let _pv2 = train.save_state(&refailed, pv1).unwrap();
    let saved_pt = train.load_state().unwrap().0;
    assert!(saved_pt.paused, "concurrent pause_train must be preserved");
    assert_eq!(
        saved_pt.blocked_culprit_cl,
        Some(777),
        "fresh culprit re-failure on 777 must NOT be wiped by stale overridden_culprit_rev"
    );
    assert!(
        saved_pt.failed_revs.contains_key(&777),
        "fresh failed_revs[777] must survive concurrent pause_train"
    );

    // --- P1-3b: Fresh submit backoff after an earlier kick survives concurrent pause/resume,
    //     and same-millisecond failure after kick retains backoff in `run_submit_once`. ---
    let mt0 = MergeTrainState {
        last_error: Some("initial flake".into()),
        last_error_at_ms: Some(1_000),
        backoff_until_ms: Some(61_000),
        consecutive_errors: 1,
        updated_at_ms: 1_000,
        ..Default::default()
    };
    let mv1 = train.save_merge_train_state(&mt0, 0).unwrap();

    let kick_submit: ControlReq = serde_json::from_value(json!({
        "action": "kick_train",
        "lane": "submit",
    }))
    .unwrap();
    handle_control_rpc(
        &policy_store,
        &Caller::new("human:owner"),
        false,
        &cfg,
        &kick_submit,
        &empty_ledger,
    )
    .unwrap();
    let owner_after_kick: MergeTrainState = serde_json::from_value(
        policy_store
            .node_get(&format_state_node_id("human:owner", STATE_MERGE_TRAIN_KEY).unwrap())
            .unwrap()
            .unwrap()
            .body,
    )
    .unwrap();
    let k0 = owner_after_kick.kick_requested_at_ms.unwrap();
    assert!(owner_after_kick.backoff_until_ms.is_none());

    // Daemon runs after kick and hits a NEW failure in the exact same millisecond `k0`.
    let new_backoff_until = k0 + 120_000;
    let failed_after_kick = MergeTrainState {
        last_error: Some("new failure after kick".into()),
        last_error_at_ms: Some(k0),
        consecutive_errors: 1,
        backoff_until_ms: Some(new_backoff_until),
        kick_requested_at_ms: Some(k0),
        control_seq: owner_after_kick.control_seq,
        updated_at_ms: k0,
        ..Default::default()
    };
    // Concurrent pause + resume on submit lane bumps `control_seq` while `kick_requested_at_ms == Some(k0)`
    // and `backoff_until_ms == None`.
    for act in ["pause_train", "resume_train"] {
        let r: ControlReq =
            serde_json::from_value(json!({ "action": act, "lane": "submit" })).unwrap();
        handle_control_rpc(
            &policy_store,
            &Caller::new("human:owner"),
            false,
            &cfg,
            &r,
            &empty_ledger,
        )
        .unwrap();
    }
    let mv2 = train
        .save_merge_train_state(&failed_after_kick, mv1)
        .unwrap();
    let saved_mt = train.load_merge_train_state().unwrap().0;
    assert!(!saved_mt.paused);
    assert_eq!(
        saved_mt.backoff_until_ms,
        Some(new_backoff_until),
        "new submit backoff must survive concurrent pause/resume after earlier kick"
    );
    // Sync owner node's control_seq and verify `run_submit_once` honors same-ms (`err_ms == kick_ms`) backoff.
    put_flywheel_task(
        &policy_store,
        "t-backoff-hold",
        "imp::flywheel",
        "approved",
        &[],
        json!({
            "title": "Held by same-ms backoff",
            "status": "approved",
            "pending_cl": 91234,
            "required_approvals": 0,
        }),
    );
    let _ = mv2;
    let coord = MergeTrainCoordinator::new(&train, Arc::new(ShellIntegrationWorkspaceOps));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let rep = rt.block_on(coord.run_submit_once(&cfg)).unwrap();
    assert!(
        rep.submitted.is_empty(),
        "same-ms failure after kick must stay in backoff"
    );

    // --- P1-4a: Trusted store host + non-owner admin `human:ops` `reset_breaker(unpark_canary_tasks: true)`
    //     commits canary task unpark under `human:ops` (passing `LandingGate` + `ProtectedWrites`). ---
    put_flywheel_task(
        &policy_store,
        "t-canary-ops",
        "imp::flywheel",
        "blocked",
        &["parked", "circuit-open"],
        json!({
            "title": "Canary-parked for human:ops",
            "status": "blocked",
            "blocked_kind": "parked",
            "parked": true,
            "parked_stage": "canary",
            "parked_reason": "canary failed",
            "canary_failures": 2,
        }),
    );
    let reset_ops: ControlReq = serde_json::from_value(json!({
        "action": "reset_breaker",
        "unpark_canary_tasks": true,
        "reason": "canary restored by ops",
        "caller_principal": "human:ops",
    }))
    .unwrap();
    let (reset_resp, _) = handle_control_rpc(
        &policy_store,
        &Caller::new("human:owner"),
        true,
        &cfg,
        &reset_ops,
        &empty_ledger,
    )
    .expect("human:ops reset_breaker(unpark_canary_tasks: true) via store host must succeed");
    assert!(reset_resp.ok);
    assert_eq!(reset_resp.receipt.actor, "human:ops");
    let unparked_canary = policy_store.node_get("t-canary-ops").unwrap().unwrap();
    assert!(!unparked_canary.tags.iter().any(|t| t == "parked"));
    assert_eq!(unparked_canary.body["unpark_by"], "human:ops");
    assert_eq!(unparked_canary.body["unpark_epoch"], 1);

    // --- P1-4b: Direct in-proc non-owner `human:ops` (`is_trusted_host = false`) on a
    //     `ProtectedWrites` policy-enforced Store succeeds for `exec_train_control` & dispatch. ---
    for direct_req in [
        json!({ "action": "pause_train", "lane": "both", "reason": "ops direct pause" }),
        json!({ "action": "resume_train", "lane": "both" }),
        json!({ "action": "pause_dispatch", "reason": "ops direct dispatch pause" }),
        json!({ "action": "resume_dispatch" }),
    ] {
        let parsed: ControlReq = serde_json::from_value(direct_req.clone()).unwrap();
        let (resp, _) = handle_control_rpc(
            &policy_store,
            &Caller::new("human:ops"),
            false,
            &cfg,
            &parsed,
            &empty_ledger,
        )
        .unwrap_or_else(|e| panic!("direct human:ops failed on {direct_req}: {e:?}"));
        assert_eq!(resp.receipt.actor, "human:ops");
    }

    // --- P1-4c: Soft-deleted state/policy nodes (`deleted = true`, `version >= 2`) do not wedge CAS. ---
    let pause_state_id = "policy:swarm.task_dispatch.pause".to_string();
    let mt_state_id = format_state_node_id("human:owner", STATE_MERGE_TRAIN_KEY).unwrap();
    let pt_state_id = format_state_node_id("human:owner", STATE_PROMOTE_TRAIN_KEY).unwrap();
    for sid in [&pause_state_id, &mt_state_id, &pt_state_id] {
        let cur = policy_store.node_get(sid).unwrap().unwrap();
        assert!(cur.version >= 1);
        policy_store
            .node_delete(&Caller::new("human:owner"), sid, Some(cur.version))
            .unwrap();
        assert!(policy_store.node_get(sid).unwrap().is_none());
    }
    for revive_req in [
        json!({ "action": "pause_dispatch", "reason": "revive after delete" }),
        json!({ "action": "pause_train", "lane": "both", "reason": "revive train after delete" }),
    ] {
        let parsed: ControlReq = serde_json::from_value(revive_req.clone()).unwrap();
        let (resp, _) = handle_control_rpc(
            &policy_store,
            &Caller::new("human:owner"),
            false,
            &cfg,
            &parsed,
            &empty_ledger,
        )
        .unwrap_or_else(|e| panic!("revive after soft-delete wedged on {revive_req}: {e:?}"));
        assert!(resp.ok);
    }
    for sid in [&pause_state_id, &mt_state_id, &pt_state_id] {
        let revived = policy_store.node_get(sid).unwrap().unwrap();
        assert!(!revived.deleted, "{sid} must be revived");
    }

    // --- P3-2: Local task with single-L `"status:canceled"` / `"canceled"` is revived on re-dispatch. ---
    let executor = ImpromptuExecutor::new("impromptu");
    let item = impromptu_flywheel::SourceItem {
        source_name: "health:test".into(),
        source_item_id: "canceled-revive-1".into(),
        dedup_key: "health:test:canceled-revive-1".into(),
        item_kind: impromptu_flywheel::SourceItemKind::Custom("health_finding".into()),
        author: "health:test".into(),
        trusted_author: true,
        title: "Revive single-L canceled".into(),
        body: "body".into(),
        url: None,
        labels: vec!["health".into()],
        file_scopes: vec![],
        revision_fingerprint: "sha256:rev1".into(),
        head_sha: None,
        snapshot_id: None,
        priority: 2,
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
        metadata: json!({}),
    };
    let b = impromptu_flywheel::FlywheelBinding::from_source_item(
        &item,
        impromptu_flywheel::TriageState::Accepted {
            accepted_by: "human:owner".into(),
            accepted_at: 1_000,
            accepted_revision: "sha256:rev1".into(),
        },
        Some("local"),
        1_000,
    );
    use impromptu_flywheel::FlywheelExecutor;
    let d1 = rt
        .block_on(executor.dispatch(&policy_store, &Caller::new("human:owner"), &b))
        .unwrap();
    let cur_task = policy_store.node_get(&d1.execution_id).unwrap().unwrap();
    policy_store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(d1.execution_id.clone()),
                tags: vec!["task".into(), "status:canceled".into()],
                body: json!({ "title": "canceled", "status": "canceled" }),
                expected_version: Some(cur_task.version),
            },
        )
        .unwrap();
    let d2 = rt
        .block_on(executor.dispatch(&policy_store, &Caller::new("human:owner"), &b))
        .unwrap();
    assert_eq!(d2.execution_id, d1.execution_id);
    let revived_task = policy_store.node_get(&d2.execution_id).unwrap().unwrap();
    assert!(
        revived_task.tags.iter().any(|t| t == "status:todo"),
        "single-L canceled task must revive to status:todo: {:?}",
        revived_task.tags
    );
}

#[test]
fn embedded_ui_assets_include_offline_bundle_and_glanceable_view_spec() {
    let assets = impromptu_flywheel::embedded_ui_assets();
    let find = |path: &str| -> &[u8] {
        assets
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, b)| *b)
            .unwrap_or_else(|| panic!("missing embedded asset {path}"))
    };

    for required in [
        "ui/glance.view.json",
        "ui/views/flywheel.view.json",
        "plugin.toml",
        "ui/dist/flywheel_glance_render.js",
        "ui/dist/flywheel_health_render.js",
        "ui/dist/flywheel_offline.js",
        "ui/dist/flywheel_render.js",
        "ui/dist/index.js",
        "ui/flywheel.css",
    ] {
        assert!(!find(required).is_empty(), "empty embedded asset {required}");
    }

    let glance: serde_json::Value =
        serde_json::from_slice(find("ui/glance.view.json")).expect("parse glance.view.json");
    assert_eq!(glance["v"], json!(1));
    assert_eq!(glance["id"], json!("flywheel-dashboard-glance"));
    assert_eq!(glance["layout"], json!("stack"));
    assert_eq!(glance["params"]["item_title_privacy"]["default"], json!("redact_locked"));
    assert_eq!(glance["params"]["locked"]["default"], json!(true));
    assert_eq!(glance["params"]["attention_summary"]["default"], json!("Unlock to view items"));
    let atoms = glance["atoms"].as_array().expect("atoms array");
    let atom_ids: Vec<&str> = atoms.iter().filter_map(|a| a["id"].as_str()).collect();
    assert_eq!(
        atom_ids,
        vec![
            "verdict",
            "needs_you_count",
            "auto_fixing_count",
            "health_suites",
            "sources_count",
            "live_promoted_rev",
            "attention_items",
        ]
    );
    for atom in atoms {
        let tmpl = atom["template"].as_str().expect("atom template string");
        assert!(!tmpl.trim().is_empty(), "empty template in {atom}");
        assert!(!tmpl.contains("{{"), "uninterpolated template placeholder in {atom}");
    }

    let manifest_raw = std::str::from_utf8(find("plugin.toml")).expect("utf8 plugin.toml");
    assert!(manifest_raw.contains("offline = \"interactive\""));
    assert!(manifest_raw.contains("paradigm = \"imp.view@1\""));
    assert!(manifest_raw.contains("display_modes = [\"inline\", \"glance\"]"));
    assert!(manifest_raw.contains("size_slots = [\"sm\", \"md\"]"));
    assert!(manifest_raw.contains("optional_features = [\"redact_locked\"]"));
    assert!(manifest_raw.contains("spec_ref = \"ui/glance.view.json\""));
    assert!(manifest_raw.contains("[[ui.views]]"));
    assert!(manifest_raw.contains("spec_ref = \"ui/views/flywheel.view.json\""));
    let fw_view: serde_json::Value =
        serde_json::from_slice(find("ui/views/flywheel.view.json")).expect("parse flywheel.view.json");
    assert_eq!(fw_view["v"], json!(1));
    assert_eq!(fw_view["id"], json!("flywheel"));
    assert_eq!(fw_view["layout"], json!("split"));
    let fw_sources = fw_view["sources"].as_object().expect("flywheel sources");
    assert!((2..=8).contains(&fw_sources.len()), "sources={}", fw_sources.len());
    for (name, src) in fw_sources {
        assert_eq!(src["capability"], json!("state.read:flywheel"), "{name}");
        let lim = src.pointer("/rpc/limit").and_then(|v| v.as_u64()).expect("rpc.limit");
        assert!((1..=500).contains(&lim), "{name} limit={lim}");
    }
    assert_eq!(fw_view.pointer("/actions/reset_breaker/door"), Some(&json!("one_way")));
    assert!(fw_view.pointer("/actions/reset_breaker/confirm/blast_radius").is_some());
    for act in ["triage_accept", "triage_defer", "triage_reject", "triage_reopen"] {
        assert_eq!(
            fw_view.pointer(&format!("/actions/{act}/args")),
            Some(&json!({
                "binding_id": "$selected.binding_id",
                "expected_revision": "$selected.expected_revision",
            })),
            "{act} must bind binding_id and expected_revision for CAS",
        );
    }
}

#[tokio::test]
async fn promote_train_dirty_receipt_preflight_skips_rollback_dedupes_state_and_auto_recovers_on_clean_receipt()
{
    use impromptu_flywheel::promote_train::{
        DiffRangeResult, PromoteCmdError, PromoteRunner, PromoteStepOutcome, PromoteTrain,
    };
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

    struct DirtyReceiptPromoteRunner {
        // 0 = dirty receipt preflight refusal (even if Fatal exit 1), 1 = clean pass,
        // 2 = genuine post-swap canary failure.
        mode: AtomicU8,
        promote_calls: Mutex<Vec<u64>>,
        rollback_calls: AtomicUsize,
    }
    impl PromoteRunner for DirtyReceiptPromoteRunner {
        fn diff_range<'a>(
            &'a self,
            _from_rev: u64,
            _to_rev: u64,
            _batch_cls: &'a [u64],
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<DiffRangeResult, String>> {
            Box::pin(async move {
                Ok(DiffRangeResult {
                    files: vec![impromptu_flywheel::ui_assets::RepoChangedFile::new(
                        "plugins/flywheel/src/promote_train.rs",
                        false,
                    )],
                    per_rev: std::collections::BTreeMap::new(),
                })
            })
        }
        fn verify_docs<'a>(
            &'a self,
            _from_rev: u64,
            _to_rev: u64,
            _batch_cls: &'a [u64],
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>>
        {
            Box::pin(async { Ok(json!({})) })
        }
        fn promote_ui<'a>(
            &'a self,
            _from_rev: u64,
            _to_rev: u64,
            _min_binary_cl: u64,
            _batch_cls: &'a [u64],
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>>
        {
            Box::pin(async { Ok(json!({})) })
        }
        fn verify_canary_rev<'a>(
            &'a self,
            rev: u64,
            _tier: BatchTier,
            _min_binary_cl: u64,
            _tip_task: &'a Node,
            _batch_cls: &'a [u64],
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>>
        {
            Box::pin(async move { Ok(json!({ "staged": rev })) })
        }
        fn promote_main_rev<'a>(
            &'a self,
            rev: u64,
            _tier: BatchTier,
            _min_binary_cl: u64,
            _tip_task: &'a Node,
            _batch_cls: &'a [u64],
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>>
        {
            Box::pin(async move {
                self.promote_calls.lock().unwrap().push(rev);
                match self.mode.load(Ordering::SeqCst) {
                    0 => Err(PromoteCmdError::Fatal(
                        "promote_main exited 1: refusing to promote: dev_verified receipt /state/promoter/dev_verified.json was built from an unsubmitted/dirty pre-submit workspace".into(),
                    )),
                    1 => Ok(json!({ "promoted": rev })),
                    _ => Err(PromoteCmdError::Fatal(
                        "promote_main exited 1: post-restart /readyz timed out; automatic LKG rollback: restored 1 binary".into(),
                    )),
                }
            })
        }
        fn rollback_main<'a>(
            &'a self,
            _cfg: &'a FlywheelConfig,
        ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.rollback_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }
    }

    let mut cfg = train_test_cfg();
    cfg.promotion.max_canary_failures = 2;
    cfg.promotion.rollback_cmd = Some(vec!["mock-rollback".into()]);
    let store = store_with_flywheel(cfg.clone());
    put_flywheel_task(
        &store,
        "t-dirty-1",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_change": "501", "file_scopes": ["plugins/flywheel/**"] }),
    );
    let submit = Arc::new(MockTrainHarness::default());
    let runner = Arc::new(DirtyReceiptPromoteRunner {
        mode: AtomicU8::new(0),
        promote_calls: Mutex::new(Vec::new()),
        rollback_calls: AtomicUsize::new(0),
    });
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("agent:lead"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        submit,
        runner.clone(),
    );

    // Repeated dirty-receipt rejections never invoke rollback, never mark rev failed or burn
    // canary_failures/block the task, and do not churn promote_train.state version on identical diagnostic.
    let out1 = train.run_promote_once().await.unwrap();
    assert!(matches!(out1, PromoteStepOutcome::TempFail { ref error } if error.contains("unsubmitted/dirty")), "{out1:?}");
    let (st1, ver1) = train.load_state().unwrap();
    assert_eq!(runner.rollback_calls.load(Ordering::SeqCst), 0);
    assert_eq!(st1.consecutive_canary_failures, 0);
    assert!(st1.failed_revs.is_empty(), "{:?}", st1.failed_revs);
    assert!(st1.last_error.as_deref().unwrap_or("").contains("unsubmitted/dirty"));

    let out2 = train.run_promote_once().await.unwrap();
    assert!(matches!(out2, PromoteStepOutcome::TempFail { .. }), "{out2:?}");
    let (st2, ver2) = train.load_state().unwrap();
    assert_eq!(runner.rollback_calls.load(Ordering::SeqCst), 0);
    assert_eq!(st2.consecutive_canary_failures, 0);
    assert_eq!(ver2, ver1, "unchanged dirty-receipt diagnostic must not churn state version");
    assert_eq!(
        store.node_get("t-dirty-1").unwrap().unwrap().body["status"],
        json!("approved"),
        "task must remain approved (not blocked)"
    );

    // Once a clean post-submit `dev_verified.json` is written for rev 501, it promotes cleanly.
    runner.mode.store(1, Ordering::SeqCst);
    let out3 = train.run_promote_once().await.unwrap();
    assert!(matches!(out3, PromoteStepOutcome::Promoted { target_rev: 501, .. }), "{out3:?}");
    let (st3, _) = train.load_state().unwrap();
    assert_eq!(st3.last_promoted_rev, 501);
    assert!(st3.last_error.is_none());
    assert_eq!(runner.rollback_calls.load(Ordering::SeqCst), 0);
    assert_eq!(store.node_get("t-dirty-1").unwrap().unwrap().body["status"], json!("done"));

    // Genuine post-swap canary failure on rev 502 still triggers rollback_main.
    put_flywheel_task(
        &store,
        "t-postswap-2",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_change": "502", "file_scopes": ["plugins/flywheel/**"] }),
    );
    runner.mode.store(2, Ordering::SeqCst);
    let out4 = train.run_promote_once().await.unwrap();
    assert!(
        !matches!(out4, PromoteStepOutcome::Promoted { .. } | PromoteStepOutcome::TempFail { .. }),
        "{out4:?}"
    );
    assert_eq!(runner.rollback_calls.load(Ordering::SeqCst), 1);

    // Real subprocess runner exports FLYWHEEL_PROMOTER_ISOLATED=1 to rollback_cmd on genuine
    // post-swap failures, while skipping rollback_cmd on exit-75 dirty-receipt preflight refusal.
    let tmp = tempfile::tempdir().unwrap();
    let env_out = tmp.path().join("rb_env.txt");
    let mut shell_cfg = cfg;
    shell_cfg.promotion.diff_range_cmd = None;
    shell_cfg.promotion.stage_dev_cmd = Some(vec!["/bin/true".into()]);
    shell_cfg.promotion.promote_main_cmd = Some(vec![
        "/bin/sh".into(),
        "-c".into(),
        "echo 'refusing to promote: dev_verified receipt workspace_dirty=true' >&2; exit 75".into(),
    ]);
    shell_cfg.promotion.rollback_cmd = Some(vec![
        "/bin/sh".into(),
        "-c".into(),
        format!("printf '%s' \"$FLYWHEEL_PROMOTER_ISOLATED\" > '{}'", env_out.display()),
    ]);
    let shell_store = store_with_flywheel(shell_cfg.clone());
    put_flywheel_task(
        &shell_store,
        "t-shell-1",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_change": "601", "file_scopes": ["plugins/flywheel/**"] }),
    );
    let shell_cfg_lock = Arc::new(std::sync::RwLock::new(shell_cfg));
    let shell_train =
        PromoteTrain::new(shell_store, Caller::new("agent:lead"), Arc::clone(&shell_cfg_lock));
    let pre = shell_train.run_promote_once().await.unwrap();
    assert!(matches!(pre, PromoteStepOutcome::TempFail { .. }), "{pre:?}");
    assert!(!env_out.exists(), "rollback_cmd must not run on preflight TempFail");
    shell_cfg_lock.write().unwrap().promotion.promote_main_cmd = Some(vec![
        "/bin/sh".into(),
        "-c".into(),
        "echo 'post-restart /readyz failed' >&2; exit 1".into(),
    ]);
    let _ = shell_train.run_promote_once().await.unwrap();
    assert_eq!(std::fs::read_to_string(&env_out).unwrap(), "1");
}

#[tokio::test]
async fn source_only_intake_gates_health_and_shift_left_on_opt_in_self_source() {
    use impromptu_flywheel::{
        handle_health_findings_triage, handle_triage_rpc, load_all_bindings, load_health_snapshots,
        query_shift_left_status, run_health_suites, ExecutionPhase, FlywheelExecutorConfig,
        FlywheelPipeline, FlywheelSourceConfig, HealthConfig, HealthFindingsTriageReq,
        HealthGateMode, HealthRunReq, HealthSuiteConfig, HealthSuiteKind, PostFixRecheckScheduler,
        ShiftLeftConfig, ShiftLeftSubscriber, SyncSourcesReq, TriageAction, TriageModeKind,
        TriageReq, TriageState, EVENT_REVIEW_DEFECT_RECORDED, EVENT_REVIEW_FAST_TRACK_INVALIDATED,
        EVENT_REVIEW_SHIFT_LEFT, EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN, SHIFT_LEFT_SOURCE_NAME,
    };
    use impromptu_store::{NodeQuery, StoreEvent};
    use std::os::unix::fs::PermissionsExt;

    // Default config has zero sources and shift_left disabled; stock single-user has only feedback.
    let def = FlywheelConfig::default();
    assert!(def.sources.is_empty());
    assert!(!def.shift_left.enabled);
    assert!(def.active_self_source().is_none());
    assert!(!def.is_shift_left_intake_enabled());
    let stock = FlywheelConfig::stock_single_user();
    stock.validate().unwrap();
    assert_eq!(stock.sources.len(), 1);
    assert_eq!(stock.sources[0].id, "feedback");
    assert_eq!(stock.sources[0].effective_kind(), "store_channel");
    assert_eq!(stock.executors.len(), 1);
    assert_eq!(stock.executors[0].id, "impromptu");
    assert!(stock.active_self_source().is_none());
    assert!(!stock.is_shift_left_intake_enabled());

    let tmp = tempfile::tempdir().unwrap();
    let write_script = |name: &str, body: &str| -> String {
        let p = tmp.path().join(name);
        std::fs::write(&p, body).unwrap();
        let mut perms = std::fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).unwrap();
        p.display().to_string()
    };
    let ratchet_file = tmp.path().join("ratchet.toml");
    std::fs::write(&ratchet_file, "schema_version = 1\n[metrics]\ndebt = 1.0\n").unwrap();
    let triage_cmd = write_script(
        "triage_suite.sh",
        concat!(
            "#!/bin/sh\n",
            "printf '%s' '{\"schema_version\":1,\"suite_id\":\"arch\",\"kind\":\"static\",",
            "\"status\":\"fail\",\"metrics\":[{\"id\":\"debt\",\"label\":\"Debt\",\"value\":5.0,\"direction\":\"down\"}],",
            "\"violations\":[{\"gate_id\":\"G1\",\"severity\":\"error\",\"fingerprint\":\"fp-g1\",",
            "\"path\":\"src/lib.rs\",\"summary\":\"boundary leak\"}]}'\n",
        ),
    );
    let blocking_cmd = write_script(
        "blocking_suite.sh",
        concat!(
            "#!/bin/sh\n",
            "printf '%s' '{\"schema_version\":1,\"suite_id\":\"block\",\"kind\":\"static\",",
            "\"status\":\"fail\",\"metrics\":[{\"id\":\"debt\",\"label\":\"Debt\",\"value\":3.0,\"direction\":\"down\"}],",
            "\"violations\":[{\"gate_id\":\"B1\",\"severity\":\"error\",\"fingerprint\":\"fp-b1\",",
            "\"path\":\"src/main.rs\",\"summary\":\"blocking regression\"}]}'\n",
        ),
    );
    let exec_log = tmp.path().join("exec_dispatched.txt");
    let custom_exec_cmd = write_script(
        "custom_exec.sh",
        &format!(
            "#!/bin/sh\ncat >> '{}'\nprintf '\\n' >> '{}'\nprintf '%s' '{{\"execution_id\":\"ext-run-1\",\"phase\":\"queued\"}}'\n",
            exec_log.display(),
            exec_log.display()
        ),
    );

    // 1. Legacy `shift_left.enabled = true, triage = "auto"` + `sources = [feedback]` (no `self`)
    //    and `self.enabled = false` MUST emit 0 tasks and 0 bindings across health & shift_left.
    let base_suites = vec![
        HealthSuiteConfig {
            id: "arch".into(),
            kind: HealthSuiteKind::Static,
            gate: HealthGateMode::Triage,
            schedule_cron: Some("* * * * *".into()),
            ratchet_file: Some(ratchet_file.display().to_string()),
            check_cmd: vec![triage_cmd.clone()],
            ..Default::default()
        },
        HealthSuiteConfig {
            id: "block".into(),
            kind: HealthSuiteKind::Static,
            gate: HealthGateMode::Blocking,
            schedule_cron: Some("* * * * *".into()),
            ratchet_file: Some(ratchet_file.display().to_string()),
            check_cmd: vec![blocking_cmd],
            ..Default::default()
        },
    ];
    for sources in [
        vec![FlywheelSourceConfig::stock_feedback()],
        vec![
            FlywheelSourceConfig::stock_feedback(),
            FlywheelSourceConfig {
                id: "self".into(),
                kind: Some("self".into()),
                enabled: false,
                triage: TriageModeKind::Auto,
                ..Default::default()
            },
        ],
    ] {
        let cfg = FlywheelConfig {
            enabled: true,
            scope_channels: vec!["imp::flywheel".into()],
            executors: vec![FlywheelExecutorConfig::stock_impromptu()],
            sources,
            shift_left: ShiftLeftConfig {
                enabled: true,
                triage: TriageModeKind::Auto,
                min_occurrences: 2,
                ..Default::default()
            },
            health: HealthConfig {
                enabled: true,
                suites: base_suites.clone(),
                ..Default::default()
            },
            ..Default::default()
        };
        cfg.validate().unwrap();
        let store = store_with_flywheel(cfg.clone());
        let owner = impromptu_store::human_caller();
        let sys = Caller::store();
        let t0 = 1_798_200_000_000i64;

        let hr = run_health_suites(
            &store,
            &owner,
            &cfg,
            &HealthRunReq { force: true, ..Default::default() },
            t0,
        )
        .await
        .unwrap();
        assert_eq!(hr.suites_run, 2);
        assert_eq!(hr.triage_emitted, 0);
        assert_eq!(load_health_snapshots(&store).unwrap().len(), 2);

        let pipe = FlywheelPipeline::new(
            store.clone(),
            owner.clone(),
            Arc::new(std::sync::RwLock::new(cfg.clone())),
        );
        let sr = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
        assert_eq!((sr.ingested, sr.dispatched, sr.health_triage_emitted), (0, 0, 0));

        let sched = PostFixRecheckScheduler::new(
            store.clone(),
            owner.clone(),
            Arc::new(std::sync::RwLock::new(cfg.clone())),
        );
        let rr = sched.run_due(t0 + 120_000).await.unwrap();
        assert_eq!(rr.triage_emitted, 0);

        let sub = ShiftLeftSubscriber::new(cfg.clone());
        for seq in 1..=3u64 {
            for (kind, payload) in [
                (
                    EVENT_REVIEW_SHIFT_LEFT,
                    json!({
                        "defect_class": "boundary",
                        "count": 3,
                        "threshold": 2,
                        "task_ids": ["t1", "t2", "t3"],
                        "review_ids": ["r1", "r2", "r3"],
                        "last_seen_ms": t0 + (seq as i64) * 1000,
                        "shift_left": true,
                    }),
                ),
                (
                    EVENT_REVIEW_DEFECT_RECORDED,
                    json!({
                        "task_id": format!("td-{seq}"),
                        "verdict": "changes",
                        "defect_class": "safety",
                        "created_ms": t0 + (seq as i64) * 1000,
                    }),
                ),
                (
                    EVENT_REVIEW_FAST_TRACK_INVALIDATED,
                    json!({ "task_id": format!("tf-{seq}"), "change_id": format!("c{seq}"), "scope": "ui" }),
                ),
                (
                    EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN,
                    json!({ "outcome": "rollback", "tier": "binary", "culprit_class": "test_fail", "revisions": [seq] }),
                ),
            ] {
                let ev = StoreEvent {
                    seq,
                    kind: kind.into(),
                    actor: "agent:reviewer".into(),
                    target: "node:t1".into(),
                    payload,
                    created_at: t0 + (seq as i64) * 1000,
                    client_op_id: None,
                };
                assert!(sub.process_store_event(&store, &sys, &ev, ev.created_at).await.unwrap().is_none());
            }
        }
        assert!(!query_shift_left_status(&store, &cfg, t0 + 5_000).unwrap().enabled);
        assert!(load_all_bindings(&store).unwrap().is_empty());
        assert!(store
            .node_query(NodeQuery { tags: vec!["task".into()], ..Default::default() })
            .unwrap()
            .is_empty());

        // Blocking health gate still rejects closing an in-scope code task while `block` fails.
        put_flywheel_task(
            &store,
            "t-gated",
            "imp::flywheel",
            "approved",
            &[],
            json!({ "submitted_change": "900", "file_scopes": ["src/main.rs"] }),
        );
        let cur = store.node_get("t-gated").unwrap().unwrap();
        let mut done_body = cur.body.clone();
        done_body["status"] = json!("done");
        let err = store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("t-gated".into()),
                    tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:done".into()],
                    body: done_body,
                    expected_version: Some(cur.version),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("block"), "expected blocking gate error, got {err}");

        // Explicit human-initiated "Create fix / triage" on a suite finding still works without `self`
        // and survives a subsequent health run without creating extra unsolicited bindings.
        let manual_out = handle_health_findings_triage(
            &store,
            &owner,
            false,
            &cfg,
            &HealthFindingsTriageReq {
                suite_id: "arch".into(),
                action: TriageAction::Accept,
                fingerprints: vec!["fp-g1".into()],
                gate_id: Some("G1".into()),
                executor: None,
                priority: Some(1),
                until_ms: None,
                reason: None,
                note: Some("explicit human fix".into()),
                expected_version: None,
                client_op_id: Some("op-human-fix".into()),
                caller_principal: None,
                store_path: None,
                http_envelope: false,
            },
        )
        .unwrap();
        assert!(manual_out.created);
        assert_eq!(manual_out.binding.executor_name.as_deref(), Some("impromptu"));
        let hr_after = run_health_suites(
            &store,
            &owner,
            &cfg,
            &HealthRunReq { force: true, ..Default::default() },
            t0 + 60_000,
        )
        .await
        .unwrap();
        assert_eq!((hr_after.triage_emitted, hr_after.triage_resolved), (0, 0));
        assert_eq!(load_all_bindings(&store).unwrap().len(), 1);

        // Post-promote recheck after the explicit human-accepted fix promotes still emits 0
        // unsolicited triage bindings (even with a persistent ratchet breach).
        let disp = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
        assert_eq!(disp.dispatched, 1);
        let fix_tid = load_all_bindings(&store).unwrap()[0]
            .1
            .execution_id
            .clone()
            .unwrap();
        let scheduled = sched.notify_tasks_promoted(&[fix_tid], 901, t0 + 70_000);
        assert_eq!(scheduled, vec!["arch".to_string()]);
        let post_fix = sched.run_due(t0 + 200_000).await.unwrap();
        assert_eq!((post_fix.suites_run, post_fix.triage_emitted), (1, 0));
        assert_eq!(load_all_bindings(&store).unwrap().len(), 1);
    }

    // 2. Opt-in `kind = "self"` defaults to `triage = "manual"`: creates `Pending` bindings routed
    //    to `self.executor` (never auto-dispatched even if `shift_left.triage = "auto"`), dedups,
    //    and dispatches to `custom_cmd` only after human accept.
    let manual_self_cfg = FlywheelConfig::from_value(&json!({
        "executors": [
            { "id": "impromptu", "kind": "impromptu" },
            { "id": "custom_cmd", "kind": "command", "command": [custom_exec_cmd] },
        ],
        "sources": [
            { "id": "self", "kind": "self", "executor": "custom_cmd" },
        ],
        "shift_left": { "triage": "auto", "min_occurrences": 2 },
        "health": {
            "enabled": true,
            "suites": [{
                "id": "arch",
                "kind": "static",
                "gate": "triage",
                "check_cmd": [triage_cmd],
            }],
        },
    }))
    .unwrap();
    assert_eq!(manual_self_cfg.sources[0].triage, TriageModeKind::Manual);
    assert!(manual_self_cfg.is_shift_left_intake_enabled());
    let mstore = store_with_flywheel(manual_self_cfg.clone());
    let owner = impromptu_store::human_caller();
    let sys = Caller::store();
    let t0 = 1_798_210_000_000i64;
    let mhr1 = run_health_suites(
        &mstore,
        &owner,
        &manual_self_cfg,
        &HealthRunReq { force: true, ..Default::default() },
        t0,
    )
    .await
    .unwrap();
    assert_eq!(mhr1.triage_emitted, 1);
    let mhr2 = run_health_suites(
        &mstore,
        &owner,
        &manual_self_cfg,
        &HealthRunReq { force: true, ..Default::default() },
        t0 + 30_000,
    )
    .await
    .unwrap();
    assert_eq!(mhr2.triage_emitted, 0, "repeat health run must dedup");

    let msub = ShiftLeftSubscriber::new(manual_self_cfg.clone());
    for (seq, tid) in [(1u64, "t-a"), (2u64, "t-b"), (3u64, "t-c")] {
        let ev = StoreEvent {
            seq,
            kind: EVENT_REVIEW_DEFECT_RECORDED.into(),
            actor: "agent:rev".into(),
            target: format!("node:{tid}"),
            payload: json!({
                "task_id": tid,
                "verdict": "changes",
                "defect_class": "correctness",
                "created_ms": t0 + (seq as i64) * 1000,
            }),
            created_at: t0 + (seq as i64) * 1000,
            client_op_id: None,
        };
        let prop = msub.process_store_event(&mstore, &sys, &ev, ev.created_at).await.unwrap();
        assert_eq!(prop.is_some(), seq == 2);
        if let Some(p) = prop {
            assert!(!p.auto_accepted);
            assert!(p.task_id.is_none());
        }
    }
    let mbindings = load_all_bindings(&mstore).unwrap();
    assert_eq!(mbindings.len(), 2);
    for (_, b) in &mbindings {
        assert!(matches!(b.triage_state, TriageState::Pending { .. }));
        assert_eq!(b.executor_name.as_deref(), Some("custom_cmd"));
    }
    let mpipe = FlywheelPipeline::new(
        mstore.clone(),
        owner.clone(),
        Arc::new(std::sync::RwLock::new(manual_self_cfg.clone())),
    );
    let msync = mpipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(msync.dispatched, 0);
    assert!(!exec_log.exists());
    assert!(mstore
        .node_query(NodeQuery { tags: vec!["task".into()], ..Default::default() })
        .unwrap()
        .is_empty());

    // Human accepts the health binding -> dispatches to `custom_cmd` (0 local tasks).
    let (health_bid, health_rev) = mbindings
        .iter()
        .find(|(_, b)| b.source_name == "health:arch")
        .map(|(_, b)| (b.binding_id.clone(), b.revision_fingerprint.clone()))
        .unwrap();
    handle_triage_rpc(
        &mstore,
        &owner,
        false,
        &manual_self_cfg,
        &TriageReq {
            action: TriageAction::Accept,
            binding_id: Some(health_bid.clone()),
            source_name: None,
            source_item_id: None,
            expected_revision: Some(health_rev),
            executor: None,
            reason: None,
            until_ms: None,
            status_filter: None,
            caller_principal: None,
        },
    )
    .unwrap();
    let msync2 = mpipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!(msync2.dispatched, 1);
    assert!(std::fs::read_to_string(&exec_log).unwrap().contains(&health_bid));

    // Explicit `shift_left.enabled = false` opts out of shift-left even when `self` is enabled.
    let sl_opt_out = FlywheelConfig::from_value(&json!({
        "sources": [{ "id": "self", "kind": "self", "triage": "auto" }],
        "shift_left": { "enabled": false },
    }))
    .unwrap();
    assert!(sl_opt_out.active_self_source().is_some());
    assert!(!sl_opt_out.is_shift_left_intake_enabled());
    // Direct struct literal with default `shift_left.enabled = false` also stays disabled,
    // and serializing/re-parsing `manual_self_cfg` preserves `shift_left.enabled = true`.
    let sl_struct_default = FlywheelConfig {
        sources: vec![FlywheelSourceConfig {
            id: "self".into(),
            kind: Some("self".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(!sl_struct_default.is_shift_left_intake_enabled());
    let round_tripped =
        FlywheelConfig::from_value(&serde_json::to_value(&manual_self_cfg).unwrap()).unwrap();
    assert!(round_tripped.shift_left.enabled && round_tripped.is_shift_left_intake_enabled());

    // 3. Opt-in `kind = "self"` with `triage = "auto"` auto-accepts and dispatches to its executor.
    let auto_cfg = FlywheelConfig::from_value(&json!({
        "executors": [{ "id": "local_imp", "kind": "impromptu" }],
        "sources": [{ "id": "self", "kind": "self", "triage": "auto", "executor": "local_imp" }],
        "health": {
            "enabled": true,
            "suites": [{
                "id": "arch",
                "kind": "static",
                "gate": "triage",
                "schedule_cron": "* * * * *",
                "check_cmd": [triage_cmd],
            }],
        },
    }))
    .unwrap();
    let astore = store_with_flywheel(auto_cfg.clone());
    let apipe = FlywheelPipeline::new(
        astore.clone(),
        owner.clone(),
        Arc::new(std::sync::RwLock::new(auto_cfg.clone())),
    );
    let async_rep = apipe
        .sync_once(&SyncSourcesReq { source_name: Some("self".into()) })
        .await
        .unwrap();
    assert_eq!((async_rep.health_triage_emitted, async_rep.dispatched), (1, 1));
    let asub = ShiftLeftSubscriber::new(auto_cfg.clone());
    for (seq, tid) in [(1u64, "ta-1"), (2u64, "ta-2")] {
        let ev = StoreEvent {
            seq,
            kind: EVENT_REVIEW_DEFECT_RECORDED.into(),
            actor: "agent:rev".into(),
            target: format!("node:{tid}"),
            payload: json!({
                "task_id": tid,
                "verdict": "changes",
                "defect_class": "hygiene",
                "created_ms": t0 + (seq as i64) * 1000,
            }),
            created_at: t0 + (seq as i64) * 1000,
            client_op_id: None,
        };
        let p = asub.process_store_event(&astore, &sys, &ev, ev.created_at).await.unwrap();
        if seq == 2 {
            let p = p.expect("auto self source must auto-dispatch shift-left proposal");
            assert!(p.auto_accepted);
            let tid = p.task_id.expect("auto task created");
            let tnode = astore.node_get(&tid).unwrap().unwrap();
            assert_eq!(tnode.body["executor"], "local_imp");
        }
    }
    let abindings = load_all_bindings(&astore).unwrap();
    assert_eq!(abindings.len(), 2);
    assert!(abindings.iter().any(|(_, b)| b.source_name == SHIFT_LEFT_SOURCE_NAME
        && b.execution_phase == ExecutionPhase::Queued
        && b.executor_name.as_deref() == Some("local_imp")));
    assert!(abindings.iter().any(|(_, b)| b.source_name == "health:arch"
        && b.execution_phase == ExecutionPhase::Queued
        && b.executor_name.as_deref() == Some("local_imp")));
}

#[tokio::test]
async fn stack_layers_merge_sources_and_executors_by_id_with_provenance_and_validation() {
    use impromptu_core::plugin::{CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD};
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_flywheel::{
        build_triage_list_payload, run_plugin_io_with_store, TriageModeKind,
        METHOD_FLYWHEEL_TRIAGE,
    };
    use impromptu_turn::contract::METHOD_PLUGIN_HELLO;
    use tokio::io::BufReader;

    let tmp = tempfile::tempdir().unwrap();
    let base_dir = tmp.path().join("base");
    let org_dir = tmp.path().join("org");
    let user_dir = tmp.path().join("user");
    for d in [&base_dir, &org_dir, &user_dir] {
        std::fs::create_dir_all(d).unwrap();
    }
    let tok = tmp.path().join("gh.tok");
    std::fs::write(&tok, "test-token\n").unwrap();
    let tok_s = tok.display().to_string();

    std::fs::write(
        base_dir.join("config.toml"),
        concat!(
            "[plugins.flywheel]\n",
            "scope_channels = [\"imp::flywheel\"]\n",
            "[[plugins.flywheel.executors]]\n",
            "id = \"impromptu\"\nlabel = \"Impromptu Base\"\nkind = \"impromptu\"\n",
            "[[plugins.flywheel.executors]]\n",
            "id = \"legacy_exec\"\nlabel = \"Legacy\"\nkind = \"command\"\ncommand = [\"/bin/true\"]\n",
            "[[plugins.flywheel.sources]]\n",
            "id = \"feedback\"\nlabel = \"Feedback\"\nkind = \"store_channel\"\nchannel = \"imp::flywheel\"\ntriage = \"trusted_owners\"\nexecutor = \"impromptu\"\n",
            "[[plugins.flywheel.sources]]\n",
            "id = \"legacy_feed\"\nlabel = \"Legacy Feed\"\nkind = \"command\"\ncommand = [\"/bin/true\"]\ntriage = \"manual\"\nexecutor = \"legacy_exec\"\n",
        ),
    )
    .unwrap();
    std::fs::write(
        org_dir.join("config.toml"),
        format!(
            concat!(
                "[[plugins.flywheel.executors]]\n",
                "id = \"org_runner\"\nlabel = \"Org Runner\"\nkind = \"external\"\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"feedback\"\nlabel = \"Org Feedback\"\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"org_issues\"\nlabel = \"Org Issues\"\nkind = \"github_issues\"\nrepo = \"example-org/widget\"\ngithub_token_file = {tok:?}\ntriage = \"auto\"\nexecutor = \"impromptu\"\n",
            ),
            tok = tok_s
        ),
    )
    .unwrap();
    std::fs::write(
        user_dir.join("config.toml"),
        format!(
            concat!(
                "[ui]\nuser_name = \"localdev\"\n",
                "[[plugins.flywheel.executors]]\n",
                "id = \"legacy_exec\"\nenabled = false\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"legacy_feed\"\nenabled = false\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"org_issues\"\ntriage = \"manual\"\nexecutor = \"org_runner\"\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"oss_issues\"\nlabel = \"OSS Issues\"\nkind = \"github_issues\"\nrepo = \"example-org/project\"\ngithub_token_file = {tok:?}\ntriage = \"manual\"\nexecutor = \"impromptu\"\n",
                "[[plugins.flywheel.sources]]\n",
                "id = \"self\"\nlabel = \"Self Health\"\nkind = \"self\"\nexecutor = \"impromptu\"\n",
            ),
            tok = tok_s
        ),
    )
    .unwrap();
    let root_cfg = tmp.path().join("config.toml");
    std::fs::write(
        &root_cfg,
        format!(
            concat!(
                "[[stack]]\nlabel = \"base\"\npath = {base:?}\n",
                "[[stack]]\nlabel = \"org\"\npath = {org:?}\n",
                "[[stack]]\nlabel = \"user\"\npath = {user:?}\n",
                "[plugins.flywheel]\nshow_in_chat = false\n",
            ),
            base = base_dir.display().to_string(),
            org = org_dir.display().to_string(),
            user = user_dir.display().to_string(),
        ),
    )
    .unwrap();

    let cfg = FlywheelConfig::from_config_path_with_stack(&root_cfg, None).unwrap();
    assert!(!cfg.show_in_chat);
    assert_eq!(cfg.instance_owner.as_deref(), Some("human:localdev"));
    assert!(cfg.active_self_source().is_some());

    let execs = cfg.resolved_executors();
    assert_eq!(
        execs.iter().map(|e| (e.id.as_str(), e.kind.as_str(), e.enabled, e.stack_layer.as_deref())).collect::<Vec<_>>(),
        vec![
            ("impromptu", "impromptu", true, Some("base")),
            ("legacy_exec", "command", false, Some("user")),
            ("org_runner", "external", true, Some("org")),
        ]
    );
    assert_eq!(execs[1].shadowed_layers, vec!["base"]);

    let srcs = cfg.resolved_sources();
    assert_eq!(
        srcs.iter()
            .map(|s| (
                s.id.as_str(),
                s.kind.as_str(),
                s.triage,
                s.executor.as_str(),
                s.enabled,
                s.stack_layer.as_deref(),
            ))
            .collect::<Vec<_>>(),
        vec![
            ("feedback", "store_channel", TriageModeKind::TrustedOwners, "impromptu", true, Some("org")),
            ("legacy_feed", "command", TriageModeKind::Manual, "legacy_exec", false, Some("user")),
            ("org_issues", "github_issues", TriageModeKind::Manual, "org_runner", true, Some("user")),
            ("oss_issues", "github_issues", TriageModeKind::Manual, "impromptu", true, Some("user")),
            ("self", "self", TriageModeKind::Manual, "impromptu", true, Some("user")),
        ]
    );
    assert_eq!(srcs[0].label, "Org Feedback");
    assert_eq!(srcs[0].shadowed_layers, vec!["base"]);
    assert_eq!(srcs[1].shadowed_layers, vec!["base"]);
    assert_eq!(srcs[2].shadowed_layers, vec!["org"]);
    assert_eq!(cfg.sources[0].channel.as_deref(), Some("imp::flywheel"));
    assert_eq!(cfg.sources[2].repo.as_deref(), Some("example-org/widget"));

    let store = impromptu_store::in_memory_store();
    let payload = build_triage_list_payload(&store, &cfg, Some("pending"), None).unwrap();
    let p_execs: Vec<&str> = payload["executors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert_eq!(p_execs, vec!["impromptu", "org_runner"]);
    let fb_proj = payload["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "feedback")
        .unwrap();
    assert_eq!(fb_proj["stack_layer"], "org");
    assert_eq!(fb_proj["shadowed_layers"], json!(["base"]));
    assert_eq!(fb_proj["triage"], "trusted_owners");
    assert_eq!(fb_proj["executor"], "impromptu");

    // OOP `hello` + `config/reload` preserve ID-keyed stack merge even when host sends
    // array-replaced `sources`/`executors` from `core::stack::merge_config_leaf_keys`.
    let (cw, sr) = tokio::io::duplex(64 * 1024);
    let (sw, cr) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(run_plugin_io_with_store(
        BufReader::new(sr),
        sw,
        store.clone(),
        impromptu_store::human_caller(),
        FlywheelConfig::default(),
    ));
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    let array_replaced = json!({
        "sources": [{ "id": "self", "kind": "self", "executor": "impromptu" }],
        "executors": [{ "id": "legacy_exec", "enabled": false }],
    });
    let group_configs = json!({
        "flywheel": { "enabled": true, "config": array_replaced },
    });
    peer.call(
        METHOD_PLUGIN_HELLO,
        json!({
            "rpc_version": CORE_PLUGIN_RPC_VERSION,
            "agent_id": "ui-plugin-host",
            "config": array_replaced,
            "group_configs": group_configs,
            "host": { "config_path": root_cfg },
        }),
        Some(Duration::from_secs(5)),
        None,
    )
    .await
    .unwrap();
    let list1: Value = peer
        .call(
            METHOD_FLYWHEEL_TRIAGE,
            json!({ "action": "list", "status_filter": "pending", "detailed": true }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let ui1 = &list1["ui_payload"];
    assert_eq!(ui1["sources"].as_array().unwrap().len(), 5, "list1={list1}");
    assert_eq!(ui1["executors"].as_array().unwrap().len(), 2, "list1={list1}");
    let legacy_row = ui1["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "legacy_feed")
        .unwrap();
    assert_eq!(legacy_row["enabled"], false);
    assert_eq!(legacy_row["stack_layer"], "user");
    assert_eq!(legacy_row["shadowed_layers"], json!(["base"]));

    // Hot-reload after editing `user/config.toml` picks up updated layer config & provenance.
    let updated_user = std::fs::read_to_string(user_dir.join("config.toml"))
        .unwrap()
        .replace(
            "id = \"self\"\nlabel = \"Self Health\"",
            "id = \"self\"\nlabel = \"Self Auto\"\ntriage = \"auto\"",
        );
    std::fs::write(user_dir.join("config.toml"), updated_user).unwrap();
    peer.call(
        METHOD_CONFIG_RELOAD,
        json!({ "config": array_replaced, "group_configs": group_configs }),
        Some(Duration::from_secs(5)),
        None,
    )
    .await
    .unwrap();
    let list2: Value = peer
        .call(
            METHOD_FLYWHEEL_TRIAGE,
            json!({ "action": "list", "status_filter": "pending", "detailed": true }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let self_row = list2["ui_payload"]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "self")
        .unwrap();
    assert_eq!(self_row["triage"], "auto");
    assert_eq!(self_row["stack_layer"], "user");
    drop(peer);
    srv.abort();
    let _ = tokio::time::timeout(Duration::from_secs(5), srv).await;

    // Fail-closed validation: intra-layer duplicate IDs, dangling/disabled executor refs,
    // all-disabled executors, and invalid `self` triage mode.
    let dup_src = FlywheelConfig::from_labeled_layers(&[(
        "user",
        &json!({ "sources": [{ "id": "fb" }, { "id": "FB" }] }),
    )])
    .unwrap_err();
    assert!(dup_src.contains("duplicate") && dup_src.contains("user"), "{dup_src}");

    let dup_exec = FlywheelConfig::from_labeled_layers(&[(
        "base",
        &json!({ "executors": [{ "id": "imp" }, { "id": "IMP" }] }),
    )])
    .unwrap_err();
    assert!(dup_exec.contains("duplicate") && dup_exec.contains("base"), "{dup_exec}");

    let dangling_nonempty = FlywheelConfig::from_labeled_layers(&[
        ("base", &json!({ "executors": [{ "id": "impromptu", "kind": "impromptu" }] })),
        ("user", &json!({ "sources": [{ "id": "fb", "executor": "missing_exec" }] })),
    ])
    .unwrap_err();
    assert!(dangling_nonempty.contains("missing_exec"), "{dangling_nonempty}");

    let dangling_empty = FlywheelConfig::from_value(&json!({
        "sources": [{ "id": "fb", "executor": "missing_exec" }],
    }))
    .unwrap_err();
    assert!(dangling_empty.contains("missing_exec"), "{dangling_empty}");

    let disabled_exec = FlywheelConfig::from_labeled_layers(&[
        (
            "base",
            &json!({
                "executors": [
                    { "id": "impromptu", "kind": "impromptu" },
                    { "id": "alt", "kind": "external" },
                ],
                "sources": [{ "id": "fb", "executor": "alt" }],
            }),
        ),
        ("user", &json!({ "executors": [{ "id": "alt", "enabled": false }] })),
    ])
    .unwrap_err();
    assert!(disabled_exec.contains("disabled"), "{disabled_exec}");

    let all_disabled_exec = FlywheelConfig::from_value(&json!({
        "executors": [{ "id": "impromptu", "kind": "impromptu", "enabled": false }],
        "sources": [{ "id": "fb", "kind": "store_channel" }],
    }))
    .unwrap_err();
    assert!(all_disabled_exec.contains("no enabled executor"), "{all_disabled_exec}");

    let invalid_self_triage = FlywheelConfig::from_value(&json!({
        "sources": [{ "id": "self", "kind": "self", "triage": "trusted_owners" }],
    }))
    .unwrap_err();
    assert!(invalid_self_triage.contains("self"), "{invalid_self_triage}");

    let gh_empty_trusted = FlywheelConfig::from_value(&json!({
        "sources": [{
            "id": "gh",
            "kind": "github_issues",
            "repo": "example-org/project",
            "triage": "trusted_owners",
        }],
    }))
    .unwrap_err();
    assert!(gh_empty_trusted.contains("trusted_authors"), "{gh_empty_trusted}");
}

#[tokio::test]
async fn owner_scoped_feedback_auto_accepts_only_authenticated_owner_and_scopes_cleanly() {
    use impromptu_flywheel::{
        load_all_bindings, ExecutionPhase, FlywheelPipeline, SyncSourcesReq, TriageState,
    };

    let mut cfg = FlywheelConfig::stock_single_user().with_instance_owner(Some("localdev"));
    cfg.scope_repos = vec!["impromptu".into()];
    cfg.validate().unwrap();

    // Non-Impromptu tasks remain strictly out of scope.
    assert!(!cfg.is_task_in_scope(
        &["task".into(), "channel:cos".into()],
        &json!({ "title": "Other channel", "channel": "cos" }),
    ));
    assert!(!cfg.is_task_in_scope(
        &["task".into(), "channel:imp::flywheel".into(), "repo:other-org/other-app".into()],
        &json!({ "title": "Other repo", "channel": "imp::flywheel" }),
    ));
    assert!(cfg.is_task_in_scope(
        &["task".into(), "channel:imp::flywheel".into()],
        &json!({ "title": "In-scope feedback task", "channel": "imp::flywheel", "flywheel": true }),
    ));

    let store = store_with_flywheel(cfg.clone());
    let owner = impromptu_store::human_caller();
    let localdev = Caller::human("localdev").unwrap();
    let stranger = Caller::human("stranger").unwrap();
    let agent = Caller::agent("worker-1").unwrap();
    let sys = Caller::store();

    let put_fb = |caller: &Caller, id: &str, ch: &str, body: Value| {
        store
            .node_put(
                caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["feedback".into(), "status:open".into(), format!("channel:{ch}")],
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };

    // Trusted owner posts (stock `human:owner`, UI-resolved `human:localdev`, and authenticated `human:localdev`).
    put_fb(&owner, "fb-owner", "imp::flywheel", json!({ "title": "Owner direct", "body": "Fix button" }));
    put_fb(
        &owner,
        "fb-owner-ui",
        "imp::flywheel",
        json!({ "title": "Owner UI handle", "body": "Fix header", "author": "human:localdev" }),
    );
    put_fb(
        &localdev,
        "fb-localdev",
        "imp::flywheel",
        json!({ "title": "Owner principal", "body": "Fix modal" }),
    );

    // Untrusted posts that MUST stay fail-closed (Pending, 0 tasks).
    put_fb(
        &agent,
        "fb-agent-spoof",
        "imp::flywheel",
        json!({ "title": "Agent spoof", "body": "Do X", "author": "human:owner" }),
    );
    put_fb(
        &sys,
        "fb-store-spoof",
        "imp::flywheel",
        json!({ "title": "Store spoof", "body": "Do Y", "author": "human:owner" }),
    );
    put_fb(
        &stranger,
        "fb-other-human",
        "imp::flywheel",
        json!({ "title": "Other human", "body": "Do Z", "author": "human:owner" }),
    );
    put_fb(
        &owner,
        "fb-ui-other",
        "imp::flywheel",
        json!({ "title": "UI other human", "body": "Do W", "author": "human:stranger" }),
    );
    put_fb(
        &owner,
        "fb-anon",
        "imp::flywheel",
        json!({ "title": "Anonymous", "body": "Do Q", "author": "anonymous" }),
    );
    put_fb(
        &owner,
        "fb-ui-agent",
        "imp::flywheel",
        json!({ "title": "UI agent", "body": "Do R", "author": "agent:helper" }),
    );
    // Out-of-scope channel feedback + unrelated task MUST stay untouched.
    put_fb(&owner, "fb-cos", "cos", json!({ "title": "Other channel fb", "body": "Ignore" }));
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("task-unrelated".into()),
                tags: vec!["task".into(), "channel:cos".into(), "status:todo".into()],
                body: json!({ "title": "Unrelated task", "channel": "cos", "status": "todo" }),
                expected_version: None,
            },
        )
        .unwrap();

    let pipe = FlywheelPipeline::new(
        store.clone(),
        owner.clone(),
        Arc::new(std::sync::RwLock::new(cfg)),
    );
    let rep = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    assert_eq!(rep.ingested, 9);
    assert_eq!(rep.dispatched, 3);

    let by_sid: std::collections::HashMap<String, _> = load_all_bindings(&store)
        .unwrap()
        .into_iter()
        .map(|(_, b)| (b.source_item_id.clone(), b))
        .collect();
    assert!(!by_sid.contains_key("fb-cos"));
    for accepted_id in ["fb-owner", "fb-owner-ui", "fb-localdev"] {
        let b = &by_sid[accepted_id];
        assert!(matches!(b.triage_state, TriageState::Accepted { .. }), "{accepted_id}: {b:?}");
        assert_eq!(b.executor_name.as_deref(), Some("impromptu"));
        assert_eq!(b.execution_phase, ExecutionPhase::Queued);
        let tid = b.execution_id.as_deref().unwrap();
        let tnode = store.node_get(tid).unwrap().unwrap();
        assert_eq!(tnode.body["executor"], "impromptu");
        assert_eq!(tnode.body["channel"], "imp::flywheel");
    }
    for held_id in [
        "fb-agent-spoof",
        "fb-store-spoof",
        "fb-other-human",
        "fb-ui-other",
        "fb-anon",
        "fb-ui-agent",
    ] {
        let b = &by_sid[held_id];
        assert!(matches!(b.triage_state, TriageState::Pending { .. }), "{held_id}: {b:?}");
        assert!(b.execution_id.is_none(), "{held_id} must not spawn a task");
    }
    assert_eq!(store.node_get("task-unrelated").unwrap().unwrap().version, 1);

    // Even with `triage = "auto"` on `store_channel`, only the authenticated owner auto-accepts;
    // agent, store, anonymous, and other-human posts stay Pending.
    let auto_fb_cfg = FlywheelConfig::from_value(&json!({
        "sources": [{
            "id": "feedback",
            "kind": "store_channel",
            "channel": "imp::flywheel",
            "triage": "auto",
        }],
    }))
    .unwrap()
    .with_instance_owner(Some("localdev"));
    let store2 = store_with_flywheel(auto_fb_cfg.clone());
    for (caller, id, extra) in [
        (&agent, "fb-a", json!({ "title": "A", "body": "a" })),
        (&sys, "fb-s", json!({ "title": "S", "body": "s" })),
        (&owner, "fb-anon2", json!({ "title": "N", "body": "n", "author": "anonymous" })),
        (&stranger, "fb-other2", json!({ "title": "O", "body": "o", "author": "human:owner" })),
        (&localdev, "fb-owner2", json!({ "title": "OK", "body": "owner auto" })),
    ] {
        store2
            .node_put(
                caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["feedback".into(), "status:open".into(), "channel:imp::flywheel".into()],
                    body: extra,
                    expected_version: None,
                },
            )
            .unwrap();
    }
    let pipe2 = FlywheelPipeline::new(
        store2.clone(),
        owner,
        Arc::new(std::sync::RwLock::new(auto_fb_cfg)),
    );
    let rep2 = pipe2.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!((rep2.ingested, rep2.dispatched), (5, 1));
    let auto_by_sid: std::collections::HashMap<String, _> = load_all_bindings(&store2)
        .unwrap()
        .into_iter()
        .map(|(_, b)| (b.source_item_id.clone(), b))
        .collect();
    assert!(matches!(auto_by_sid["fb-owner2"].triage_state, TriageState::Accepted { .. }));
    for held in ["fb-a", "fb-s", "fb-anon2", "fb-other2"] {
        assert!(matches!(auto_by_sid[held].triage_state, TriageState::Pending { .. }), "{held}");
    }
}

#[tokio::test]
async fn m0_2_multi_user_flywheel_trusted_authors_and_dispatch_pause_policy_transition() {
    use impromptu_flywheel::control::{
        handle_control_rpc, ControlReq, POLICY_TASK_DISPATCH_PAUSE_ID,
    };
    use impromptu_flywheel::source::{FlywheelSource, StoreChannelSource};
    use impromptu_flywheel::FlywheelSourceConfig;
    use impromptu_store::{format_state_node_id, NodeQuery, DEFAULT_HUMAN_PRINCIPAL};

    // 1. `effective_trusted_authors_with_mode` omits `human:owner` in MultiUser mode.
    let src_cfg: FlywheelSourceConfig = serde_json::from_value(json!({
        "id": "fb",
        "kind": "store_channel",
        "channel": "imp::flywheel",
        "triage": "auto"
    }))
    .unwrap();
    let mu_none = src_cfg.effective_trusted_authors_with_mode(None, true);
    assert!(mu_none.is_empty(), "MultiUser without instance_owner must not synthesize human:owner: {mu_none:?}");
    let mu_alice = src_cfg.effective_trusted_authors_with_mode(Some("human:alice"), true);
    assert_eq!(mu_alice, vec!["human:alice".to_string()]);

    // StoreChannelSource on a MultiUser store trusts human:alice (instance_owner), not human:bob.
    let mu_store = impromptu_store::in_memory_store().with_multi_user(true).unwrap();
    let alice = Caller::human("alice").unwrap();
    let bob = Caller::human("bob").unwrap();
    mu_store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("fb-mu-alice".into()),
                tags: vec!["feedback".into(), "status:open".into(), "channel:imp::flywheel".into()],
                body: json!({ "title": "Alice item", "body": "trusted" }),
                expected_version: None,
            },
        )
        .unwrap();
    mu_store
        .node_put(
            &bob,
            NodePutReq {
                id: Some("fb-mu-bob".into()),
                tags: vec!["feedback".into(), "status:open".into(), "channel:imp::flywheel".into()],
                body: json!({ "title": "Bob item", "body": "untrusted" }),
                expected_version: None,
            },
        )
        .unwrap();
    let source = StoreChannelSource::with_instance_owner(src_cfg, Some("human:alice"));
    let polled = source.poll(&mu_store).await.unwrap();
    let by_id: BTreeMap<String, _> = polled
        .into_iter()
        .map(|it| (it.source_item_id.clone(), it))
        .collect();
    assert!(by_id["fb-mu-alice"].trusted_author);
    assert!(!by_id["fb-mu-bob"].trusted_author);

    // 2. Dispatch pause in MultiUser writes `policy:swarm.task_dispatch.pause` under alice with zero human:owner.
    let cfg = FlywheelConfig::default();
    let empty_ledger = BTreeMap::new();
    let pause_req: ControlReq =
        serde_json::from_value(json!({ "action": "pause_dispatch", "reason": "multi-user hold" }))
            .unwrap();
    let paused =
        handle_control_rpc(&mu_store, &alice, false, &cfg, &pause_req, &empty_ledger).unwrap();
    assert!(paused.0.changed);
    assert_eq!(paused.0.receipt.actor, "human:alice");
    let pnode = mu_store.node_get(POLICY_TASK_DISPATCH_PAUSE_ID).unwrap().unwrap();
    assert_eq!(pnode.owner, "human:alice");
    assert_eq!(pnode.body["paused"], true);
    assert!(pnode.has_tag("kind:policy"));
    for n in mu_store.node_query(NodeQuery::default()).unwrap() {
        assert!(
            !n.id.contains(DEFAULT_HUMAN_PRINCIPAL) && n.owner != DEFAULT_HUMAN_PRINCIPAL,
            "unexpected human:owner node: {n:?}"
        );
    }

    // 3. SingleUser legacy transition: existing `state:human:owner:swarm.task_dispatch.pause` is
    //    observed and cleaned up when transitioning via `policy:swarm.task_dispatch.pause`.
    let su_store = impromptu_store::in_memory_store();
    let legacy_id =
        format_state_node_id(DEFAULT_HUMAN_PRINCIPAL, "swarm.task_dispatch.pause").unwrap();
    su_store
        .node_put(
            &human_caller(),
            NodePutReq {
                id: Some(legacy_id.clone()),
                tags: vec!["state".into()],
                body: json!({ "paused": true, "reason": "legacy pause" }),
                expected_version: None,
            },
        )
        .unwrap();
    let resume_req: ControlReq =
        serde_json::from_value(json!({ "action": "resume_dispatch" })).unwrap();
    let resumed =
        handle_control_rpc(&su_store, &human_caller(), false, &cfg, &resume_req, &empty_ledger)
            .unwrap();
    assert!(resumed.0.changed, "resuming legacy active pause must report changed=true");
    let migrated = su_store.node_get(POLICY_TASK_DISPATCH_PAUSE_ID).unwrap().unwrap();
    assert_eq!(migrated.body["paused"], false);
    assert!(
        su_store.node_get(&legacy_id).unwrap().is_none_or(|n| n.deleted),
        "legacy state:human:owner:swarm.task_dispatch.pause must be cleaned up on transition"
    );
}

#[tokio::test]
async fn promote_train_binary_cooldown_coalesces_batches_and_skips_ui_and_docs() {
    let def = FlywheelConfig::default();
    assert_eq!(def.promotion.binary_promote_cooldown_secs, 1_800);
    assert_eq!(def.promotion.lead_turn_drain_grace_secs, 300);

    let mut bad = FlywheelConfig::default();
    bad.promotion.binary_promote_cooldown_secs = 86_401;
    assert!(bad.validate().is_err());
    let mut bad_grace = FlywheelConfig::default();
    bad_grace.promotion.lead_turn_drain_grace_secs = 3_601;
    assert!(bad_grace.validate().is_err());

    let mut cfg = train_test_cfg();
    cfg.promotion.binary_promote_cooldown_secs = 1_800;
    let store = store_with_flywheel(cfg.clone());
    let harness = MockTrainHarness::new();
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        harness.clone(),
        harness.clone(),
    );

    // 1. First binary batch (100) promotes immediately and persists last_binary_promoted_at_ms.
    put_flywheel_task(
        &store,
        "t-100",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 100, "file_scopes": ["plugins/a/**"] }),
    );
    assert!(matches!(
        train.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Promoted { target_rev: 100, tier: BatchTier::Binary, .. }
    ));
    let (st_after_100, _) = train.load_state().unwrap();
    let first_bin_ms = st_after_100.last_binary_promoted_at_ms.expect("binary timestamp persisted");

    // 2. Docs-only (101) and UI-only (102) fast paths are NOT delayed by the binary cooldown.
    put_flywheel_task(
        &store,
        "t-101",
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
    assert!(matches!(
        train.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Promoted { target_rev: 101, tier: BatchTier::DocsOnly, .. }
    ));

    put_flywheel_task(
        &store,
        "t-102",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 102, "file_scopes": ["ui/**"] }),
    );
    harness.diff_result.lock().unwrap().insert(
        (101, 102),
        DiffRangeResult {
            files: vec![
                RepoChangedFile::new("ui/core/app.ts", false),
                RepoChangedFile::new("ui/core/dist/app.js", false),
            ],
            per_rev: BTreeMap::from([(
                102,
                vec![
                    RepoChangedFile::new("ui/core/app.ts", false),
                    RepoChangedFile::new("ui/core/dist/app.js", false),
                ],
            )]),
        },
    );
    assert!(matches!(
        train.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Promoted { target_rev: 102, tier: BatchTier::UiOnly, .. }
    ));
    assert_eq!(harness.ui_calls.lock().unwrap().as_slice(), &[(101, 102, 100)]);
    assert_eq!(
        train.load_state().unwrap().0.last_binary_promoted_at_ms,
        Some(first_bin_ms),
        "UI/docs promotions must not reset the binary cooldown clock"
    );

    // 3. Binary batch 103 inside cooldown defers and caches classification (no diff_range churn).
    put_flywheel_task(
        &store,
        "t-103",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 103, "file_scopes": ["plugins/b/**"] }),
    );
    let d1 = train.run_promote_once().await.unwrap();
    assert_eq!(
        d1,
        PromoteStepOutcome::DeferredForCooldown {
            target_rev: 103,
            cooldown_until_ms: first_bin_ms + 1_800_000,
        }
    );
    let diffs_after_d1 = harness.diff_calls.lock().unwrap().len();
    assert_eq!(train.run_promote_once().await.unwrap(), d1);
    assert_eq!(
        harness.diff_calls.lock().unwrap().len(),
        diffs_after_d1,
        "repeated polls of the same deferred binary batch must not re-run diff_range"
    );
    let defer_103_events = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.kind == impromptu_flywheel::EVENT_TRACE_PROMOTE_TRAIN
                && e.payload["action"] == "binary_cooldown_deferred"
                && e.payload["target_rev"] == 103
        })
        .count();
    assert_eq!(defer_103_events, 1);

    // 4. Second binary batch 104 also defers; cooldown survives a fresh PromoteTrain restart.
    put_flywheel_task(
        &store,
        "t-104",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 104, "file_scopes": ["plugins/c/**"] }),
    );
    assert!(matches!(
        train.run_promote_once().await.unwrap(),
        PromoteStepOutcome::DeferredForCooldown { target_rev: 104, .. }
    ));
    let restarted = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );
    assert!(matches!(
        restarted.run_promote_once().await.unwrap(),
        PromoteStepOutcome::DeferredForCooldown { target_rev: 104, .. }
    ));
    assert_eq!(harness.promote_calls.lock().unwrap().as_slice(), &[(100, BatchTier::Binary, 100)]);

    // 5. Once cooldown elapses, 103 and 104 coalesce into ONE binary promotion at 104.
    let (mut st, ver) = restarted.load_state().unwrap();
    st.last_binary_promoted_at_ms = Some(store.now_ms() - 1_801_000);
    restarted.save_state(&st, ver).unwrap();
    assert_eq!(
        restarted.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Promoted {
            target_rev: 104,
            max_binary_cl: 104,
            tier: BatchTier::Binary,
            closed_tasks: vec!["t-103".into(), "t-104".into()],
        }
    );
    assert_eq!(
        harness.promote_calls.lock().unwrap().as_slice(),
        &[(100, BatchTier::Binary, 100), (104, BatchTier::Binary, 104)]
    );

    // 6. A newer operator kick_requested_at_ms bypasses the active cooldown.
    put_flywheel_task(
        &store,
        "t-105",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 105, "file_scopes": ["plugins/d/**"] }),
    );
    assert!(matches!(
        restarted.run_promote_once().await.unwrap(),
        PromoteStepOutcome::DeferredForCooldown { target_rev: 105, .. }
    ));
    let (mut st, ver) = restarted.load_state().unwrap();
    st.kick_requested_at_ms = Some(st.last_binary_promoted_at_ms.unwrap() + 1);
    st.control_seq += 1;
    restarted.save_state(&st, ver).unwrap();
    assert!(matches!(
        restarted.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Promoted { target_rev: 105, tier: BatchTier::Binary, .. }
    ));
}

#[tokio::test]
async fn promote_train_drains_active_lead_turn_and_bounds_hung_turn() {
    let mut cfg = train_test_cfg();
    cfg.promotion.lead_turn_drain_grace_secs = 10;
    let store = store_with_flywheel(cfg.clone());
    let cfg_arc = Arc::new(std::sync::RwLock::new(cfg));
    let harness = MockTrainHarness::new();
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::clone(&cfg_arc),
        harness.clone(),
        harness.clone(),
    );
    let put_lead = |tags: Vec<&str>, meta: Value| {
        store
            .node_put(
                &Caller::new("human:owner"),
                NodePutReq {
                    id: Some("agent:lead".into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    body: json!({ "meta": meta }),
                    expected_version: None,
                },
            )
            .unwrap();
    };
    let has_trace = |action: &str, rev: u64| {
        store.events_since(0, None).unwrap().into_iter().any(|e| {
            e.kind == impromptu_flywheel::EVENT_TRACE_PROMOTE_TRAIN
                && e.payload["action"] == action
                && e.payload["target_rev"] == rev
        })
    };

    // Case A: Active live agent:lead turn finishes -> waits before cutover, then promotes promptly.
    put_lead(vec!["actor", "role:lead"], json!({ "active_turn": true, "pid": std::process::id() }));
    put_flywheel_task(
        &store,
        "t-200",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 200, "file_scopes": ["plugins/a/**"] }),
    );
    let t_a = train.clone();
    let fut_a = tokio::spawn(async move { t_a.run_promote_once().await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while !has_trace("lead_turn_drain_started", 200) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("drain started event emitted");
    assert_eq!(harness.canary_calls.lock().unwrap().len(), 1);
    assert!(harness.promote_calls.lock().unwrap().is_empty(), "must not cut over mid-turn");
    put_lead(
        vec!["actor", "role:lead"],
        json!({ "active_turn": false, "pid": std::process::id() }),
    );
    let out_a = tokio::time::timeout(Duration::from_secs(3), fut_a).await.unwrap().unwrap().unwrap();
    assert!(matches!(out_a, PromoteStepOutcome::Promoted { target_rev: 200, .. }));
    assert!(has_trace("lead_turn_drained", 200));

    // Case B: Hung agent:lead turn force-promotes once the bounded grace window expires.
    cfg_arc.write().unwrap().promotion.lead_turn_drain_grace_secs = 1;
    put_lead(vec!["actor", "role:lead"], json!({ "active_turn": true, "pid": std::process::id() }));
    put_flywheel_task(
        &store,
        "t-201",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 201, "file_scopes": ["plugins/a/**"] }),
    );
    let started = std::time::Instant::now();
    let out_b = tokio::time::timeout(Duration::from_secs(4), train.run_promote_once())
        .await
        .unwrap()
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(900));
    assert!(matches!(out_b, PromoteStepOutcome::Promoted { target_rev: 201, .. }));
    assert!(has_trace("lead_turn_drain_expired", 201));

    // Case C: Stale active_turn with a dead PID or offline tag does not delay cutover.
    cfg_arc.write().unwrap().promotion.lead_turn_drain_grace_secs = 10;
    let mut dead_child = std::process::Command::new("true").spawn().unwrap();
    let dead_pid = dead_child.id();
    let _ = dead_child.wait().unwrap();
    put_lead(vec!["actor", "role:lead"], json!({ "active_turn": true, "pid": dead_pid }));
    put_flywheel_task(
        &store,
        "t-202",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 202, "file_scopes": ["plugins/a/**"] }),
    );
    let out_c = tokio::time::timeout(Duration::from_secs(2), train.run_promote_once())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(out_c, PromoteStepOutcome::Promoted { target_rev: 202, .. }));
    assert!(!has_trace("lead_turn_drain_started", 202));

    put_lead(
        vec!["actor", "role:lead", "offline"],
        json!({ "active_turn": true, "pid": std::process::id() }),
    );
    put_flywheel_task(
        &store,
        "t-203",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 203, "file_scopes": ["plugins/a/**"] }),
    );
    let out_c2 = tokio::time::timeout(Duration::from_secs(2), train.run_promote_once())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(out_c2, PromoteStepOutcome::Promoted { target_rev: 203, .. }));
    assert!(!has_trace("lead_turn_drain_started", 203));

    // Case D: Pausing promotion while draining aborts before promote_main_rev runs.
    put_lead(vec!["actor", "role:lead"], json!({ "active_turn": true, "pid": std::process::id() }));
    put_flywheel_task(
        &store,
        "t-204",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 204, "file_scopes": ["plugins/a/**"] }),
    );
    let t_d = train.clone();
    let fut_d = tokio::spawn(async move { t_d.run_promote_once().await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while !has_trace("lead_turn_drain_started", 204) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("drain started for 204");
    let (mut st, ver) = train.load_state().unwrap();
    st.paused = true;
    st.control_seq += 1;
    train.save_state(&st, ver).unwrap();
    let out_d = tokio::time::timeout(Duration::from_secs(3), fut_d).await.unwrap().unwrap().unwrap();
    assert_eq!(out_d, PromoteStepOutcome::Idle);
    assert!(harness.promote_calls.lock().unwrap().iter().all(|(rev, _, _)| *rev != 204));

    // Case E: Active agent:lead-f-* reply fork drains even when agent:lead is idle; retiring it
    // unblocks cutover promptly, while an unrelated active worker does not trigger lead drain.
    let (mut st, ver) = train.load_state().unwrap();
    st.paused = false;
    st.control_seq += 1;
    train.save_state(&st, ver).unwrap();
    put_lead(
        vec!["actor", "role:lead"],
        json!({ "active_turn": false, "pid": std::process::id() }),
    );
    let put_actor = |id: &str, tags: Vec<&str>, meta: Value| {
        store
            .node_put(
                &Caller::new("human:owner"),
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    body: json!({ "meta": meta }),
                    expected_version: None,
                },
            )
            .unwrap();
    };
    put_actor(
        "agent:lead-f-7a",
        vec!["actor", "fork_of:lead"],
        json!({ "active_turn": true, "pid": std::process::id() }),
    );
    put_actor(
        "agent:worker-9",
        vec!["actor", "role:worker"],
        json!({ "active_turn": true, "pid": std::process::id() }),
    );
    put_flywheel_task(
        &store,
        "t-205",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 205, "file_scopes": ["plugins/a/**"] }),
    );
    let t_e = train.clone();
    let fut_e = tokio::spawn(async move { t_e.run_promote_once().await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while !has_trace("lead_turn_drain_started", 205) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("drain started for active lead-f-* fork");
    assert!(harness.promote_calls.lock().unwrap().iter().all(|(rev, _, _)| *rev != 205));
    let fork_ev = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .find(|e| {
            e.kind == impromptu_flywheel::EVENT_TRACE_PROMOTE_TRAIN
                && e.payload["action"] == "lead_turn_drain_started"
                && e.payload["target_rev"] == 205
        })
        .unwrap();
    assert_eq!(fork_ev.payload["actors"], json!(["agent:lead-f-7a"]));
    put_actor(
        "agent:lead-f-7a",
        vec!["actor", "fork_of:lead", "retired"],
        json!({ "active_turn": true, "pid": std::process::id() }),
    );
    let out_e = tokio::time::timeout(Duration::from_secs(3), fut_e).await.unwrap().unwrap().unwrap();
    assert!(matches!(out_e, PromoteStepOutcome::Promoted { target_rev: 205, .. }));
    assert!(has_trace("lead_turn_drained", 205));
}

#[tokio::test]
async fn promote_train_batch_id_stays_monotonic_across_restarts_and_lanes() {
    let cfg = train_test_cfg();
    let store = store_with_flywheel(cfg.clone());
    let harness = MockTrainHarness::new();
    let mk_train = || {
        PromoteTrain::with_runners(
            store.clone(),
            Caller::new("human:owner"),
            Arc::new(std::sync::RwLock::new(cfg.clone())),
            harness.clone(),
            harness.clone(),
        )
    };

    // Seed MergeTrainState at 2057 with empty PromoteTrainState (simulates Lane 2 running after
    // restart before Lane 1 finishes boot recovery).
    let seeder = mk_train();
    seeder
        .save_merge_train_state(
            &MergeTrainState { next_batch_seq: 2057, ..Default::default() },
            0,
        )
        .unwrap();

    put_flywheel_task(
        &store,
        "t-300",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 300, "file_scopes": ["plugins/a/**"] }),
    );
    let train1 = mk_train();
    assert!(matches!(
        train1.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Promoted { target_rev: 300, .. }
    ));
    assert_eq!(train1.load_state().unwrap().0.next_batch_seq, 2058);

    // Restart while MergeTrainState is still 2057: must advance to 2059 (no duplicate 2058 or 1).
    put_flywheel_task(
        &store,
        "t-301",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 301, "file_scopes": ["plugins/a/**"] }),
    );
    let train2 = mk_train();
    assert!(matches!(
        train2.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Promoted { target_rev: 301, .. }
    ));
    assert_eq!(train2.load_state().unwrap().0.next_batch_seq, 2059);

    // Restart with a higher active_prep.batch_id (2065) than next_batch_seq (2060): advances to 2066.
    let (_, mt_ver) = train2.load_merge_train_state().unwrap();
    train2
        .save_merge_train_state(
            &MergeTrainState {
                next_batch_seq: 2060,
                active_prep: Some(ActivePrepState {
                    batch_id: 2065,
                    base_rev: Some(301),
                    phase: "verifying".into(),
                    candidate_task_ids: vec!["t-prep".into()],
                    pid: 1,
                    started_at_ms: store.now_ms(),
                }),
                ..Default::default()
            },
            mt_ver,
        )
        .unwrap();
    put_flywheel_task(
        &store,
        "t-302",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 302, "file_scopes": ["plugins/a/**"] }),
    );
    let train3 = mk_train();
    assert!(matches!(
        train3.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Promoted { target_rev: 302, .. }
    ));

    // A failed promotion (2067) still persists next_batch_seq so the next restart emits 2068.
    harness.failing_cls.lock().unwrap().insert(303);
    put_flywheel_task(
        &store,
        "t-303",
        "imp::flywheel",
        "approved",
        &[],
        json!({ "submitted_cl": 303, "file_scopes": ["plugins/a/**"] }),
    );
    let train4 = mk_train();
    assert!(matches!(train4.run_promote_once().await.unwrap(), PromoteStepOutcome::Failed { .. }));
    assert_eq!(train4.load_state().unwrap().0.next_batch_seq, 2067);

    harness.failing_cls.lock().unwrap().remove(&303);
    let train5 = mk_train();
    assert!(matches!(
        train5.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Promoted { target_rev: 303, .. }
    ));

    let promoted_ids: Vec<(u64, u64)> = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_BATCH_PROMOTED)
        .map(|e| (e.payload["rev"].as_u64().unwrap(), e.payload["batch_id"].as_u64().unwrap()))
        .collect();
    assert_eq!(promoted_ids, vec![(300, 2058), (301, 2059), (302, 2066), (303, 2068)]);
}

