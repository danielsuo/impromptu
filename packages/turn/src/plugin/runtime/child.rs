//! Crate-local, zero-`unsafe` process-group oneshot runner and sensitive-env scrubbing
//! backed by `process_wrap` and `nix` (pending host `ChildSpawner` injection).

#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin, ChildStdout as TokioChildStdout,
};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const ONESHOT_OBS_SEMAPHORE: usize = 8;

fn spawn_command_wrap(cmd: Command) -> io::Result<Box<dyn ChildWrapper>> {
    let mut wrap = CommandWrap::from(cmd);
    #[cfg(unix)]
    wrap.wrap(ProcessGroup::leader());
    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        wrap.wrap(CreationFlags(CREATE_NEW_PROCESS_GROUP));
        wrap.wrap(JobObject);
    }
    wrap.spawn()
}

struct ChildProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    fn spawn(cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
        let child = spawn_command_wrap(cmd)?;
        let pid = child.id();
        Ok(Self {
            child: Some(child),
            pid,
            kill_on_drop,
        })
    }

    fn take_tokio_pipes(
        &mut self,
    ) -> io::Result<(
        Option<TokioChildStdin>,
        Option<TokioChildStdout>,
        Option<TokioChildStderr>,
    )> {
        let Some(child) = self.child.as_mut() else {
            return Ok((None, None, None));
        };
        let stdin = child
            .inner_mut()
            .stdin()
            .take()
            .map(TokioChildStdin::from_std)
            .transpose()?;
        let stdout = child
            .inner_mut()
            .stdout()
            .take()
            .map(TokioChildStdout::from_std)
            .transpose()?;
        let stderr = child
            .inner_mut()
            .stderr()
            .take()
            .map(TokioChildStderr::from_std)
            .transpose()?;
        Ok((stdin, stdout, stderr))
    }

    fn kill_group(&mut self) {
        if let Some(child) = self.child.as_mut() {
            if child.kill().is_err() {
                let _ = child.try_wait();
            }
        }
        #[cfg(unix)]
        if self.pid > 1 {
            if let Ok(raw) = i32::try_from(self.pid) {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(raw),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
        }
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
            None => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "child already reaped",
            )),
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

enum CommandRunOutcome {
    Exited {
        code: i32,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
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

async fn run_command_pgid(
    mut cmd: Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> io::Result<CommandRunOutcome> {
    cmd.stdin(if stdin_bytes.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut group = ChildProcessGroup::spawn(cmd, true)?;
    let (stdin, stdout, stderr) = group.take_tokio_pipes()?;
    let in_task = match (stdin_bytes, stdin) {
        (Some(bytes), Some(mut w)) => {
            let owned = bytes.to_vec();
            Some(tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let _ = w.write_all(&owned).await;
                let _ = w.shutdown().await;
            }))
        }
        _ => None,
    };
    let out_task = read_pipe_to_end(stdout);
    let err_task = read_pipe_to_end(stderr);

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

    if let Some(t) = in_task {
        t.abort();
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
        tokio::join!(out_task, err_task)
    })
    .await
    {
        Ok((o, e)) => (o.unwrap_or_default(), e.unwrap_or_default()),
        Err(_) => (Vec::new(), Vec::new()),
    };
    Ok(CommandRunOutcome::Exited {
        code: exit_code.unwrap_or(1),
        stdout,
        stderr,
    })
}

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
const SENSITIVE_ENV_PREFIXES: &[&str] =
    &["OPENAI_", "ANTHROPIC_", "GEMINI_", "AWS_", "CREDENTIAL"];
const NON_PASSTHROUGH_ENV_EXACT: &[&str] = &["IMP_STORE_ADMIN_TOKEN", "IMP_STORE_AUTH_TOKEN"];

pub(crate) fn is_sensitive_env_var(name: &str) -> bool {
    let u = name.trim().to_ascii_uppercase();
    !u.is_empty()
        && (SENSITIVE_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_SUFFIXES.iter().any(|s| u.ends_with(s))
            || SENSITIVE_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
            || u.contains("_CREDENTIAL"))
}

fn scrub_std_child_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        if let Some(name) = k.to_str() {
            let upper = name.trim().to_ascii_uppercase();
            if NON_PASSTHROUGH_ENV_EXACT.contains(&upper.as_str()) || is_sensitive_env_var(name) {
                cmd.env_remove(&k);
            }
        }
    }
}

