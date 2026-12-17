//! [`GitWorktree`] (`"git_worktree"`) backend over PGID-supervised `git worktree` commands.

use crate::backend::{
    allocate_workspace_id, now_epoch_ms, truncate_utf8, validate_branch_name, validate_rel_path,
    validate_rev_spec, MergeStrategy, WorkspaceBackend, WorkspaceCreateReq, WorkspaceDiff,
    WorkspaceDiffReq, WorkspaceError, WorkspaceInfo, WorkspaceIntegrateResult, WorkspaceListReq,
    WorkspaceMergeReq, WorkspaceSyncReq, DEFAULT_COMMAND_TIMEOUT_MS, DEFAULT_MAX_COPY_BYTES,
};
use crate::registry::WorkspaceRegistry;
use async_trait::async_trait;
use impromptu_host::process::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const BACKEND_GIT_WORKTREE: &str = "git_worktree";
const META_REPO_ROOT: &str = "repo_root";
const META_INTEGRATED_HEAD: &str = "integrated_head";

struct GitOutput {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl GitOutput {
    fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    fn detail(&self) -> String {
        let err = String::from_utf8_lossy(&self.stderr).trim().to_string();
        if !err.is_empty() {
            err
        } else {
            String::from_utf8_lossy(&self.stdout).trim().to_string()
        }
    }
}

/// Non-prescriptive Git worktree backend storing isolated checkouts under `<root>/worktrees/<id>`.
#[derive(Debug, Clone)]
pub struct GitWorktree {
    git_bin: String,
    timeout: Duration,
    max_copy_bytes: u64,
}

impl Default for GitWorktree {
    fn default() -> Self {
        Self::new(Duration::from_millis(DEFAULT_COMMAND_TIMEOUT_MS), DEFAULT_MAX_COPY_BYTES)
    }
}

impl GitWorktree {
    pub fn new(timeout: Duration, max_copy_bytes: u64) -> Self {
        Self {
            git_bin: "git".into(),
            timeout: timeout.max(Duration::from_millis(100)),
            max_copy_bytes,
        }
    }

    pub fn with_git_bin(mut self, git_bin: impl Into<String>) -> Self {
        self.git_bin = git_bin.into();
        self
    }

    async fn run_git(
        &self,
        cwd: &Path,
        args: &[&str],
        stdin_bytes: Option<&[u8]>,
    ) -> Result<GitOutput, WorkspaceError> {
        let mut cmd = Command::new(&self.git_bin);
        scrub_std_child_env(&mut cmd, &[]);
        cmd.args(args).current_dir(cwd).env("GIT_TERMINAL_PROMPT", "0").env("LC_ALL", "C");
        match run_command_pgid(cmd, stdin_bytes, self.timeout, None).await {
            Ok(CommandRunOutcome::Exited { code, stdout, stderr }) => {
                Ok(GitOutput { code, stdout, stderr })
            }
            Ok(CommandRunOutcome::TimedOut) => Err(WorkspaceError::Exec {
                backend: BACKEND_GIT_WORKTREE.into(),
                message: format!("git timed out after {}ms", self.timeout.as_millis()),
            }),
            Ok(CommandRunOutcome::Cancelled) => Err(WorkspaceError::Exec {
                backend: BACKEND_GIT_WORKTREE.into(),
                message: "git command cancelled".into(),
            }),
            Err(e) => Err(WorkspaceError::Exec {
                backend: BACKEND_GIT_WORKTREE.into(),
                message: format!("failed to spawn '{}': {e}", self.git_bin),
            }),
        }
    }

    async fn run_git_ok(
        &self,
        cwd: &Path,
        args: &[&str],
        stdin_bytes: Option<&[u8]>,
    ) -> Result<GitOutput, WorkspaceError> {
        let out = self.run_git(cwd, args, stdin_bytes).await?;
        if out.code != 0 {
            return Err(WorkspaceError::Exec {
                backend: BACKEND_GIT_WORKTREE.into(),
                message: format!(
                    "git {} exited {}: {}",
                    args.first().copied().unwrap_or(""),
                    out.code,
                    out.detail()
                ),
            });
        }
        Ok(out)
    }

    async fn repo_toplevel(&self, cwd: &Path) -> Option<PathBuf> {
        if !cwd.is_dir() {
            return None;
        }
        let out = self.run_git(cwd, &["rev-parse", "--show-toplevel"], None).await.ok()?;
        if out.code != 0 {
            return None;
        }
        let s = out.stdout_str();
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
    }

