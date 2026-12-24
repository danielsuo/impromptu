//! Minimal LLM-free process-group child supervision, secret env-scrubbing, and death/shutdown
//! signals built on `process_wrap::std`.
//!
//! Systemd cgroup scoping, stale PGID manifest reaping, and raw TTY/PTY helpers remain outside
//! `core/` (in `host/src/process/` until `CL-3` moves them to `plugins/shell` and `imp/`).

use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use std::io;
use std::process::{ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::time::Duration;
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin, ChildStdout as TokioChildStdout,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Stdio disposition applied after wrapping in [`ChildProcessGroup::spawn_with_stdio`], because
/// `std::process::Command` exposes no getters for existing `stdin`/`stdout`/`stderr` handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildStdio {
    Inherit,
    Null,
    Piped,
}

impl From<ChildStdio> for Stdio {
    fn from(value: ChildStdio) -> Self {
        match value {
            ChildStdio::Inherit => Stdio::inherit(),
            ChildStdio::Null => Stdio::null(),
            ChildStdio::Piped => Stdio::piped(),
        }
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

/// Spawns `cmd` inside its own process group. On Linux, when `die_with_parent` is `true`, arms
/// `PR_SET_PDEATHSIG(SIGTERM)` in `pre_exec` (verifying `getppid()` against the pre-fork PID to
/// close the fork-to-prctl race even under subreapers) from a process-lifetime spawner thread,
/// because Linux delivers `PR_SET_PDEATHSIG` when the *spawning thread* exits rather than the
/// whole process.
fn spawn_in_group(cmd: Command, die_with_parent: bool) -> io::Result<Box<dyn ChildWrapper>> {
    #[cfg(target_os = "linux")]
    if die_with_parent {
        return spawn_with_pdeathsig_linux(cmd);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = die_with_parent;
    spawn_command_wrap(cmd)
}

#[cfg(target_os = "linux")]
fn spawn_with_pdeathsig_linux(cmd: Command) -> io::Result<Box<dyn ChildWrapper>> {
    use std::sync::mpsc::{self, Sender, SyncSender};
    use std::sync::Mutex;

    type SpawnReq = (Command, SyncSender<io::Result<Box<dyn ChildWrapper>>>);
    static SPAWNER: Mutex<Option<Sender<SpawnReq>>> = Mutex::new(None);

    let tx = {
        let mut guard = crate::lock_or_recover(&SPAWNER);
        if let Some(ref existing) = *guard {
            existing.clone()
        } else {
            let (tx, rx) = mpsc::channel::<SpawnReq>();
            std::thread::Builder::new().name("imp-child-spawner".into()).spawn(move || {
                while let Ok((mut req_cmd, reply)) = rx.recv() {
                    let expected_ppid = std::process::id() as nix::libc::pid_t;
                    // SAFETY: `prctl(PR_SET_PDEATHSIG, ...)` and `getppid()` are raw
                    // async-signal-safe syscalls that neither allocate nor acquire locks.
                    // Returning `Err` makes `std::process` abort the forked child via `_exit`
                    // before `execve` if the parent already exited or was reparented.
                    unsafe {
                        use std::os::unix::process::CommandExt;
                        req_cmd.pre_exec(move || {
                            if nix::libc::prctl(nix::libc::PR_SET_PDEATHSIG, nix::libc::SIGTERM)
                                != 0
                            {
                                return Err(io::Error::last_os_error());
                            }
                            if nix::libc::getppid() != expected_ppid {
                                return Err(io::Error::from_raw_os_error(nix::libc::ESRCH));
                            }
                            Ok(())
                        });
                    }
                    let _ = reply.send(spawn_command_wrap(req_cmd));
                }
            })?;
            *guard = Some(tx.clone());
            tx
        }
    };

    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    tx.send((cmd, reply_tx))
        .map_err(|_| io::Error::other("imp-child-spawner thread is unavailable"))?;
    reply_rx
        .recv()
        .map_err(|_| io::Error::other("imp-child-spawner thread exited before replying"))?
}

/// Owns a child spawned into its own process group (`ProcessGroup::leader(0)` on Unix) and reaps
/// the entire group on drop unless [`Self::disarm`] is called after clean exit.
pub struct ChildProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    /// Spawns `cmd` inside its own process group via `process_wrap::std::CommandWrap`.
    pub fn spawn(cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
        Self::spawn_with_stdio(cmd, kill_on_drop, None, None, None)
    }

    /// Spawns `cmd` inside its own process group with optional stdio overrides applied after wrap.
    pub fn spawn_with_stdio(
        mut cmd: Command,
        kill_on_drop: bool,
        stdin: Option<ChildStdio>,
        stdout: Option<ChildStdio>,
        stderr: Option<ChildStdio>,
    ) -> io::Result<Self> {
        if let Some(s) = stdin {
            cmd.stdin(Stdio::from(s));
        }
        if let Some(s) = stdout {
            cmd.stdout(Stdio::from(s));
        }
        if let Some(s) = stderr {
            cmd.stderr(Stdio::from(s));
        }
        let child = spawn_in_group(cmd, kill_on_drop)?;
        let pid = child.id();
        Ok(Self { child: Some(child), pid, kill_on_drop })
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
    ) -> io::Result<(Option<TokioChildStdin>, Option<TokioChildStdout>, Option<TokioChildStderr>)>
    {
        let (stdin, stdout, stderr) = self.take_std_pipes();
        let stdin = stdin.map(TokioChildStdin::from_std).transpose()?;
        let stdout = stdout.map(TokioChildStdout::from_std).transpose()?;
        let stderr = stderr.map(TokioChildStderr::from_std).transpose()?;
        Ok((stdin, stdout, stderr))
    }

    /// Sends `SIGTERM` (Unix) to the entire process group.
    pub fn signal_term(&self) {
        let Some(child) = self.child.as_ref() else {
            return;
        };
        #[cfg(unix)]
        let _ = child.signal(15);
        #[cfg(not(unix))]
        let _ = child;
    }

    /// Sends `SIGKILL` to the process group and all descendants.
    pub fn kill_group(&mut self) {
        if let Some(child) = self.child.as_mut() {
            if child.kill().is_err() {
                let _ = child.try_wait();
            }
        }
        #[cfg(unix)]
        {
            let pgid = nix::unistd::Pid::from_raw(self.pid as i32);
            let _ = nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGKILL);
        }
        self.kill_on_drop = false;
    }

    /// Non-blocking check whether the process group has exited.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }

    /// Blocking wait for the child and its process group to exit.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        match self.child.as_mut() {
            Some(child) => child.wait(),
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "child already reaped")),
        }
    }

    /// Returns `true` if the child or any process in its group is still alive.
    pub fn is_group_alive(&mut self) -> bool {
        if self.child.as_mut().is_some_and(|c| c.try_wait().ok().flatten().is_none()) {
            return true;
        }
        #[cfg(unix)]
        {
            let pgid = nix::unistd::Pid::from_raw(self.pid as i32);
            nix::sys::signal::killpg(pgid, None).is_ok()
        }
        #[cfg(not(unix))]
        false
    }

    /// Prevents `Drop` from killing the process group (call only after clean exit).
    pub fn disarm(&mut self) {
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

/// Captures output or timeout/cancellation from [`run_command_pgid`].
pub enum CommandRunOutcome {
    Exited { code: i32, stdout: Vec<u8>, stderr: Vec<u8> },
    TimedOut,
    Cancelled,
}

async fn read_pipe_to_end<R>(pipe: Option<R>) -> JoinHandle<Vec<u8>>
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

/// Runs `cmd` inside its own `process_wrap` process group, writing optional `stdin_bytes`,
/// enforcing `timeout` and `cancel`, and killing the full process group on timeout/cancellation.
pub async fn run_command_pgid(
    mut cmd: Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> io::Result<CommandRunOutcome> {
    cmd.stdin(if stdin_bytes.is_some() { Stdio::piped() } else { Stdio::null() })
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
    let out_task = read_pipe_to_end(stdout).await;
    let err_task = read_pipe_to_end(stderr).await;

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
    Ok(CommandRunOutcome::Exited { code: exit_code.unwrap_or(1), stdout, stderr })
}

// ── Sensitive env scrubbing & death/shutdown signals ──────────────────────────────────────────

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

const FORBIDDEN_SECRET_INJECT_EXACT: &[&str] = &[
    "PATH", "HOME", "USER", "SHELL", "IFS", "ENV", "BASH_ENV", "ZDOTDIR", "CDPATH",
    "PYTHONPATH", "PYTHONSTARTUP", "NODE_OPTIONS", "PERL5OPT", "RUBYOPT", "RUSTFLAGS",
    "RUSTC_WRAPPER", "IMP_STORE_ADMIN_TOKEN", "IMP_STORE_AUTH_TOKEN", "IMP_DIE_WITH_PARENT",
    "IMP_PLUGIN_NAME", "IMP_PLUGIN_ROOT", "IMP_AGENT_ID",
];

/// Returns `true` when `name` matches canonical secret/env syntax `^[A-Z][A-Z0-9_]{1,63}$`.
pub fn is_valid_secret_env_name(name: &str) -> bool {
    let b = name.as_bytes();
    (2..=64).contains(&b.len())
        && b[0].is_ascii_uppercase()
        && b[1..].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
}

/// Returns `true` when injecting a plugin secret into `name` could hijack process loading or host
/// auth/identity.
pub fn is_forbidden_secret_env_name(name: &str) -> bool {
    let u = name.trim().to_ascii_uppercase();
    FORBIDDEN_SECRET_INJECT_EXACT.contains(&u.as_str())
        || u.starts_with("LD_")
        || u.starts_with("DYLD_")
        || u.starts_with("BASH_FUNC_")
        || u.starts_with("IMP_SECRET_")
        || u.starts_with("IMP_VAULT_")
}

/// Scoped, zeroize-on-drop secret environment binding applied to a child process strictly after
/// [`scrub_child_env`] / [`scrub_std_child_env`]. Never formats its plaintext value in `Debug`.
#[derive(Clone)]
pub struct ScopedSecretEnv {
    slot: String,
    env_var: String,
    value: crate::redact::ZeroizingSecret,
}

impl ScopedSecretEnv {
    pub fn new(
        slot: impl Into<String>,
        env_var: impl Into<String>,
        value: impl AsRef<str>,
    ) -> Result<Self, String> {
        let (slot, env_var, val) = (slot.into(), env_var.into(), value.as_ref());
        if slot.trim().is_empty() {
            return Err("scoped secret slot must not be empty".into());
        }
        if !is_valid_secret_env_name(&env_var) || is_forbidden_secret_env_name(&env_var) {
            return Err(format!("invalid or forbidden secret env var name '{env_var}'"));
        }
        if val.is_empty() || val.contains('\0') {
            return Err(format!("invalid secret value for '{env_var}'"));
        }
        Ok(Self { slot, env_var, value: crate::redact::ZeroizingSecret::new(val) })
    }

    pub fn slot(&self) -> &str { &self.slot }
    pub fn env_var(&self) -> &str { &self.env_var }
    /// Exposes the secret for in-process auth/key-fp8 or child env (auto-registered in `redact`).
    pub fn expose_secret(&self) -> &str {
        crate::redact::register_secret_literal(&self.slot, self.value.as_str().trim());
        self.value.as_str()
    }
}

impl std::fmt::Debug for ScopedSecretEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopedSecretEnv")
            .field("slot", &self.slot)
            .field("env_var", &self.env_var)
            .field("value", &crate::redact::REDACTED)
            .finish()
    }
}

