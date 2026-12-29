//! Crate-local, zero-`unsafe` process-group child supervision and sensitive-env scrubbing
//! backed by `process_wrap` and `nix` (pending host `ChildSpawner` injection).

use impromptu_core::redact::{should_scrub_env_var, ScopedSecretEnv};
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use std::io;
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin, ChildStdout as TokioChildStdout,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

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

/// Delegates Linux forks to a process-lifetime OS thread so children that arm `PR_SET_PDEATHSIG`
/// (e.g. via inherited `IMP_DIE_WITH_PARENT=1`) are not spuriously killed when a short-lived
/// `spawn_blocking` or `block_in_place`-retired Tokio worker thread exits.
#[cfg(target_os = "linux")]
fn spawn_on_lifetime_thread(cmd: Command) -> io::Result<Box<dyn ChildWrapper>> {
    use std::sync::mpsc::{self, Sender, SyncSender};
    use std::sync::Mutex;

    type SpawnReq = (Command, SyncSender<io::Result<Box<dyn ChildWrapper>>>);
    static SPAWNER: Mutex<Option<Sender<SpawnReq>>> = Mutex::new(None);

    let tx = {
        let mut guard = impromptu_core::lock_or_recover(&SPAWNER);
        if let Some(ref existing) = *guard {
            existing.clone()
        } else {
            let (tx, rx) = mpsc::channel::<SpawnReq>();
            std::thread::Builder::new()
                .name("imp-claude-spawner".into())
                .spawn(move || {
                    while let Ok((req_cmd, reply)) = rx.recv() {
                        let _ = reply.send(spawn_command_wrap(req_cmd));
                    }
                })?;
            *guard = Some(tx.clone());
            tx
        }
    };

    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    tx.send((cmd, reply_tx))
        .map_err(|_| io::Error::other("imp-claude-spawner thread is unavailable"))?;
    reply_rx
        .recv()
        .map_err(|_| io::Error::other("imp-claude-spawner thread exited before replying"))?
}

fn spawn_in_group(cmd: Command, kill_on_drop: bool) -> io::Result<Box<dyn ChildWrapper>> {
    #[cfg(target_os = "linux")]
    if kill_on_drop {
        return spawn_on_lifetime_thread(cmd);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = kill_on_drop;
    spawn_command_wrap(cmd)
}

#[cfg(unix)]
fn valid_pgid(pgid: u32) -> Option<nix::unistd::Pid> {
    if pgid <= 1 {
        return None;
    }
    i32::try_from(pgid).ok().map(nix::unistd::Pid::from_raw)
}

pub(crate) struct ChildProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    pub(crate) fn spawn(cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
        let child = spawn_in_group(cmd, kill_on_drop)?;
        let pid = child.id();
        Ok(Self {
            child: Some(child),
            pid,
            kill_on_drop,
        })
    }

    pub(crate) fn id(&self) -> u32 {
        self.pid
    }

    pub(crate) fn take_tokio_pipes(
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

    pub(crate) fn signal_term(&self) {
        let Some(child) = self.child.as_ref() else {
            return;
        };
        #[cfg(unix)]
        let _ = child.signal(nix::sys::signal::Signal::SIGTERM as i32);
        #[cfg(not(unix))]
        let _ = child;
    }

    pub(crate) fn kill_group(&mut self) {
        if let Some(child) = self.child.as_mut() {
            if child.kill().is_err() {
                let _ = child.try_wait();
            }
        }
        #[cfg(unix)]
        if let Some(pgid) = valid_pgid(self.pid) {
            let _ = nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGKILL);
        }
        self.kill_on_drop = false;
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }

    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        match self.child.as_mut() {
            Some(child) => child.wait(),
            None => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "child already reaped",
            )),
        }
    }

    pub(crate) fn disarm(&mut self) {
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

pub(crate) async fn run_command_pgid(
    mut cmd: Command,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> io::Result<CommandRunOutcome> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut group = ChildProcessGroup::spawn(cmd, true)?;
    let (_, stdout, stderr) = group.take_tokio_pipes()?;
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

    if let Some(kind) = outcome_kind {
        out_task.abort();
        err_task.abort();
        return Ok(kind);
    }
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

pub(crate) fn scrub_std_child_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        if let Some(name) = k.to_str() {
            if should_scrub_env_var(name, &[]) {
                cmd.env_remove(&k);
            }
        }
    }
}