    async fn resolve_commit(&self, cwd: &Path, rev: &str) -> Result<String, WorkspaceError> {
        let spec = format!("{rev}^{{commit}}");
        let out =
            self.run_git(cwd, &["rev-parse", "--verify", "--end-of-options", &spec], None).await?;
        if out.code != 0 {
            return Err(WorkspaceError::InvalidInput(format!(
                "unknown git revision '{rev}': {}",
                out.detail()
            )));
        }
        Ok(out.stdout_str().trim().to_string())
    }

    async fn current_branch(&self, cwd: &Path) -> Option<String> {
        let out =
            self.run_git(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"], None).await.ok()?;
        if out.code != 0 {
            return None;
        }
        let name = out.stdout_str().trim().to_string();
        (!name.is_empty()).then_some(name)
    }

    async fn has_user_identity(&self, cwd: &Path) -> bool {
        let name_ok = self
            .run_git(cwd, &["config", "--get", "user.name"], None)
            .await
            .is_ok_and(|o| o.code == 0 && !o.stdout_str().trim().is_empty());
        let email_ok = self
            .run_git(cwd, &["config", "--get", "user.email"], None)
            .await
            .is_ok_and(|o| o.code == 0 && !o.stdout_str().trim().is_empty());
        name_ok && email_ok
    }

    async fn run_git_with_identity(
        &self,
        cwd: &Path,
        args: &[&str],
    ) -> Result<GitOutput, WorkspaceError> {
        if self.has_user_identity(cwd).await {
            return self.run_git(cwd, args, None).await;
        }
        let mut full = vec!["-c", "user.name=Workspace", "-c", "user.email=workspace@localhost"];
        full.extend_from_slice(args);
        self.run_git(cwd, &full, None).await
    }

    async fn porcelain_status(
        &self,
        cwd: &Path,
    ) -> Result<(Vec<String>, Vec<String>), WorkspaceError> {
        let out = self
            .run_git_ok(cwd, &["status", "--porcelain=v1", "-z", "--untracked-files=all"], None)
            .await?;
        Ok(parse_porcelain_z(&out.stdout))
    }

    async fn conflicted_files(&self, cwd: &Path) -> Vec<String> {
        let Ok(out) =
            self.run_git(cwd, &["diff", "--name-only", "--diff-filter=U", "-z"], None).await
        else {
            return Vec::new();
        };
        if out.code != 0 {
            return Vec::new();
        }
        let mut files: Vec<String> = out
            .stdout
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        files.sort();
        files.dedup();
        files
    }

    async fn rev_list_count(&self, cwd: &Path, range: &str) -> Result<usize, WorkspaceError> {
        let out = self.run_git_ok(cwd, &["rev-list", "--count", range], None).await?;
        out.stdout_str().trim().parse::<usize>().map_err(|e| WorkspaceError::Exec {
            backend: BACKEND_GIT_WORKTREE.into(),
            message: format!("invalid rev-list count for '{range}': {e}"),
        })
    }

    fn repo_root_for(ws: &WorkspaceInfo) -> Option<PathBuf> {
        ws.meta
            .get(META_REPO_ROOT)
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
            .or_else(|| ws.source_cwd.clone())
    }

    async fn resolve_sync_onto(
        &self,
        ws: &WorkspaceInfo,
        req: &WorkspaceSyncReq,
    ) -> Result<String, WorkspaceError> {
        match req.onto.as_deref() {
            Some(rev) => {
                let valid = validate_rev_spec("onto", rev)?;
                self.resolve_commit(&ws.path, &valid).await
            }
            None => {
                let repo_root = Self::repo_root_for(ws).ok_or_else(|| {
                    WorkspaceError::InvalidInput(
                        "onto revision required when workspace has no source_cwd".into(),
                    )
                })?;
                self.resolve_commit(&repo_root, "HEAD").await
            }
        }
    }

    async fn carry_working_tree(
        &self,
        source_repo: &Path,
        dest_wt: &Path,
        same_base_as_head: bool,
    ) -> Result<(), WorkspaceError> {
        let diff = self.run_git_ok(source_repo, &["diff", "--binary", "HEAD"], None).await?;
        if !diff.stdout.is_empty() {
            if diff.stdout.len() as u64 > self.max_copy_bytes {
                return Err(WorkspaceError::InvalidInput(format!(
                    "fork diff ({} bytes) exceeds max_copy_bytes ({})",
                    diff.stdout.len(),
                    self.max_copy_bytes
                )));
            }
            let apply_args: &[&str] = if same_base_as_head {
                &["apply", "--binary", "--whitespace=nowarn", "-"]
            } else {
                &["apply", "--binary", "--3way", "--whitespace=nowarn", "-"]
            };
            self.run_git_ok(dest_wt, apply_args, Some(&diff.stdout)).await?;
        }

        let untracked = self
            .run_git_ok(source_repo, &["ls-files", "--others", "--exclude-standard", "-z"], None)
            .await?;
        let mut copied: u64 = 0;
        for raw in untracked.stdout.split(|&b| b == 0).filter(|s| !s.is_empty()) {
            let rel_str = std::str::from_utf8(raw).map_err(|_| {
                WorkspaceError::InvalidInput("non-UTF-8 untracked path cannot be forked".into())
            })?;
            let rel = validate_rel_path(rel_str)?;
            let src = source_repo.join(&rel);
            let meta = match fs::symlink_metadata(&src) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            copied = copied.saturating_add(meta.len());
            if copied > self.max_copy_bytes {
                return Err(WorkspaceError::InvalidInput(format!(
                    "fork copy ({copied} bytes) exceeds max_copy_bytes ({})",
                    self.max_copy_bytes
                )));
            }
            let dst = dest_wt.join(&rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).map_err(|e| WorkspaceError::Exec {
                    backend: BACKEND_GIT_WORKTREE.into(),
                    message: format!("failed to create {}: {e}", parent.display()),
                })?;
            }
            fs::copy(&src, &dst).map_err(|e| WorkspaceError::Exec {
                backend: BACKEND_GIT_WORKTREE.into(),
                message: format!("failed to copy untracked file '{}': {e}", rel.display()),
            })?;
        }
        Ok(())
    }

