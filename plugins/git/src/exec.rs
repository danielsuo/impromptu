//! PGID-isolated, environment-scrubbed `git` subprocess execution over
//! `impromptu_core::child`.

use crate::contract::GitError;
use impromptu_core::child::{
    run_command_pgid, scrub_std_child_env, ChildProcessGroup, ChildStdio, CommandRunOutcome,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

pub const GIT_EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
pub const GIT_EMPTY_TREE_SHA256: &str =
    "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";
const MAX_STDERR_BYTES: usize = 64 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

/// Inherited Git environment variables cleared on every invocation so caller
/// state cannot redirect repositories, indexes, diff drivers, or prompts.
const SCRUBBED_GIT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_OPTS",
    "GIT_PAGER",
    "PAGER",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    "GIT_ATTR_SOURCE",
];

/// Hardening `-c` flags injected before every Git subcommand.
const SAFE_GIT_CONFIG_ARGS: &[&str] = &[
    "-c",
    "core.quotepath=false",
    "-c",
    "protocol.file.allow=never",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "diff.external=",
    "-c",
    "diff.mnemonicPrefix=false",
    "-c",
    "diff.noprefix=false",
    "-c",
    "color.ui=never",
    "-c",
    "gc.auto=0",
    "-c",
    "maintenance.auto=false",
    "-c",
    "commit.gpgsign=false",
    "-c",
    "blame.ignoreRevsFile=",
];

