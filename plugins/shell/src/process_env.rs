//! Unix pseudo-terminal (PTY) allocation, FD readiness polling, and termios inspection helpers.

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