    async fn find_worktree_for_branch(&self, repo_root: &Path, branch: &str) -> Option<PathBuf> {
        let out =
            self.run_git(repo_root, &["worktree", "list", "--porcelain", "-z"], None).await.ok()?;
        if out.code != 0 {
            return None;
        }
        let want = format!("refs/heads/{branch}");
        let mut cur_path: Option<PathBuf> = None;
        let mut cur_branch: Option<String> = None;
        for rec in out.stdout.split(|&b| b == 0) {
            let line = String::from_utf8_lossy(rec);
            if line.is_empty() {
                if cur_branch.as_deref() == Some(want.as_str()) {
                    return cur_path;
                }
                cur_path = None;
                cur_branch = None;
            } else if let Some(p) = line.strip_prefix("worktree ") {
                cur_path = Some(PathBuf::from(p));
            } else if let Some(b) = line.strip_prefix("branch ") {
                cur_branch = Some(b.to_string());
            }
        }
        if cur_branch.as_deref() == Some(want.as_str()) {
            return cur_path;
        }
        None
    }

    async fn has_tracked_changes(&self, cwd: &Path) -> Result<bool, WorkspaceError> {
        let (dirty, untracked) = self.porcelain_status(cwd).await?;
        let untracked_set: BTreeSet<&str> = untracked.iter().map(String::as_str).collect();
        Ok(dirty.iter().any(|p| !untracked_set.contains(p.as_str())))
    }

    async fn force_cleanup_worktree(&self, repo_root: &Path, wt_path: &Path) {
        if let Some(p) = wt_path.to_str() {
            let _ =
                self.run_git(repo_root, &["worktree", "remove", "--force", "--", p], None).await;
        }
        let _ = self.run_git(repo_root, &["worktree", "prune"], None).await;
    }

    async fn merge_fast_forward(
        &self,
        ws_id: &str,
        target_dir: &Path,
        target_label: &str,
        target_head: &str,
        ws_head: &str,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        let out = self
            .run_git(target_dir, &["merge", "--ff-only", "--end-of-options", ws_head], None)
            .await?;
        if out.code != 0 {
            return Ok(WorkspaceIntegrateResult {
                id: ws_id.to_string(),
                ok: false,
                head_rev: Some(target_head.to_string()),
                conflicts: Vec::new(),
                summary: format!("fast-forward into '{target_label}' failed: {}", out.detail()),
            });
        }
        let new_head = self.resolve_commit(target_dir, "HEAD").await?;
        Ok(WorkspaceIntegrateResult {
            id: ws_id.to_string(),
            ok: true,
            head_rev: Some(new_head.clone()),
            conflicts: Vec::new(),
            summary: format!("fast-forwarded '{target_label}' to {new_head}"),
        })
    }