/// Injects scoped `secrets` into a post-scrub `Command`, validating every entry against
/// `declared_env_vars` before exposing any secret (`ScopedSecretEnv::new` already enforces
/// canonical syntax and the forbidden env-name denylist).
pub(crate) fn inject_scoped_std_child_env(
    cmd: &mut Command,
    declared_env_vars: &[&str],
    secrets: &[ScopedSecretEnv],
) -> Result<usize, String> {
    for e in secrets {
        if !declared_env_vars.contains(&e.env_var()) {
            return Err(format!(
                "refusing to inject undeclared secret env var '{}'",
                e.env_var()
            ));
        }
    }
    for e in secrets {
        cmd.env(e.env_var(), e.expose_secret());
    }
    Ok(secrets.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test] // allow_core_test
    fn claude_valid_pgid_rejects_reserved_and_overflowing_values() {
        assert_eq!(valid_pgid(0), None);
        assert_eq!(valid_pgid(1), None);
        assert_eq!(valid_pgid(2), Some(nix::unistd::Pid::from_raw(2)));
        assert_eq!(
            valid_pgid(i32::MAX as u32),
            Some(nix::unistd::Pid::from_raw(i32::MAX))
        );
        assert_eq!(valid_pgid((i32::MAX as u32) + 1), None);
        assert_eq!(valid_pgid(u32::MAX), None);

        for pid in [0, 1, (i32::MAX as u32) + 1, u32::MAX] {
            let mut group = ChildProcessGroup {
                child: None,
                pid,
                kill_on_drop: true,
            };
            group.kill_group();
            assert!(!group.kill_on_drop);
        }
    }

    #[cfg(target_os = "linux")]
    const PDEATHSIG_READY_ENV: &str = "CLAUDE_TEST_PDEATHSIG_READY";

    #[cfg(target_os = "linux")]
    #[test] // allow_core_test
    fn claude_pdeathsig_child_helper() {
        let Ok(ready_path) = std::env::var(PDEATHSIG_READY_ENV) else {
            return;
        };
        nix::sys::prctl::set_pdeathsig(Some(nix::sys::signal::Signal::SIGTERM))
            .expect("arm PR_SET_PDEATHSIG(SIGTERM)");
        assert!(nix::unistd::getppid().as_raw() > 1, "parent exited before pdeathsig");
        std::fs::write(&ready_path, b"ready").expect("write ready marker");
        std::thread::sleep(Duration::from_secs(30));
    }

    #[cfg(target_os = "linux")]
    #[test] // allow_core_test
    fn claude_kill_on_drop_group_survives_spawning_thread_exit_with_pdeathsig() {
        use std::os::unix::process::ExitStatusExt;
        use std::time::Instant;

        let dir = tempfile::tempdir().expect("tempdir");
        let spawn_from_short_lived_thread = |label: &str, kill_on_drop: bool| {
            let ready = dir.path().join(format!("{label}.ready"));
            let log = dir.path().join(format!("{label}.log"));
            std::thread::spawn(move || {
                let out = std::fs::File::create(&log).expect("create child log");
                let err = out.try_clone().expect("clone child log");
                let mut cmd = Command::new(std::env::current_exe().expect("current_exe"));
                cmd.args([
                    "--exact",
                    "child::tests::claude_pdeathsig_child_helper",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env(PDEATHSIG_READY_ENV, &ready)
                .env_remove("RUST_TEST_THREADS")
                .env_remove("XML_OUTPUT_FILE")
                .env_remove("TESTBRIDGE_TEST_ONLY")
                .env_remove("TEST_SHARD_INDEX")
                .env_remove("TEST_TOTAL_SHARDS")
                .env_remove("TEST_SHARD_STATUS_FILE")
                .stdin(Stdio::null())
                .stdout(Stdio::from(out))
                .stderr(Stdio::from(err));

                let mut group =
                    ChildProcessGroup::spawn(cmd, kill_on_drop).expect("spawn child group");
                let deadline = Instant::now() + Duration::from_secs(10);
                while !ready.exists() {
                    if let Some(status) = group.try_wait().expect("try_wait") {
                        let output = std::fs::read_to_string(&log).unwrap_or_default();
                        panic!("pdeathsig helper exited early ({status}): {output}");
                    }
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for pdeathsig helper ready marker: {}",
                        std::fs::read_to_string(&log).unwrap_or_default()
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                group
            })
            .join()
            .expect("spawning thread joined")
        };

        let mut group = spawn_from_short_lived_thread("lifetime", true);
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(
            group.try_wait().expect("try_wait after thread exit"),
            None,
            "child should survive spawning thread exit"
        );
        group.kill_group();
        let status = group.wait().expect("wait after kill_group");
        assert_eq!(status.signal(), Some(nix::sys::signal::Signal::SIGKILL as i32));

        // Negative control: `kill_on_drop = false` forks directly on the caller thread, proving the
        // helper genuinely receives `SIGTERM` when its spawning thread exits.
        let mut direct = spawn_from_short_lived_thread("direct", false);
        let exit_deadline = Instant::now() + Duration::from_secs(5);
        let direct_status = loop {
            if let Some(st) = direct.try_wait().expect("try_wait direct control") {
                break st;
            }
            if Instant::now() >= exit_deadline {
                direct.kill_group();
                let _ = direct.wait();
                panic!("direct caller-thread control child did not exit on thread termination");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(direct_status.signal(), Some(nix::sys::signal::Signal::SIGTERM as i32));
    }
}
