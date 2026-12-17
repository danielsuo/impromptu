//! Process-group child supervision built on `process_wrap::std`.

use crate::config::{resolve_path, state_dir, write_file_atomic};
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin, ChildStdout as TokioChildStdout,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Environment variable overriding the directory used for crash-safe active PGID manifests.
pub const IMP_PGID_DIR_ENV: &str = "IMP_PGID_DIR";

static MANIFEST_SEQ: AtomicU64 = AtomicU64::new(1);
static SCOPE_UNIT_SEQ: AtomicU64 = AtomicU64::new(1);
static DEFAULT_SYSTEMD_SCOPE_OK: OnceLock<bool> = OnceLock::new();

/// Persisted metadata for an active [`ChildProcessGroup`], used by [`reap_stale_pgids`] after a
/// hard parent crash (`SIGKILL` / power loss) while verifying start-time / command identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgidManifest {
    pub pid: u32,
    pub pgid: u32,
    pub command: String,
    #[serde(default)]
    pub start_ticks: Option<u64>,
    pub parent_pid: u32,
    #[serde(default)]
    pub parent_start_ticks: Option<u64>,
    pub created_ms: u64,
}

/// Summary returned by [`reap_stale_pgids`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReapSummary {
    pub reaped: usize,
    pub cleaned_already_dead: usize,
    pub skipped_live_parent: usize,
    pub skipped_pid_reuse: usize,
    pub removed_corrupt: usize,
}

/// Optional `systemd-run --user --scope` cgroup OOM / memory limit configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemdScopeConfig {
    pub enabled: bool,
    pub memory_max: Option<String>,
    pub memory_high: Option<String>,
    pub oom_policy: Option<String>,
    pub unit_prefix: Option<String>,
    pub systemd_run_bin: Option<PathBuf>,
}

/// Stdio disposition applied after wrapping in [`ChildProcessGroup::spawn_with_options`], because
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

/// Spawn options for [`ChildProcessGroup::spawn_with_options`].
#[derive(Debug, Clone, Default)]
pub struct ProcessSpawnOptions {
    pub kill_on_drop: bool,
    pub manifest_dir: Option<PathBuf>,
    pub systemd_scope: SystemdScopeConfig,
    pub stdin: Option<ChildStdio>,
    pub stdout: Option<ChildStdio>,
    pub stderr: Option<ChildStdio>,
}

/// Default state subdirectory for PGID manifests (`<state_dir>/pgids`).
pub fn default_pgid_manifest_dir() -> PathBuf {
    state_dir().join("pgids")
}

/// Resolves the active PGID manifest directory from an explicit override or `IMP_PGID_DIR`.
pub fn resolve_pgid_manifest_dir(override_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = override_dir {
        return Some(dir.to_path_buf());
    }
    let raw = std::env::var(IMP_PGID_DIR_ENV).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(resolve_path(trimmed).unwrap_or_else(|| PathBuf::from(trimmed)))
}

fn now_epoch_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn command_label(cmd: &Command) -> String {
    let prog = cmd.get_program();
    Path::new(prog)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| prog.to_string_lossy().into_owned())
}

#[cfg(target_os = "linux")]
fn read_proc_stat(pid: u32) -> Option<(char, u32, u64)> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = raw.rfind(')')?;
    let rest = raw.get(rparen + 1..)?.trim_start();
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After `pid (comm)`: index 0 = state (field 3), index 2 = pgrp (field 5), index 19 = starttime (field 22).
    let state = fields.first()?.chars().next()?;
    let pgrp: u32 = fields.get(2)?.parse().ok()?;
    let start_ticks: u64 = fields.get(19)?.parse().ok()?;
    Some((state, pgrp, start_ticks))
}

#[cfg(target_os = "linux")]
fn process_start_ticks(pid: u32) -> Option<u64> {
    read_proc_stat(pid).map(|(_, _, t)| t)
}

#[cfg(not(target_os = "linux"))]
fn process_start_ticks(_pid: u32) -> Option<u64> {
    None
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    if let Some((state, _, _)) = read_proc_stat(pid) {
        return state != 'Z' && state != 'X';
    }
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), None).is_ok()
}