    async fn merge_rebase(
        &self,
        ws: &WorkspaceInfo,
        target_dir: &Path,
        target_label: &str,
        target_head: &str,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        let reb = self
            .run_git_with_identity(&ws.path, &["rebase", "--end-of-options", target_head])
            .await?;
        if reb.code != 0 {
            let conflicts = self.conflicted_files(&ws.path).await;
            let _ = self.run_git(&ws.path, &["rebase", "--abort"], None).await;
            return Ok(WorkspaceIntegrateResult {
                id: ws.id.clone(),
                ok: false,
                head_rev: Some(target_head.to_string()),
                conflicts,
                summary: format!(
                    "rebase of '{}' onto '{target_label}' aborted due to conflict: {}",
                    ws.id,
                    reb.detail()
                ),
            });
        }
        let rebased_head = self.resolve_commit(&ws.path, "HEAD").await?;
        self.run_git_ok(target_dir, &["merge", "--ff-only", "--end-of-options", &rebased_head], None)
            .await?;
        let new_head = self.resolve_commit(target_dir, "HEAD").await?;
        Ok(WorkspaceIntegrateResult {
            id: ws.id.clone(),
            ok: true,
            head_rev: Some(new_head.clone()),
            conflicts: Vec::new(),
            summary: format!("rebased '{}' and fast-forwarded '{target_label}' to {new_head}", ws.id),
        })
    }

    async fn merge_squash(
        &self,
        ws_id: &str,
        target_dir: &Path,
        target_label: &str,
        target_head: &str,
        ws_head: &str,
        commit_msg: &str,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        let sq = self
            .run_git(target_dir, &["merge", "--squash", "--end-of-options", ws_head], None)
            .await?;
        if sq.code != 0 {
            let conflicts = self.conflicted_files(target_dir).await;
            let _ = self.run_git(target_dir, &["reset", "--merge"], None).await;
            return Ok(WorkspaceIntegrateResult {
                id: ws_id.to_string(),
                ok: false,
                head_rev: Some(target_head.to_string()),
                conflicts,
                summary: format!(
                    "squash merge of '{ws_id}' into '{target_label}' aborted due to conflict: {}",
                    sq.detail()
                ),
            });
        }
        let staged = self.run_git(target_dir, &["diff", "--cached", "--quiet"], None).await?;
        if staged.code == 0 {
            return Ok(WorkspaceIntegrateResult {
                id: ws_id.to_string(),
                ok: true,
                head_rev: Some(target_head.to_string()),
                conflicts: Vec::new(),
                summary: format!("squash merge into '{target_label}' had no new changes"),
            });
        }
        let msg_flag = format!("--message={commit_msg}");
        let commit = self.run_git_with_identity(target_dir, &["commit", &msg_flag]).await?;
        if commit.code != 0 {
            let _ = self.run_git(target_dir, &["reset", "--merge"], None).await;
            return Err(WorkspaceError::Exec {
                backend: BACKEND_GIT_WORKTREE.into(),
                message: format!("git commit after squash failed: {}", commit.detail()),
            });
        }
        let new_head = self.resolve_commit(target_dir, "HEAD").await?;
        Ok(WorkspaceIntegrateResult {
            id: ws_id.to_string(),
            ok: true,
            head_rev: Some(new_head.clone()),
            conflicts: Vec::new(),
            summary: format!("squashed '{ws_id}' into '{target_label}' as {new_head}"),
        })
    }

    async fn merge_three_way(
        &self,
        ws_id: &str,
        target_dir: &Path,
        target_label: &str,
        target_head: &str,
        ws_head: &str,
        commit_msg: &str,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        let msg_flag = format!("--message={commit_msg}");
        let mg = self
            .run_git_with_identity(
                target_dir,
                &["merge", "--no-ff", &msg_flag, "--end-of-options", ws_head],
            )
            .await?;
        if mg.code != 0 {
            let conflicts = self.conflicted_files(target_dir).await;
            let _ = self.run_git(target_dir, &["merge", "--abort"], None).await;
            return Ok(WorkspaceIntegrateResult {
                id: ws_id.to_string(),
                ok: false,
                head_rev: Some(target_head.to_string()),
                conflicts,
                summary: format!(
                    "three-way merge of '{ws_id}' into '{target_label}' aborted due to conflict: {}",
                    mg.detail()
                ),
            });
        }
        let new_head = self.resolve_commit(target_dir, "HEAD").await?;
        Ok(WorkspaceIntegrateResult {
            id: ws_id.to_string(),
            ok: true,
            head_rev: Some(new_head.clone()),
            conflicts: Vec::new(),
            summary: format!("merged '{ws_id}' into '{target_label}' as {new_head}"),
        })
    }

