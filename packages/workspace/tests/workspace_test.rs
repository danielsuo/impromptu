//! Behavioral integration tests for `impromptu_workspace` (`Workspace`, `GitWorktree`, `TempDir`,
//! `RuntimeCwd`, `serve_on_builder`, and OOP `impromptu-workspace`).

use async_trait::async_trait;
use impromptu_core::{CancellationToken, Context, EventQueue, Func, Output, Plugin};
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::{
    plugin_spec_from_manifest,
    ConfigReloadParams,
    ConfigReloadResult,
    GroupConfigEntry,
    HelloParams,
    HelloReply,
    HostContext,
    PluginManifest,
    PluginPolicyConfig,
    PluginSpec,
    ShutdownParams,
    ToolCallParams,
    ToolCallResult,
    ToolDecl,
    ToolsListParams,
    ToolsListResult,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_CONFIG_RELOAD,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::tool::{ContextToolExt, DoorClass, FuncToolExt, ToolInvocation};
use impromptu_workspace::{
    now_epoch_ms, plugin_builder, run_stdio_plugin_with_io, MergeStrategy, RuntimeCwd, Workspace,
    WorkspaceBackend, WorkspaceConfig, WorkspaceCreateReq, WorkspaceDiff, WorkspaceDiffReq,
    WorkspaceError, WorkspaceGcReq, WorkspaceGcResult, WorkspaceInfo, WorkspaceIntegrateResult,
    WorkspaceListReq, WorkspaceMergeReq, WorkspaceSyncReq, ALL_WORKSPACE_TOOLS,
    BACKEND_GIT_WORKTREE, BACKEND_TEMPDIR, GROUP_WORKSPACE, PLUGIN_NAME, TOOL_WORKSPACE_CREATE,
    TOOL_WORKSPACE_DIFF, TOOL_WORKSPACE_GC, TOOL_WORKSPACE_LIST, TOOL_WORKSPACE_MERGE,
    TOOL_WORKSPACE_SYNC,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tempfile::TempDir as ScratchDir;

fn has_git_binary() -> bool {
    if Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success()) {
        return true;
    }
    let require = std::env::var("IMP_REQUIRE_GIT").ok().as_deref() == Some("1")
        || std::env::var_os("CARGO").is_some();
    assert!(!require, "`git` binary is required in PATH for GitWorktree tests");
    false
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .output()
        .unwrap_or_else(|e| panic!("spawn git {args:?}: {e}"));
    assert!(
        out.status.success(),
        "git {args:?} in {} failed ({}): stdout={} stderr={}",
        cwd.display(),
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_git_repo(dir: &Path) -> String {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Test User"]);
    git(dir, &["config", "user.email", "test@example.invalid"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    fs::write(dir.join("hello.txt"), "line1\nline2\n").unwrap();
    git(dir, &["add", "hello.txt"]);
    git(dir, &["commit", "-m", "initial"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn commit_file(dir: &Path, rel: &str, contents: &str, msg: &str) -> String {
    if let Some(parent) = dir.join(rel).parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(dir.join(rel), contents).unwrap();
    git(dir, &["add", "--", rel]);
    git(dir, &["commit", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

fn make_workspace(root: &Path) -> Workspace {
    Workspace::new(WorkspaceConfig {
        root_dir: root.to_path_buf(),
        command_timeout_ms: 30_000,
        max_copy_bytes: 16 * 1024 * 1024,
    })
}

async fn invoke_ctx_tool(ctx: &mut Context, name: &str, args: Value) -> Result<Value, String> {
    let call = ToolInvocation { id: "c1".into(), name: name.into(), args };
    let q = EventQueue::default();
    let cancel = CancellationToken::new();
    let res = ctx
        .invoke_tool_checked(call, 1, &q, &cancel)
        .await
        .expect("tool invocation not preempted");
    match res.output {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("bad JSON `{text}`: {e}")),
        Err(e) => Err(e),
    }
}

fn install_oop_tools(ctx: &mut Context, peer: &RpcPeer, tools: &[ToolDecl]) {
    for decl in tools {
        let peer = peer.clone();
        let name = decl.name.clone();
        let door = DoorClass::from_slug(decl.effective_door_slug()).unwrap_or_default();
        let schema = json!({
            "name": decl.name,
            "description": decl.description,
            "parameters": decl.parameters,
        });
        let func = Func::tool(schema, move |inp| {
            let peer = peer.clone();
            let name = name.clone();
            async move {
                let params = ToolCallParams {
                    name: name.clone(),
                    args: inp.event.payload,
                    turn: inp.seq,
                };
                let res: ToolCallResult = peer
                    .call_typed(
                        METHOD_TOOLS_CALL,
                        &params,
                        Some(std::time::Duration::from_secs(30)),
                        None,
                    )
                    .await
                    .map_err(|e| format!("plugin '{PLUGIN_NAME}' tool '{name}': {e}"))?;
                Ok(Output::text(res.text.unwrap_or_default()))
            }
        })
        .with_door(door);
        ctx.tool(func);
    }
}

fn find_workspace_oop_bin() -> PathBuf {
    if let Some(bin) = option_env!("CARGO_BIN_EXE_impromptu-workspace") {
        let p = PathBuf::from(bin);
        if p.is_file() {
            return p.canonicalize().unwrap_or(p);
        }
    }
    if let (Ok(srcdir), Ok(ws), Some(rel)) = (
        std::env::var("TEST_SRCDIR"),
        std::env::var("TEST_WORKSPACE"),
        option_env!("IMP_WORKSPACE_BIN_REL"),
    ) {
        let p = PathBuf::from(srcdir).join(ws).join(rel);
        if p.is_file() {
            return p.canonicalize().unwrap_or(p);
        }
    }
    impromptu_workspace::find_workspace_bin()
        .expect("impromptu-workspace OOP binary must be built for integration tests")
}

#[tokio::test]
async fn git_worktree_create_fork_list_diff_and_sync() {
    if !has_git_binary() {
        return;
    }
    let scratch = ScratchDir::new().unwrap();
    let repo = scratch.path().join("repo");
    let base = init_git_repo(&repo);
    let ws = make_workspace(&scratch.path().join("state"));

    // Clean auto-probed create selects `git_worktree`.
    let clean = ws
        .create(WorkspaceCreateReq {
            name: Some("clean-wt".into()),
            source_cwd: Some(repo.clone()),
            branch: Some("feat/clean".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(clean.id, "clean-wt");
    assert_eq!(clean.uri, "workspace://git_worktree/clean-wt");
    assert_eq!(clean.backend, BACKEND_GIT_WORKTREE);
    assert_eq!(clean.base_rev.as_deref(), Some(base.as_str()));
    assert_eq!(clean.head_rev.as_deref(), Some(base.as_str()));
    assert_eq!(clean.branch.as_deref(), Some("feat/clean"));
    assert!(!clean.dirty);
    assert!(clean.path.join("hello.txt").is_file());
    // Registry lives in sidecar state dir — zero pollution in source repo.
    assert_eq!(git(&repo, &["status", "--porcelain=v1"]), "");

    // `fork: true` carries staged, unstaged, and untracked files into an isolated worktree.
    fs::write(repo.join("staged.txt"), "staged payload\n").unwrap();
    git(&repo, &["add", "staged.txt"]);
    fs::write(repo.join("hello.txt"), "line1\nline2-edited\n").unwrap();
    fs::write(repo.join("notes.txt"), "untracked note\n").unwrap();

    let forked = ws
        .create(WorkspaceCreateReq {
            name: Some("forked-wt".into()),
            source_cwd: Some(repo.clone()),
            fork: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(forked.dirty);
    assert_eq!(fs::read_to_string(forked.path.join("staged.txt")).unwrap(), "staged payload\n");
    assert_eq!(fs::read_to_string(forked.path.join("hello.txt")).unwrap(), "line1\nline2-edited\n");
    assert_eq!(fs::read_to_string(forked.path.join("notes.txt")).unwrap(), "untracked note\n");

    // Reset repo working tree so main can advance cleanly.
    git(&repo, &["reset", "--hard", "HEAD"]);
    fs::remove_file(repo.join("notes.txt")).unwrap();

    // `diff` returns sorted changed_files (including untracked), unified patch, stat_only, and UTF-8 truncation.
    let diff =
        ws.diff(WorkspaceDiffReq { id: "forked-wt".into(), ..Default::default() }).await.unwrap();
    assert!(diff.dirty);
    assert_eq!(diff.changed_files, vec!["hello.txt", "notes.txt", "staged.txt"]);
    assert!(diff.patch.contains("+line2-edited"));
    assert!(diff.patch.contains("+staged payload"));
    assert!(diff.patch.contains("+untracked note"));
    assert!(!diff.truncated);

    let stat = ws
        .diff(WorkspaceDiffReq {
            id: "forked-wt".into(),
            paths: vec!["hello.txt".into()],
            stat_only: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(stat.changed_files, vec!["hello.txt"]);
    assert!(stat.patch.contains("hello.txt"));

    let trunc = ws
        .diff(WorkspaceDiffReq { id: "forked-wt".into(), max_bytes: 24, ..Default::default() })
        .await
        .unwrap();
    assert!(trunc.truncated);
    assert!(trunc.patch.len() <= 24);

    // `list` reports live dirty state for both workspaces.
    let listed = ws.list(WorkspaceListReq::default()).await.unwrap();
    assert_eq!(listed.len(), 2);
    let by_id: BTreeMap<_, _> = listed.into_iter().map(|w| (w.id.clone(), w)).collect();
    assert!(!by_id["clean-wt"].dirty);
    assert!(by_id["forked-wt"].dirty);

    // Clean `sync`: commit non-overlapping change in `clean-wt` while main advances elsewhere.
    commit_file(&clean.path, "feature.txt", "from clean-wt\n", "add feature");
    let main_c2 = commit_file(&repo, "upstream.txt", "from main\n", "add upstream");
    let synced = ws
        .sync(WorkspaceSyncReq { id: "clean-wt".into(), onto: Some(main_c2.clone()) })
        .await
        .unwrap();
    assert!(synced.ok, "expected clean sync: {synced:?}");
    assert!(synced.conflicts.is_empty());
    assert!(clean.path.join("upstream.txt").is_file());
    assert!(clean.path.join("feature.txt").is_file());

    // Conflicting `sync`: auto-aborts rebase, reports conflict file, and preserves clean-wt HEAD.
    let pre_conflict_head = git(&clean.path, &["rev-parse", "HEAD"]);
    let conflict_main = commit_file(&repo, "feature.txt", "conflicting main\n", "conflict on main");
    let bad_sync = ws
        .sync(WorkspaceSyncReq { id: "clean-wt".into(), onto: Some(conflict_main) })
        .await
        .unwrap();
    assert!(!bad_sync.ok);
    assert_eq!(bad_sync.conflicts, vec!["feature.txt"]);
    assert_eq!(git(&clean.path, &["rev-parse", "HEAD"]), pre_conflict_head);
    assert_eq!(git(&clean.path, &["status", "--porcelain=v1"]), "");
}

#[tokio::test]
async fn git_worktree_merge_all_four_strategies_and_conflict_abort() {
    if !has_git_binary() {
        return;
    }
    let scratch = ScratchDir::new().unwrap();
    let repo = scratch.path().join("repo");
    init_git_repo(&repo);
    let ws = make_workspace(&scratch.path().join("state"));

    // 1. FastForward (and verify non-FF fails cleanly when diverged).
    let w_ff = ws
        .create(WorkspaceCreateReq {
            name: Some("m-ff".into()),
            source_cwd: Some(repo.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let ff_commit = commit_file(&w_ff.path, "ff.txt", "ff\n", "ff change");
    let r_ff = ws
        .merge(WorkspaceMergeReq {
            id: "m-ff".into(),
            into: Some("main".into()),
            strategy: MergeStrategy::FastForward,
            message: None,
        })
        .await
        .unwrap();
    assert!(r_ff.ok && r_ff.head_rev.as_deref() == Some(ff_commit.as_str()));
    assert!(repo.join("ff.txt").is_file());
    // `workspace_merge` never auto-deletes the workspace, and post-merge clean GC succeeds.
    assert!(w_ff.path.is_dir());
    let gc_ff = ws
        .gc(WorkspaceGcReq { id: Some("m-ff".into()), prune_clean: false, force: false })
        .await
        .unwrap();
    assert_eq!(gc_ff.removed, vec!["m-ff"]);

    // 2. Rebase strategy (when main has diverged; also verify FastForward rejects divergence).
    let w_reb = ws
        .create(WorkspaceCreateReq {
            name: Some("m-rebase".into()),
            source_cwd: Some(repo.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    commit_file(&w_reb.path, "rebased.txt", "rebased\n", "rebased change");
    commit_file(&repo, "main_div1.txt", "div1\n", "main div 1");

    let non_ff = ws
        .merge(WorkspaceMergeReq {
            id: "m-rebase".into(),
            strategy: MergeStrategy::FastForward,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!non_ff.ok);
    assert!(!repo.join("rebased.txt").exists());

    let r_reb = ws
        .merge(WorkspaceMergeReq {
            id: "m-rebase".into(),
            strategy: MergeStrategy::Rebase,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(r_reb.ok, "{r_reb:?}");
    assert!(repo.join("rebased.txt").is_file());
    ws.gc(WorkspaceGcReq { id: Some("m-rebase".into()), prune_clean: false, force: false })
        .await
        .unwrap();

    // 3. Squash strategy (collapses multiple commits, allows clean post-merge GC, and still
    //    refuses GC if a new unmerged commit lands after the squash).
    let w_sq = ws
        .create(WorkspaceCreateReq {
            name: Some("m-squash".into()),
            source_cwd: Some(repo.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    commit_file(&w_sq.path, "sq1.txt", "one\n", "sq part 1");
    commit_file(&w_sq.path, "sq2.txt", "two\n", "sq part 2");
    let before_sq_count: usize = git(&repo, &["rev-list", "--count", "HEAD"]).parse().unwrap();
    let r_sq = ws
        .merge(WorkspaceMergeReq {
            id: "m-squash".into(),
            strategy: MergeStrategy::Squash,
            message: Some("squashed feature".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(r_sq.ok, "{r_sq:?}");
    let after_sq_count: usize = git(&repo, &["rev-list", "--count", "HEAD"]).parse().unwrap();
    assert_eq!(after_sq_count, before_sq_count + 1);
    assert_eq!(git(&repo, &["log", "-1", "--format=%s"]), "squashed feature");
    assert!(repo.join("sq1.txt").is_file() && repo.join("sq2.txt").is_file());
    ws.gc(WorkspaceGcReq { id: Some("m-squash".into()), prune_clean: false, force: false })
        .await
        .unwrap();

    // 4. ThreeWay strategy (creates merge commit with 2 parents, plus conflict safety).
    let w_3w = ws
        .create(WorkspaceCreateReq {
            name: Some("m-3way".into()),
            source_cwd: Some(repo.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    commit_file(&w_3w.path, "three.txt", "three\n", "three-way branch");
    commit_file(&repo, "main_div2.txt", "div2\n", "main div 2");
    let r_3w = ws
        .merge(WorkspaceMergeReq {
            id: "m-3way".into(),
            strategy: MergeStrategy::ThreeWay,
            message: Some("merge m-3way".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(r_3w.ok, "{r_3w:?}");
    let parents = git(&repo, &["rev-list", "--parents", "-n", "1", "HEAD"]);
    assert_eq!(parents.split_whitespace().count(), 3, "expected 2-parent merge commit: {parents}");
    ws.gc(WorkspaceGcReq { id: Some("m-3way".into()), prune_clean: false, force: false })
        .await
        .unwrap();

    // 5. Conflicting ThreeWay & Squash merges abort cleanly with target & workspace preserved.
    let w_conf = ws
        .create(WorkspaceCreateReq {
            name: Some("m-conflict".into()),
            source_cwd: Some(repo.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    commit_file(&w_conf.path, "hello.txt", "workspace side\n", "ws edit");
    let main_before = commit_file(&repo, "hello.txt", "main side\n", "main edit");

    for strat in [MergeStrategy::ThreeWay, MergeStrategy::Squash, MergeStrategy::Rebase] {
        let res = ws
            .merge(WorkspaceMergeReq {
                id: "m-conflict".into(),
                strategy: strat,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!res.ok, "expected conflict for {strat:?}: {res:?}");
        assert_eq!(res.conflicts, vec!["hello.txt"]);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), main_before);
        assert_eq!(git(&repo, &["status", "--porcelain=v1"]), "");
        assert_eq!(fs::read_to_string(repo.join("hello.txt")).unwrap(), "main side\n");
        assert!(w_conf.path.is_dir());
    }
}

#[tokio::test]
async fn git_worktree_gc_refuses_unstaged_staged_untracked_and_unmerged_without_force() {
    if !has_git_binary() {
        return;
    }
    let scratch = ScratchDir::new().unwrap();
    let repo = scratch.path().join("repo");
    init_git_repo(&repo);
    let ws = make_workspace(&scratch.path().join("state"));

    let create_named = |name: &str| {
        let ws = ws.clone();
        let repo = repo.clone();
        let name = name.to_string();
        async move {
            ws.create(WorkspaceCreateReq {
                name: Some(name),
                source_cwd: Some(repo),
                ..Default::default()
            })
            .await
            .unwrap()
        }
    };

    let w_clean = create_named("wt-clean").await;
    let w_unstaged = create_named("wt-unstaged").await;
    let w_staged = create_named("wt-staged").await;
    let w_untracked = create_named("wt-untracked").await;
    let w_unmerged = create_named("wt-unmerged").await;

    fs::write(w_unstaged.path.join("hello.txt"), "unstaged edit\n").unwrap();
    fs::write(w_staged.path.join("staged.txt"), "staged\n").unwrap();
    git(&w_staged.path, &["add", "staged.txt"]);
    fs::write(w_untracked.path.join("scratch.txt"), "untracked\n").unwrap();
    commit_file(&w_unmerged.path, "ahead.txt", "unmerged commit\n", "ahead of base");

    for id in ["wt-unstaged", "wt-staged", "wt-untracked", "wt-unmerged"] {
        let err = ws
            .gc(WorkspaceGcReq { id: Some(id.into()), prune_clean: false, force: false })
            .await
            .unwrap_err();
        match err {
            WorkspaceError::Dirty { id: dirty_id, dirty_files, unmerged_commits } => {
                assert_eq!(dirty_id, id);
                if id == "wt-unmerged" {
                    assert_eq!(unmerged_commits, 1);
                } else {
                    assert!(!dirty_files.is_empty());
                }
            }
            other => panic!("expected WorkspaceError::Dirty for {id}, got {other:?}"),
        }
    }

    // `prune_clean: true` removes only `wt-clean` and reports all 4 dirty/unmerged in `skipped_dirty`.
    let pruned = ws.gc(WorkspaceGcReq { id: None, prune_clean: true, force: false }).await.unwrap();
    assert_eq!(pruned.removed, vec!["wt-clean"]);
    assert!(!w_clean.path.exists());
    let mut skipped = pruned.skipped_dirty.clone();
    skipped.sort();
    assert_eq!(skipped, vec!["wt-staged", "wt-unmerged", "wt-unstaged", "wt-untracked"]);

    // Explicit `force: true` removes each dirty/unmerged worktree and unregisters it.
    for id in ["wt-unstaged", "wt-staged", "wt-untracked", "wt-unmerged"] {
        let res = ws
            .gc(WorkspaceGcReq { id: Some(id.into()), prune_clean: false, force: true })
            .await
            .unwrap();
        assert_eq!(res.removed, vec![id]);
    }
    assert!(ws.list(WorkspaceListReq::default()).await.unwrap().is_empty());
    assert!(!w_unmerged.path.exists());
}

#[tokio::test]
async fn tempdir_lifecycle_dirty_gc_copy_cap_and_boundary_validation() {
    let scratch = ScratchDir::new().unwrap();
    let src = scratch.path().join("plain_dir");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::create_dir_all(src.join("target")).unwrap();
    fs::create_dir_all(src.join("node_modules")).unwrap();
    fs::write(src.join("a.txt"), "alpha\nbeta\n").unwrap();
    fs::write(src.join("sub/b.txt"), "keep\n").unwrap();
    fs::write(src.join("target/ignored.bin"), vec![0u8; 4096]).unwrap();
    fs::write(src.join("node_modules/ignored.js"), "ignored").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc/hosts", src.join("escape_link")).unwrap();

    let ws = make_workspace(&scratch.path().join("state"));

    // Outside git, auto-probe selects `tempdir`; `fork: true` copies regular files and skips
    // `target/`, `node_modules/`, and symlinks.
    let forked = ws
        .create(WorkspaceCreateReq {
            name: Some("td-fork".into()),
            source_cwd: Some(src.clone()),
            fork: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(forked.backend, BACKEND_TEMPDIR);
    assert_eq!(forked.uri, "workspace://tempdir/td-fork");
    assert!(!forked.dirty);
    assert!(forked.path.join("a.txt").is_file());
    assert!(forked.path.join("sub/b.txt").is_file());
    assert!(!forked.path.join("target").exists());
    assert!(!forked.path.join("node_modules").exists());
    assert!(!forked.path.join("escape_link").exists());

    // Modify, add, and delete files: diff reflects all three, and `gc(force: false)` refuses.
    fs::write(forked.path.join("a.txt"), "alpha\nbeta-updated\n").unwrap();
    fs::write(forked.path.join("c.txt"), "created\n").unwrap();
    fs::remove_file(forked.path.join("sub/b.txt")).unwrap();

    let diff =
        ws.diff(WorkspaceDiffReq { id: "td-fork".into(), ..Default::default() }).await.unwrap();
    assert!(diff.dirty);
    assert_eq!(diff.changed_files, vec!["a.txt", "c.txt", "sub/b.txt"]);
    assert!(diff.patch.contains("+beta-updated"));
    assert!(diff.patch.contains("+created"));
    assert!(diff.patch.contains("-keep"));

    let err = ws
        .gc(WorkspaceGcReq { id: Some("td-fork".into()), prune_clean: false, force: false })
        .await
        .unwrap_err();
    assert!(matches!(err, WorkspaceError::Dirty { .. }), "expected Dirty, got {err:?}");

    // Upstream non-conflicting addition syncs in while pre-existing upstream symlink `escape_link`
    // is surfaced as a conflict (never silently skipped or dereferenced); once removed, sync is ok.
    fs::write(src.join("upstream.txt"), "from-src\n").unwrap();
    let sync_res = ws.sync(WorkspaceSyncReq { id: "td-fork".into(), onto: None }).await.unwrap();
    #[cfg(unix)]
    {
        assert!(!sync_res.ok);
        assert_eq!(sync_res.conflicts, vec!["escape_link"]);
        assert!(fs::symlink_metadata(forked.path.join("escape_link")).is_err());
        fs::remove_file(src.join("escape_link")).unwrap();
        let sync_clean =
            ws.sync(WorkspaceSyncReq { id: "td-fork".into(), onto: None }).await.unwrap();
        assert!(sync_clean.ok && sync_clean.conflicts.is_empty());
    }
    #[cfg(not(unix))]
    assert!(sync_res.ok);
    assert_eq!(fs::read_to_string(forked.path.join("upstream.txt")).unwrap(), "from-src\n");

    fs::write(src.join("a.txt"), "concurrent-upstream-edit\n").unwrap();
    let conflict_merge =
        ws.merge(WorkspaceMergeReq { id: "td-fork".into(), ..Default::default() }).await.unwrap();
    assert!(!conflict_merge.ok);
    assert_eq!(conflict_merge.conflicts, vec!["a.txt"]);
    assert!(!src.join("c.txt").exists(), "conflicting merge must not apply partial writes");

    // Restore `src/a.txt` to baseline so merge succeeds cleanly, then `gc(force: false)` removes it.
    fs::write(src.join("a.txt"), "alpha\nbeta\n").unwrap();
    let ok_merge =
        ws.merge(WorkspaceMergeReq { id: "td-fork".into(), ..Default::default() }).await.unwrap();
    assert!(ok_merge.ok, "{ok_merge:?}");
    assert_eq!(fs::read_to_string(src.join("a.txt")).unwrap(), "alpha\nbeta-updated\n");
    assert_eq!(fs::read_to_string(src.join("c.txt")).unwrap(), "created\n");
    assert!(!src.join("sub/b.txt").exists());

    let gc_ok = ws
        .gc(WorkspaceGcReq { id: Some("td-fork".into()), prune_clean: false, force: false })
        .await
        .unwrap();
    assert_eq!(gc_ok.removed, vec!["td-fork"]);
    assert!(!forked.path.exists());

    // Dirty empty tempdir refuses `gc(force: false)` and deletes on `force: true`.
    let empty_td = ws
        .create(WorkspaceCreateReq {
            backend: Some(BACKEND_TEMPDIR.into()),
            name: Some("td-empty".into()),
            source_cwd: Some(src.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    fs::write(empty_td.path.join("dirty.txt"), "1").unwrap();
    assert!(matches!(
        ws.gc(WorkspaceGcReq { id: Some("td-empty".into()), prune_clean: false, force: false })
            .await,
        Err(WorkspaceError::Dirty { .. })
    ));
    ws.gc(WorkspaceGcReq { id: Some("td-empty".into()), prune_clean: false, force: true })
        .await
        .unwrap();
    assert!(!empty_td.path.exists());

    // `max_copy_bytes` cap rejects oversized fork and leaves zero partial directory.
    let tiny_ws = Workspace::new(WorkspaceConfig {
        root_dir: scratch.path().join("tiny_state"),
        command_timeout_ms: 10_000,
        max_copy_bytes: 4,
    });
    let cap_err = tiny_ws
        .create(WorkspaceCreateReq {
            name: Some("too-big".into()),
            source_cwd: Some(src.clone()),
            fork: true,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(cap_err, WorkspaceError::InvalidInput(_)), "{cap_err:?}");
    assert!(!scratch.path().join("tiny_state/temp/too-big").exists());
    assert!(tiny_ws.list(WorkspaceListReq::default()).await.unwrap().is_empty());

    // Boundary hardening: path traversal, option injection, and empty gc rejected.
    for bad_name in ["", "../escape", "a/b", "-flag", ".hidden", "foo..bar", &"x".repeat(65)] {
        assert!(
            matches!(
                ws.create(WorkspaceCreateReq {
                    name: Some(bad_name.into()),
                    source_cwd: Some(src.clone()),
                    ..Default::default()
                })
                .await,
                Err(WorkspaceError::InvalidInput(_))
            ),
            "expected InvalidInput for name '{bad_name}'"
        );
    }
    let clean_check = ws
        .create(WorkspaceCreateReq {
            name: Some("td-bounds".into()),
            source_cwd: Some(src.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    for bad_path in ["../secret", "/etc/passwd", "--output=/tmp/x", "a/../../b"] {
        assert!(
            matches!(
                ws.diff(WorkspaceDiffReq {
                    id: clean_check.id.clone(),
                    paths: vec![bad_path.into()],
                    ..Default::default()
                })
                .await,
                Err(WorkspaceError::InvalidInput(_))
            ),
            "expected InvalidInput for diff path '{bad_path}'"
        );
    }
    assert!(matches!(
        ws.gc(WorkspaceGcReq { id: None, prune_clean: false, force: false }).await,
        Err(WorkspaceError::InvalidInput(_))
    ));
    // `deny_unknown_fields` on tool requests and config.
    assert!(serde_json::from_value::<WorkspaceCreateReq>(json!({"bogus": 1})).is_err());
    assert!(serde_json::from_value::<WorkspaceConfig>(json!({"bogus": 1})).is_err());
}

struct StubExternalBackend;

#[async_trait]
impl WorkspaceBackend for StubExternalBackend {
    fn name(&self) -> &str {
        "custom"
    }
    async fn probe(&self, source_cwd: &Path) -> bool {
        source_cwd.join(".custom-vcs").exists()
    }
    async fn create(
        &self,
        root: &Path,
        req: &WorkspaceCreateReq,
    ) -> Result<WorkspaceInfo, WorkspaceError> {
        let id = req.name.clone().unwrap();
        let path = root.join("custom").join(&id);
        fs::create_dir_all(&path).unwrap();
        Ok(WorkspaceInfo {
            uri: WorkspaceInfo::uri_for("custom", &id),
            id,
            backend: "custom".into(),
            path,
            source_cwd: req.source_cwd.clone(),
            base_rev: Some("r0".into()),
            head_rev: Some("r0".into()),
            branch: None,
            dirty: false,
            created_at_ms: now_epoch_ms(),
            meta: Value::Null,
        })
    }
    async fn status(
        &self,
        _ws: &WorkspaceInfo,
    ) -> Result<(bool, Vec<String>, usize), WorkspaceError> {
        Ok((false, Vec::new(), 0))
    }
    async fn list(
        &self,
        root: &Path,
        _req: &WorkspaceListReq,
    ) -> Result<Vec<WorkspaceInfo>, WorkspaceError> {
        Ok(impromptu_workspace::WorkspaceRegistry::new(root)
            .list()?
            .into_iter()
            .filter(|w| w.backend == "custom")
            .collect())
    }
    async fn diff(
        &self,
        ws: &WorkspaceInfo,
        _req: &WorkspaceDiffReq,
    ) -> Result<WorkspaceDiff, WorkspaceError> {
        Ok(WorkspaceDiff {
            id: ws.id.clone(),
            dirty: false,
            changed_files: Vec::new(),
            patch: String::new(),
            truncated: false,
        })
    }
    async fn sync(
        &self,
        ws: &WorkspaceInfo,
        _req: &WorkspaceSyncReq,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        Ok(WorkspaceIntegrateResult {
            id: ws.id.clone(),
            ok: true,
            head_rev: ws.head_rev.clone(),
            conflicts: Vec::new(),
            summary: "ok".into(),
        })
    }
    async fn merge(
        &self,
        ws: &WorkspaceInfo,
        _req: &WorkspaceMergeReq,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        Ok(WorkspaceIntegrateResult {
            id: ws.id.clone(),
            ok: true,
            head_rev: ws.head_rev.clone(),
            conflicts: Vec::new(),
            summary: "ok".into(),
        })
    }
    async fn remove(&self, ws: &WorkspaceInfo, _force: bool) -> Result<(), WorkspaceError> {
        let _ = fs::remove_dir_all(&ws.path);
        Ok(())
    }
}

#[tokio::test]
async fn inproc_plugin_runtime_cwd_concurrency_and_custom_backend_precedence() {
    let scratch = ScratchDir::new().unwrap();
    let ws =
        make_workspace(&scratch.path().join("state")).with_backend(Arc::new(StubExternalBackend));
    assert_eq!(ws.backend_names(), vec!["custom", BACKEND_GIT_WORKTREE, BACKEND_TEMPDIR]);

    // Custom backend wins probe when `.custom-vcs` exists, and falls through to `git_worktree` ->
    // `tempdir` otherwise.
    let custom_src = scratch.path().join("custom_repo");
    if has_git_binary() {
        init_git_repo(&custom_src);
    } else {
        fs::create_dir_all(&custom_src).unwrap();
    }
    fs::write(custom_src.join(".custom-vcs"), "").unwrap();
    let picked = ws
        .create(WorkspaceCreateReq { source_cwd: Some(custom_src), ..Default::default() })
        .await
        .unwrap();
    assert_eq!(picked.backend, "custom");

    // 4 concurrent in-proc `Context`s with distinct `RuntimeCwd`s invoke `workspace_create`
    // without passing `source_cwd` and never race on process-global `current_dir`.
    let mut handles = Vec::new();
    for idx in 0..4 {
        let src = scratch.path().join(format!("actor_src_{idx}"));
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("owner.txt"), format!("actor-{idx}")).unwrap();
        let ws_clone = ws.clone();
        handles.push(tokio::spawn(async move {
            let mut ctx = Context::new();
            ctx.extensions.insert(RuntimeCwd(src.clone()));
            ws_clone.register(&mut ctx).unwrap();
            let v = invoke_ctx_tool(
                &mut ctx,
                TOOL_WORKSPACE_CREATE,
                json!({ "name": format!("actor-{idx}"), "fork": true }),
            )
            .await
            .unwrap();
            let info: WorkspaceInfo = serde_json::from_value(v).unwrap();
            assert_eq!(info.source_cwd.as_deref(), Some(src.as_path()));
            assert_eq!(
                fs::read_to_string(info.path.join("owner.txt")).unwrap(),
                format!("actor-{idx}")
            );
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    // Verify plugin registers only the 6 workspace_* tools (0 event callbacks, 0 sources).
    let mut ctx = Context::new();
    ws.register(&mut ctx).unwrap();
    let registered: Vec<String> = ctx.funcs.iter().map(|f| f.name.clone()).collect();
    assert_eq!(registered, ALL_WORKSPACE_TOOLS);
    assert!(ctx.funcs.iter().all(|f| f.on.is_empty()));
}

#[tokio::test]
async fn oop_impromptu_workspace_manifest_parity_tool_roundtrip_and_group_toggle() {
    // 1. Static manifest <-> PluginBuilder tool/door/group parity.
    let manifest_raw = include_str!("../plugin.toml");
    let manifest: PluginManifest = parse_toml_str(manifest_raw).unwrap();
    assert_eq!(manifest.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(manifest.rpc_version, Some(1));
    assert_eq!(manifest.handshake, Some(true));
    assert_eq!(manifest.groups.len(), 1);
    assert_eq!(manifest.groups[0].name, GROUP_WORKSPACE);

    let builder_decls = plugin_builder(None).tool_decls();
    assert_eq!(builder_decls.len(), ALL_WORKSPACE_TOOLS.len());
    assert_eq!(manifest.tools.len(), ALL_WORKSPACE_TOOLS.len());
    for (m, b) in manifest.tools.iter().zip(builder_decls.iter()) {
        assert_eq!(m.name, b.name);
        assert_eq!(m.door, b.door);
        assert!(m.door.is_some());
    }

    // 2. End-to-end OOP subprocess roundtrip via `RpcPeer` (git repo when `git` is in PATH,
    // tempdir fork fallback in minimal git-less sandboxes so the OOP path is always exercised).
    let use_git = has_git_binary();
    let scratch = ScratchDir::new().unwrap();
    let repo = scratch.path().join("oop_repo");
    if use_git {
        init_git_repo(&repo);
    } else {
        fs::create_dir_all(&repo).unwrap();
        fs::write(repo.join("hello.txt"), "hello\n").unwrap();
    }
    let cfg_path = scratch.path().join("config.toml");
    let state_root = scratch.path().join("oop_state");
    fs::write(
        &cfg_path,
        format!("[workspace]\nroot_dir = {:?}\ncommand_timeout_ms = 30000\n", state_root),
    )
    .unwrap();

    let policy = PluginPolicyConfig {
        enabled: Some(true),
        allow: Some(manifest.capabilities.allow.clone()),
        grant_manifest: true,
        ..Default::default()
    };
    let mut spec: PluginSpec =
        plugin_spec_from_manifest(PLUGIN_NAME, manifest, scratch.path().to_path_buf(), &policy)
            .unwrap();
    spec.cmd = vec![
        find_workspace_oop_bin().to_string_lossy().into_owned(),
        "--config".into(),
        cfg_path.to_string_lossy().into_owned(),
    ];
    spec.cwd = repo.clone();

    let mut oop_child = tokio::process::Command::new(&spec.cmd[0])
        .args(&spec.cmd[1..])
        .current_dir(&spec.cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let child_stdin = oop_child.stdin.take().expect("child stdin");
    let child_stdout = oop_child.stdout.take().expect("child stdout");
    let oop_peer = RpcPeer::spawn(
        tokio::io::BufReader::new(child_stdout),
        child_stdin,
        RpcRegistry::new(),
    );
    let hello: HelloReply = oop_peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test-agent".into(),
                runtime_id: 1,
                granted: vec!["tools".into()],
                host: HostContext {
                    cwd: Some(repo.clone()),
                    state_dir: Some(state_root.clone()),
                    config_path: Some(cfg_path.clone()),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(std::time::Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.rpc_version, CORE_PLUGIN_RPC_VERSION);
    let oop_tools = if hello.tools.is_empty() {
        let listed: ToolsListResult = oop_peer
            .call_typed(
                METHOD_TOOLS_LIST,
                &ToolsListParams {},
                Some(std::time::Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap();
        listed.tools
    } else {
        hello.tools
    };
    let mut ctx = Context::new();
    install_oop_tools(&mut ctx, &oop_peer, &oop_tools);

    let create_args = if use_git {
        json!({ "name": "oop-wt" })
    } else {
        json!({ "name": "oop-wt", "fork": true })
    };
    let created: WorkspaceInfo = serde_json::from_value(
        invoke_ctx_tool(&mut ctx, TOOL_WORKSPACE_CREATE, create_args).await.unwrap(),
    )
    .unwrap();
    assert_eq!(created.backend, if use_git { BACKEND_GIT_WORKTREE } else { BACKEND_TEMPDIR });
    assert!(created.path.join("hello.txt").is_file());

    let listed = invoke_ctx_tool(&mut ctx, TOOL_WORKSPACE_LIST, json!({})).await.unwrap();
    assert_eq!(listed["workspaces"].as_array().unwrap().len(), 1);

    // Dirty file blocks OOP `workspace_gc(force: false)`.
    fs::write(created.path.join("oop_new.txt"), "hello oop\n").unwrap();
    let diff: WorkspaceDiff = serde_json::from_value(
        invoke_ctx_tool(&mut ctx, TOOL_WORKSPACE_DIFF, json!({ "id": "oop-wt" })).await.unwrap(),
    )
    .unwrap();
    assert!(diff.dirty && diff.changed_files == vec!["oop_new.txt"]);
    let gc_err =
        invoke_ctx_tool(&mut ctx, TOOL_WORKSPACE_GC, json!({ "id": "oop-wt" })).await.unwrap_err();
    assert!(gc_err.contains("dirty") && gc_err.contains("force"), "unexpected error: {gc_err}");

    // Sync + merge via OOP `workspace_merge`, then clean (or forced for tempdir) `workspace_gc`.
    if use_git {
        commit_file(&created.path, "oop_new.txt", "hello oop\n", "oop commit");
    }
    let synced: WorkspaceIntegrateResult = serde_json::from_value(
        invoke_ctx_tool(&mut ctx, TOOL_WORKSPACE_SYNC, json!({ "id": "oop-wt" })).await.unwrap(),
    )
    .unwrap();
    assert!(synced.ok);
    let merged: WorkspaceIntegrateResult = serde_json::from_value(
        invoke_ctx_tool(&mut ctx, TOOL_WORKSPACE_MERGE, json!({ "id": "oop-wt" })).await.unwrap(),
    )
    .unwrap();
    assert!(merged.ok);
    assert!(repo.join("oop_new.txt").is_file());

    let gc_ok: WorkspaceGcResult = serde_json::from_value(
        invoke_ctx_tool(&mut ctx, TOOL_WORKSPACE_GC, json!({ "id": "oop-wt", "force": !use_git }))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(gc_ok.removed, vec!["oop-wt"]);

    // Live `config/reload` disables and re-enables the `workspace` group cleanly.
    let mut disabled = BTreeMap::new();
    disabled.insert(
        GROUP_WORKSPACE.to_string(),
        GroupConfigEntry { enabled: false, config: Value::Null },
    );
    let rep: ConfigReloadResult = oop_peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams { group_configs: disabled, ..Default::default() },
            Some(std::time::Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(rep.ok && rep.active_groups.is_empty() && rep.tools.is_empty());
    assert!(invoke_ctx_tool(&mut ctx, TOOL_WORKSPACE_LIST, json!({})).await.is_err());

    let mut reenabled = BTreeMap::new();
    reenabled.insert(
        GROUP_WORKSPACE.to_string(),
        GroupConfigEntry { enabled: true, config: Value::Null },
    );
    let rep2: ConfigReloadResult = oop_peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams { group_configs: reenabled, ..Default::default() },
            Some(std::time::Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(rep2.ok && rep2.active_groups == vec![GROUP_WORKSPACE] && rep2.tools.len() == 6);
    assert!(invoke_ctx_tool(&mut ctx, TOOL_WORKSPACE_LIST, json!({})).await.is_ok());

    let _ = oop_peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
        )
        .await;
    drop(ctx);
    drop(oop_peer);
    if tokio::time::timeout(std::time::Duration::from_secs(2), oop_child.wait()).await.is_err() {
        let _ = oop_child.kill().await;
    }

    // 3. In-process duplex `run_stdio_plugin_with_io` smoke check + malformed config fail-closed.
    let bad_cfg = scratch.path().join("bad.toml");
    fs::write(&bad_cfg, "[workspace]\nunknown_key = true\n").unwrap();
    assert!(Workspace::from_config_path(Some(&bad_cfg)).is_err());

    let (client_io, server_io) = tokio::io::duplex(8192);
    let (sr, sw) = tokio::io::split(server_io);
    drop(client_io);
    run_stdio_plugin_with_io(Some(&cfg_path), sr, sw).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn tempdir_symlinks_never_dereferenced_in_diff_sync_merge_or_gc() {
    use std::os::unix::fs::symlink;

    let scratch = tempfile::tempdir().unwrap();
    let outside = scratch.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let secret = outside.join("secret.txt");
    fs::write(&secret, "TOP_SECRET_SENTINEL_42\n").unwrap();
    let victim = outside.join("victim.txt");
    fs::write(&victim, "untouched\n").unwrap();
    let outside_sub = outside.join("sub");
    fs::create_dir_all(&outside_sub).unwrap();

    let src = scratch.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("a.txt"), "v1\n").unwrap();

    let ws_plugin = make_workspace(&scratch.path().join("ws_root"));
    let ws = ws_plugin
        .create(WorkspaceCreateReq {
            backend: Some(BACKEND_TEMPDIR.into()),
            name: Some("sym-ws".into()),
            source_cwd: Some(src.clone()),
            fork: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // 1. Out-of-tree and dangling symlinks inside workspace: `diff` never leaks target contents or
    // fails with ENOENT, `merge` fails closed with conflicts and writes nothing, `gc` refuses
    // without force and removes cleanly with force without touching `secret`.
    symlink(&secret, ws.path.join("leak")).unwrap();
    symlink(scratch.path().join("nonexistent-target"), ws.path.join("bad")).unwrap();

    let diff =
        ws_plugin.diff(WorkspaceDiffReq { id: ws.id.clone(), ..Default::default() }).await.unwrap();
    assert!(diff.dirty);
    assert_eq!(diff.changed_files, vec!["bad", "leak"]);
    assert!(
        !diff.patch.contains("TOP_SECRET_SENTINEL_42") && diff.patch.contains("+symlink ->"),
        "diff must not read symlink target: {}",
        diff.patch
    );

    let merge_res = ws_plugin
        .merge(WorkspaceMergeReq { id: ws.id.clone(), ..Default::default() })
        .await
        .unwrap();
    assert!(!merge_res.ok);
    assert_eq!(merge_res.conflicts, vec!["bad", "leak"]);
    assert!(fs::symlink_metadata(src.join("leak")).is_err());
    assert!(fs::symlink_metadata(src.join("bad")).is_err());

    let gc_err = ws_plugin
        .gc(WorkspaceGcReq { id: Some(ws.id.clone()), ..Default::default() })
        .await
        .expect_err("dirty symlinks must refuse non-forced gc");
    assert!(matches!(gc_err, WorkspaceError::Dirty { ref dirty_files, .. }
        if dirty_files == &["bad", "leak"]));

    // Remove workspace symlinks and verify upstream symlink add + regular->symlink replacement are
    // both flagged as conflicts in `sync` without dereferencing into workspace or snapshot.
    fs::remove_file(ws.path.join("leak")).unwrap();
    fs::remove_file(ws.path.join("bad")).unwrap();
    fs::remove_file(src.join("a.txt")).unwrap();
    symlink(&secret, src.join("a.txt")).unwrap();
    symlink(&secret, src.join("up_leak")).unwrap();
    symlink(scratch.path().join("missing-up"), src.join("up_bad")).unwrap();

    let sync_res =
        ws_plugin.sync(WorkspaceSyncReq { id: ws.id.clone(), onto: None }).await.unwrap();
    assert!(!sync_res.ok);
    assert_eq!(sync_res.conflicts, vec!["a.txt", "up_bad", "up_leak"]);
    assert_eq!(fs::read_to_string(ws.path.join("a.txt")).unwrap(), "v1\n");
    assert!(fs::symlink_metadata(ws.path.join("up_leak")).is_err());
    assert!(fs::symlink_metadata(ws.path.join("up_bad")).is_err());

    // 2. Target file symlink & target directory symlink block `merge` without writing outside.
    let tgt = scratch.path().join("tgt");
    fs::create_dir_all(&tgt).unwrap();
    symlink(&victim, tgt.join("a.txt")).unwrap();
    symlink(&outside_sub, tgt.join("sub")).unwrap();
    fs::write(ws.path.join("a.txt"), "overwrite\n").unwrap();
    fs::create_dir_all(ws.path.join("sub")).unwrap();
    fs::write(ws.path.join("sub/escape.txt"), "escape\n").unwrap();

    let tgt_merge = ws_plugin
        .merge(WorkspaceMergeReq {
            id: ws.id.clone(),
            into: Some(tgt.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!tgt_merge.ok);
    assert_eq!(tgt_merge.conflicts, vec!["a.txt", "sub/escape.txt"]);
    assert_eq!(fs::read_to_string(&victim).unwrap(), "untouched\n");
    assert!(!outside_sub.join("escape.txt").exists());

    ws_plugin
        .gc(WorkspaceGcReq { id: Some(ws.id), force: true, prune_clean: false })
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(&secret).unwrap(), "TOP_SECRET_SENTINEL_42\n");
}

#[tokio::test]
async fn sync_advances_base_rev_and_resolve_workspace_config_honors_state_dir_and_enabled() {
    let scratch = tempfile::tempdir().unwrap();
    let ws_plugin = make_workspace(&scratch.path().join("ws_root"));

    // 1. Dirty `TempDir` sync updates `ws.base_rev` to the synced baseline digest (NOT the dirty
    // workspace digest), so `diff` reports only local edits and reverting them yields clean GC.
    let src = scratch.path().join("td_src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("local.txt"), "v1\n").unwrap();
    fs::write(src.join("upstream.txt"), "u1\n").unwrap();

    let td = ws_plugin
        .create(WorkspaceCreateReq {
            backend: Some(BACKEND_TEMPDIR.into()),
            name: Some("td-sync-base".into()),
            source_cwd: Some(src.clone()),
            fork: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let orig_base = td.base_rev.clone().unwrap();
    fs::write(td.path.join("local.txt"), "local-dirty\n").unwrap();
    fs::write(src.join("upstream.txt"), "u2\n").unwrap();

    let td_sync = ws_plugin.sync(WorkspaceSyncReq { id: td.id.clone(), onto: None }).await.unwrap();
    assert!(td_sync.ok);
    let wire = serde_json::to_value(&td_sync).unwrap();
    let keys: Vec<&str> = wire.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["id", "ok", "head_rev", "conflicts", "summary"]);

    let td_after = ws_plugin.registry().get(&td.id).unwrap();
    assert!(td_after.dirty);
    assert_ne!(td_after.base_rev.as_deref(), Some(orig_base.as_str()));
    assert_ne!(
        td_after.base_rev, td_after.head_rev,
        "dirty tempdir sync must store synced baseline digest, not dirty working-tree digest"
    );
    let td_diff =
        ws_plugin.diff(WorkspaceDiffReq { id: td.id.clone(), ..Default::default() }).await.unwrap();
    assert_eq!(td_diff.changed_files, vec!["local.txt"]);
    // Revert the single dirty file: head digest now matches synced `base_rev`, clean GC succeeds.
    fs::write(td.path.join("local.txt"), "v1\n").unwrap();
    let td_clean = ws_plugin
        .list(WorkspaceListReq { backend: Some(BACKEND_TEMPDIR.into()), source_cwd: None })
        .await
        .unwrap()
        .into_iter()
        .find(|w| w.id == td.id)
        .unwrap();
    assert!(!td_clean.dirty);
    assert_eq!(td_clean.head_rev, td_after.base_rev);
    ws_plugin.gc(WorkspaceGcReq { id: Some(td.id), ..Default::default() }).await.unwrap();

    // 2. `GitWorktree` sync: (a) local commit rebased onto advanced upstream sets `base_rev` to
    // upstream HEAD so `diff` excludes upstream commits; (b) zero-commit worktree synced onto an
    // explicit `onto` branch ahead of `repo_root` HEAD allows non-forced GC; (c) `-`-prefixed
    // squash commit message succeeds literally.
    if has_git_binary() {
        let repo = scratch.path().join("git_repo");
        let _ = init_git_repo(&repo);
        let wt_local = ws_plugin
            .create(WorkspaceCreateReq {
                name: Some("wt-rebased".into()),
                source_cwd: Some(repo.clone()),
                branch: Some("feat/rebased".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let wt_zero = ws_plugin
            .create(WorkspaceCreateReq {
                name: Some("wt-onto".into()),
                source_cwd: Some(repo.clone()),
                ..Default::default()
            })
            .await
            .unwrap();

        // Local commit in `wt_local`, upstream commit in `repo`.
        fs::write(wt_local.path.join("local_only.txt"), "mine\n").unwrap();
        git(&wt_local.path, &["add", "local_only.txt"]);
        git(&wt_local.path, &["commit", "-m", "local commit"]);

        fs::write(repo.join("upstream_only.txt"), "theirs\n").unwrap();
        git(&repo, &["add", "upstream_only.txt"]);
        git(&repo, &["commit", "-m", "upstream advance"]);
        let upstream_head = git(&repo, &["rev-parse", "HEAD"]);

        let s1 =
            ws_plugin.sync(WorkspaceSyncReq { id: wt_local.id.clone(), onto: None }).await.unwrap();
        assert!(s1.ok);
        let wt_local_after = ws_plugin.registry().get(&wt_local.id).unwrap();
        assert_eq!(wt_local_after.base_rev.as_deref(), Some(upstream_head.as_str()));
        let d1 = ws_plugin
            .diff(WorkspaceDiffReq { id: wt_local.id.clone(), ..Default::default() })
            .await
            .unwrap();
        assert_eq!(
            d1.changed_files,
            vec!["local_only.txt"],
            "rebased workspace diff must exclude upstream commits"
        );
        assert!(ws_plugin
            .gc(WorkspaceGcReq { id: Some(wt_local.id.clone()), ..Default::default() })
            .await
            .is_err());

        // Zero-commit `wt_zero` synced onto `feat/rebased` (ahead of `repo` HEAD) updates
        // `base_rev` to `feat/rebased` and permits clean non-forced GC.
        let feat_head = git(&wt_local.path, &["rev-parse", "HEAD"]);
        let s2 = ws_plugin
            .sync(WorkspaceSyncReq { id: wt_zero.id.clone(), onto: Some("feat/rebased".into()) })
            .await
            .unwrap();
        assert!(s2.ok);
        assert_eq!(
            ws_plugin.registry().get(&wt_zero.id).unwrap().base_rev.as_deref(),
            Some(feat_head.as_str())
        );
        let gc_zero = ws_plugin
            .gc(WorkspaceGcReq { id: Some(wt_zero.id), ..Default::default() })
            .await
            .expect("zero-commit worktree synced to ahead branch must gc cleanly");
        assert_eq!(gc_zero.removed, vec!["wt-onto"]);

        // `-`-prefixed squash commit message works without flag parsing.
        let sq = ws_plugin
            .merge(WorkspaceMergeReq {
                id: wt_local.id.clone(),
                into: None,
                strategy: MergeStrategy::Squash,
                message: Some("-dash squash msg".into()),
            })
            .await
            .unwrap();
        assert!(sq.ok);
        assert_eq!(git(&repo, &["log", "-1", "--format=%s"]), "-dash squash msg");
        ws_plugin.gc(WorkspaceGcReq { id: Some(wt_local.id), ..Default::default() }).await.unwrap();
    }

    // 3. `resolve_workspace_config`: `host_state_dir` fallback applies even when `cfg_path` is
    // `Some(...)` (unless `root_dir` was explicitly set), `"enabled"` is stripped across both
    // group overrides and `[workspace]` TOML sections, and `!entry.enabled` short-circuits.
    let state_dir = scratch.path().join("state");
    let empty_cfg = scratch.path().join("empty.toml");
    fs::write(&empty_cfg, "").unwrap();
    let (en, cfg) = impromptu_workspace::resolve_workspace_config(
        Some(&empty_cfg),
        Some(&state_dir),
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(en && cfg.root_dir == state_dir.join("workspaces"));

    let partial_cfg = scratch.path().join("partial.toml");
    fs::write(&partial_cfg, "[workspace]\nenabled = true\ncommand_timeout_ms = 12345\n").unwrap();
    let (en, cfg) = impromptu_workspace::resolve_workspace_config(
        Some(&partial_cfg),
        Some(&state_dir),
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(en && cfg.command_timeout_ms == 12345 && cfg.root_dir == state_dir.join("workspaces"));

    let explicit_root = scratch.path().join("custom_root");
    let explicit_cfg = scratch.path().join("explicit.toml");
    fs::write(
        &explicit_cfg,
        format!("[workspace]\nenabled = true\nroot_dir = '{}'\n", explicit_root.display()),
    )
    .unwrap();
    let (en, cfg) = impromptu_workspace::resolve_workspace_config(
        Some(&explicit_cfg),
        Some(&state_dir),
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(en && cfg.root_dir == explicit_root);

    let file_disabled = scratch.path().join("disabled.toml");
    fs::write(&file_disabled, "[workspace]\nenabled = false\n").unwrap();
    let (en, _) = impromptu_workspace::resolve_workspace_config(
        Some(&file_disabled),
        Some(&state_dir),
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(!en);

    let mut group_override = BTreeMap::new();
    group_override.insert(
        GROUP_WORKSPACE.to_string(),
        GroupConfigEntry {
            enabled: true,
            config: json!({ "enabled": true, "max_copy_bytes": 4096 }),
        },
    );
    let (en, cfg) = impromptu_workspace::resolve_workspace_config(
        Some(&explicit_cfg),
        Some(&state_dir),
        &group_override,
    )
    .unwrap();
    assert!(en && cfg.max_copy_bytes == 4096 && cfg.root_dir == state_dir.join("workspaces"));

    // `!entry.enabled` short-circuits even when `cfg_path` contains invalid syntax.
    let broken_cfg = scratch.path().join("broken.toml");
    fs::write(&broken_cfg, "[workspace]\nunknown = 1\n").unwrap();
    let mut off = BTreeMap::new();
    off.insert(
        GROUP_WORKSPACE.to_string(),
        GroupConfigEntry { enabled: false, config: json!({ "unknown": 1 }) },
    );
    let (en, _) =
        impromptu_workspace::resolve_workspace_config(Some(&broken_cfg), Some(&state_dir), &off)
            .unwrap();
    assert!(!en);

    let bad_enabled = scratch.path().join("bad_enabled.toml");
    fs::write(&bad_enabled, "[workspace]\nenabled = \"yes\"\n").unwrap();
    assert!(impromptu_workspace::resolve_workspace_config(
        Some(&bad_enabled),
        Some(&state_dir),
        &BTreeMap::new(),
    )
    .is_err());
}
