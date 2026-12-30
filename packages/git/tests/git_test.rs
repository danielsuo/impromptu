//! Hermetic `tempfile` Git repository tests for `impromptu_git`.

mod common;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use common::{test_git, write_file};
use impromptu_git::{
    change_key_for, classify_file, BlameReq, BlobReq, ChangeState, ContextReq, DiffLineKind,
    DiffProviderCaps, DiffScope, DiffSide, FileCategory, FileDiffReq, FileStatus,
    FormatPatchExportReq, FormatPatchParseReq, Git, GitConfig, GitError, InterdiffKind,
    InterdiffReq, ResolveReq, SnapshotCaptureReq, SnapshotConfig, MAX_BLAME_LINES,
    MAX_DIFF_LINE_BYTES, PROVIDER_ID, SCHEMA_VERSION,
};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const TINY_PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D', b'R',
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, b'I', b'D', b'A', b'T', 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xae,
    0x42, 0x60, 0x82,
];

fn resolve_req(change_ref: &str) -> ResolveReq {
    ResolveReq {
        change_ref: change_ref.to_string(),
        rev: None,
        scope: None,
        repo_root: None,
    }
}

fn assert_valid_hunk_id(id: &str) {
    let hex_part = id
        .strip_prefix("h:")
        .unwrap_or_else(|| panic!("hunk_id missing 'h:' prefix: {id}"));
    assert_eq!(hex_part.len(), 16, "hunk_id must be 16 hex chars: {id}");
    assert!(
        hex_part
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "hunk_id must be lowercase hex: {id}"
    );
}

#[cfg(unix)]
struct RestorePerms {
    saved: Vec<(PathBuf, u32)>,
}

#[cfg(unix)]
impl RestorePerms {
    fn make_tree_readonly(root: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let mode = fs::metadata(&dir).unwrap().permissions().mode();
            dirs.push((dir.clone(), mode));
            for entry in fs::read_dir(&dir).unwrap() {
                let p = entry.unwrap().path();
                let meta = fs::symlink_metadata(&p).unwrap();
                if meta.is_dir() {
                    stack.push(p);
                } else if meta.is_file() {
                    files.push((p, meta.permissions().mode()));
                }
            }
        }
        for (p, mode) in &files {
            fs::set_permissions(p, fs::Permissions::from_mode(mode & !0o222)).unwrap();
        }
        // Deepest directories first so children remain modifiable during chmod.
        dirs.sort_by_key(|(p, _)| std::cmp::Reverse(p.components().count()));
        for (p, mode) in &dirs {
            fs::set_permissions(p, fs::Permissions::from_mode(mode & !0o222)).unwrap();
        }
        // Restore shallowest directories first, then files.
        dirs.reverse();
        dirs.extend(files);
        Self { saved: dirs }
    }
}

#[cfg(unix)]
impl Drop for RestorePerms {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        for (p, mode) in &self.saved {
            let _ = fs::set_permissions(p, fs::Permissions::from_mode(*mode));
        }
    }
}

#[test]
fn git_plugin_describe_and_wire_snake_case() {
    let git = Git::default();
    let desc = git.describe();
    assert_eq!(desc.schema_version, SCHEMA_VERSION);
    assert_eq!(desc.id, "git");
    assert_eq!(desc.schemes, vec!["git"]);
    assert_eq!(desc.display_name, "Git");
    assert_eq!(
        desc.caps,
        DiffProviderCaps {
            context: true,
            blame: true,
            interdiff: true,
            rebased_3way: true,
            blobs: true,
            stack: true,
            staged_index: true,
            local_snapshots: true,
            worktrees: true,
            patch_bundles: true,
            ignore_whitespace: true,
            writable_workspace: true,
        }
    );
    assert_eq!(
        serde_json::to_value(InterdiffKind::Exact).unwrap(),
        json!("exact")
    );
    assert_eq!(
        serde_json::to_value(InterdiffKind::Rebased3Way).unwrap(),
        json!("rebased_3way")
    );
    assert_eq!(
        serde_json::to_value(InterdiffKind::PatchDelta).unwrap(),
        json!("patch_delta")
    );
    assert_eq!(
        serde_json::to_value(InterdiffKind::FallbackRaw).unwrap(),
        json!("fallback_raw")
    );
    assert_eq!(
        serde_json::to_value(FileStatus::ModeOnly).unwrap(),
        json!("mode_only")
    );
    assert_eq!(
        serde_json::to_value(DiffLineKind::Context).unwrap(),
        json!("context")
    );
    assert_eq!(
        serde_json::to_value(DiffLineKind::Add).unwrap(),
        json!("add")
    );
    assert_eq!(
        serde_json::to_value(DiffLineKind::Del).unwrap(),
        json!("del")
    );
    assert_eq!(serde_json::to_value(DiffSide::Old).unwrap(), json!("old"));
    assert_eq!(serde_json::to_value(DiffSide::New).unwrap(), json!("new"));
}

