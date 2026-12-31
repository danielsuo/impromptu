//! Crate-local plugin-binary lookup, env-scrubbing, and PGID subprocess I/O
//! helpers for `impromptu_diff` (keeping `impromptu_core` usage strictly pure).

use impromptu_core::plugin::PLUGIN_BIN_DIR_ENV;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;
use tokio::process::{ChildStderr as TokioChildStderr, ChildStdout as TokioChildStdout};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const SENSITIVE_ENV_EXACT: &[&str] = &["API_KEY", "TOKEN", "SECRET", "PASSWORD", "AUTHORIZATION"];
const SENSITIVE_ENV_SUFFIXES: &[&str] = &[
    "_KEY",
    "_APIKEY",
    "_TOKEN",
    "_TOKENS",
    "_SECRET",
    "_SECRETS",
    "_PASSWORD",
    "_PASS",
    "_PASSWD",
    "_AUTH",
    "_BEARER",
];
const SENSITIVE_ENV_PREFIXES: &[&str] = &["OPENAI_", "ANTHROPIC_", "GEMINI_", "AWS_", "CREDENTIAL"];
const NON_PASSTHROUGH_ENV_EXACT: &[&str] = &["IMP_STORE_ADMIN_TOKEN", "IMP_STORE_AUTH_TOKEN"];

fn absolutize_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().map(|c| c.join(&p)).unwrap_or(p)
    }
}

fn resolve_bare_plugin_exe(prog: &str) -> Option<PathBuf> {
    if prog.contains('/') || prog.contains('\\') {
        return None;
    }
    let has_ext = Path::new(prog).extension().is_some();
    let check_dir = |dir: &Path| -> Option<PathBuf> {
        #[cfg(windows)]
        if !has_ext {
            let exe = dir.join(format!("{prog}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
        let _ = has_ext;
        let p = dir.join(prog);
        p.is_file().then_some(p)
    };
    if let Some(dir) = std::env::var_os(PLUGIN_BIN_DIR_ENV).filter(|v| !v.is_empty()) {
        if let Some(p) = check_dir(Path::new(&dir)) {
            return Some(p);
        }
    }
    let cur = std::env::current_exe().ok();
    let exe_dir = cur.as_deref().and_then(Path::parent);
    let deps_parent = exe_dir
        .filter(|d| d.file_name().is_some_and(|n| n == "deps"))
        .and_then(Path::parent);
    for dir in [exe_dir, deps_parent].into_iter().flatten() {
        if let Some(p) = check_dir(dir) {
            return Some(p);
        }
    }
    if let Some(tdir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        for profile in ["debug", "release"] {
            if let Some(p) = check_dir(&Path::new(&tdir).join(profile)) {
                return Some(p);
            }
        }
    }
    for key in ["TEST_BINARY", "CARGO_MANIFEST_DIR"] {
        if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let mut cur = Path::new(&val);
            for _ in 0..5 {
                let Some(dir) = cur.parent() else { break };
                for profile in ["target/debug", "target/release"] {
                    if let Some(p) = check_dir(&dir.join(profile)) {
                        return Some(p);
                    }
                }
                cur = dir;
            }
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR").filter(|v| !v.is_empty()) {
        let base = match std::env::var_os("TEST_WORKSPACE").filter(|v| !v.is_empty()) {
            Some(w) => Path::new(&srcdir).join(w),
            None => PathBuf::from(&srcdir),
        };
        let mut seeds = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            seeds.push(exe);
        }
        if let Some(tb) = std::env::var_os("TEST_BINARY").filter(|v| !v.is_empty()) {
            let p = Path::new(&tb);
            seeds.push(if p.is_absolute() { p.to_path_buf() } else { base.join(p) });
        }
        let mut roots = Vec::new();
        for seed in seeds {
            for anc in seed.ancestors() {
                if !anc.starts_with(&base) || anc == base {
                    continue;
                }
                for rel in ["state", "agent", "packages", "plugins", "ui"] {
                    let direct = anc.join(rel);
                    if direct.is_dir() && !roots.contains(&direct) {
                        roots.push(direct);
                    }
                    if let Ok(subs) = std::fs::read_dir(anc) {
                        for sub in subs.flatten() {
                            let nested = sub.path().join(rel);
                            if nested.is_dir() && !roots.contains(&nested) {
                                roots.push(nested);
                            }
                        }
                    }
                }
            }
        }
        for root in roots {
            if let Some(p) = check_dir(&root) {
                return Some(p);
            }
            if let Ok(rd) = std::fs::read_dir(root) {
                for ent in rd.flatten() {
                    if ent.path().is_dir() {
                        if let Some(p) = check_dir(&ent.path()) {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }
    None
}

pub(crate) fn find_builtin_plugin_bin(
    env_var: &str,
    cargo_bin_env: Option<&str>,
    bin_name: &str,
) -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(env_var) {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(absolutize_path(p));
        }
    }
    if let Some(k) = cargo_bin_env {
        if let Some(p) = std::env::var_os(k) {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(absolutize_path(pb));
            }
        }
    }
    resolve_bare_plugin_exe(bin_name)
}

fn is_sensitive_env_var(name: &str) -> bool {
    let u = name.trim().to_ascii_uppercase();
    !u.is_empty()
        && (NON_PASSTHROUGH_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_SUFFIXES.iter().any(|s| u.ends_with(s))
            || SENSITIVE_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
            || u.contains("_CREDENTIAL"))
}

/// Removes all sensitive and non-passthrough inherited environment variables from `cmd`.
pub(crate) fn scrub_std_child_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(is_sensitive_env_var) {
            cmd.env_remove(&k);
        }
    }
}

struct ChildProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    fn spawn(cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
        let mut wrap = CommandWrap::from(cmd);
        #[cfg(unix)]
        wrap.wrap(ProcessGroup::leader());
        #[cfg(windows)]
        {
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            wrap.wrap(CreationFlags(CREATE_NEW_PROCESS_GROUP));
            wrap.wrap(JobObject);
        }
        let child = wrap.spawn()?;
        let pid = child.id();
        Ok(Self { child: Some(child), pid, kill_on_drop })
    }

    fn take_output_pipes(
        &mut self,
    ) -> io::Result<(Option<TokioChildStdout>, Option<TokioChildStderr>)> {
        let Some(child) = self.child.as_mut() else {
            return Ok((None, None));
        };
        let stdout =
            child.inner_mut().stdout().take().map(TokioChildStdout::from_std).transpose()?;
        let stderr =
            child.inner_mut().stderr().take().map(TokioChildStderr::from_std).transpose()?;
        Ok((stdout, stderr))
    }

    fn kill_group(&mut self) {
        if let Some(child) = self.child.as_mut() {
            if child.kill().is_err() {
                let _ = child.try_wait();
            }
        }
        #[cfg(unix)]
        if let Ok(raw) = i32::try_from(self.pid) {
            if raw > 1 {
                let pgid = nix::unistd::Pid::from_raw(raw);
                let _ = nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGKILL);
            }
        }
        #[cfg(not(unix))]
        let _ = self.pid;
        self.kill_on_drop = false;
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        match self.child.as_mut() {
            Some(child) => child.wait(),
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "child already reaped")),
        }
    }

    fn disarm(&mut self) {
        self.kill_on_drop = false;
    }
}