pub(crate) fn oneshot_sem() -> Arc<Semaphore> {
    static ONESHOT_SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    ONESHOT_SEM
        .get_or_init(|| Arc::new(Semaphore::new(ONESHOT_OBS_SEMAPHORE)))
        .clone()
}

pub(crate) async fn run_oneshot_command(
    cmd_parts: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
    stdin_bytes: &[u8],
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<Result<(i32, String, String), &'static str>, String> {
    let Some((prog, args)) = cmd_parts.split_first() else {
        return Err("oneshot plugin callback command is empty".into());
    };
    let mut c = Command::new(prog);
    c.args(args);
    if !cwd.as_os_str().is_empty() {
        c.current_dir(cwd);
    }
    scrub_std_child_env(&mut c);
    c.envs(env);
    c.env("IMP_DIE_WITH_PARENT", "1");
    match run_command_pgid(c, Some(stdin_bytes), timeout, cancel).await {
        Ok(CommandRunOutcome::Exited {
            code,
            stdout,
            stderr,
        }) => Ok(Ok((
            code,
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        ))),
        Ok(CommandRunOutcome::TimedOut) => Ok(Err("timed out")),
        Ok(CommandRunOutcome::Cancelled) => Err("cancelled".into()),
        Err(e) => Err(format!("spawn oneshot '{prog}': {e}")),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;

    #[tokio::test]
    async fn process_wrap_pgid_lifecycle_cancellation_and_grandchild_reap() {
        let mut c1 = Command::new("sleep");
        c1.arg("30");
        let mut group = ChildProcessGroup::spawn(c1, true).unwrap();
        assert!(group.pid > 0);
        assert!(group.try_wait().unwrap().is_none());
        group.kill_group();
        let st = group.wait().unwrap();
        group.disarm();
        assert!(!st.success());

        // Grandchild spawned inside the PGID is also killed when kill_group() fires.
        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("gc.pid");
        let mut c_gc = Command::new("sh");
        c_gc.args([
            "-c",
            &format!("sleep 30 & echo $! > '{}'; wait", pid_file.display()),
        ]);
        let mut gc_group = ChildProcessGroup::spawn(c_gc, true).unwrap();
        for _ in 0..40 {
            if pid_file.exists()
                && !fs::read_to_string(&pid_file)
                    .unwrap_or_default()
                    .trim()
                    .is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let gc_pid: i32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        gc_group.kill_group();
        let _ = gc_group.wait();
        gc_group.disarm();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            nix::sys::signal::killpg(nix::unistd::Pid::from_raw(gc_group.pid as i32), None)
                .is_err()
        );
        assert!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(gc_pid), None).is_err(),
            "detached grandchild {gc_pid} should be reaped by kill_group()"
        );

        let c2 = Command::new("true");
        let out = run_command_pgid(c2, None, Duration::from_secs(5), None)
            .await
            .unwrap();
        assert!(matches!(out, CommandRunOutcome::Exited { code: 0, .. }));

        let tok = CancellationToken::new();
        let tok2 = tok.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            tok2.cancel();
        });
        let mut c3 = Command::new("sleep");
        c3.arg("30");
        let out3 = run_command_pgid(c3, None, Duration::from_secs(5), Some(&tok))
            .await
            .unwrap();
        assert!(matches!(out3, CommandRunOutcome::Cancelled));
    }
}
