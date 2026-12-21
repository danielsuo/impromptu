//! Store-free child OS process-group lifecycle, lineage env, and log-tail helpers.

use impromptu_core::child::ChildProcessGroup;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const ENV_PARENT_AGENT_ID: &str = "IMP_PARENT_AGENT_ID";
pub const ENV_SPAWN_DEPTH: &str = "IMP_SPAWN_DEPTH";
pub const ENV_STORE_AUTH_TOKEN: &str = "IMP_STORE_AUTH_TOKEN";
pub const ENV_STORE_ADMIN_TOKEN: &str = "IMP_STORE_ADMIN_TOKEN";

pub const MAX_SPAWN_DEPTH: u32 = 4;
pub const MAX_CHILDREN_PER_PARENT: usize = 8;
pub const DEFAULT_RELOAD_DRAIN_TIMEOUT_SECS: u64 = 15;
pub const MAX_RELOAD_DRAIN_TIMEOUT_SECS: u64 = 300;

pub const DEFAULT_STOP_GRACE_MS: u64 = 1_500;
pub const DEFAULT_RELOAD_KILL_GRACE_MS: u64 = 2_000;
pub const REAP_POLL_MS: u64 = 25;
pub const DEFAULT_LOG_TAIL_BYTES: usize = 1_024;
pub const DEFAULT_LOG_TAIL_LINES: usize = 10;

/// Environment variables always scrubbed before launching any child process so privileged
/// host tokens never leak unless explicitly minted per child in [`ProcessSpec::env`].
pub const SCRUBBED_PARENT_ENV: &[&str] = &[ENV_STORE_ADMIN_TOKEN, ENV_STORE_AUTH_TOKEN];

/// Reads this process's parent agent identifier from [`ENV_PARENT_AGENT_ID`], if set.
pub fn parent_from_env() -> Option<String> {
    std::env::var(ENV_PARENT_AGENT_ID).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Reads this process's spawn depth from [`ENV_SPAWN_DEPTH`] (defaults to `0`).
pub fn depth_from_env() -> u32 {
    std::env::var(ENV_SPAWN_DEPTH).ok().and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0)
}

/// Current wall-clock timestamp in Unix epoch milliseconds.
pub fn now_epoch_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Validates a child agent identifier (safe for `agent://<id>`, state keys, and log filenames).
pub fn validate_child_id(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("agent principal must not be empty".into());
    }
    if t.len() > 128 {
        return Err(format!("agent principal '{t}' exceeds 128 characters"));
    }
    if t == "." || t == ".." || t.eq_ignore_ascii_case("store") {
        return Err(format!("agent principal '{t}' is reserved"));
    }
    if t.starts_with('-') {
        return Err(format!("invalid agent principal '{t}': leading '-' forbidden"));
    }
    if !t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) {
        return Err(format!(
            "invalid agent principal '{t}': allowed characters are [A-Za-z0-9_.-]"
        ));
    }
    Ok(t.to_string())
}

/// Trims an optional string and maps empty/whitespace-only inputs to `None`.
pub fn opt_trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Formats an [`ExitStatus`] into `(exit_code, human_summary, clean)`.
pub fn describe_exit(status: Option<ExitStatus>) -> (Option<i32>, String, bool) {
    match status {
        Some(st) => {
            if let Some(code) = st.code() {
                (Some(code), format!("exit_code={code}"), code == 0)
            } else {
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    if let Some(sig) = st.signal() {
                        return (None, format!("signal={sig}"), false);
                    }
                }
                (None, format!("{st}"), st.success())
            }
        }
        None => (None, "unknown".into(), false),
    }
}

/// Specification for launching a supervised child process in an isolated process group.
#[derive(Clone, Debug)]
pub struct ProcessSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub parent_id: String,
    pub child_depth: u32,
    pub log_path: Option<PathBuf>,
    pub pipe_stdin: bool,
    /// When `true` (and `pipe_stdin` is `false`), spawns without `PR_SET_PDEATHSIG` /
    /// `kill_on_drop` and sets `IMP_DIE_WITH_PARENT=0` so the child survives a graceful
    /// supervisor restart and can be re-adopted by its persisted PID.
    pub survive_parent_shutdown: bool,
}

/// Live OS child process wrapped in its own process group.
pub struct ProcessChild {
    group: ChildProcessGroup,
    stdin: Option<std::process::ChildStdin>,
    pub pid: u32,
    pub started_at: Instant,
    pub started_ms: i64,
    pub log_path: Option<PathBuf>,
}

impl ProcessChild {
    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>, String> {
        self.group.try_wait().map_err(|e| format!("try_wait(pid={}): {e}", self.pid))
    }

    pub fn take_stdin(&mut self) -> Option<std::process::ChildStdin> {
        self.stdin.take()
    }

    pub fn signal_term(&self) {
        self.group.signal_term();
    }

    pub fn signal_kill(&mut self) {
        self.group.kill_group();
    }
}

/// Outcome of [`terminate_process_group`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminateOutcome {
    pub status: Option<ExitStatus>,
    pub escalated_sigkill: bool,
}

