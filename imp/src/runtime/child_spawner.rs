//! Concrete host process-group child spawner implementing [`impromptu_core::tool::ChildSpawner`],
//! sensitive environment scrubbing, and shutdown-signal helpers (`specs/packages.md` §§2.1, 2.8,
//! 7.3 `W4.1a`).
//!
//! Built strictly on `process_wrap::std` (`ProcessGroup::leader()` on Unix, `JobObject` on
//! Windows) with zero `unsafe` code and zero direct `nix` imports (preserving the `imp/src`
//! boundary gate until `W4.1b`). Consequently:
//! - Kernel-level Linux `PR_SET_PDEATHSIG` for [`ChildSpec::die_with_parent`] (which requires
//!   `CommandExt::pre_exec`) and standalone raw-PGID signal helpers remain deferred to `W4.1b`;
//!   [`HostChildSpawner`] enforces process-group reaping on completion, timeout, cancellation,
//!   and drop (`kill_on_drop`).
//! - After the leader exits, [`ChildProcessGroup::is_group_alive`] checks `/proc/<pid>/stat` on
//!   Linux for any non-zombie process still belonging to the group (because `process_wrap`'s
//!   `signal(0)` rejects signal number `0`). Non-Linux Unix fallback reports only leader liveness
//!   until `W4.1b`.
//! - `ScopedSecretEnv` (along with its `is_valid_secret_env_name` /
//!   `is_forbidden_secret_env_name` injection checks) remains in `core` until `W4.1b` relocates
//!   it without duplicating the type or splitting its secret-env denylist across crates.

use impromptu_core::tool::{
    ChildError, ChildExit, ChildHandle, ChildOutput, ChildPipes, ChildSpawner, ChildSpec,
    ChildStdio,
};
use impromptu_core::{lock_or_recover, CancellationToken, RefFut};
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use std::io;
use std::process::{ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin, ChildStdout as TokioChildStdout,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

#[cfg(unix)]
const SIGTERM_NUM: i32 = 15;
#[cfg(unix)]
const ESRCH_ERRNO: i32 = 3;

const POLL_INTERVAL: Duration = Duration::from_millis(5);
const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
const PIPE_READ_CHUNK_BYTES: usize = 8 * 1024;
const PIPE_CHANNEL_CAPACITY: usize = 64;

fn to_std_stdio(value: ChildStdio) -> Stdio {
    match value {
        ChildStdio::Inherit => Stdio::inherit(),
        ChildStdio::Null => Stdio::null(),
        ChildStdio::Piped => Stdio::piped(),
    }
}

fn is_no_such_process(err: &io::Error) -> bool {
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(ESRCH_ERRNO)
    }
    #[cfg(not(unix))]
    {
        let _ = err;
        false
    }
}

fn exit_from_status(status: ExitStatus) -> ChildExit {
    if let Some(code) = status.code() {
        return ChildExit::Exited { code };
    }
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return ChildExit::Signaled { signal };
    }
    ChildExit::Exited { code: 1 }
}

fn map_spawn_error(program: &str, err: io::Error) -> ChildError {
    let msg = format!("failed to spawn '{program}': {err}");
    match err.kind() {
        io::ErrorKind::NotFound => ChildError::not_found(msg),
        io::ErrorKind::PermissionDenied => ChildError::permission_denied(msg),
        _ => ChildError::spawn_failed(msg),
    }
}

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

#[cfg(target_os = "linux")]
fn parse_proc_stat_state_and_pgrp(stat: &str) -> Option<(char, u32)> {
    // Field 2 (`comm`) may contain spaces and parentheses; split on the final `')'`.
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_ascii_whitespace();
    let state = fields.next()?.chars().next()?;
    let _ppid = fields.next()?;
    let pgrp = fields.next()?.parse::<u32>().ok()?;
    Some((state, pgrp))
}

#[cfg(target_os = "linux")]
fn linux_pgid_has_live_process(pgid: u32) -> bool {
    if pgid == 0 {
        return false;
    }
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.is_empty() || !name_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        if let Some((state, pgrp)) = parse_proc_stat_state_and_pgrp(&stat) {
            if pgrp == pgid && !matches!(state, 'Z' | 'X' | 'x') {
                return true;
            }
        }
    }
    false
}