#[cfg(not(unix))]
fn process_is_alive(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
fn process_command_matches(pid: u32, expected: &str) -> Option<bool> {
    if expected.trim().is_empty() {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
            let c = comm.trim();
            if !c.is_empty() {
                let exp = Path::new(expected)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(expected);
                return Some(exp.starts_with(c) || c.starts_with(exp));
            }
        }
    }
    let out = Command::new("ps").args(["-o", "comm=", "-p", &pid.to_string()]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let comm = line.trim();
    if comm.is_empty() {
        return None;
    }
    let base = Path::new(comm).file_name().and_then(|s| s.to_str()).unwrap_or(comm);
    let exp = Path::new(expected).file_name().and_then(|s| s.to_str()).unwrap_or(expected);
    Some(base == exp || exp.starts_with(base) || base.starts_with(exp))
}

fn is_parent_still_alive(parent_pid: u32, expected_start_ticks: Option<u64>) -> bool {
    if !process_is_alive(parent_pid) {
        return false;
    }
    match (expected_start_ticks, process_start_ticks(parent_pid)) {
        (Some(exp), Some(actual)) => exp == actual,
        _ => true,
    }
}

#[cfg(target_os = "linux")]
fn pgid_has_matching_member(pgid: u32, expected_start_ticks: Option<u64>) -> bool {
    let Some(exp) = expected_start_ticks else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for ent in entries.flatten() {
        let Some(pid) = ent.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if let Some((state, pgrp, ticks)) = read_proc_stat(pid) {
            if pgrp == pgid && state != 'Z' && state != 'X' && ticks >= exp {
                return true;
            }
        }
    }
    false
}

#[cfg(all(unix, not(target_os = "linux")))]
fn pgid_has_matching_member(_pgid: u32, _expected_start_ticks: Option<u64>) -> bool {
    false
}

#[cfg(unix)]
fn terminate_and_kill_pgid(pgid: u32) {
    let raw = nix::unistd::Pid::from_raw(pgid as i32);
    let _ = nix::sys::signal::killpg(raw, nix::sys::signal::Signal::SIGTERM);
    for _ in 0..10 {
        if nix::sys::signal::killpg(raw, None).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = nix::sys::signal::killpg(raw, nix::sys::signal::Signal::SIGKILL);
}

/// Scans `dir` for leftover [`PgidManifest`] files left behind by crashed parents, verifying
/// parent exit and target start-time / command identity (avoiding PID-reuse kills) before
/// signalling stale process groups.
pub fn reap_stale_pgids(dir: &Path) -> io::Result<ReapSummary> {
    let mut summary = ReapSummary::default();
    if !dir.is_dir() {
        return Ok(summary);
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        let is_manifest = path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.starts_with("pgid-") && n.ends_with(".json"));
        if !is_manifest || !path.is_file() {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<PgidManifest>(&bytes) else {
            let _ = std::fs::remove_file(&path);
            summary.removed_corrupt += 1;
            continue;
        };
        if is_parent_still_alive(manifest.parent_pid, manifest.parent_start_ticks) {
            summary.skipped_live_parent += 1;
            continue;
        }
        #[cfg(unix)]
        {
            let self_pgid = nix::unistd::getpgrp().as_raw() as u32;
            let self_pid = std::process::id();
            if manifest.pgid == 0 || manifest.pgid == self_pgid || manifest.pgid == self_pid {
                let _ = std::fs::remove_file(&path);
                summary.skipped_pid_reuse += 1;
                continue;
            }
            let leader_alive = process_is_alive(manifest.pid);
            let pgid_alive =
                nix::sys::signal::killpg(nix::unistd::Pid::from_raw(manifest.pgid as i32), None)
                    .is_ok();
            if !leader_alive && !pgid_alive {
                let _ = std::fs::remove_file(&path);
                summary.cleaned_already_dead += 1;
                continue;
            }
            let verified = if leader_alive {
                match (manifest.start_ticks, process_start_ticks(manifest.pid)) {
                    (Some(exp), Some(actual)) => exp == actual,
                    _ => process_command_matches(manifest.pid, &manifest.command).unwrap_or(false),
                }
            } else {
                pgid_has_matching_member(manifest.pgid, manifest.start_ticks)
            };
            if !verified {
                let _ = std::fs::remove_file(&path);
                summary.skipped_pid_reuse += 1;
                continue;
            }
            terminate_and_kill_pgid(manifest.pgid);
            let _ = std::fs::remove_file(&path);
            summary.reaped += 1;
        }
        #[cfg(not(unix))]
        {
            let _ = std::fs::remove_file(&path);
            summary.cleaned_already_dead += 1;
        }
    }
    Ok(summary)
}

fn find_in_path(bin: &Path) -> bool {
    if bin.components().count() > 1 {
        return bin.is_file();
    }
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

fn probe_systemd_user_scope(prog: &Path, require_user_bus: bool) -> bool {
    #[cfg(not(unix))]
    {
        let _ = (prog, require_user_bus);
        false
    }
    #[cfg(unix)]
    {
        if !find_in_path(prog) {
            return false;
        }
        if require_user_bus
            && std::env::var_os("XDG_RUNTIME_DIR").is_none()
            && std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none()
        {
            return false;
        }
        let Ok(mut child) = Command::new(prog)
            .args(["--user", "--scope", "--quiet", "--", "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            match child.try_wait() {
                Ok(Some(st)) => return st.success(),
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
    }
}

/// Probes whether `systemd-run --user --scope` can launch scopes in the current environment.
/// Default `"systemd-run"` probes are cached process-wide; explicit `bin` overrides are probed live.
pub fn systemd_user_scope_available(bin: Option<&Path>) -> bool {
    match bin {
        Some(path) => probe_systemd_user_scope(path, false),
        None => *DEFAULT_SYSTEMD_SCOPE_OK
            .get_or_init(|| probe_systemd_user_scope(Path::new("systemd-run"), cfg!(target_os = "linux"))),
    }
}

fn sanitize_unit_prefix(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' })
        .collect();
    if cleaned.is_empty() {
        "impromptu-proc".into()
    } else {
        cleaned
    }
}

/// Wraps `cmd` in `systemd-run --user --scope` with optional cgroup memory/OOM properties when
/// `cfg.enabled` is true and [`systemd_user_scope_available`] succeeds; otherwise returns `(cmd, false)`.
///
/// Note: `std::process::Command` does not expose getters for `stdin`/`stdout`/`stderr`, so callers
/// invoking this helper directly must configure stdio **after** wrapping (or use
/// [`ChildProcessGroup::spawn_with_options`] with [`ProcessSpawnOptions::stdin`]/`stdout`/`stderr`).
pub fn wrap_command_in_systemd_scope(cmd: Command, cfg: &SystemdScopeConfig) -> (Command, bool) {
    if !cfg.enabled || !systemd_user_scope_available(cfg.systemd_run_bin.as_deref()) {
        return (cmd, false);
    }
    let runner = cfg.systemd_run_bin.as_deref().unwrap_or_else(|| Path::new("systemd-run"));
    let mut wrapped = Command::new(runner);
    wrapped.args(["--user", "--scope", "--quiet"]);
    if let Some(prefix) = cfg.unit_prefix.as_deref().filter(|s| !s.trim().is_empty()) {
        let seq = SCOPE_UNIT_SEQ.fetch_add(1, Ordering::Relaxed);
        wrapped.arg(format!(
            "--unit={}-{}-{}",
            sanitize_unit_prefix(prefix),
            std::process::id(),
            seq
        ));
    }
    if let Some(mem_max) = cfg.memory_max.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        wrapped.args(["-p", &format!("MemoryMax={mem_max}")]);
    }
    if let Some(mem_high) = cfg.memory_high.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        wrapped.args(["-p", &format!("MemoryHigh={mem_high}")]);
    }
    if let Some(oom) = cfg.oom_policy.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        wrapped.args(["-p", &format!("OOMPolicy={oom}")]);
    }
    wrapped.arg("--");
    wrapped.arg(cmd.get_program());
    wrapped.args(cmd.get_args());
    if let Some(dir) = cmd.get_current_dir() {
        wrapped.current_dir(dir);
    }
    for (k, v) in cmd.get_envs() {
        match v {
            Some(val) => {
                wrapped.env(k, val);
            }
            None => {
                wrapped.env_remove(k);
            }
        }
    }
    (wrapped, true)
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
        let mut guard = SPAWNER.lock().unwrap_or_else(|e| e.into_inner());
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
    manifest_path: Option<PathBuf>,
}

impl ChildProcessGroup {
    /// Spawns `cmd` inside its own process group via `process_wrap::std::CommandWrap`, persisting
    /// an active PGID manifest when `IMP_PGID_DIR` is set.
    pub fn spawn(cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
        Self::spawn_with_options(
            cmd,
            ProcessSpawnOptions { kill_on_drop, ..Default::default() },
        )
    }

    /// Spawns `cmd` with explicit PGID manifest directory, stdio overrides, and optional `systemd-run` cgroup scope.
    pub fn spawn_with_options(cmd: Command, opts: ProcessSpawnOptions) -> io::Result<Self> {
        let command = command_label(&cmd);
        let (mut cmd, _scoped) = wrap_command_in_systemd_scope(cmd, &opts.systemd_scope);
        if let Some(s) = opts.stdin {
            cmd.stdin(Stdio::from(s));
        }
        if let Some(s) = opts.stdout {
            cmd.stdout(Stdio::from(s));
        }
        if let Some(s) = opts.stderr {
            cmd.stderr(Stdio::from(s));
        }
        let manifest_dir = resolve_pgid_manifest_dir(opts.manifest_dir.as_deref());
        let child = spawn_in_group(cmd, opts.kill_on_drop)?;
        let pid = child.id();
        let mut group = Self { child: Some(child), pid, kill_on_drop: true, manifest_path: None };
        if let Some(dir) = manifest_dir {
            let parent_pid = std::process::id();
            let seq = MANIFEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("pgid-{parent_pid}-{pid}-{seq}.json"));
            let manifest = PgidManifest {
                pid,
                pgid: pid,
                command,
                start_ticks: process_start_ticks(pid),
                parent_pid,
                parent_start_ticks: process_start_ticks(parent_pid),
                created_ms: now_epoch_ms(),
            };
            let json = match serde_json::to_vec(&manifest) {
                Ok(j) => j,
                Err(e) => {
                    group.kill_group();
                    let _ = group.wait();
                    return Err(io::Error::new(io::ErrorKind::InvalidData, e));
                }
            };
            if let Err(e) = write_file_atomic(&path, &json) {
                group.kill_group();
                let _ = group.wait();
                return Err(io::Error::other(e));
            }
            group.manifest_path = Some(path);
        }
        group.kill_on_drop = opts.kill_on_drop;
        Ok(group)
    }

    /// Returns the OS process / group leader id.
    pub fn id(&self) -> u32 {
        self.pid
    }

    /// Returns the active PGID manifest file path if manifest tracking was enabled for this group.
    pub fn manifest_path(&self) -> Option<&Path> {
        self.manifest_path.as_deref()
    }

    fn remove_manifest(&mut self) {
        if let Some(path) = self.manifest_path.take() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Takes the child's raw `std::process` stdio handles.
    pub fn take_std_pipes(&mut self) -> (Option<ChildStdin>, Option<ChildStdout>, Option<ChildStderr>) {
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
    ) -> io::Result<(Option<TokioChildStdin>, Option<TokioChildStdout>, Option<TokioChildStderr>)> {
        let (stdin, stdout, stderr) = self.take_std_pipes();
        let stdin = stdin.map(TokioChildStdin::from_std).transpose()?;
        let stdout = stdout.map(TokioChildStdout::from_std).transpose()?;
        let stderr = stderr.map(TokioChildStderr::from_std).transpose()?;
        Ok((stdin, stdout, stderr))
    }

    /// Sends `SIGTERM` (Unix) or `start_kill` (non-Unix) to the entire process group.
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
        self.remove_manifest();
    }

    /// Non-blocking check whether the process group has exited.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let res = match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        };
        if matches!(res, Ok(Some(_))) {
            self.remove_manifest();
        }
        res
    }

    /// Blocking wait for the child and its process group to exit.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        let res = match self.child.as_mut() {
            Some(child) => child.wait(),
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "child already reaped")),
        };
        if res.is_ok() {
            self.remove_manifest();
        }
        res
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
        self.remove_manifest();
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

mod env_and_tty;
pub use env_and_tty::*;