    async fn execute_merge_in_target(
        &self,
        ws: &WorkspaceInfo,
        target_dir: &Path,
        target_label: &str,
        req: &WorkspaceMergeReq,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        if self.has_tracked_changes(target_dir).await? {
            return Err(WorkspaceError::InvalidInput(format!(
                "target '{target_label}' has uncommitted tracked changes"
            )));
        }
        if self.has_tracked_changes(&ws.path).await? {
            return Err(WorkspaceError::InvalidInput(format!(
                "workspace '{}' has uncommitted tracked changes; commit or discard before merging",
                ws.id
            )));
        }
        let target_head = self.resolve_commit(target_dir, "HEAD").await?;
        let ws_head = self.resolve_commit(&ws.path, "HEAD").await?;
        let default_msg = format!("Merge workspace {}", ws.id);
        let commit_msg =
            req.message.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&default_msg);

        match req.strategy {
            MergeStrategy::FastForward => {
                self.merge_fast_forward(&ws.id, target_dir, target_label, &target_head, &ws_head)
                    .await
            }
            MergeStrategy::Rebase => {
                self.merge_rebase(ws, target_dir, target_label, &target_head).await
            }
            MergeStrategy::Squash => {
                self.merge_squash(
                    &ws.id,
                    target_dir,
                    target_label,
                    &target_head,
                    &ws_head,
                    commit_msg,
                )
                .await
            }
            MergeStrategy::ThreeWay => {
                self.merge_three_way(
                    &ws.id,
                    target_dir,
                    target_label,
                    &target_head,
                    &ws_head,
                    commit_msg,
                )
                .await
            }
        }
    }
}

/// Parses `git status --porcelain=v1 -z` into sorted `(all_dirty_paths, untracked_paths)`.
fn parse_porcelain_z(raw: &[u8]) -> (Vec<String>, Vec<String>) {
    let mut dirty = BTreeSet::new();
    let mut untracked = BTreeSet::new();
    let mut fields = raw.split(|&b| b == 0);
    while let Some(entry) = fields.next() {
        if entry.len() < 4 || entry[2] != b' ' {
            continue;
        }
        let x = entry[0];
        let y = entry[1];
        let path = String::from_utf8_lossy(&entry[3..]).into_owned();
        if x == b'?' && y == b'?' {
            untracked.insert(path.clone());
        }
        dirty.insert(path);
        // Rename/copy records are followed by an extra NUL-terminated source path.
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _ = fields.next();
        }
    }
    (dirty.into_iter().collect(), untracked.into_iter().collect())
}

#[async_trait]
impl WorkspaceBackend for GitWorktree {
    fn name(&self) -> &str {
        BACKEND_GIT_WORKTREE
    }

    async fn probe(&self, source_cwd: &Path) -> bool {
        self.repo_toplevel(source_cwd).await.is_some()
    }