/// Owns a child spawned into its own process group (`ProcessGroup::leader()` on Unix) and reaps
/// the entire group on drop unless [`Self::disarm`] or [`Self::kill_group`] is called.
pub struct ChildProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    exit_status: Option<ExitStatus>,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    /// Spawns `cmd` inside its own process group via `process_wrap::std::CommandWrap`.
    pub fn spawn(cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
        Self::spawn_with_stdio(cmd, kill_on_drop, None, None, None)
    }

    /// Spawns `cmd` inside its own process group with optional stdio overrides applied before
    /// wrapping.
    pub fn spawn_with_stdio(
        mut cmd: Command,
        kill_on_drop: bool,
        stdin: Option<ChildStdio>,
        stdout: Option<ChildStdio>,
        stderr: Option<ChildStdio>,
    ) -> io::Result<Self> {
        if let Some(s) = stdin {
            cmd.stdin(to_std_stdio(s));
        }
        if let Some(s) = stdout {
            cmd.stdout(to_std_stdio(s));
        }
        if let Some(s) = stderr {
            cmd.stderr(to_std_stdio(s));
        }
        let child = spawn_command_wrap(cmd)?;
        let pid = child.id();
        Ok(Self {
            child: Some(child),
            pid,
            exit_status: None,
            kill_on_drop,
        })
    }

    /// Returns the OS process / group leader id.
    pub fn id(&self) -> u32 {
        self.pid
    }

    /// Takes the child's raw `std::process` stdio handles.
    pub fn take_std_pipes(
        &mut self,
    ) -> (Option<ChildStdin>, Option<ChildStdout>, Option<ChildStderr>) {
        let Some(child) = self.child.as_mut() else {
            return (None, None, None);
        };
        (
            child.inner_mut().stdin().take(),
            child.inner_mut().stdout().take(),
            child.inner_mut().stderr().take(),
        )
    }

    /// Takes the child's stdio pipes converted into async Tokio stream wrappers.
    pub fn take_tokio_pipes(
        &mut self,
    ) -> io::Result<(
        Option<TokioChildStdin>,
        Option<TokioChildStdout>,
        Option<TokioChildStderr>,
    )> {
        let (stdin, stdout, stderr) = self.take_std_pipes();
        let stdin = stdin.map(TokioChildStdin::from_std).transpose()?;
        let stdout = stdout.map(TokioChildStdout::from_std).transpose()?;
        let stderr = stderr.map(TokioChildStderr::from_std).transpose()?;
        Ok((stdin, stdout, stderr))
    }

    /// Sends `SIGTERM` (Unix) to the entire process group.
    pub fn signal_term(&self) -> io::Result<()> {
        let Some(child) = self.child.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "child already reaped",
            ));
        };
        #[cfg(unix)]
        {
            child.signal(SIGTERM_NUM)
        }
        #[cfg(not(unix))]
        {
            let _ = child;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "graceful process-group SIGTERM is unsupported on this platform",
            ))
        }
    }

    fn reap_after_kill(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        loop {
            match child.wait() {
                Ok(status) => {
                    self.exit_status.get_or_insert(status);
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    if let Ok(Some(status)) = child.inner_mut().try_wait() {
                        self.exit_status.get_or_insert(status);
                    }
                    break;
                }
            }
        }
    }

    /// Force-kills the process group and all descendants, reaps the leader (and any reparented
    /// group members), and disarms kill-on-drop.
    ///
    /// Returns `Ok(())` when the process group has already exited (`ESRCH`).
    pub fn kill_group(&mut self) -> io::Result<()> {
        let Some(child) = self.child.as_mut() else {
            self.kill_on_drop = false;
            return Ok(());
        };
        match child.start_kill() {
            Ok(()) => {}
            Err(err) if is_no_such_process(&err) => {}
            Err(err) => return Err(err),
        }
        self.reap_after_kill();
        self.kill_on_drop = false;
        Ok(())
    }

    /// Non-blocking check whether the process-group leader has exited.
    ///
    /// Polls the inner leader handle directly so the leader's exit status is preserved even when
    /// running as a subreaper with live grandchildren, leaving `ProcessGroupChild::wait` able to
    /// reap remaining reparented group members on [`Self::kill_group`].
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.exit_status {
            return Ok(Some(status));
        }
        let Some(child) = self.child.as_mut() else {
            return Ok(None);
        };
        loop {
            match child.inner_mut().try_wait() {
                Ok(Some(status)) => {
                    self.exit_status = Some(status);
                    return Ok(Some(status));
                }
                Ok(None) => return Ok(None),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
    }

    /// Blocking wait for the child and its process group to exit.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.exit_status {
            return Ok(status);
        }
        let Some(child) = self.child.as_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "child already reaped",
            ));
        };
        loop {
            match child.wait() {
                Ok(status) => {
                    self.exit_status = Some(status);
                    return Ok(status);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
    }

    /// Returns `true` if the child leader or (on Linux) any non-zombie process in its group is
    /// still alive.
    pub fn is_group_alive(&mut self) -> bool {
        if self.exit_status.is_none()
            && self.child.is_some()
            && matches!(self.try_wait(), Ok(None))
        {
            return true;
        }
        #[cfg(target_os = "linux")]
        {
            linux_pgid_has_live_process(self.pid)
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Prevents `Drop` from killing the process group (call only after clean exit).
    pub fn disarm(&mut self) {
        self.kill_on_drop = false;
    }
}

impl Drop for ChildProcessGroup {
    fn drop(&mut self) {
        if self.kill_on_drop {
            let _ = self.kill_group();
        }
    }
}

#[derive(Default)]
struct CapturedPipe {
    bytes: Vec<u8>,
    truncated: bool,
}

struct AbortOnDrop(Option<JoinHandle<()>>);

impl AbortOnDrop {
    fn abort(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }

    async fn join_or_abort(&mut self) {
        if let Some(handle) = self.0.as_mut() {
            let _ = handle.await;
        }
        self.0 = None;
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.abort();
    }
}

fn spawn_capped_capture<R>(
    pipe: Option<R>,
    max_bytes: Option<usize>,
) -> (Arc<Mutex<CapturedPipe>>, AbortOnDrop)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let captured = Arc::new(Mutex::new(CapturedPipe::default()));
    let Some(mut reader) = pipe else {
        return (captured, AbortOnDrop(None));
    };
    let sink = Arc::clone(&captured);
    let handle = tokio::spawn(async move {
        let mut buf = [0u8; PIPE_READ_CHUNK_BYTES];
        let mut truncated = false;
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    // Keep draining after hitting the cap so the child never deadlocks on a full
                    // OS pipe buffer.
                    if truncated {
                        continue;
                    }
                    let mut guard = lock_or_recover(&sink);
                    match max_bytes {
                        None => guard.bytes.extend_from_slice(&buf[..n]),
                        Some(limit) => {
                            let rem = limit.saturating_sub(guard.bytes.len());
                            if rem > 0 {
                                let take = rem.min(n);
                                guard.bytes.extend_from_slice(&buf[..take]);
                            }
                            if n > rem {
                                guard.truncated = true;
                                truncated = true;
                            }
                        }
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });
    (captured, AbortOnDrop(Some(handle)))
}

fn spawn_stdin_payload(stdin: Option<TokioChildStdin>, payload: Option<&[u8]>) -> AbortOnDrop {
    match (payload, stdin) {
        (Some(bytes), Some(mut writer)) => {
            let owned = bytes.to_vec();
            AbortOnDrop(Some(tokio::spawn(async move {
                let _ = writer.write_all(&owned).await;
                let _ = writer.shutdown().await;
            })))
        }
        // Drop any unused piped stdin immediately so the child observes EOF.
        _ => AbortOnDrop(None),
    }
}

fn spawn_stream_reader<R>(
    pipe: Option<R>,
    max_bytes: Option<usize>,
) -> Option<mpsc::Receiver<Vec<u8>>>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let mut reader = pipe?;
    let (tx, rx) = mpsc::channel::<Vec<u8>>(PIPE_CHANNEL_CAPACITY);
    tokio::spawn(async move {
        let mut tx = if max_bytes == Some(0) { None } else { Some(tx) };
        let mut sent = 0usize;
        let mut buf = [0u8; PIPE_READ_CHUNK_BYTES];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    let Some(sender) = tx.as_ref() else {
                        // Cap already reached: keep draining until EOF to avoid pipe deadlock.
                        continue;
                    };
                    let (take, hit_cap) = match max_bytes {
                        None => (n, false),
                        Some(limit) => {
                            let rem = limit.saturating_sub(sent);
                            let take = rem.min(n);
                            (take, sent.saturating_add(take) >= limit)
                        }
                    };
                    if take > 0 {
                        if sender.send(buf[..take].to_vec()).await.is_err() {
                            break;
                        }
                        sent = sent.saturating_add(take);
                    }
                    if hit_cap {
                        tx = None;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });
    Some(rx)
}

fn spawn_stream_writer(stdin: TokioChildStdin) -> mpsc::Sender<Vec<u8>> {
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(PIPE_CHANNEL_CAPACITY);
    tokio::spawn(async move {
        let mut writer = stdin;
        while let Some(chunk) = rx.recv().await {
            if writer.write_all(&chunk).await.is_err() || writer.flush().await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });
    tx
}

async fn sleep_until_opt(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending::<()>().await,
    }
}

async fn run_group_to_output(
    mut group: ChildProcessGroup,
    stdin_bytes: Option<&[u8]>,
    timeout: Option<Duration>,
    max_stdout_bytes: Option<usize>,
    max_stderr_bytes: Option<usize>,
    cancel: Option<&CancellationToken>,
) -> io::Result<ChildOutput> {
    let (stdin, stdout, stderr) = group.take_tokio_pipes()?;
    let mut in_task = spawn_stdin_payload(stdin, stdin_bytes);
    let (out_buf, mut out_task) = spawn_capped_capture(stdout, max_stdout_bytes);
    let (err_buf, mut err_task) = spawn_capped_capture(stderr, max_stderr_bytes);

    let deadline = timeout.and_then(|d| tokio::time::Instant::now().checked_add(d));
    let exit = loop {
        if let Some(status) = group.try_wait()? {
            break exit_from_status(status);
        }
        let cancelled = async {
            match cancel {
                Some(tok) => tok.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            biased;
            _ = cancelled => break ChildExit::Cancelled,
            _ = sleep_until_opt(deadline) => break ChildExit::TimedOut,
            _ = tokio::time::sleep(POLL_INTERVAL) => {}
        }
    };

    in_task.abort();
    // Always terminate and reap the full PGID (including detached grandchildren) before draining
    // pipes so remaining pipe writers close and partial output on timeout/cancel is preserved.
    let _ = group.kill_group();
    group.disarm();

    if tokio::time::timeout(PIPE_DRAIN_TIMEOUT, async {
        tokio::join!(out_task.join_or_abort(), err_task.join_or_abort());
    })
    .await
    .is_err()
    {
        out_task.abort();
        err_task.abort();
    }

    let stdout_cap = std::mem::take(&mut *lock_or_recover(&out_buf));
    let stderr_cap = std::mem::take(&mut *lock_or_recover(&err_buf));
    Ok(ChildOutput {
        exit,
        stdout: stdout_cap.bytes,
        stderr: stderr_cap.bytes,
        stdout_truncated: stdout_cap.truncated,
        stderr_truncated: stderr_cap.truncated,
    })
}

/// Captures output or timeout/cancellation from [`run_command_pgid`].
pub enum CommandRunOutcome {
    Exited {
        code: i32,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    TimedOut,
    Cancelled,
}

/// Runs `cmd` inside its own `process_wrap` process group, writing optional `stdin_bytes`,
/// enforcing `timeout` and `cancel`, and killing the full process group on exit, timeout, or
/// cancellation.
pub async fn run_command_pgid(
    mut cmd: Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> io::Result<CommandRunOutcome> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Ok(CommandRunOutcome::Cancelled);
    }
    cmd.stdin(if stdin_bytes.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let group = ChildProcessGroup::spawn(cmd, true)?;
    let out = run_group_to_output(group, stdin_bytes, Some(timeout), None, None, cancel).await?;
    Ok(match out.exit {
        ChildExit::Exited { code } => CommandRunOutcome::Exited {
            code,
            stdout: out.stdout,
            stderr: out.stderr,
        },
        ChildExit::Signaled { .. } => CommandRunOutcome::Exited {
            code: 1,
            stdout: out.stdout,
            stderr: out.stderr,
        },
        ChildExit::TimedOut => CommandRunOutcome::TimedOut,
        ChildExit::Cancelled => CommandRunOutcome::Cancelled,
    })
}

fn build_command(spec: &ChildSpec) -> Command {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args);
    if let Some(cwd) = &spec.cwd {
        cmd.current_dir(cwd);
    }
    // Exact 4-step environment order mandated by `ChildSpec`:
    // 1. env_clear  2. scrub_env (with env_passthrough; denylist wins)  3. env_remove  4. env
    if spec.env_clear {
        cmd.env_clear();
    } else if spec.scrub_env {
        scrub_std_child_env(&mut cmd, &spec.env_passthrough);
    }
    for key in &spec.env_remove {
        cmd.env_remove(key);
    }
    for (key, value) in &spec.env {
        cmd.env(key, value);
    }
    cmd.stdin(to_std_stdio(spec.stdin))
        .stdout(to_std_stdio(spec.stdout))
        .stderr(to_std_stdio(spec.stderr));
    cmd
}

/// Concrete [`ChildHandle`] returned by [`HostChildSpawner::spawn`].
pub struct HostChildHandle {
    group: ChildProcessGroup,
    pipes: Option<ChildPipes>,
    deadline: Option<tokio::time::Instant>,
    reaped: bool,
}

impl ChildHandle for HostChildHandle {
    fn id(&self) -> u32 {
        self.group.id()
    }

    fn take_pipes(&mut self) -> ChildPipes {
        self.pipes.take().unwrap_or_default()
    }

    fn signal_term(&self) -> Result<(), ChildError> {
        match self.group.signal_term() {
            Ok(()) => Ok(()),
            Err(err) if is_no_such_process(&err) => Err(ChildError::already_reaped()),
            Err(err) if err.kind() == io::ErrorKind::Unsupported => {
                Err(ChildError::unsupported(err.to_string()))
            }
            Err(err) => Err(ChildError::signal_failed(format!(
                "failed to signal process group {}: {err}",
                self.group.id()
            ))),
        }
    }

    fn kill_group(&mut self) -> Result<(), ChildError> {
        self.group.kill_group().map_err(|err| {
            ChildError::signal_failed(format!(
                "failed to kill process group {}: {err}",
                self.group.id()
            ))
        })
    }

    fn try_wait(&mut self) -> Result<Option<ChildExit>, ChildError> {
        if self.reaped {
            return Ok(None);
        }
        self.group
            .try_wait()
            .map(|opt| opt.map(exit_from_status))
            .map_err(|err| {
                ChildError::wait_failed(format!(
                    "failed to poll process group {}: {err}",
                    self.group.id()
                ))
            })
    }

    fn wait(&mut self) -> RefFut<'_, Result<ChildExit, ChildError>> {
        Box::pin(async move {
            if self.reaped {
                return Err(ChildError::already_reaped());
            }
            loop {
                match self.group.try_wait() {
                    Ok(Some(status)) => {
                        self.reaped = true;
                        return Ok(exit_from_status(status));
                    }
                    Ok(None) => {}
                    Err(err) => {
                        return Err(ChildError::wait_failed(format!(
                            "failed to wait on process group {}: {err}",
                            self.group.id()
                        )));
                    }
                }
                tokio::select! {
                    biased;
                    _ = sleep_until_opt(self.deadline) => {
                        let _ = self.group.kill_group();
                        self.group.disarm();
                        self.reaped = true;
                        return Ok(ChildExit::TimedOut);
                    }
                    _ = tokio::time::sleep(POLL_INTERVAL) => {}
                }
            }
        })
    }

    fn is_group_alive(&mut self) -> bool {
        self.group.is_group_alive()
    }

    fn disarm(&mut self) {
        self.group.disarm();
    }
}

/// Concrete host [`ChildSpawner`] backed by `process_wrap::std` process groups.
#[derive(Debug, Default, Clone, Copy)]
pub struct HostChildSpawner;

impl HostChildSpawner {
    /// Creates a new [`HostChildSpawner`].
    pub const fn new() -> Self {
        Self
    }
}

impl ChildSpawner for HostChildSpawner {
    fn run<'a>(
        &'a self,
        spec: &'a ChildSpec,
        cancel: Option<&'a CancellationToken>,
    ) -> RefFut<'a, Result<ChildOutput, ChildError>> {
        Box::pin(async move {
            spec.validate()?;
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Ok(ChildOutput::cancelled());
            }
            let cmd = build_command(spec);
            // `run` owns the child with no returned handle, so dropping the future mid-flight must
            // still reap the process group rather than orphaning it.
            let group = ChildProcessGroup::spawn(cmd, true)
                .map_err(|err| map_spawn_error(&spec.program, err))?;
            let pid = group.id();
            run_group_to_output(
                group,
                spec.stdin_bytes.as_deref(),
                spec.timeout,
                spec.max_stdout_bytes,
                spec.max_stderr_bytes,
                cancel,
            )
            .await
            .map_err(|err| {
                ChildError::wait_failed(format!("failed while running process group {pid}: {err}"))
            })
        })
    }

    fn spawn<'a>(&'a self, spec: &'a ChildSpec) -> RefFut<'a, Result<Box<dyn ChildHandle>, ChildError>> {
        Box::pin(async move {
            spec.validate()?;
            let cmd = build_command(spec);
            let mut group = ChildProcessGroup::spawn(cmd, spec.kill_on_drop)
                .map_err(|err| map_spawn_error(&spec.program, err))?;
            let (stdin, stdout, stderr) = group
                .take_tokio_pipes()
                .map_err(|err| map_spawn_error(&spec.program, err))?;
            let stdin_tx = match (spec.stdin_bytes.as_deref(), stdin) {
                (Some(bytes), Some(mut writer)) => {
                    let owned = bytes.to_vec();
                    tokio::spawn(async move {
                        let _ = writer.write_all(&owned).await;
                        let _ = writer.shutdown().await;
                    });
                    None
                }
                (None, Some(writer)) => Some(spawn_stream_writer(writer)),
                (_, None) => None,
            };
            let pipes = ChildPipes {
                stdin: stdin_tx,
                stdout: spawn_stream_reader(stdout, spec.max_stdout_bytes),
                stderr: spawn_stream_reader(stderr, spec.max_stderr_bytes),
            };
            let deadline = spec
                .timeout
                .and_then(|d| tokio::time::Instant::now().checked_add(d));
            Ok(Box::new(HostChildHandle {
                group,
                pipes: Some(pipes),
                deadline,
                reaped: false,
            }) as Box<dyn ChildHandle>)
        })
    }
}