pub(crate) fn apply_scoped_secrets(
    declared_env_vars: &[&str],
    secrets: &[ScopedSecretEnv],
    mut set_env: impl FnMut(&str, &str),
) -> Result<usize, String> {
    for e in secrets {
        if !is_valid_secret_env_name(&e.env_var) || is_forbidden_secret_env_name(&e.env_var) {
            return Err(format!("forbidden secret env var '{}'", e.env_var));
        }
        if !declared_env_vars.contains(&e.env_var.as_str()) {
            return Err(format!("refusing to inject undeclared secret env var '{}'", e.env_var));
        }
    }
    for e in secrets {
        set_env(&e.env_var, e.expose_secret());
    }
    Ok(secrets.len())
}

/// Returns `true` when an environment variable name matches sensitive credential/provider patterns.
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
pub fn scrub_std_child_env(cmd: &mut std::process::Command, passthrough: &[String]) {
    for (k, _) in std::env::vars_os() {
        if let Some(name) = k.to_str() {
            if should_scrub_env_var(name, passthrough) {
                cmd.env_remove(&k);
            }
        }
    }
}

/// Injects scoped `secrets` into a post-scrub `tokio::process::Command`, failing closed for any
/// env var outside `declared_env_vars` and registering each literal in [`crate::redact`].
pub fn inject_scoped_child_env(
    cmd: &mut tokio::process::Command,
    declared_env_vars: &[&str],
    secrets: &[ScopedSecretEnv],
) -> Result<usize, String> {
    apply_scoped_secrets(declared_env_vars, secrets, |k, v| { cmd.env(k, v); })
}