    async fn create(
        &self,
        root: &Path,
        req: &WorkspaceCreateReq,
    ) -> Result<WorkspaceInfo, WorkspaceError> {
        let source = req.source_cwd.as_deref().ok_or_else(|| {
            WorkspaceError::InvalidInput("source_cwd is required for git_worktree".into())
        })?;
        let repo_root = self.repo_toplevel(source).await.ok_or_else(|| {
            WorkspaceError::InvalidInput(format!(
                "'{}' is not inside a git working tree",
                source.display()
            ))
        })?;
        let wt_parent = root.join("worktrees");
        let id = allocate_workspace_id(req.name.as_deref(), |cand| wt_parent.join(cand).exists())?;
        let branch = req.branch.as_deref().map(validate_branch_name).transpose()?;
        let source_head = self.resolve_commit(&repo_root, "HEAD").await?;
        let base_commit = match req.base_rev.as_deref() {
            Some(rev) => {
                let valid = validate_rev_spec("base_rev", rev)?;
                self.resolve_commit(&repo_root, &valid).await?
            }
            None => source_head.clone(),
        };

        fs::create_dir_all(&wt_parent).map_err(|e| WorkspaceError::Exec {
            backend: BACKEND_GIT_WORKTREE.into(),
            message: format!("failed to create {}: {e}", wt_parent.display()),
        })?;
        let wt_path = wt_parent.join(&id);
        if wt_path.exists() {
            return Err(WorkspaceError::InvalidInput(format!(
                "worktree path '{}' already exists",
                wt_path.display()
            )));
        }
        let wt_str = wt_path.to_str().ok_or_else(|| {
            WorkspaceError::InvalidInput("worktree path is not valid UTF-8".into())
        })?;

        if let Some(ref br) = branch {
            self.run_git_ok(
                &repo_root,
                &["worktree", "add", "-b", br, "--", wt_str, &base_commit],
                None,
            )
            .await?;
        } else {
            self.run_git_ok(
                &repo_root,
                &["worktree", "add", "--detach", "--", wt_str, &base_commit],
                None,
            )
            .await?;
        }

        if req.fork {
            if let Err(err) =
                self.carry_working_tree(&repo_root, &wt_path, base_commit == source_head).await
            {
                self.force_cleanup_worktree(&repo_root, &wt_path).await;
                if let Some(ref br) = branch {
                    let _ = self.run_git(&repo_root, &["branch", "-D", "--", br], None).await;
                }
                return Err(err);
            }
        }

        let head_rev = self.resolve_commit(&wt_path, "HEAD").await?;
        let (dirty_files, _) = self.porcelain_status(&wt_path).await?;
        Ok(WorkspaceInfo {
            id: id.clone(),
            uri: WorkspaceInfo::uri_for(BACKEND_GIT_WORKTREE, &id),
            backend: BACKEND_GIT_WORKTREE.into(),
            path: wt_path,
            source_cwd: Some(repo_root.clone()),
            base_rev: Some(base_commit),
            head_rev: Some(head_rev),
            branch,
            dirty: !dirty_files.is_empty(),
            created_at_ms: now_epoch_ms(),
            meta: json!({ META_REPO_ROOT: repo_root }),
        })
    }

    async fn status(
        &self,
        ws: &WorkspaceInfo,
    ) -> Result<(bool, Vec<String>, usize), WorkspaceError> {
        if !ws.path.exists() {
            return Ok((false, Vec::new(), 0));
        }
        let (dirty_files, _) = self.porcelain_status(&ws.path).await?;
        let anchor =
            ws.meta.get(META_INTEGRATED_HEAD).and_then(|v| v.as_str()).or(ws.base_rev.as_deref());
        let mut unmerged = match anchor {
            Some(base) => {
                let valid = validate_rev_spec("base_rev", base)?;
                self.rev_list_count(&ws.path, &format!("{valid}..HEAD")).await?
            }
            None => 0,
        };
        if unmerged > 0 {
            if let Some(repo_root) = Self::repo_root_for(ws).filter(|p| p.is_dir() && *p != ws.path)
            {
                if let Ok(repo_head) = self.resolve_commit(&repo_root, "HEAD").await {
                    if let Ok(vs_repo) =
                        self.rev_list_count(&ws.path, &format!("{repo_head}..HEAD")).await
                    {
                        unmerged = unmerged.min(vs_repo);
                    }
                }
            }
        }
        Ok((!dirty_files.is_empty(), dirty_files, unmerged))
    }

    async fn list(
        &self,
        root: &Path,
        req: &WorkspaceListReq,
    ) -> Result<Vec<WorkspaceInfo>, WorkspaceError> {
        if req.backend.as_deref().is_some_and(|b| b != BACKEND_GIT_WORKTREE) {
            return Ok(Vec::new());
        }
        let filter_repo = match req.source_cwd.as_deref() {
            Some(src) => Some(self.repo_toplevel(src).await.unwrap_or_else(|| src.to_path_buf())),
            None => None,
        };
        let reg = WorkspaceRegistry::new(root);
        let mut out = Vec::new();
        for mut ws in reg.list()? {
            if ws.backend != BACKEND_GIT_WORKTREE {
                continue;
            }
            if let Some(ref want) = filter_repo {
                if Self::repo_root_for(&ws).as_deref() != Some(want.as_path())
                    && ws.source_cwd.as_deref() != Some(want.as_path())
                {
                    continue;
                }
            }
            if ws.path.is_dir() {
                if let Ok((dirty, _, _)) = self.status(&ws).await {
                    ws.dirty = dirty;
                }
                if let Ok(head) = self.resolve_commit(&ws.path, "HEAD").await {
                    ws.head_rev = Some(head);
                }
                ws.branch = self.current_branch(&ws.path).await.or(ws.branch);
            }
            out.push(ws);
        }
        Ok(out)
    }