// ── Sensitive env scrubbing & shutdown signals ────────────────────────────────────────────────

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
const NON_PASSTHROUGH_ENV_EXACT: &[&str] = &[
    "IMP_STORE_ADMIN_TOKEN",
    "IMP_STORE_AUTH_TOKEN",
    "IMP_STORE_SCOPE_TOKEN",
];

/// Returns `true` when an environment variable name matches sensitive credential/provider
/// patterns.
pub fn is_sensitive_env_var(name: &str) -> bool {
    let u = name.trim().to_ascii_uppercase();
    !u.is_empty()
        && (SENSITIVE_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_SUFFIXES.iter().any(|s| u.ends_with(s))
            || SENSITIVE_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
            || u.contains("_CREDENTIAL"))
}

fn env_wildcard_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Returns `true` when inherited environment variable `name` must be removed before spawning a
/// child. Host store auth tokens are always scrubbed regardless of `passthrough`.
pub fn should_scrub_env_var(name: &str, passthrough: &[String]) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    if NON_PASSTHROUGH_ENV_EXACT.contains(&upper.as_str()) {
        return true;
    }
    let allowed = passthrough
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .any(|p| env_wildcard_match(p, name));
    is_sensitive_env_var(name) && !allowed
}

/// Removes sensitive inherited parent environment variables from `cmd`, keeping entries matching
/// `passthrough` (exact names or `*`/`?` wildcards).
pub fn scrub_child_env(cmd: &mut tokio::process::Command, passthrough: &[String]) {
    for (k, _) in std::env::vars_os() {
        if let Some(name) = k.to_str() {
            if should_scrub_env_var(name, passthrough) {
                cmd.env_remove(&k);
            }
        }
    }
}