/// `std::process::Command` counterpart to [`inject_scoped_child_env`].
pub fn inject_scoped_std_child_env(
    cmd: &mut std::process::Command,
    declared_env_vars: &[&str],
    secrets: &[ScopedSecretEnv],
) -> Result<usize, String> {
    apply_scoped_secrets(declared_env_vars, secrets, |k, v| { cmd.env(k, v); })
}

/// Scrubs sensitive inherited environment variables and applies scoped `secrets` post-scrub.
pub fn scrub_and_inject_child_env(
    cmd: &mut tokio::process::Command,
    passthrough: &[String],
    declared_env_vars: &[&str],
    secrets: &[ScopedSecretEnv],
) -> Result<usize, String> {
    scrub_child_env(cmd, passthrough);
    inject_scoped_child_env(cmd, declared_env_vars, secrets)
}

/// `std::process::Command` counterpart to [`scrub_and_inject_child_env`].
pub fn scrub_and_inject_std_child_env(
    cmd: &mut std::process::Command,
    passthrough: &[String],
    declared_env_vars: &[&str],
    secrets: &[ScopedSecretEnv],
) -> Result<usize, String> {
    scrub_std_child_env(cmd, passthrough);
    inject_scoped_std_child_env(cmd, declared_env_vars, secrets)
}