    async fn diff(
        &self,
        ws: &WorkspaceInfo,
        req: &WorkspaceDiffReq,
    ) -> Result<WorkspaceDiff, WorkspaceError> {
        if !ws.path.is_dir() {
            return Err(WorkspaceError::NotFound(ws.id.clone()));
        }
        let base = match req.base_rev.as_deref() {
            Some(rev) => validate_rev_spec("base_rev", rev)?,
            None => match ws.base_rev.as_deref() {
                Some(rev) => validate_rev_spec("base_rev", rev)?,
                None => "HEAD".into(),
            },
        };
        let _ = self.resolve_commit(&ws.path, &base).await?;
        let rel_paths: Vec<String> = req
            .paths
            .iter()
            .map(|p| validate_rel_path(p).map(|pb| pb.to_string_lossy().into_owned()))
            .collect::<Result<_, _>>()?;

        let (dirty_files, untracked_files) = self.porcelain_status(&ws.path).await?;
        let filtered_untracked: Vec<&String> = untracked_files
            .iter()
            .filter(|u| {
                rel_paths.is_empty()
                    || rel_paths.iter().any(|p| {
                        *u == p
                            || u.strip_prefix(p.as_str()).is_some_and(|rest| rest.starts_with('/'))
                    })
            })
            .collect();

        let mut name_args: Vec<&str> = vec!["diff", "--name-only", "-z", &base, "--"];
        for p in &rel_paths {
            name_args.push(p.as_str());
        }
        let names_out = self.run_git_ok(&ws.path, &name_args, None).await?;
        let mut changed = BTreeSet::new();
        for raw in names_out.stdout.split(|&b| b == 0).filter(|s| !s.is_empty()) {
            changed.insert(String::from_utf8_lossy(raw).into_owned());
        }
        for u in &filtered_untracked {
            changed.insert((*u).clone());
        }

        let mut diff_args: Vec<&str> = if req.stat_only {
            vec!["diff", "--stat", &base, "--"]
        } else {
            vec!["diff", &base, "--"]
        };
        for p in &rel_paths {
            diff_args.push(p.as_str());
        }
        let mut patch = self.run_git_ok(&ws.path, &diff_args, None).await?.stdout_str();

        for u in &filtered_untracked {
            if patch.len() > req.max_bytes {
                break;
            }
            if req.stat_only {
                patch.push_str(&format!(" {u} (untracked)\n"));
            } else {
                let extra = self
                    .run_git(&ws.path, &["diff", "--no-index", "--", "/dev/null", u.as_str()], None)
                    .await?;
                // `git diff --no-index` exits 1 when differences exist.
                if extra.code == 0 || extra.code == 1 {
                    patch.push_str(&extra.stdout_str());
                }
            }
        }

        let (patch, truncated) = truncate_utf8(patch, req.max_bytes);
        Ok(WorkspaceDiff {
            id: ws.id.clone(),
            dirty: !dirty_files.is_empty(),
            changed_files: changed.into_iter().collect(),
            patch,
            truncated,
        })
    }

    async fn sync(
        &self,
        ws: &WorkspaceInfo,
        req: &WorkspaceSyncReq,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        if !ws.path.is_dir() {
            return Err(WorkspaceError::NotFound(ws.id.clone()));
        }
        let onto_commit = self.resolve_sync_onto(ws, req).await?;
        let orig_head = self.resolve_commit(&ws.path, "HEAD").await?;
        let out = self
            .run_git_with_identity(&ws.path, &["rebase", "--end-of-options", &onto_commit])
            .await?;
        if out.code != 0 {
            let conflicts = self.conflicted_files(&ws.path).await;
            let _ = self.run_git(&ws.path, &["rebase", "--abort"], None).await;
            return Ok(WorkspaceIntegrateResult {
                id: ws.id.clone(),
                ok: false,
                head_rev: Some(orig_head),
                conflicts,
                summary: format!("rebase onto {onto_commit} aborted: {}", out.detail()),
            });
        }
        let new_head = self.resolve_commit(&ws.path, "HEAD").await?;
        Ok(WorkspaceIntegrateResult {
            id: ws.id.clone(),
            ok: true,
            head_rev: Some(new_head.clone()),
            conflicts: Vec::new(),
            summary: format!("synced '{}' onto {onto_commit} (HEAD {new_head})", ws.id),
        })
    }