/// Removes sensitive inherited parent environment variables from a `std::process::Command`.
pub fn scrub_std_child_env(cmd: &mut Command, passthrough: &[String]) {
    for (k, _) in std::env::vars_os() {
        if let Some(name) = k.to_str() {
            if should_scrub_env_var(name, passthrough) {
                cmd.env_remove(&k);
            }
        }
    }
}

const EXIT_SIGINT: i32 = 130;

struct ShutdownSignals {
    #[cfg(unix)]
    sigint: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    sigterm: Option<tokio::signal::unix::Signal>,
}

impl ShutdownSignals {
    fn new() -> Self {
        Self {
            #[cfg(unix)]
            sigint: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok(),
            #[cfg(unix)]
            sigterm: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok(),
        }
    }

    #[cfg(unix)]
    async fn recv_sigint(sigint: &mut Option<tokio::signal::unix::Signal>) {
        match sigint.as_mut() {
            Some(s) => {
                if s.recv().await.is_none() {
                    std::future::pending::<()>().await;
                }
            }
            None => {
                if tokio::signal::ctrl_c().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        }
    }

    async fn recv_interrupt(&mut self) {
        #[cfg(unix)]
        Self::recv_sigint(&mut self.sigint).await;
        #[cfg(not(unix))]
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    async fn recv_any(&mut self) {
        #[cfg(unix)]
        {
            let term_fut = async {
                match self.sigterm.as_mut() {
                    Some(s) => {
                        if s.recv().await.is_none() {
                            std::future::pending::<()>().await;
                        }
                    }
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                () = Self::recv_sigint(&mut self.sigint) => {}
                () = term_fut => {}
            }
        }
        #[cfg(not(unix))]
        self.recv_interrupt().await;
    }
}

/// Waits for `SIGINT` (`Ctrl-C`) or (on Unix) `SIGTERM`.
pub fn wait_shutdown_signal() -> impl std::future::Future<Output = ()> {
    let mut signals = ShutdownSignals::new();
    async move {
        signals.recv_any().await;
    }
}

/// Returns `true` when `IMP_DIE_WITH_PARENT` is set to `1` or `true` (case-insensitive).
pub fn is_die_with_parent_enabled() -> bool {
    std::env::var("IMP_DIE_WITH_PARENT").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Arms `SIGINT` and (on Unix) `SIGTERM` synchronously, cancels `shutdown` on the first
/// signal, and force-exits (`130`) if a subsequent `SIGINT` (`Ctrl-C`) arrives while draining.
/// Duplicate `SIGTERM` stays idempotent so Linux `PR_SET_PDEATHSIG` (which can deliver
/// `SIGTERM` twice during multi-threaded parent `exit_group`) and supervisors do not bypass
/// socket/guard cleanup. Callers must abort the returned handle once graceful shutdown
/// completes.
pub fn spawn_signal_shutdown(shutdown: &CancellationToken) -> JoinHandle<()> {
    let tok = shutdown.clone();
    let mut signals = ShutdownSignals::new();
    tokio::spawn(async move {
        tokio::select! {
            biased;
            () = tok.cancelled() => return,
            () = signals.recv_any() => tok.cancel(),
        }
        // `tokio::signal` keeps its OS handler installed after the first signal,
        // so a second Ctrl-C during a stalled drain must force-exit explicitly.
        signals.recv_interrupt().await;
        std::process::exit(EXIT_SIGINT);
    })
}