impl Drop for ChildProcessGroup {
    fn drop(&mut self) {
        if self.kill_on_drop {
            self.kill_group();
        }
    }
}

pub(crate) enum CommandRunOutcome {
    Exited { code: i32, stdout: Vec<u8>, stderr: Vec<u8> },
    TimedOut,
    Cancelled,
}

fn read_pipe_to_end<R>(pipe: Option<R>) -> JoinHandle<Vec<u8>>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let Some(mut r) = pipe else {
            return Vec::new();
        };
        let mut buf = Vec::new();
        let _ = tokio::io::AsyncReadExt::read_to_end(&mut r, &mut buf).await;
        buf
    })
}

pub(crate) async fn run_command_pgid(
    mut cmd: Command,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> io::Result<CommandRunOutcome> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut group = ChildProcessGroup::spawn(cmd, true)?;
    let (stdout, stderr) = group.take_output_pipes()?;
    let mut out_task = read_pipe_to_end(stdout);
    let mut err_task = read_pipe_to_end(stderr);

    let deadline = tokio::time::Instant::now() + timeout;
    let mut exit_code: Option<i32> = None;
    let mut outcome_kind: Option<CommandRunOutcome> = None;

    loop {
        if let Some(st) = group.try_wait()? {
            exit_code = Some(st.code().unwrap_or(1));
            break;
        }
        let cancelled = async {
            match cancel {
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
                outcome_kind = Some(CommandRunOutcome::Cancelled);
                break;
            }
            _ = tokio::time::sleep_until(deadline) => {
                group.kill_group();
                let _ = group.wait();
                group.disarm();
                outcome_kind = Some(CommandRunOutcome::TimedOut);
                break;
            }
            _ = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    }

    if let Some(kind) = outcome_kind {
        out_task.abort();
        err_task.abort();
        return Ok(kind);
    }
    // Reap any detached grandchildren remaining in this PGID after the leader exits.
    group.kill_group();
    group.disarm();
    let (stdout, stderr) = match tokio::time::timeout(Duration::from_millis(500), async {
        tokio::join!(&mut out_task, &mut err_task)
    })
    .await
    {
        Ok((o, e)) => (o.unwrap_or_default(), e.unwrap_or_default()),
        Err(_) => {
            out_task.abort();
            err_task.abort();
            (Vec::new(), Vec::new())
        }
    };
    Ok(CommandRunOutcome::Exited { code: exit_code.unwrap_or(1), stdout, stderr })
}