    async fn synced_base_rev(&self, ws: &WorkspaceInfo, req: &WorkspaceSyncReq) -> Option<String> {
        self.resolve_sync_onto(ws, req).await.ok()
    }

    async fn merge(
        &self,
        ws: &WorkspaceInfo,
        req: &WorkspaceMergeReq,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        if !ws.path.is_dir() {
            return Err(WorkspaceError::NotFound(ws.id.clone()));
        }
        let repo_root = Self::repo_root_for(ws).ok_or_else(|| {
            WorkspaceError::InvalidInput(format!(
                "workspace '{}' has no recorded source git repository",
                ws.id
            ))
        })?;
        let into_branch = req.into.as_deref().map(validate_branch_name).transpose()?;

        if let Some(ref branch) = into_branch {
            if let Some(existing_wt) = self.find_worktree_for_branch(&repo_root, branch).await {
                if existing_wt == ws.path {
                    return Err(WorkspaceError::InvalidInput(format!(
                        "branch '{branch}' is already checked out by workspace '{}'",
                        ws.id
                    )));
                }
                return self.execute_merge_in_target(ws, &existing_wt, branch, req).await;
            }
            // Target branch is not checked out in any worktree: verify it exists and merge inside
            // a short-lived auxiliary worktree so the primary checkout stays undisturbed.
            let _ = self.resolve_commit(&repo_root, &format!("refs/heads/{branch}")).await?;
            let aux_parent =
                ws.path.parent().map(Path::to_path_buf).unwrap_or_else(std::env::temp_dir);
            let aux_path = aux_parent.join(format!(".merge-{}-{}", ws.id, std::process::id()));
            let _ = fs::remove_dir_all(&aux_path);
            let aux_str = aux_path.to_str().ok_or_else(|| {
                WorkspaceError::InvalidInput("auxiliary merge path is not valid UTF-8".into())
            })?;
            self.run_git_ok(&repo_root, &["worktree", "add", "--", aux_str, branch], None).await?;
            let res = self.execute_merge_in_target(ws, &aux_path, branch, req).await;
            self.force_cleanup_worktree(&repo_root, &aux_path).await;
            return res;
        }

        let label = self.current_branch(&repo_root).await.unwrap_or_else(|| "HEAD".into());
        self.execute_merge_in_target(ws, &repo_root, &label, req).await
    }

    async fn remove(&self, ws: &WorkspaceInfo, force: bool) -> Result<(), WorkspaceError> {
        let (dirty, dirty_files, unmerged_commits) = self.status(ws).await?;
        if !force && (dirty || unmerged_commits > 0) {
            return Err(WorkspaceError::Dirty { id: ws.id.clone(), dirty_files, unmerged_commits });
        }
        let repo_root = Self::repo_root_for(ws);
        if ws.path.exists() {
            let wt_str = ws.path.to_str().ok_or_else(|| {
                WorkspaceError::InvalidInput("worktree path is not valid UTF-8".into())
            })?;
            if let Some(repo) = repo_root.as_ref().filter(|p| p.is_dir()) {
                let args: Vec<&str> = if force {
                    vec!["worktree", "remove", "--force", "--", wt_str]
                } else {
                    vec!["worktree", "remove", "--", wt_str]
                };
                self.run_git_ok(repo, &args, None).await?;
                let _ = self.run_git(repo, &["worktree", "prune"], None).await;
            } else if force {
                fs::remove_dir_all(&ws.path).map_err(|e| WorkspaceError::Exec {
                    backend: BACKEND_GIT_WORKTREE.into(),
                    message: format!("failed to remove {}: {e}", ws.path.display()),
                })?;
            } else {
                return Err(WorkspaceError::Exec {
                    backend: BACKEND_GIT_WORKTREE.into(),
                    message: format!("source repository missing for workspace '{}'", ws.id),
                });
            }
        } else if let Some(repo) = repo_root.as_ref().filter(|p| p.is_dir()) {
            let _ = self.run_git(repo, &["worktree", "prune"], None).await;
        }
        Ok(())
    }
}

/// Returns the metadata key used to record the latest commit integrated via `workspace_merge`.
pub(crate) const fn integrated_head_meta_key() -> &'static str {
    META_INTEGRATED_HEAD
}
