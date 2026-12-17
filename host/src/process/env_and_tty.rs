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

/// Returns `true` when an environment variable name matches sensitive credential/provider patterns.
pub fn is_sensitive_env_var(name: &str) -> bool {
    let u = name.trim().to_ascii_uppercase();
    !u.is_empty()
        && (SENSITIVE_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_SUFFIXES.iter().any(|s| u.ends_with(s))
            || SENSITIVE_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
            || u.contains("_CREDENTIAL"))
}

const NON_PASSTHROUGH_ENV_EXACT: &[&str] = &["IMP_STORE_ADMIN_TOKEN", "IMP_STORE_AUTH_TOKEN"];

fn should_scrub_env_var(name: &str, passthrough: &[String]) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    if NON_PASSTHROUGH_ENV_EXACT.contains(&upper.as_str()) {
        return true;
    }
    let allowed = passthrough
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .any(|p| crate::glob_match(p, name));
    is_sensitive_env_var(name) && !allowed
}

/// Removes sensitive inherited parent environment variables from `cmd`, keeping entries matching
/// `passthrough` (exact names or `*` wildcards).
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

/// Saved Unix terminal mode returned by [`enter_raw_stdin`].
#[cfg(unix)]
#[derive(Clone, Debug)]
pub struct RawStdinMode(nix::sys::termios::Termios);

/// Puts standard input into unbuffered raw mode and returns the prior state for [`restore_stdin`].
#[cfg(unix)]
pub fn enter_raw_stdin() -> Result<RawStdinMode, String> {
    use nix::sys::termios::{
        tcgetattr, tcsetattr, InputFlags, LocalFlags, SetArg, SpecialCharacterIndices,
    };
    use std::os::fd::AsFd;
    let stdin = std::io::stdin();
    let orig = tcgetattr(stdin.as_fd()).map_err(|e| format!("tcgetattr: {e}"))?;
    let mut raw = orig.clone();
    raw.input_flags
        .remove(InputFlags::IXON | InputFlags::ICRNL | InputFlags::INLCR | InputFlags::IGNCR);
    raw.local_flags
        .remove(LocalFlags::ICANON | LocalFlags::ECHO | LocalFlags::ISIG | LocalFlags::IEXTEN);
    raw.control_chars[SpecialCharacterIndices::VMIN as usize] = 1;
    raw.control_chars[SpecialCharacterIndices::VTIME as usize] = 0;
    tcsetattr(stdin.as_fd(), SetArg::TCSANOW, &raw).map_err(|e| format!("tcsetattr: {e}"))?;
    Ok(RawStdinMode(orig))
}

/// Restores standard input attributes previously captured by [`enter_raw_stdin`].
#[cfg(unix)]
pub fn restore_stdin(saved: &RawStdinMode) -> Result<(), String> {
    use nix::sys::termios::{tcsetattr, SetArg};
    use std::os::fd::AsFd;
    let stdin = std::io::stdin();
    tcsetattr(stdin.as_fd(), SetArg::TCSANOW, &saved.0)
        .map_err(|e| format!("tcsetattr restore: {e}"))
}

/// Result of a bounded standard-input readiness poll.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StdinPoll {
    Ready,
    Timeout,
    Hup,
}

/// Polls standard input for readable bytes for up to `timeout_ms` milliseconds.
#[cfg(unix)]
pub fn poll_stdin_readable(timeout_ms: u16) -> Result<StdinPoll, String> {
    use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
    use std::os::fd::AsFd;
    let stdin = std::io::stdin();
    let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
    match poll(&mut fds, PollTimeout::from(timeout_ms)) {
        Ok(0) | Err(nix::errno::Errno::EINTR) => Ok(StdinPoll::Timeout),
        Ok(_) => {
            let rev = fds[0].revents().unwrap_or(PollFlags::empty());
            if rev.contains(PollFlags::POLLIN) {
                Ok(StdinPoll::Ready)
            } else if rev.contains(PollFlags::POLLHUP) {
                Ok(StdinPoll::Hup)
            } else if rev.intersects(PollFlags::POLLERR | PollFlags::POLLNVAL) {
                Err("tty stdin poll error".into())
            } else {
                Ok(StdinPoll::Timeout)
            }
        }
        Err(e) => Err(format!("poll tty stdin: {e}")),
    }
}

/// Returns `true` when `err` is Unix `EIO` (e.g. PTY master closed).
#[cfg(unix)]
pub fn is_io_eio(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(nix::errno::Errno::EIO as i32)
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

/// Opens a new Unix pseudo-terminal `(master, slave)` pair with `O_CLOEXEC`.
#[cfg(unix)]
pub fn open_pty_pair() -> Result<(std::fs::File, std::fs::File), String> {
    use nix::fcntl::OFlag;
    use nix::pty::{grantpt, posix_openpt, ptsname_r, unlockpt};
    use std::os::fd::OwnedFd;
    let master = posix_openpt(OFlag::O_RDWR | OFlag::O_NOCTTY | OFlag::O_CLOEXEC)
        .map_err(|e| format!("posix_openpt: {e}"))?;
    grantpt(&master).map_err(|e| format!("grantpt: {e}"))?;
    unlockpt(&master).map_err(|e| format!("unlockpt: {e}"))?;
    let slave_path = ptsname_r(&master).map_err(|e| format!("ptsname_r: {e}"))?;
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&slave_path)
        .map_err(|e| format!("open pty slave '{slave_path}': {e}"))?;
    Ok((std::fs::File::from(OwnedFd::from(master)), slave))
}

/// Polls an arbitrary Unix file descriptor for `POLLIN` up to `timeout_ms`.
#[cfg(unix)]
pub fn poll_fd_readable(fd: std::os::fd::BorrowedFd<'_>, timeout_ms: u16) -> bool {
    use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
    let mut fds = [PollFd::new(fd, PollFlags::POLLIN)];
    matches!(poll(&mut fds, PollTimeout::from(timeout_ms)), Ok(n) if n > 0)
}

/// Returns `(icanon, echo)` local termios flags for a Unix TTY/PTY file descriptor.
#[cfg(unix)]
pub fn tty_cooked_flags(fd: std::os::fd::BorrowedFd<'_>) -> Result<(bool, bool), String> {
    use nix::sys::termios::{tcgetattr, LocalFlags};
    let t = tcgetattr(fd).map_err(|e| format!("tcgetattr: {e}"))?;
    Ok((t.local_flags.contains(LocalFlags::ICANON), t.local_flags.contains(LocalFlags::ECHO)))
}