/// Wait for SIGINT (`Ctrl-C`) or (on Unix) SIGTERM.
pub fn wait_shutdown_signal() -> impl std::future::Future<Output = ()> {
    #[cfg(unix)]
    let sig = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    async move {
        #[cfg(unix)]
        if let Some(mut s) = sig {
            tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = s.recv() => {} }
            return;
        }
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Returns `true` when `IMP_DIE_WITH_PARENT` is set to `1` or `true` (case-insensitive).
pub fn is_die_with_parent_enabled() -> bool {
    std::env::var("IMP_DIE_WITH_PARENT")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Returns the current OS parent process ID (`getppid`).
#[cfg(unix)]
pub fn parent_pid() -> u32 {
    nix::unistd::getppid().as_raw().max(0) as u32
}

/// Arms Linux `PR_SET_PDEATHSIG(SIGTERM)` when `IMP_DIE_WITH_PARENT=1` (or `true`), and
/// immediately cancels `shutdown` if the parent already died (`getppid() <= 1`) before `prctl`.
pub fn arm_parent_death_signal(shutdown: &CancellationToken) {
    #[cfg(unix)]
    {
        if !is_die_with_parent_enabled() {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            use nix::sys::prctl::set_pdeathsig;
            use nix::sys::signal::Signal;
            let _ = set_pdeathsig(Some(Signal::SIGTERM));
        }
        if parent_pid() <= 1 {
            shutdown.cancel();
        }
    }
    #[cfg(not(unix))]
    let _ = shutdown;
}

/// Spawns a background task cancelling `shutdown` on `SIGINT` or (on Unix) `SIGTERM`.
pub fn spawn_signal_shutdown(shutdown: &CancellationToken) -> JoinHandle<()> {
    let tok = shutdown.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = tok.cancelled() => {}
            _ = wait_shutdown_signal() => { tok.cancel(); }
        }
    })
}

/// Sends `SIGTERM` to process group `-pgid`, returning whether a signal was delivered.
#[cfg(unix)]
pub fn signal_process_group_term(pgid: u32) -> bool {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;
    pgid > 1 && kill(Pid::from_raw(-(pgid as i32)), Signal::SIGTERM).is_ok()
}

/// Returns `true` when process `pid` exists (signal `0` probe).
#[cfg(unix)]
pub fn is_pid_alive(pid: i32) -> bool {
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    pid > 0 && kill(Pid::from_raw(pid), None).is_ok()
}

/// Sends `SIGKILL` to process group `-pgid`, returning whether a signal was delivered.
#[cfg(unix)]
pub fn signal_process_group_kill(pgid: u32) -> bool {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;
    pgid > 1 && kill(Pid::from_raw(-(pgid as i32)), Signal::SIGKILL).is_ok()
}
