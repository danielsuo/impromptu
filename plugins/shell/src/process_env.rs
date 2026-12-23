//! Unix pseudo-terminal (PTY) allocation, FD readiness polling, and termios inspection helpers.

/// Opens a new Unix pseudo-terminal `(master, slave)` pair with `FD_CLOEXEC`.
#[cfg(unix)]
pub fn open_pty_pair() -> Result<(std::fs::File, std::fs::File), String> {
    use nix::fcntl::{fcntl, FcntlArg, FdFlag};
    use nix::pty::openpty;
    let pty = openpty(None, None).map_err(|e| format!("openpty: {e}"))?;
    fcntl(&pty.master, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))
        .map_err(|e| format!("fcntl master FD_CLOEXEC: {e}"))?;
    fcntl(&pty.slave, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))
        .map_err(|e| format!("fcntl slave FD_CLOEXEC: {e}"))?;
    Ok((std::fs::File::from(pty.master), std::fs::File::from(pty.slave)))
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