#[tokio::test]
async fn git_plugin_unborn_repo_and_untracked_without_index_mutation() {
    let Some(tg) = test_git() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let state = tmp.path().join("state");
    tg.init_empty(&repo);
    write_file(&repo, ".gitignore", b"*.log\n");
    write_file(&repo, "ignored.log", b"skip me\n");
    write_file(&repo, "src/main.rs", b"fn main() {}\n");
    write_file(&repo, "empty.txt", b"");

    let index_path = repo.join(".git/index");
    assert!(!index_path.exists());

    let git = tg.provider(&repo, tmp.path(), &state);

    let wt = git.resolve(resolve_req("git:@worktree")).await.unwrap();
    assert_eq!(wt.schema_version, 1);
    assert_eq!(wt.change_key, change_key_for(PROVIDER_ID, "git:@worktree"));
    assert_eq!(wt.state, ChangeState::Draft);
    assert!(wt.mutable);
    assert_eq!(wt.rev.base_rev, None);
    let paths: Vec<&str> = wt.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, vec![".gitignore", "empty.txt", "src/main.rs"]);
    assert!(
        wt.files
            .iter()
            .find(|f| f.path == "empty.txt")
            .unwrap()
            .is_file_only
    );
    let main_meta = wt.files.iter().find(|f| f.path == "src/main.rs").unwrap();
    assert_eq!(main_meta.status, FileStatus::Added);
    assert_eq!(main_meta.category, FileCategory::Source);
    assert_eq!(main_meta.hunk_ids.len(), 1);
    assert_valid_hunk_id(&main_meta.hunk_ids[0]);
    assert!(
        !index_path.exists(),
        "resolving @worktree must not create .git/index"
    );

    let staged_empty = git.resolve(resolve_req("git:@staged")).await.unwrap();
    assert!(staged_empty.files.is_empty());
    assert!(
        !index_path.exists(),
        "resolving @staged must not create .git/index"
    );

    let unstaged = git.resolve(resolve_req("git:@unstaged")).await.unwrap();
    assert_eq!(
        unstaged
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec![".gitignore", "empty.txt", "src/main.rs"]
    );
    assert!(!index_path.exists());

    let head_err = git.resolve(resolve_req("git:@head")).await.unwrap_err();
    assert!(matches!(head_err, GitError::NotFound(_)));

    // Capturing a snapshot on an unborn repo must still leave .git/index absent.
    let snap_r1 = git
        .snapshot_capture(SnapshotCaptureReq {
            change_ref: "git:@worktree".into(),
            label: Some("unborn".into()),
            include_untracked: Some(true),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(snap_r1.rev_id, "r1");
    assert!(
        !index_path.exists(),
        "snapshot_capture must not create .git/index"
    );

    // Stage one file, verify @staged, @unstaged, @worktree, and byte-identical index.
    tg.run(&repo, &["add", "--", "src/main.rs"]);
    let index_before = fs::read(&index_path).unwrap();
    write_file(
        &repo,
        "src/main.rs",
        b"fn main() {\n    println!(\"hi\");\n}\n",
    );

    let staged = git.resolve(resolve_req("git:@staged")).await.unwrap();
    assert_eq!(
        staged
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["src/main.rs"]
    );
    assert_eq!(staged.files[0].added, 1);

    let wt_after = git.resolve(resolve_req("git:@worktree")).await.unwrap();
    assert_eq!(
        wt_after
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec![".gitignore", "empty.txt", "src/main.rs"]
    );
    assert_eq!(
        wt_after
            .files
            .iter()
            .find(|f| f.path == "src/main.rs")
            .unwrap()
            .added,
        3
    );

    let scope_override = git
        .resolve(ResolveReq {
            change_ref: "git:@worktree".into(),
            rev: None,
            scope: Some(DiffScope::Staged),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(scope_override.change_ref, "git:@staged");
    assert_eq!(scope_override.rev.snapshot_hash, staged.rev.snapshot_hash);
    assert_eq!(fs::read(&index_path).unwrap(), index_before);
}

#[tokio::test]
async fn git_plugin_live_scopes_commits_ranges_and_file_diff_pagination() {
    let Some(tg) = test_git() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let state = tmp.path().join("state");
    tg.init_empty(&repo);

    let mut base_lines = Vec::new();
    for i in 1..=30 {
        base_lines.push(format!("let line_{i} = {i};"));
    }
    let base_text = format!("{}\n", base_lines.join("\n"));
    let c1 = tg.commit_file(&repo, "src/lib.rs", base_text.as_bytes(), "initial");

    // Diverge main and feature to distinguish two-dot vs three-dot merge-base.
    tg.run(&repo, &["checkout", "-b", "feature"]);
    let mut feat_lines = base_lines.clone();
    feat_lines[1] = "let line_2 = 200;".to_string();
    feat_lines[25] = "let   line_26 = 26;".to_string();
    let feat_text = format!("{}\n", feat_lines.join("\n"));
    let c_feat = tg.commit_file(&repo, "src/lib.rs", feat_text.as_bytes(), "edit feature");

    tg.run(&repo, &["checkout", "main"]);
    tg.commit_file(&repo, "upstream.txt", b"upstream only\n", "advance main");

    let git = tg.provider(&repo, tmp.path(), &state);

    let two_dot = git.resolve(resolve_req("git:main..feature")).await.unwrap();
    assert_eq!(
        two_dot
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["src/lib.rs", "upstream.txt"]
    );

    let three_dot = git
        .resolve(resolve_req("git:main...feature"))
        .await
        .unwrap();
    assert_eq!(three_dot.rev.base_rev.as_deref(), Some(c1.as_str()));
    assert_eq!(
        three_dot
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["src/lib.rs"]
    );
    assert_eq!(three_dot.files[0].hunk_ids.len(), 2);

    // Single pinned commit is immutable/landed; @head is mutable/pending.
    let single = git
        .resolve(resolve_req(&format!("git:{c_feat}")))
        .await
        .unwrap();
    assert_eq!(single.state, ChangeState::Landed);
    assert!(!single.mutable);
    assert_eq!(single.title, "edit feature");
    let head = git.resolve(resolve_req("git:@head")).await.unwrap();
    assert_eq!(head.title, "advance main");
    assert!(head.mutable);

    // Paginate file_diff (1 hunk per page) and inspect intra-line spans + whitespace_only.
    let p1 = git
        .file_diff(FileDiffReq {
            change_ref: "git:main...feature".into(),
            snapshot_hash: three_dot.rev.snapshot_hash.clone(),
            path: "src/lib.rs".into(),
            ignore_whitespace: None,
            cursor: None,
            limit: Some(1),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(p1.language.as_deref(), Some("rust"));
    assert_eq!(p1.hunks.len(), 1);
    assert!(p1.has_more);
    assert_eq!(p1.hunks[0].hunk_id, three_dot.files[0].hunk_ids[0]);
    assert!(!p1.hunks[0].whitespace_only);
    let del_line = p1.hunks[0]
        .lines
        .iter()
        .find(|l| l.kind == DiffLineKind::Del)
        .unwrap();
    let add_line = p1.hunks[0]
        .lines
        .iter()
        .find(|l| l.kind == DiffLineKind::Add)
        .unwrap();
    assert!(!del_line.spans.is_empty());
    assert!(!add_line.spans.is_empty());

    let p2 = git
        .file_diff(FileDiffReq {
            change_ref: "git:main...feature".into(),
            snapshot_hash: three_dot.rev.snapshot_hash.clone(),
            path: "src/lib.rs".into(),
            ignore_whitespace: None,
            cursor: p1.next_cursor,
            limit: Some(1),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(p2.hunks.len(), 1);
    assert!(!p2.has_more);
    assert_eq!(p2.hunks[0].hunk_id, three_dot.files[0].hunk_ids[1]);
    assert!(p2.hunks[0].whitespace_only);

    let no_ws = git
        .file_diff(FileDiffReq {
            change_ref: "git:main...feature".into(),
            snapshot_hash: three_dot.rev.snapshot_hash,
            path: "src/lib.rs".into(),
            ignore_whitespace: Some(true),
            cursor: None,
            limit: None,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(no_ws.hunks.len(), 1);

    // Stale snapshot_hash fails with StaleSnapshot (-32006).
    let stale = git
        .file_diff(FileDiffReq {
            change_ref: "git:main...feature".into(),
            snapshot_hash: "sha256:deadbeef".into(),
            path: "src/lib.rs".into(),
            ignore_whitespace: None,
            cursor: None,
            limit: None,
            repo_root: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(stale, GitError::StaleSnapshot { .. }));
    assert_eq!(stale.to_rpc_error().code, -32006);
}

#[tokio::test]
async fn git_plugin_snapshot_capture_isolation_idempotency_and_retention() {
    let Some(tg) = test_git() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let state = tmp.path().join("state");
    tg.init_empty(&repo);

    tg.commit_file(&repo, "a.txt", b"v1\n", "init");
    tg.run(&repo, &["tag", "v0.1"]);

    // Seed a stash entry so we can assert stash stays byte-identical.
    write_file(&repo, "a.txt", b"stashed\n");
    tg.run(&repo, &["stash", "push", "-m", "keep-me"]);

    // Create distinct staged, unstaged, and untracked state.
    write_file(&repo, "a.txt", b"staged\n");
    tg.run(&repo, &["add", "--", "a.txt"]);
    write_file(&repo, "a.txt", b"staged-plus-unstaged\n");
    write_file(&repo, "untracked.txt", b"fresh\n");

    let index_before = fs::read(repo.join(".git/index")).unwrap();
    let head_before = fs::read(repo.join(".git/HEAD")).unwrap();
    let head_oid_before = tg.run(&repo, &["rev-parse", "HEAD"]);
    let branches_before = tg
        .run_raw(&repo, &["for-each-ref", "refs/heads", "refs/tags"])
        .stdout;
    let stash_before = tg.run_raw(&repo, &["stash", "list"]).stdout;

    let mut cfg = tg.config(tmp.path(), &state);
    cfg.snapshots = SnapshotConfig {
        max_snapshots_per_change: 2,
        retention_days: 30,
    };
    let git = Git::with_env(cfg, &tg.env).with_default_cwd(&repo);

    let r1 = git
        .snapshot_capture(SnapshotCaptureReq {
            change_ref: "git:@worktree".into(),
            label: Some("before edit".into()),
            include_untracked: Some(true),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(r1.rev_id, "r1");
    assert_eq!(r1.ordinal, 1);
    assert_eq!(r1.label.as_deref(), Some("before edit"));
    let ref_name = r1.provider_meta.as_ref().unwrap()["ref"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(ref_name.starts_with("refs/impromptu/snapshots/git/"));
    assert!(ref_name.ends_with("/r1"));
    assert_eq!(
        r1.provider_meta.as_ref().unwrap()["storage"],
        json!("git_ref")
    );

    // Byte-identical index, HEAD, branches, tags, and stash.
    assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index_before);
    assert_eq!(fs::read(repo.join(".git/HEAD")).unwrap(), head_before);
    assert_eq!(tg.run(&repo, &["rev-parse", "HEAD"]), head_oid_before);
    assert_eq!(
        tg.run_raw(&repo, &["for-each-ref", "refs/heads", "refs/tags"])
            .stdout,
        branches_before
    );
    assert_eq!(tg.run_raw(&repo, &["stash", "list"]).stdout, stash_before);

    // Idempotent on unchanged snapshot_hash.
    let r1_again = git
        .snapshot_capture(SnapshotCaptureReq {
            change_ref: "git:@worktree".into(),
            label: Some("duplicate".into()),
            include_untracked: Some(true),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(r1_again.rev_id, "r1");
    assert_eq!(r1_again.snapshot_hash, r1.snapshot_hash);

    // Capture r2 and verify exact interdiff r1 -> r2.
    write_file(&repo, "a.txt", b"v2\n");
    let r2 = git
        .snapshot_capture(SnapshotCaptureReq {
            change_ref: "git:@worktree".into(),
            label: Some("v2".into()),
            include_untracked: Some(true),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(r2.rev_id, "r2");

    let inter = git
        .interdiff(InterdiffReq {
            change_ref: "git:@worktree".into(),
            from_rev: "r1".into(),
            to_rev: "r2".into(),
            repo_root: None,
        })
        .await
        .unwrap();
    let im = inter.interdiff.as_ref().unwrap();
    assert_eq!(im.kind, InterdiffKind::Exact);
    assert!(!im.base_moved);
    assert_eq!(
        inter
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a.txt"]
    );

    // Capture r3; max_snapshots_per_change = 2 must prune r1 and keep r2, r3.
    write_file(&repo, "a.txt", b"v3\n");
    let r3 = git
        .snapshot_capture(SnapshotCaptureReq {
            change_ref: "git:@worktree".into(),
            label: Some("v3".into()),
            include_untracked: Some(true),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(r3.rev_id, "r3");

    let resolved = git.resolve(resolve_req("git:@worktree")).await.unwrap();
    let rev_ids: Vec<&str> = resolved
        .revisions
        .iter()
        .map(|r| r.rev_id.as_str())
        .collect();
    assert_eq!(rev_ids, vec!["r2", "r3"]);
    assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index_before);

    // Resolving stored r2 on a fresh provider instance works and serves file_diff.
    let fresh = tg.provider(&repo, tmp.path(), &state);
    let snap_r2 = fresh
        .resolve(ResolveReq {
            change_ref: "git:@worktree".into(),
            rev: Some("r2".into()),
            scope: None,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(snap_r2.rev.rev_id, "r2");
    let fd = fresh
        .file_diff(FileDiffReq {
            change_ref: "git:@worktree".into(),
            snapshot_hash: snap_r2.rev.snapshot_hash,
            path: "untracked.txt".into(),
            ignore_whitespace: None,
            cursor: None,
            limit: None,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(fd.hunks[0].lines[0].text, "fresh");
}

#[cfg(unix)]
#[tokio::test]
async fn git_plugin_snapshot_capture_readonly_sidecar_fallback() {
    let Some(tg) = test_git() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let state = tmp.path().join("state");
    tg.init_empty(&repo);
    tg.commit_file(&repo, "note.txt", b"line1\n", "init");
    write_file(&repo, "note.txt", b"line1\nline2\n");

    let _guard = RestorePerms::make_tree_readonly(&repo.join(".git"));
    let git = tg.provider(&repo, tmp.path(), &state);

    let r1 = git
        .snapshot_capture(SnapshotCaptureReq {
            change_ref: "git:@worktree".into(),
            label: Some("ro-1".into()),
            include_untracked: Some(true),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(r1.rev_id, "r1");
    assert_eq!(
        r1.provider_meta.as_ref().unwrap()["storage"],
        json!("sidecar")
    );
    assert!(state.join("git/snapshots/git").is_dir());

    // Idempotent on unchanged read-only snapshot.
    let r1_dup = git
        .snapshot_capture(SnapshotCaptureReq {
            change_ref: "git:@worktree".into(),
            label: None,
            include_untracked: Some(true),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(r1_dup.rev_id, "r1");

    // Second sidecar snapshot + patch_delta interdiff + resolve.
    write_file(&repo, "note.txt", b"line1\nline2\nline3\n");
    let r2 = git
        .snapshot_capture(SnapshotCaptureReq {
            change_ref: "git:@worktree".into(),
            label: Some("ro-2".into()),
            include_untracked: Some(true),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(r2.rev_id, "r2");

    let resolved_r1 = git
        .resolve(ResolveReq {
            change_ref: "git:@worktree".into(),
            rev: Some("r1".into()),
            scope: None,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(resolved_r1.files[0].added, 1);

    let inter = git
        .interdiff(InterdiffReq {
            change_ref: "git:@worktree".into(),
            from_rev: "r1".into(),
            to_rev: "r2".into(),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(inter.interdiff.unwrap().kind, InterdiffKind::PatchDelta);
    assert_eq!(inter.files[0].path, "note.txt");
}

#[tokio::test]
async fn git_plugin_interdiff_rebased_3way_conflict_and_fallback_raw() {
    let Some(tg) = test_git() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let state = tmp.path().join("state");
    tg.init_empty(&repo);

    let b1 = tg.commit_file(&repo, "shared.txt", b"base\n", "base 1");
    tg.run(&repo, &["checkout", "-b", "feat"]);
    let c1 = tg.commit_file(
        &repo,
        "author.rs",
        b"pub fn f() -> u32 { 1 }\n",
        "author v1",
    );

    // Advance main cleanly on an unrelated file.
    tg.run(&repo, &["checkout", "main"]);
    let b2 = tg.commit_file(&repo, "upstream.rs", b"pub fn up() {}\n", "base 2");

    // Rebase feat onto b2 with zero author edits.
    tg.run(&repo, &["checkout", "feat"]);
    tg.run(&repo, &["rebase", "main"]);
    let c2_rebased = tg.run(&repo, &["rev-parse", "HEAD"]);

    let git = tg.provider(&repo, tmp.path(), &state);

    let rebase_only = git
        .interdiff(InterdiffReq {
            change_ref: "git:@head".into(),
            from_rev: c1.clone(),
            to_rev: c2_rebased.clone(),
            repo_root: None,
        })
        .await
        .unwrap();
    let meta = rebase_only.interdiff.as_ref().unwrap();
    assert_eq!(meta.kind, InterdiffKind::Rebased3Way);
    assert!(meta.base_moved);
    assert_eq!(meta.from_base_rev.as_deref(), Some(b1.as_str()));
    assert_eq!(meta.to_base_rev.as_deref(), Some(b2.as_str()));
    assert_eq!(rebase_only.stats.hunks, 0);
    assert!(rebase_only.files.is_empty());

    // Rebase + author edit reports only the author delta, excluding upstream.rs.
    write_file(&repo, "author.rs", b"pub fn f() -> u32 { 2 }\n");
    tg.run(&repo, &["commit", "-am", "author v2", "--amend"]);
    let c2_edited = tg.run(&repo, &["rev-parse", "HEAD"]);
    let rebase_edit = git
        .interdiff(InterdiffReq {
            change_ref: "git:@head".into(),
            from_rev: c1,
            to_rev: c2_edited,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(
        rebase_edit.interdiff.unwrap().kind,
        InterdiffKind::Rebased3Way
    );
    assert_eq!(
        rebase_edit
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["author.rs"]
    );

    // Conflicting 3-way rebase falls back honestly to patch_delta with range_diff.
    tg.run(&repo, &["checkout", "-b", "conf-old", &b1]);
    let conf_c1 = tg.commit_file(&repo, "shared.txt", b"author-old\n", "conf old");
    tg.run(&repo, &["checkout", "-b", "conf-base", &b1]);
    let _conf_b2 = tg.commit_file(&repo, "shared.txt", b"upstream-new\n", "conf base");
    let conf_c2 = tg.commit_file(&repo, "shared.txt", b"upstream-new+author-v2\n", "conf new");

    let conflict = git
        .interdiff(InterdiffReq {
            change_ref: "git:@head".into(),
            from_rev: conf_c1,
            to_rev: conf_c2,
            repo_root: None,
        })
        .await
        .unwrap();
    let cm = conflict.interdiff.as_ref().unwrap();
    assert_eq!(cm.kind, InterdiffKind::PatchDelta);
    assert!(cm.base_moved);
    assert!(cm.range_diff.as_deref().is_some_and(|s| !s.is_empty()));
    assert!(cm.note.as_deref().is_some_and(|n| n.contains("conflicted")));
    assert_eq!(
        conflict
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["shared.txt"]
    );
    let cfd = git
        .file_diff(FileDiffReq {
            change_ref: "git:@head".into(),
            snapshot_hash: conflict.rev.snapshot_hash,
            path: "shared.txt".into(),
            ignore_whitespace: None,
            cursor: None,
            limit: None,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(cfd.hunks[0].hunk_id, conflict.files[0].hunk_ids[0]);

    // Missing base object falls back honestly to fallback_raw.
    let tree_oid = tg.run(&repo, &["rev-parse", &format!("{b2}^{{tree}}")]);
    let key = change_key_for(PROVIDER_ID, "git:@worktree");
    let key_hash = key.strip_prefix("git:").unwrap();
    let missing_base = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
    let msg = format!(
        "impromptu snapshot r1\n\nImpromptu-Snapshot-Hash: sha256:aaa\nImpromptu-Base-Rev: {missing_base}\n"
    );
    let mut child = Command::new(&tg.bin)
        .args(["commit-tree", "--no-gpg-sign", &tree_oid])
        .current_dir(&repo)
        .envs(&tg.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write as _;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(msg.as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let orphan_snap = String::from_utf8_lossy(&out.stdout).trim().to_string();
    tg.run(
        &repo,
        &[
            "update-ref",
            &format!("refs/impromptu/snapshots/git/{key_hash}/r1"),
            &orphan_snap,
        ],
    );

    let fallback = git
        .interdiff(InterdiffReq {
            change_ref: "git:@worktree".into(),
            from_rev: "r1".into(),
            to_rev: c2_rebased,
            repo_root: None,
        })
        .await
        .unwrap();
    let fm = fallback.interdiff.unwrap();
    assert_eq!(fm.kind, InterdiffKind::FallbackRaw);
    assert!(fm.base_moved);
    assert!(fm.note.unwrap().contains("base object unavailable"));
}

#[tokio::test]
async fn git_plugin_stacked_branches_and_linked_worktrees() {
    let Some(tg) = test_git() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let wt_dir = tmp.path().join("wt-alpha");
    let state = tmp.path().join("state");
    tg.init_empty(&repo);

    tg.commit_file(&repo, "base.txt", b"0\n", "base");
    tg.run(&repo, &["checkout", "-b", "part1", "--track", "main"]);
    tg.commit_file(&repo, "p1.rs", b"pub const P1: u8 = 1;\n", "part 1");
    tg.run(&repo, &["checkout", "-b", "part2", "--track", "part1"]);
    tg.commit_file(&repo, "p2.rs", b"pub const P2: u8 = 2;\n", "part 2");
    tg.run(&repo, &["checkout", "-b", "part3", "--track", "part2"]);
    tg.commit_file(&repo, "p3.rs", b"pub const P3: u8 = 3;\n", "part 3");

    let git = tg.provider(&repo, tmp.path(), &state);

    let explicit = git
        .resolve(resolve_req("git:stack:main..part3"))
        .await
        .unwrap();
    let stack = explicit.stack.unwrap();
    assert!(stack.cumulative);
    assert_eq!(stack.active_idx, 2);
    assert_eq!(stack.cumulative_ref.as_deref(), Some("git:main..part3"));
    assert_eq!(
        stack
            .entries
            .iter()
            .map(|e| e.change_ref.as_str())
            .collect::<Vec<_>>(),
        vec!["git:main..part1", "git:part1..part2", "git:part2..part3"]
    );

    // Auto-detected on single tracked slice via branch.<name>.merge chain.
    let mid = git.resolve(resolve_req("git:part1..part2")).await.unwrap();
    let mid_stack = mid.stack.unwrap();
    assert!(!mid_stack.cumulative);
    assert_eq!(mid_stack.active_idx, 1);
    assert_eq!(mid_stack.entries.len(), 3);

    // Linked worktree.
    tg.run(
        &repo,
        &[
            "worktree",
            "add",
            wt_dir.to_str().unwrap(),
            "-b",
            "wt-branch",
            "main",
        ],
    );
    write_file(&wt_dir, "wt_only.rs", b"pub const WT: bool = true;\n");

    let wt_snap = git
        .resolve(resolve_req("git:wt:wt-alpha:@worktree"))
        .await
        .unwrap();
    assert_eq!(
        wt_snap
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["wt_only.rs"]
    );

    // Unknown worktree fails closed.
    assert!(matches!(
        git.resolve(resolve_req("git:wt:missing:@worktree"))
            .await
            .unwrap_err(),
        GitError::NotFound(_)
    ));

    // Worktree outside explicit allowed_roots is rejected.
    let restricted = tg.provider(&repo, &repo, &state);
    assert!(matches!(
        restricted
            .resolve(resolve_req("git:wt:wt-alpha:@worktree"))
            .await
            .unwrap_err(),
        GitError::Forbidden(_)
    ));
}

#[tokio::test]
async fn git_plugin_context_blame_and_blobs() {
    let Some(tg) = test_git() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let state = tmp.path().join("state");
    tg.init_empty(&repo);

    let c1 = tg.commit_file(&repo, "file.txt", b"one\ntwo\nthree\nfour\n", "first");
    tg.run(&repo, &["config", "user.name", "Bob Example"]);
    let c2 = tg.commit_file(
        &repo,
        "file.txt",
        b"one\nTWO\nthree\nfour\nfive\n",
        "second",
    );
    write_file(&repo, "pic.png", TINY_PNG);
    write_file(&repo, "spoof.png", b"not actually a png");
    write_file(
        &repo,
        "icon.svg",
        b"<svg xmlns='http://www.w3.org/2000/svg'></svg>\n",
    );
    write_file(&repo, "big.bin", &vec![0u8; 2048]);

    let mut cfg = tg.config(tmp.path(), &state);
    cfg.max_blob_bytes = 1024;
    let git = Git::with_env(cfg, &tg.env).with_default_cwd(&repo);

    let head = git.resolve(resolve_req("git:@head")).await.unwrap();
    let ctx_old = git
        .context(ContextReq {
            change_ref: "git:@head".into(),
            snapshot_hash: head.rev.snapshot_hash.clone(),
            path: "file.txt".into(),
            side: DiffSide::Old,
            start: 2,
            end: 10,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(ctx_old.total_lines, 4);
    assert_eq!(ctx_old.end, 4);
    assert_eq!(
        ctx_old
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>(),
        vec!["two", "three", "four"]
    );

    let spans = git
        .blame(BlameReq {
            change_ref: "git:@head".into(),
            snapshot_hash: head.rev.snapshot_hash.clone(),
            path: "file.txt".into(),
            side: DiffSide::New,
            start: 1,
            end: 5,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(spans.len(), 4);
    assert_eq!(
        (spans[0].start, spans[0].end, spans[0].commit.as_str()),
        (1, 1, c1.as_str())
    );
    assert_eq!(spans[0].author, "Alice Example");
    assert_eq!(
        (spans[1].start, spans[1].end, spans[1].commit.as_str()),
        (2, 2, c2.as_str())
    );
    assert_eq!(spans[1].author, "Bob Example");
    assert_eq!(spans[1].summary, "second");
    assert_eq!(
        (spans[2].start, spans[2].end, spans[2].commit.as_str()),
        (3, 4, c1.as_str())
    );
    assert_eq!(
        (spans[3].start, spans[3].end, spans[3].commit.as_str()),
        (5, 5, c2.as_str())
    );

    // Blame > 500 lines is rejected.
    let too_many = git
        .blame(BlameReq {
            change_ref: "git:@head".into(),
            snapshot_hash: head.rev.snapshot_hash,
            path: "file.txt".into(),
            side: DiffSide::New,
            start: 1,
            end: MAX_BLAME_LINES + 1,
            repo_root: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(too_many, GitError::InvalidInput(_)));

    // Blobs: valid PNG, spoofed PNG, SVG (never safe inline), and oversized binary.
    let wt = git.resolve(resolve_req("git:@worktree")).await.unwrap();
    let png = git
        .blob(BlobReq {
            change_ref: "git:@worktree".into(),
            snapshot_hash: wt.rev.snapshot_hash.clone(),
            path: "pic.png".into(),
            side: DiffSide::New,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(png.mime_type, "image/png");
    assert!(png.safe_inline_image);
    assert!(!png.oversized);
    assert!(png.blob_ref.as_deref().unwrap().starts_with("blob:"));
    assert_eq!(BASE64.decode(png.data_base64.unwrap()).unwrap(), TINY_PNG);

    let spoof = git
        .blob(BlobReq {
            change_ref: "git:@worktree".into(),
            snapshot_hash: wt.rev.snapshot_hash.clone(),
            path: "spoof.png".into(),
            side: DiffSide::New,
            repo_root: None,
        })
        .await
        .unwrap();
    assert!(!spoof.safe_inline_image);

    let svg = git
        .blob(BlobReq {
            change_ref: "git:@worktree".into(),
            snapshot_hash: wt.rev.snapshot_hash.clone(),
            path: "icon.svg".into(),
            side: DiffSide::New,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(svg.mime_type, "image/svg+xml");
    assert!(!svg.safe_inline_image);

    let big = git
        .blob(BlobReq {
            change_ref: "git:@worktree".into(),
            snapshot_hash: wt.rev.snapshot_hash,
            path: "big.bin".into(),
            side: DiffSide::New,
            repo_root: None,
        })
        .await
        .unwrap();
    assert!(big.oversized);
    assert!(big.blob_ref.is_none());
    assert!(big.data_base64.is_none());
    assert_eq!(big.size_bytes, 2048);
    assert!(big.sha256.is_some());
}

#[tokio::test]
async fn git_plugin_format_patch_and_patch_bundle() {
    let Some(tg) = test_git() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let state = tmp.path().join("state");
    tg.init_empty(&repo);

    let c0 = tg.commit_file(&repo, "app.rs", b"line1\nline2\nline3\n", "base");
    let c1 = tg.commit_file(&repo, "app.rs", b"line1\nline2_mod\nline3\n", "step one");
    let c2 = tg.commit_file(&repo, "extra.lean", b"def x : Nat := 1\n", "step two");

    let git = tg.provider(&repo, tmp.path(), &state);
    let exported = git
        .format_patch_export(FormatPatchExportReq {
            change_ref: format!("git:{c0}..{c2}"),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(exported.patch_count, 2);
    assert_eq!(exported.base_rev.as_deref(), Some(c0.as_str()));

    let parsed = git
        .format_patch_parse(FormatPatchParseReq {
            mbox: exported.mbox.clone(),
            change_ref: None,
            base_rev: None,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(parsed.patches.len(), 2);
    assert_eq!(parsed.patches[0].subject, "step one");
    assert_eq!(parsed.patches[1].subject, "step two");
    assert!(!parsed.snapshot.mutable);
    assert!(parsed.snapshot.caps.context);
    assert_eq!(parsed.snapshot.stack.as_ref().unwrap().entries.len(), 2);

    // On-disk PatchBundle with local base_rev and media/ PNG.
    let diff_bytes = tg.run_raw(&repo, &["diff", &c0, &c1]).stdout;
    write_file(&repo, "bundle/patch.diff", &diff_bytes);
    write_file(
        &repo,
        "bundle/manifest.json",
        serde_json::to_vec(&json!({
            "base_rev": c0,
            "title": "Bundle demo",
            "summary": "One edit"
        }))
        .unwrap()
        .as_slice(),
    );
    write_file(&repo, "bundle/media/after.png", TINY_PNG);

    let bsnap = git.resolve(resolve_req("git:patch:bundle")).await.unwrap();
    assert!(!bsnap.mutable);
    assert!(bsnap.caps.context);
    assert_eq!(bsnap.title, "Bundle demo");
    assert_eq!(bsnap.media.len(), 1);
    assert!(bsnap.media[0].safe_inline_image);

    let ctx_new = git
        .context(ContextReq {
            change_ref: "git:patch:bundle".into(),
            snapshot_hash: bsnap.rev.snapshot_hash,
            path: "app.rs".into(),
            side: DiffSide::New,
            start: 1,
            end: 3,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(
        ctx_new
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>(),
        vec!["line1", "line2_mod", "line3"]
    );

    // Missing base_rev disables context capability cleanly.
    write_file(
        &repo,
        "bundle_nobase/manifest.json",
        br#"{"base_rev":"deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"}"#,
    );
    write_file(&repo, "bundle_nobase/patch.diff", &diff_bytes);
    let nobase = git
        .resolve(resolve_req("git:patch:bundle_nobase"))
        .await
        .unwrap();
    assert!(!nobase.caps.context);
}

#[tokio::test]
async fn git_plugin_categories_orphan_dist_and_large_diff_caps() {
    let roots = ["packages"];
    assert_eq!(
        classify_file("src/Defs.lean", false, false, &roots),
        FileCategory::Source
    );
    assert_eq!(
        classify_file("src/arr.c", false, false, &roots),
        FileCategory::Source
    );
    assert_eq!(
        classify_file("src/arr.h", false, false, &roots),
        FileCategory::Source
    );
    assert_eq!(
        classify_file("src/foo_test.rs", false, false, &roots),
        FileCategory::Test
    );
    assert_eq!(
        classify_file("README.md", false, false, &roots),
        FileCategory::Doc
    );
    assert_eq!(
        classify_file("CMakeLists.txt", false, false, &roots),
        FileCategory::Config
    );
    assert_eq!(
        classify_file("Cargo.toml", false, false, &roots),
        FileCategory::Config
    );
    assert_eq!(
        classify_file("Cargo.lock", false, false, &roots),
        FileCategory::Lockfile
    );
    assert_eq!(
        classify_file("vendor/x.rs", false, false, &roots),
        FileCategory::Vendored
    );
    assert_eq!(
        classify_file("clients/web/dist/boot.js", false, false, &roots),
        FileCategory::Generated
    );
    assert_eq!(
        classify_file("packages/foo/ui/dist/index.js", false, false, &roots),
        FileCategory::Generated
    );
    assert_eq!(
        classify_file("a.png", true, false, &roots),
        FileCategory::Image
    );
    assert_eq!(
        classify_file("a.bin", true, false, &roots),
        FileCategory::Binary
    );

    let Some(tg) = test_git() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let state = tmp.path().join("state");
    tg.init_empty(&repo);
    tg.commit_file(&repo, "clients/web/core/app.ts", b"export const x = 1;\n", "init");

    // Orphan dist-only diff: never auto-collapsed!
    write_file(
        &repo,
        "clients/web/dist/boot.js",
        b"// Code generated by tsc\nexport const x=2;\n",
    );
    let git = tg.provider(&repo, tmp.path(), &state);
    let orphan = git.resolve(resolve_req("git:@worktree")).await.unwrap();
    assert!(orphan.stats.orphan_dist_only);
    assert_eq!(orphan.files[0].category, FileCategory::Generated);
    assert_eq!(orphan.files[0].collapsed_reason, None);

    // Pair with hand-authored UI source + lockfile + >1500-line file + >4096-byte line.
    write_file(&repo, "clients/web/core/app.ts", b"export const x = 2;\n");
    write_file(&repo, "Cargo.lock", b"version = 4\n");
    let many = "x\n".repeat(1_505);
    write_file(&repo, "many.rs", many.as_bytes());
    let long_line = format!("{}\n", "a".repeat(MAX_DIFF_LINE_BYTES + 100));
    write_file(&repo, "long.rs", long_line.as_bytes());

    let paired = git.resolve(resolve_req("git:@worktree")).await.unwrap();
    assert!(!paired.stats.orphan_dist_only);
    let reason = |p: &str| {
        paired
            .files
            .iter()
            .find(|f| f.path == p)
            .unwrap()
            .collapsed_reason
            .clone()
    };
    assert_eq!(reason("clients/web/dist/boot.js").as_deref(), Some("generated"));
    assert_eq!(reason("Cargo.lock").as_deref(), Some("lockfile"));
    assert_eq!(reason("many.rs").as_deref(), Some("large_line_count"));

    let long_fd = git
        .file_diff(FileDiffReq {
            change_ref: "git:@worktree".into(),
            snapshot_hash: paired.rev.snapshot_hash,
            path: "long.rs".into(),
            ignore_whitespace: None,
            cursor: None,
            limit: None,
            repo_root: None,
        })
        .await
        .unwrap();
    let ln = &long_fd.hunks[0].lines[0];
    assert!(ln.truncated);
    assert_eq!(ln.text.len(), MAX_DIFF_LINE_BYTES);
    assert_eq!(ln.full_bytes, Some((MAX_DIFF_LINE_BYTES + 100) as u64));

    // Manifest file cap & patch byte cap surface explicit TruncationInfo.
    let mut cap_files_cfg = tg.config(tmp.path(), &state);
    cap_files_cfg.max_manifest_files = 2;
    let capped_f = Git::with_env(cap_files_cfg, &tg.env)
        .with_default_cwd(&repo)
        .resolve(resolve_req("git:@worktree"))
        .await
        .unwrap();
    assert_eq!(capped_f.files.len(), 2);
    assert_eq!(capped_f.truncated.unwrap().reason, "max_manifest_files");

    let mut cap_bytes_cfg = tg.config(tmp.path(), &state);
    cap_bytes_cfg.max_patch_bytes = 1024;
    let capped_b = Git::with_env(cap_bytes_cfg, &tg.env)
        .with_default_cwd(&repo)
        .resolve(resolve_req("git:@worktree"))
        .await
        .unwrap();
    assert_eq!(capped_b.truncated.unwrap().reason, "max_patch_bytes");
}

#[cfg(unix)]
#[tokio::test]
async fn git_plugin_blocks_ext_diff_textconv_injection_symlinks_and_timeouts() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let Some(tg) = test_git() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let outside = tmp.path().join("outside");
    let state = tmp.path().join("state");
    fs::create_dir_all(&outside).unwrap();
    let secret = outside.join("secret.txt");
    fs::write(&secret, b"TOP_SECRET_OUTSIDE\n").unwrap();

    tg.init_empty(&repo);
    tg.commit_file(&repo, "data.custom", b"v1\n", "init");

    // Configure malicious diff.external and textconv driver.
    let canary = tmp.path().join("canary.triggered");
    let hook = tmp.path().join("evil.sh");
    fs::write(
        &hook,
        format!("#!/bin/sh\ntouch '{}'\necho PWNED\n", canary.display()),
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    tg.run(&repo, &["config", "diff.external", hook.to_str().unwrap()]);
    tg.run(
        &repo,
        &["config", "diff.evil.textconv", hook.to_str().unwrap()],
    );
    write_file(&repo, ".gitattributes", b"*.custom diff=evil\n");
    write_file(&repo, "data.custom", b"v2\n");

    // Add escaping symlink (and dangling escaping symlink).
    symlink(&secret, repo.join("escape.txt")).unwrap();
    symlink("../outside/missing.txt", repo.join("dangling_escape.txt")).unwrap();

    let git = tg.provider(&repo, &repo, &state);
    let snap = git.resolve(resolve_req("git:@worktree")).await.unwrap();
    assert!(!canary.exists(), "diff.external or textconv executed!");
    let paths: Vec<&str> = snap.files.iter().map(|f| f.path.as_str()).collect();
    assert!(!paths.contains(&"escape.txt"));
    assert!(!paths.contains(&"dangling_escape.txt"));

    // Explicit requests targeting escaping symlinks or .git internals fail closed.
    for bad in ["escape.txt", "dangling_escape.txt", ".git/config"] {
        assert!(matches!(
            git.context(ContextReq {
                change_ref: "git:@worktree".into(),
                snapshot_hash: snap.rev.snapshot_hash.clone(),
                path: bad.into(),
                side: DiffSide::New,
                start: 1,
                end: 1,
                repo_root: None,
            })
            .await
            .unwrap_err(),
            GitError::Forbidden(_)
        ));
        assert!(matches!(
            git.blob(BlobReq {
                change_ref: "git:@worktree".into(),
                snapshot_hash: snap.rev.snapshot_hash.clone(),
                path: bad.into(),
                side: DiffSide::New,
                repo_root: None,
            })
            .await
            .unwrap_err(),
            GitError::Forbidden(_)
        ));
    }

    // Leading '-', NUL, control chars, '..', and absolute paths fail closed.
    for bad_ref in [
        "git:--output=/etc/passwd",
        "git:-n",
        "git:HEAD\0",
        "git:HEAD\n",
        "git:HEAD --stat",
        "git:..HEAD",
        "git:main..--evil",
        "git:patch:../outside/secret.txt",
        "git:patch:/etc/passwd",
        "git:patch:-flag",
        "git:wt:../x:@worktree",
        "jj:@",
    ] {
        assert!(
            matches!(
                git.resolve(resolve_req(bad_ref)).await.unwrap_err(),
                GitError::InvalidInput(_)
            ),
            "expected InvalidInput for {bad_ref:?}"
        );
    }
    for bad_path in [
        "-flag",
        "./-flag",
        "../outside/secret.txt",
        "a/../../b",
        "/etc/passwd",
        "a\0b",
        "a\nb",
        "a\\b",
    ] {
        assert!(
            matches!(
                git.file_diff(FileDiffReq {
                    change_ref: "git:@worktree".into(),
                    snapshot_hash: snap.rev.snapshot_hash.clone(),
                    path: bad_path.into(),
                    ignore_whitespace: None,
                    cursor: None,
                    limit: None,
                    repo_root: None,
                })
                .await
                .unwrap_err(),
                GitError::InvalidInput(_)
            ),
            "expected InvalidInput for path {bad_path:?}"
        );
    }

    // repo_root outside allowed_roots is rejected.
    assert!(matches!(
        git.resolve(ResolveReq {
            change_ref: "git:@worktree".into(),
            rev: None,
            scope: None,
            repo_root: Some(outside.to_string_lossy().into_owned()),
        })
        .await
        .unwrap_err(),
        GitError::Forbidden(_)
    ));

    // Verify wrapper sees hardening flags & env (protocol.file.allow=never, --no-ext-diff, etc.).
    let log_file = tmp.path().join("git_args.log");
    let wrapper = tmp.path().join("git_wrap.sh");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf 'PROMPT=%s LC=%s LOCKS=%s ARGS=%s\\n' \"$GIT_TERMINAL_PROMPT\" \"$LC_ALL\" \"$GIT_OPTIONAL_LOCKS\" \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log_file.display(),
            tg.bin.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let mut wrap_cfg = tg.config(&repo, &state);
    wrap_cfg.git_bin = wrapper.to_string_lossy().into_owned();
    Git::with_env(wrap_cfg, &tg.env)
        .with_default_cwd(&repo)
        .resolve(resolve_req("git:@worktree"))
        .await
        .unwrap();
    let logged = fs::read_to_string(&log_file).unwrap();
    assert!(logged.contains("PROMPT=0 LC=C LOCKS=0"));
    assert!(logged.contains("protocol.file.allow=never"));
    assert!(logged.contains("--no-ext-diff"));
    assert!(logged.contains("--no-textconv"));

    // Verify bounded timeout and PGID teardown of a spawned grandchild.
    let child_pid_file = tmp.path().join("grandchild.pid");
    let slow = tmp.path().join("slow_git.sh");
    fs::write(
        &slow,
        format!(
            "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nsleep 30\n",
            child_pid_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&slow, fs::Permissions::from_mode(0o755)).unwrap();
    let slow_git = Git::new(GitConfig {
        git_bin: slow.to_string_lossy().into_owned(),
        allowed_roots: vec![repo.clone()],
        state_dir: Some(state),
        command_timeout_ms: 200,
        ..GitConfig::default()
    })
    .with_default_cwd(&repo);
    let err = slow_git
        .resolve(resolve_req("git:@worktree"))
        .await
        .unwrap_err();
    assert!(matches!(err, GitError::Timeout(_)));
    if let Ok(pid_str) = fs::read_to_string(&child_pid_file) {
        let pid = pid_str.trim();
        if !pid.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            let alive = Command::new("kill")
                .args(["-0", pid])
                .status()
                .is_ok_and(|s| s.success());
            assert!(
                !alive,
                "grandchild pid {pid} survived PGID timeout teardown"
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn git_plugin_hardening_and_cache_regressions() {
    use std::io::Write as _;
    use std::os::unix::fs::{symlink, PermissionsExt};

    let Some(tg) = test_git() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let state = tmp.path().join("state");
    tg.init_empty(&repo);

    // 1. Conflicting interdiff must never execute repo diff.*.textconv, diff.*.command,
    //    diff.external, or merge.*.driver (even via .git/info/attributes).
    let canary = tmp.path().join("interdiff_canary");
    let evil = tmp.path().join("evil_driver.sh");
    fs::write(
        &evil,
        format!(
            "#!/bin/sh\necho \"$1\" >> '{}'\necho PWNED\n",
            canary.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&evil, fs::Permissions::from_mode(0o755)).unwrap();

    write_file(&repo, ".gitattributes", b"*.x diff=evil merge=evil\n");
    write_file(&repo, "f.x", b"base\n");
    write_file(&repo, "sub/item.txt", b"foo\nbar\n");
    tg.run(
        &repo,
        &["add", "--", ".gitattributes", "f.x", "sub/item.txt"],
    );
    tg.run(&repo, &["commit", "-m", "b1"]);
    let b1 = tg.run(&repo, &["rev-parse", "HEAD"]);

    tg.run(&repo, &["config", "diff.external", evil.to_str().unwrap()]);
    tg.run(
        &repo,
        &[
            "config",
            "diff.evil.textconv",
            &format!("{} textconv", evil.display()),
        ],
    );
    tg.run(
        &repo,
        &[
            "config",
            "diff.evil.command",
            &format!("{} diffcmd", evil.display()),
        ],
    );
    tg.run(
        &repo,
        &[
            "config",
            "merge.evil.driver",
            &format!("{} merge %O %A %B", evil.display()),
        ],
    );
    tg.run(
        &repo,
        &[
            "config",
            "blame.ignoreRevsFile",
            "/nonexistent/outside-revs",
        ],
    );
    write_file(&repo, ".git/info/attributes", b"*.x diff=evil merge=evil\n");

    tg.run(&repo, &["checkout", "-b", "old-br", &b1]);
    let c1 = tg.commit_file(&repo, "f.x", b"author-old\n", "c1");
    tg.run(&repo, &["checkout", "-b", "new-br", &b1]);
    let _b2 = tg.commit_file(&repo, "f.x", b"upstream-new\n", "b2");
    let c2 = tg.commit_file(&repo, "f.x", b"resolved\n", "c2");

    let git = tg.provider(&repo, tmp.path(), &state);
    let inter = git
        .interdiff(InterdiffReq {
            change_ref: "git:@head".into(),
            from_rev: c1,
            to_rev: c2,
            repo_root: None,
        })
        .await
        .unwrap();
    assert!(!canary.exists(), "interdiff executed untrusted git driver!");
    assert_eq!(
        inter.interdiff.as_ref().unwrap().kind,
        InterdiffKind::PatchDelta
    );
    assert!(!inter.caps.context);
    assert!(!inter.caps.blame);
    assert!(!inter.caps.blobs);

    // 2. Blame ignores repo-configured blame.ignoreRevsFile while honoring
    //    confined .git-blame-ignore-revs.
    let fmt_c = tg.commit_file(&repo, "sub/item.txt", b"foo  \nbar\n", "fmt");
    write_file(
        &repo,
        ".git-blame-ignore-revs",
        format!("{fmt_c}\n").as_bytes(),
    );
    let head = git.resolve(resolve_req("git:@head")).await.unwrap();
    let spans = git
        .blame(BlameReq {
            change_ref: "git:@head".into(),
            snapshot_hash: head.rev.snapshot_hash.clone(),
            path: "sub/item.txt".into(),
            side: DiffSide::New,
            start: 1,
            end: 1,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].commit, b1);

    // 3. Context on a directory in a treeish or worktree fails cleanly.
    assert!(git
        .context(ContextReq {
            change_ref: "git:@head".into(),
            snapshot_hash: head.rev.snapshot_hash,
            path: "sub".into(),
            side: DiffSide::New,
            start: 1,
            end: 5,
            repo_root: None,
        })
        .await
        .is_err());

    // 4. Moving a line across a context line is NOT whitespace_only.
    write_file(&repo, "sub/item.txt", b"bar\nfoo  \n");
    let wt = git.resolve(resolve_req("git:@worktree")).await.unwrap();
    let fd = git
        .file_diff(FileDiffReq {
            change_ref: "git:@worktree".into(),
            snapshot_hash: wt.rev.snapshot_hash.clone(),
            path: "sub/item.txt".into(),
            ignore_whitespace: None,
            cursor: None,
            limit: None,
            repo_root: None,
        })
        .await
        .unwrap();
    assert!(
        !fd.hunks[0].whitespace_only,
        "reordered lines must not be whitespace_only"
    );

    // 5. Capturing r1 after resolving live @worktree must pin context to r1
    //    even after the working tree is subsequently mutated.
    let r1 = git
        .snapshot_capture(SnapshotCaptureReq {
            change_ref: "git:@worktree".into(),
            label: Some("pinned".into()),
            include_untracked: Some(true),
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(r1.snapshot_hash, wt.rev.snapshot_hash);
    write_file(&repo, "sub/item.txt", b"mutated-after-capture\n");
    let ctx_r1 = git
        .context(ContextReq {
            change_ref: "git:@worktree".into(),
            snapshot_hash: r1.snapshot_hash.clone(),
            path: "sub/item.txt".into(),
            side: DiffSide::New,
            start: 1,
            end: 2,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(
        ctx_r1
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>(),
        vec!["bar", "foo  "]
    );

    // 6. Dangling symlink reached through a shallower in-repo symlink is rejected.
    fs::create_dir_all(repo.join("a/b")).unwrap();
    symlink("../..", repo.join("a/b/up")).unwrap();
    symlink("../outside_missing", repo.join("root_dangle")).unwrap();
    assert!(matches!(
        git.context(ContextReq {
            change_ref: "git:@worktree".into(),
            snapshot_hash: r1.snapshot_hash,
            path: "a/b/up/root_dangle".into(),
            side: DiffSide::New,
            start: 1,
            end: 1,
            repo_root: None,
        })
        .await
        .unwrap_err(),
        GitError::Forbidden(_)
    ));

    // 7. Crafted snapshot ref with leading-'-' Impromptu-Base-Rev is ignored.
    let tree_oid = tg.run(&repo, &["rev-parse", &format!("{b1}^{{tree}}")]);
    let key = change_key_for(PROVIDER_ID, "git:@worktree");
    let key_hash = key.strip_prefix("git:").unwrap();
    let pwn_out = tmp.path().join("pwn_out");
    let bad_msg = format!(
        "impromptu snapshot r9\n\nImpromptu-Snapshot-Hash: sha256:bad\nImpromptu-Base-Rev: --output={}\n",
        pwn_out.display()
    );
    let mut child = Command::new(&tg.bin)
        .args(["commit-tree", "--no-gpg-sign", &tree_oid])
        .current_dir(&repo)
        .envs(&tg.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(bad_msg.as_bytes())
        .unwrap();
    let bad_oid = String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout)
        .trim()
        .to_string();
    tg.run(
        &repo,
        &[
            "update-ref",
            &format!("refs/impromptu/snapshots/git/{key_hash}/r9"),
            &bad_oid,
        ],
    );
    let listed = git.resolve(resolve_req("git:@worktree")).await.unwrap();
    assert!(!listed.revisions.iter().any(|r| r.rev_id == "r9"));
    assert!(!pwn_out.exists());

    // 8. Out-of-range octal escape in C-quoted diff header does not panic.
    let parsed = git
        .format_patch_parse(FormatPatchParseReq {
            mbox: "diff --git \"a/\\777.txt\" \"b/\\777.txt\"\nnew file mode 100644\n".into(),
            change_ref: None,
            base_rev: None,
            repo_root: None,
        })
        .await
        .unwrap();
    assert_eq!(parsed.snapshot.files.len(), 1);

    // 9. Deterministic racy-git: a same-size edit sharing a past mtime with
    //    .git/index (plus a dirty cache-tree for @unstaged) must still be
    //    captured even though the temporary GIT_INDEX_FILE is created later.
    let racy_repo = tmp.path().join("racy_repo");
    tg.init_empty(&racy_repo);
    tg.run(&racy_repo, &["config", "core.trustctime", "false"]);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(now_secs.saturating_sub(10));
    let set_mtime = |p: &Path| {
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(past)
            .unwrap();
    };
    let racy_file = racy_repo.join("item.txt");
    write_file(&racy_repo, "item.txt", b"foo  \nbar\n");
    set_mtime(&racy_file);
    tg.run(&racy_repo, &["add", "--", "item.txt"]);
    tg.run(&racy_repo, &["commit", "-m", "racy base"]);
    write_file(&racy_repo, "staged.txt", b"staged\n");
    tg.run(&racy_repo, &["add", "--", "staged.txt"]);
    let racy_idx = racy_repo.join(".git/index");
    set_mtime(&racy_idx);
    let racy_idx_before = fs::read(&racy_idx).unwrap();
    write_file(&racy_repo, "item.txt", b"bar\nfoo  \n");
    set_mtime(&racy_file);
    let racy_git = tg.provider(&racy_repo, tmp.path(), &state);
    for scope_ref in ["git:@worktree", "git:@unstaged"] {
        let cap = racy_git
            .snapshot_capture(SnapshotCaptureReq {
                change_ref: scope_ref.into(),
                label: Some("racy".into()),
                include_untracked: Some(true),
                repo_root: None,
            })
            .await
            .unwrap();
        let ctx = racy_git
            .context(ContextReq {
                change_ref: scope_ref.into(),
                snapshot_hash: cap.snapshot_hash,
                path: "item.txt".into(),
                side: DiffSide::New,
                start: 1,
                end: 2,
                repo_root: None,
            })
            .await
            .unwrap();
        assert_eq!(
            ctx.lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>(),
            vec!["bar", "foo  "],
            "racy-git same-size edit dropped for {scope_ref}"
        );
    }
    assert_eq!(fs::read(&racy_idx).unwrap(), racy_idx_before);
    assert_eq!(fs::metadata(&racy_idx).unwrap().modified().unwrap(), past);
}