/// Standard diff flags disabling external diff drivers, textconv, and color.
pub const SAFE_DIFF_FLAGS: &[&str] = &[
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--full-index",
    "--find-renames",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

#[derive(Debug, Clone)]
pub struct GitOutput {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub truncated: bool,
}

impl GitOutput {
    pub fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn detail(&self) -> String {
        let err = String::from_utf8_lossy(&self.stderr).trim().to_string();
        if !err.is_empty() {
            err
        } else {
            String::from_utf8_lossy(&self.stdout).trim().to_string()
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GitRunOpts<'a> {
    pub read_only: bool,
    pub stdin: Option<&'a [u8]>,
    pub extra_env: Vec<(&'a str, String)>,
    pub cancel: Option<&'a CancellationToken>,
}

impl<'a> GitRunOpts<'a> {
    pub fn read() -> Self {
        Self {
            read_only: true,
            ..Self::default()
        }
    }

    pub fn write() -> Self {
        Self {
            read_only: false,
            ..Self::default()
        }
    }
}

/// Hardened Git subprocess runner (never mutates process-global `cwd`).
#[derive(Debug, Clone)]
pub struct GitRunner {
    git_bin: String,
    timeout: Duration,
    base_env: BTreeMap<String, String>,
}

impl GitRunner {
    pub fn new(git_bin: impl Into<String>, timeout: Duration) -> Self {
        Self {
            git_bin: git_bin.into(),
            timeout: timeout.max(Duration::from_millis(100)),
            base_env: BTreeMap::new(),
        }
    }

    /// Propagates only safe runtime locator env vars (`GIT_EXEC_PATH`,
    /// `GIT_TEMPLATE_DIR`) from an explicit per-plugin environment map.
    pub fn with_runtime_env(mut self, env: &BTreeMap<String, String>) -> Self {
        for key in ["GIT_EXEC_PATH", "GIT_TEMPLATE_DIR"] {
            if let Some(val) = env.get(key).filter(|v| !v.trim().is_empty()) {
                self.base_env.insert(key.to_string(), val.clone());
            }
        }
        self
    }

    fn build_command(&self, repo: &Path, args: &[&str], opts: &GitRunOpts<'_>) -> Command {
        let mut cmd = Command::new(&self.git_bin);
        scrub_std_child_env(&mut cmd, &[]);
        for key in SCRUBBED_GIT_ENV {
            cmd.env_remove(key);
        }
        for (k, v) in &self.base_env {
            cmd.env(k, v);
        }
        cmd.current_dir(repo)
            .arg("-C")
            .arg(repo)
            .args(SAFE_GIT_CONFIG_ARGS)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .env("GIT_LITERAL_PATHSPECS", "1");
        if opts.read_only {
            cmd.env("GIT_OPTIONAL_LOCKS", "0");
        }
        for (k, v) in &opts.extra_env {
            cmd.env(k, v);
        }
        cmd
    }

    /// Executes a Git command via `impromptu_core::child::run_command_pgid`.
    pub async fn run(
        &self,
        repo: &Path,
        args: &[&str],
        opts: GitRunOpts<'_>,
    ) -> Result<GitOutput, GitError> {
        let cmd = self.build_command(repo, args, &opts);
        match run_command_pgid(cmd, opts.stdin, self.timeout, opts.cancel).await {
            Ok(CommandRunOutcome::Exited {
                code,
                stdout,
                stderr,
            }) => Ok(GitOutput {
                code,
                stdout,
                stderr,
                truncated: false,
            }),
            Ok(CommandRunOutcome::TimedOut) => Err(GitError::Timeout(format!(
                "git {} timed out after {}ms",
                args.first().copied().unwrap_or(""),
                self.timeout.as_millis()
            ))),
            Ok(CommandRunOutcome::Cancelled) => Err(GitError::Cancelled(format!(
                "git {} cancelled",
                args.first().copied().unwrap_or("")
            ))),
            Err(e) => Err(GitError::Exec(format!(
                "failed to spawn '{}': {e}",
                self.git_bin
            ))),
        }
    }

    pub async fn run_ok(
        &self,
        repo: &Path,
        args: &[&str],
        opts: GitRunOpts<'_>,
    ) -> Result<GitOutput, GitError> {
        let out = self.run(repo, args, opts).await?;
        if out.code != 0 {
            return Err(GitError::Exec(format!(
                "git {} exited {}: {}",
                args.first().copied().unwrap_or(""),
                out.code,
                out.detail()
            )));
        }
        Ok(out)
    }

    /// Executes a Git command inside its own `ChildProcessGroup`, capping
    /// captured stdout at `max_stdout_bytes` and killing the full PGID as soon
    /// as the cap, timeout, or cancellation triggers.
    pub async fn run_bounded(
        &self,
        repo: &Path,
        args: &[&str],
        opts: GitRunOpts<'_>,
        max_stdout_bytes: usize,
    ) -> Result<GitOutput, GitError> {
        let cmd = self.build_command(repo, args, &opts);
        let subcmd = args.first().copied().unwrap_or("");
        let mut group = ChildProcessGroup::spawn_with_stdio(
            cmd,
            true,
            Some(ChildStdio::Null),
            Some(ChildStdio::Piped),
            Some(ChildStdio::Piped),
        )
        .map_err(|e| GitError::Exec(format!("failed to spawn '{}': {e}", self.git_bin)))?;

        let (_stdin, stdout, stderr) = group
            .take_tokio_pipes()
            .map_err(|e| GitError::Exec(format!("failed to take git pipes: {e}")))?;

        let mut out_task = tokio::spawn(read_capped(stdout, max_stdout_bytes));
        let err_task = tokio::spawn(read_capped(stderr, MAX_STDERR_BYTES));
        let deadline = tokio::time::Instant::now() + self.timeout;
        let mut out_done: Option<(Vec<u8>, bool)> = None;

        let exit_code = loop {
            if out_done.is_none() && out_task.is_finished() {
                let res = (&mut out_task)
                    .await
                    .unwrap_or_else(|_| (Vec::new(), false));
                if res.1 {
                    // Stdout crossed cap: terminate the entire PGID promptly.
                    group.kill_group();
                    let _ = group.wait();
                    group.disarm();
                    let err_bytes = tokio::time::timeout(DRAIN_TIMEOUT, err_task)
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .map(|(b, _)| b)
                        .unwrap_or_default();
                    return Ok(GitOutput {
                        code: 0,
                        stdout: res.0,
                        stderr: err_bytes,
                        truncated: true,
                    });
                }
                out_done = Some(res);
            }

            match group.try_wait() {
                Ok(Some(st)) => break st.code().unwrap_or(1),
                Ok(None) => {}
                Err(e) => {
                    group.kill_group();
                    let _ = group.wait();
                    group.disarm();
                    out_task.abort();
                    err_task.abort();
                    return Err(GitError::Exec(format!("failed polling git {subcmd}: {e}")));
                }
            }

            let cancelled = async {
                match opts.cancel {
                    Some(tok) => tok.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                biased;
                _ = cancelled => {
                    group.kill_group();
                    let _ = group.wait();
                    group.disarm();
                    out_task.abort();
                    err_task.abort();
                    return Err(GitError::Cancelled(format!("git {subcmd} cancelled")));
                }
                _ = tokio::time::sleep_until(deadline) => {
                    group.kill_group();
                    let _ = group.wait();
                    group.disarm();
                    out_task.abort();
                    err_task.abort();
                    return Err(GitError::Timeout(format!(
                        "git {subcmd} timed out after {}ms",
                        self.timeout.as_millis()
                    )));
                }
                _ = tokio::time::sleep(POLL_INTERVAL) => {}
            }
        };

        group.kill_group();
        group.disarm();
        let (stdout_bytes, truncated) = match out_done {
            Some(pair) => pair,
            None => tokio::time::timeout(DRAIN_TIMEOUT, out_task)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_else(|| (Vec::new(), false)),
        };
        let stderr_bytes = tokio::time::timeout(DRAIN_TIMEOUT, err_task)
            .await
            .ok()
            .and_then(Result::ok)
            .map(|(b, _)| b)
            .unwrap_or_default();

        Ok(GitOutput {
            code: if truncated { 0 } else { exit_code },
            stdout: stdout_bytes,
            stderr: stderr_bytes,
            truncated,
        })
    }

    pub async fn repo_toplevel(&self, dir: &Path) -> Result<PathBuf, GitError> {
        let out = self
            .run(dir, &["rev-parse", "--show-toplevel"], GitRunOpts::read())
            .await?;
        if out.code != 0 {
            return Err(GitError::NotFound(format!(
                "'{}' is not inside a git repository: {}",
                dir.display(),
                out.detail()
            )));
        }
        let raw = out.stdout_str();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(GitError::NotFound(format!(
                "'{}' has no git working tree",
                dir.display()
            )));
        }
        std::fs::canonicalize(trimmed)
            .map_err(|e| GitError::Io(format!("cannot canonicalize git toplevel '{trimmed}': {e}")))
    }

    pub async fn git_path(&self, repo: &Path, flag_or_sub: &[&str]) -> Result<PathBuf, GitError> {
        let mut args = vec!["rev-parse"];
        args.extend_from_slice(flag_or_sub);
        let out = self.run_ok(repo, &args, GitRunOpts::read()).await?;
        let trimmed = out.stdout_str().trim().to_string();
        let p = PathBuf::from(&trimmed);
        let joined = if p.is_absolute() { p } else { repo.join(p) };
        Ok(std::fs::canonicalize(&joined).unwrap_or(joined))
    }

    pub async fn empty_tree_oid(&self, repo: &Path) -> Result<&'static str, GitError> {
        let out = self
            .run(
                repo,
                &["rev-parse", "--show-object-format"],
                GitRunOpts::read(),
            )
            .await?;
        if out.code == 0 && out.stdout_str().trim() == "sha256" {
            Ok(GIT_EMPTY_TREE_SHA256)
        } else {
            Ok(GIT_EMPTY_TREE_SHA1)
        }
    }

    pub async fn zero_oid(&self, repo: &Path) -> Result<&'static str, GitError> {
        let empty = self.empty_tree_oid(repo).await?;
        if empty.len() == 64 {
            Ok("0000000000000000000000000000000000000000000000000000000000000000")
        } else {
            Ok("0000000000000000000000000000000000000000")
        }
    }

    pub async fn try_resolve_commit(
        &self,
        repo: &Path,
        rev: &str,
    ) -> Result<Option<String>, GitError> {
        let spec = format!("{rev}^{{commit}}");
        let out = self
            .run(
                repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    &spec,
                ],
                GitRunOpts::read(),
            )
            .await?;
        if out.code != 0 {
            return Ok(None);
        }
        let oid = out.stdout_str().trim().to_string();
        Ok((!oid.is_empty()).then_some(oid))
    }

    pub async fn resolve_commit(&self, repo: &Path, rev: &str) -> Result<String, GitError> {
        self.try_resolve_commit(repo, rev)
            .await?
            .ok_or_else(|| GitError::NotFound(format!("unknown git revision '{rev}'")))
    }

    pub async fn has_treeish(&self, repo: &Path, rev: &str) -> Result<bool, GitError> {
        let spec = format!("{rev}^{{tree}}");
        let out = self
            .run(
                repo,
                &["cat-file", "-e", "--end-of-options", &spec],
                GitRunOpts::read(),
            )
            .await?;
        Ok(out.code == 0)
    }
}

async fn read_capped<R>(reader: Option<R>, max_bytes: usize) -> (Vec<u8>, bool)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(mut r) = reader else {
        return (Vec::new(), false);
    };
    let mut out = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match r.read(&mut chunk).await {
            Ok(0) | Err(_) => return (out, false),
            Ok(n) => {
                let remaining = max_bytes.saturating_sub(out.len());
                if n > remaining {
                    out.extend_from_slice(&chunk[..remaining]);
                    return (out, true);
                }
                out.extend_from_slice(&chunk[..n]);
            }
        }
    }
}
