//! Crate-local, zero-`unsafe` process-group child supervision and sensitive-env scrubbing
//! backed by `process_wrap` and `nix` (pending host `ChildSpawner` injection).

use impromptu_core::redact::{should_scrub_env_var, ScopedSecretEnv};
use impromptu_core::tool::ChildStdio;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use std::io;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};

fn to_std_stdio(value: ChildStdio) -> Stdio {
    match value {
        ChildStdio::Inherit => Stdio::inherit(),
        ChildStdio::Null => Stdio::null(),
        ChildStdio::Piped => Stdio::piped(),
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
enum SpawnReq {
    Group(
        Command,
        std::sync::mpsc::SyncSender<io::Result<Box<dyn ChildWrapper>>>,
    ),
    Std(Command, std::sync::mpsc::SyncSender<io::Result<Child>>),
}

/// Delegates Linux forks to a process-lifetime OS thread so children that arm `PR_SET_PDEATHSIG`
/// (e.g. via inherited `IMP_DIE_WITH_PARENT=1`) are not spuriously killed when a short-lived
/// `spawn_blocking` or `block_in_place`-retired Tokio worker thread exits.
#[cfg(target_os = "linux")]
fn lifetime_spawner() -> io::Result<std::sync::mpsc::Sender<SpawnReq>> {
    use std::sync::mpsc::{self, Sender};
    use std::sync::Mutex;

    static SPAWNER: Mutex<Option<Sender<SpawnReq>>> = Mutex::new(None);

    let mut guard = impromptu_core::lock_or_recover(&SPAWNER);
    if let Some(ref existing) = *guard {
        return Ok(existing.clone());
    }
    let (tx, rx) = mpsc::channel::<SpawnReq>();
    std::thread::Builder::new()
        .name("imp-acp-spawner".into())
        .spawn(move || {
            while let Ok(req) = rx.recv() {
                match req {
                    SpawnReq::Group(cmd, reply) => {
                        let _ = reply.send(spawn_command_wrap(cmd));
                    }
                    SpawnReq::Std(mut cmd, reply) => {
                        let _ = reply.send(cmd.spawn());
                    }
                }
            }
        })?;
    *guard = Some(tx.clone());
    Ok(tx)
}

#[cfg(target_os = "linux")]
fn spawn_on_lifetime_thread<T>(
    make_req: impl FnOnce(std::sync::mpsc::SyncSender<io::Result<T>>) -> SpawnReq,
) -> io::Result<T> {
    let tx = lifetime_spawner()?;
    let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
    tx.send(make_req(reply_tx))
        .map_err(|_| io::Error::other("imp-acp-spawner thread is unavailable"))?;
    reply_rx
        .recv()
        .map_err(|_| io::Error::other("imp-acp-spawner thread exited before replying"))?
}

fn spawn_in_group(cmd: Command, kill_on_drop: bool) -> io::Result<Box<dyn ChildWrapper>> {
    #[cfg(target_os = "linux")]
    if kill_on_drop {
        return spawn_on_lifetime_thread(|reply| SpawnReq::Group(cmd, reply));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = kill_on_drop;
    spawn_command_wrap(cmd)
}

/// Spawns a supervised `std::process::Child`, delegating to the process-lifetime spawner thread on
/// Linux so callers running inside `tokio::task::spawn_blocking` do not trigger `PR_SET_PDEATHSIG`
/// when the blocking worker exits.
pub(crate) fn spawn_std_child(cmd: Command) -> io::Result<Child> {
    #[cfg(target_os = "linux")]
    {
        spawn_on_lifetime_thread(|reply| SpawnReq::Std(cmd, reply))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut cmd = cmd;
        cmd.spawn()
    }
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
    pub(crate) fn spawn_with_stdio(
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
        let child = spawn_in_group(cmd, kill_on_drop)?;
        let pid = child.id();
        Ok(Self {
            child: Some(child),
            pid,
            kill_on_drop,
        })
    }

    pub(crate) fn take_std_pipes(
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

pub(crate) fn scrub_std_child_env(cmd: &mut Command, passthrough: &[String]) {
    for (k, _) in std::env::vars_os() {
        if let Some(name) = k.to_str() {
            if should_scrub_env_var(name, passthrough) {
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

#[cfg(unix)]
pub(crate) fn signal_process_group_term(pgid: u32) -> bool {
    use nix::sys::signal::{killpg, Signal};
    valid_pgid(pgid).is_some_and(|pid| killpg(pid, Signal::SIGTERM).is_ok())
}

#[cfg(unix)]
pub(crate) fn signal_process_group_kill(pgid: u32) -> bool {
    use nix::sys::signal::{killpg, Signal};
    valid_pgid(pgid).is_some_and(|pid| killpg(pid, Signal::SIGKILL).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test] // allow_core_test
    fn acp_valid_pgid_rejects_reserved_and_overflowing_values() {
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
            assert!(!signal_process_group_term(pid));
            assert!(!signal_process_group_kill(pid));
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
    const PDEATHSIG_READY_ENV: &str = "ACP_TEST_PDEATHSIG_READY";

    #[cfg(target_os = "linux")]
    #[test] // allow_core_test
    fn acp_pdeathsig_child_helper() {
        let Ok(ready_path) = std::env::var(PDEATHSIG_READY_ENV) else {
            return;
        };
        nix::sys::prctl::set_pdeathsig(Some(nix::sys::signal::Signal::SIGTERM))
            .expect("arm PR_SET_PDEATHSIG(SIGTERM)");
        assert!(nix::unistd::getppid().as_raw() > 1, "parent exited before pdeathsig");
        std::fs::write(&ready_path, b"ready").expect("write ready marker");
        std::thread::sleep(std::time::Duration::from_secs(30));
    }

    #[cfg(target_os = "linux")]
    fn pdeathsig_helper_cmd(ready: &std::path::Path, log: &std::path::Path) -> Command {
        let out = std::fs::File::create(log).expect("create child log");
        let err = out.try_clone().expect("clone child log");
        let mut cmd = Command::new(std::env::current_exe().expect("current_exe"));
        cmd.args([
            "--exact",
            "child::tests::acp_pdeathsig_child_helper",
            "--test-threads=1",
            "--nocapture",
        ])
        .env(PDEATHSIG_READY_ENV, ready)
        .env_remove("RUST_TEST_THREADS")
        .env_remove("XML_OUTPUT_FILE")
        .env_remove("TESTBRIDGE_TEST_ONLY")
        .env_remove("TEST_SHARD_INDEX")
        .env_remove("TEST_TOTAL_SHARDS")
        .env_remove("TEST_SHARD_STATUS_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
        cmd
    }

    #[cfg(target_os = "linux")]
    fn wait_for_ready(
        ready: &std::path::Path,
        log: &std::path::Path,
        mut try_wait: impl FnMut() -> io::Result<Option<ExitStatus>>,
    ) {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            if let Some(status) = try_wait().expect("try_wait") {
                let output = std::fs::read_to_string(log).unwrap_or_default();
                panic!("pdeathsig helper exited early ({status}): {output}");
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for pdeathsig helper ready marker: {}",
                std::fs::read_to_string(log).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(target_os = "linux")]
    #[test] // allow_core_test
    fn acp_kill_on_drop_group_survives_spawning_thread_exit_with_pdeathsig() {
        use std::os::unix::process::ExitStatusExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let ready = dir.path().join("ready");
        let log = dir.path().join("child.log");

        let mut group = std::thread::spawn(move || {
            let cmd = pdeathsig_helper_cmd(&ready, &log);
            let mut group = ChildProcessGroup::spawn_with_stdio(cmd, true, None, None, None)
                .expect("spawn child group");
            wait_for_ready(&ready, &log, || group.try_wait());
            group
        })
        .join()
        .expect("spawning thread joined");

        std::thread::sleep(std::time::Duration::from_millis(250));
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
        let direct_ready = dir.path().join("direct.ready");
        let direct_log = dir.path().join("direct.log");
        let mut direct = std::thread::spawn(move || {
            let cmd = pdeathsig_helper_cmd(&direct_ready, &direct_log);
            let mut group = ChildProcessGroup::spawn_with_stdio(cmd, false, None, None, None)
                .expect("spawn direct control group");
            wait_for_ready(&direct_ready, &direct_log, || group.try_wait());
            group
        })
        .join()
        .expect("direct spawning thread joined");
        let exit_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let direct_status = loop {
            if let Some(st) = direct.try_wait().expect("try_wait direct control") {
                break st;
            }
            if std::time::Instant::now() >= exit_deadline {
                direct.kill_group();
                let _ = direct.wait();
                panic!("direct caller-thread control child did not exit on thread termination");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(direct_status.signal(), Some(nix::sys::signal::Signal::SIGTERM as i32));
    }

    #[cfg(target_os = "linux")]
    #[test] // allow_core_test
    fn acp_spawn_std_child_survives_spawning_thread_exit_with_pdeathsig() {
        use std::os::unix::process::{CommandExt, ExitStatusExt};

        struct ReapGuard(Option<Child>);
        impl Drop for ReapGuard {
            fn drop(&mut self) {
                if let Some(mut child) = self.0.take() {
                    let _ = signal_process_group_kill(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let ready = dir.path().join("ready");
        let log = dir.path().join("child.log");

        let mut guard = std::thread::spawn(move || {
            let mut cmd = pdeathsig_helper_cmd(&ready, &log);
            cmd.process_group(0);
            let mut guard = ReapGuard(Some(spawn_std_child(cmd).expect("spawn std child")));
            wait_for_ready(&ready, &log, || {
                guard.0.as_mut().expect("child present").try_wait()
            });
            guard
        })
        .join()
        .expect("spawning thread joined");

        std::thread::sleep(std::time::Duration::from_millis(250));
        let child = guard.0.as_mut().expect("child present");
        assert_eq!(
            child.try_wait().expect("try_wait after thread exit"),
            None,
            "std child should survive spawning thread exit"
        );
        assert!(signal_process_group_kill(child.id()));
        let status = child.wait().expect("wait after killpg");
        let _ = guard.0.take();
        assert_eq!(status.signal(), Some(nix::sys::signal::Signal::SIGKILL as i32));
    }
}