/// Spawns `spec` in a new process group with scrubbed parent tokens and optional log capture.
pub fn spawn_process_group(spec: &ProcessSpec) -> Result<ProcessChild, String> {
    if spec.program.as_os_str().is_empty() {
        return Err("child program path must not be empty".into());
    }
    let survive = spec.survive_parent_shutdown && !spec.pipe_stdin;
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .current_dir(&spec.cwd)
        .stdin(if spec.pipe_stdin { Stdio::piped() } else { Stdio::null() });
    for key in SCRUBBED_PARENT_ENV {
        cmd.env_remove(key);
    }
    for (k, v) in &spec.env {
        if k == ENV_STORE_ADMIN_TOKEN {
            continue;
        }
        cmd.env(k, v);
    }
    cmd.env("IMP_DIE_WITH_PARENT", if survive { "0" } else { "1" })
        .env(ENV_PARENT_AGENT_ID, &spec.parent_id)
        .env(ENV_SPAWN_DEPTH, spec.child_depth.to_string());

    if let Some(ref lp) = spec.log_path {
        if let Some(parent) = lp.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create child log dir '{}': {e}", parent.display()))?;
        }
        let out = open_append_log(lp)?;
        let err =
            out.try_clone().map_err(|e| format!("clone child log '{}': {e}", lp.display()))?;
        cmd.stdout(Stdio::from(out)).stderr(Stdio::from(err));
    } else {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }

    let mut group = ChildProcessGroup::spawn(cmd, !survive)
        .map_err(|e| format!("spawn '{}': {e}", spec.program.display()))?;
    let (stdin, _, _) = group.take_std_pipes();
    let pid = group.id();
    Ok(ProcessChild {
        group,
        stdin,
        pid,
        started_at: Instant::now(),
        started_ms: now_epoch_ms(),
        log_path: spec.log_path.clone(),
    })
}

fn open_append_log(path: &Path) -> Result<File, String> {
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).map_err(|e| format!("open child log '{}': {e}", path.display()))
}

/// Terminates a child process group gracefully (`SIGTERM -> grace -> SIGKILL`) and reaps it.
pub fn terminate_process_group(child: &mut ProcessChild, grace: Duration) -> TerminateOutcome {
    if let Ok(Some(st)) = child.try_wait() {
        return TerminateOutcome { status: Some(st), escalated_sigkill: false };
    }
    child.signal_term();
    if !grace.is_zero() {
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            if let Ok(Some(st)) = child.try_wait() {
                return TerminateOutcome { status: Some(st), escalated_sigkill: false };
            }
            std::thread::sleep(Duration::from_millis(REAP_POLL_MS));
        }
    }
    child.signal_kill();
    let kill_deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < kill_deadline {
        if let Ok(Some(st)) = child.try_wait() {
            return TerminateOutcome { status: Some(st), escalated_sigkill: true };
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    TerminateOutcome { status: child.try_wait().ok().flatten(), escalated_sigkill: true }
}

/// Terminates and reaps a batch of child process groups in parallel (`SIGTERM` all, wait, `SIGKILL`).
pub fn reap_process_groups(children: &mut [ProcessChild], grace: Duration) {
    for c in children.iter_mut() {
        if c.try_wait().ok().flatten().is_none() {
            c.signal_term();
        }
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if children.iter_mut().all(|c| c.try_wait().ok().flatten().is_some()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(REAP_POLL_MS));
    }
    for c in children.iter_mut() {
        if c.try_wait().ok().flatten().is_none() {
            c.signal_kill();
            let _ = c.try_wait();
        }
    }
}

/// Reads at most the trailing `max_bytes` / `max_lines` of a child log file (UTF-8 lossy).
pub fn read_log_tail(path: &Path, max_bytes: usize, max_lines: usize) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    let take = (len as usize).min(max_bytes);
    let _ = f.seek(SeekFrom::End(-(take as i64))).ok()?;
    let mut buf = Vec::with_capacity(take);
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        return None;
    }
    let start = lines.len().saturating_sub(max_lines);
    Some(lines[start..].join("\n"))
}

/// Looks up `key` in a NUL-delimited `/proc/<pid>/environ` buffer.
pub fn environ_value<'a>(raw: &'a [u8], key: &str) -> Option<&'a str> {
    let key_bytes = key.as_bytes();
    for entry in raw.split(|&b| b == 0) {
        if entry.len() > key_bytes.len()
            && entry.starts_with(key_bytes)
            && entry[key_bytes.len()] == b'='
        {
            return std::str::from_utf8(&entry[key_bytes.len() + 1..]).ok();
        }
    }
    None
}

/// Returns `true` when a NUL-delimited `/proc/<pid>/environ` buffer marks an ephemeral pool child
/// spawned with `survive_parent_shutdown` (`IMP_DIE_WITH_PARENT=0` plus non-empty `IMP_POOL_ROLE`
/// and `IMP_SCOPE_ID`).
pub fn environ_is_detached_pool_child(raw: &[u8]) -> bool {
    let non_empty = |k: &str| environ_value(raw, k).is_some_and(|v| !v.trim().is_empty());
    environ_value(raw, "IMP_DIE_WITH_PARENT") == Some("0")
        && non_empty("IMP_POOL_ROLE")
        && non_empty("IMP_SCOPE_ID")
}
