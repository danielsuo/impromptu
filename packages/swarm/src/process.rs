//! Store-free child OS process-group lifecycle, lineage env, and log-tail helpers.

use crate::local_io::{is_sensitive_env_var, ChildProcessGroup};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const ENV_PARENT_AGENT_ID: &str = "IMP_PARENT_AGENT_ID";
pub const ENV_SPAWN_DEPTH: &str = "IMP_SPAWN_DEPTH";
pub const ENV_STORE_AUTH_TOKEN: &str = "IMP_STORE_AUTH_TOKEN";
pub const ENV_STORE_ADMIN_TOKEN: &str = "IMP_STORE_ADMIN_TOKEN";
pub(crate) const ENV_ORIGIN_STORE_ALIAS: &str = "IMP_ORIGIN_STORE_ALIAS";
pub(crate) const ENV_ORIGIN_STORE_UID: &str = "IMP_ORIGIN_STORE_UID";

// Derived from `"IMP_"` + namespace/backend + suffix (matching `impromptu_store`'s
// `IMP_<BACKEND>_<SUFFIX>` convention and `packages/flywheel`'s scrubber) so
// `boundary-env-channel` keeps flagging cross-crate readers/writers rather than this
// removal-only scrubber, while keeping `process.rs` store-free.
const SCRUBBED_STORE_ENV_SUFFIXES: &[&str] = &[
    "TARGET",
    "PATH",
    "SOCKET",
    "SOCKET_BACKEND",
    "SCOPE",
    "AUTH_SCOPE",
    "ALLOWED_SIBLINGS",
    "PLUGIN_ROOTS",
];
const SCRUBBED_BACKEND_ENV_SUFFIXES: &[&str] =
    &["URL", "DIRECT_URL", "DATABASE", "TARGET", "SCOPE", "SCHEMA"];
const DEFAULT_SCRUBBED_STORE_BACKENDS: &[&str] = &["postgres"];

/// Appends `IMP_<SCHEME>_<SUFFIX>` parent-Store environment variable names for `scheme`
/// (excluding `_BIN` binary locators).
pub(crate) fn append_backend_store_env_names(scheme: &str, out: &mut BTreeSet<String>) {
    let prefix = format!("IMP_{}", scheme.to_ascii_uppercase().replace(['-', '+'], "_"));
    for suffix in SCRUBBED_BACKEND_ENV_SUFFIXES {
        out.insert(format!("{prefix}_{suffix}"));
    }
}

/// Default parent-Store environment variables stripped when launching a child bound to a
/// non-primary Store. Binary-locator variables (`IMP_STORE_BIN`, `IMP_POSTGRES_STORE_BIN`)
/// are kept.
pub(crate) fn non_primary_scrubbed_store_env() -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for suffix in SCRUBBED_STORE_ENV_SUFFIXES {
        set.insert(format!("IMP_STORE_{suffix}"));
    }
    for backend in DEFAULT_SCRUBBED_STORE_BACKENDS {
        append_backend_store_env_names(backend, &mut set);
    }
    set
}
/// Environment marker injected into spawned prefix-fork subprocesses (`<trunk_short_id>`).
pub const ENV_FORK_OF: &str = "IMP_FORK_OF";
/// Environment variable carrying the forked-from turn ID for opt-in custom fork commands.
pub const ENV_FORK_TURN_ID: &str = "IMP_FORK_TURN_ID";
/// Environment variable carrying the routed origin root thread ID for opt-in custom fork commands.
pub const ENV_FORK_ORIGIN_THREAD: &str = "IMP_FORK_ORIGIN_THREAD";
/// Environment variable carrying the routed origin node ID for opt-in custom fork commands.
pub const ENV_FORK_ORIGIN_NODE: &str = "IMP_FORK_ORIGIN_NODE";
/// Environment variable carrying the spawned fork's own bare principal for PID-reuse-safe
/// re-adoption and targeted termination across supervisor restarts.
pub const ENV_FORK_PRINCIPAL: &str = "IMP_FORK_PRINCIPAL";
/// Environment variable pointing a spawned prefix fork at the trunk's committed
/// `ForkPrefixSnapshot` file (injected strictly via host-only launch overrides).
pub const ENV_FORK_PREFIX_PATH: &str = "IMP_FORK_PREFIX_PATH";
/// Environment marker enforcing fail-closed read-only `/btw` side-question tool execution on a
/// spawned prefix fork (`"1"`).
pub const ENV_FORK_READ_ONLY: &str = "IMP_FORK_READ_ONLY";
/// Environment variable carrying the per-agent/per-tape sticky prefix-cache routing affinity key.
/// Standing trunks, prefix forks (`lead-f-*`), and scoped workers each receive their own isolated
/// key so concurrent branches never collide on the same upstream session affinity bucket.
pub const ENV_SWARM_AGENT: &str = "SWARM_AGENT";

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

/// Ephemeral prefix-fork identity/snapshot markers scrubbed from the parent environment before
/// applying [`ProcessSpec::env`] so children spawned by a fork never inherit the fork's markers.
const SCRUBBED_FORK_ENV: &[&str] = &[
    ENV_FORK_OF,
    ENV_FORK_PRINCIPAL,
    ENV_FORK_TURN_ID,
    ENV_FORK_ORIGIN_THREAD,
    ENV_FORK_ORIGIN_NODE,
    ENV_FORK_PREFIX_PATH,
    ENV_FORK_READ_ONLY,
];

/// Strict ambient environment allowlist inherited by `proc://` / `stdio://` children when present
/// in the parent process environment. Everything else (including API keys, cloud credentials,
/// `DBUS_SESSION_BUS_ADDRESS`, and arbitrary secrets) is dropped unless explicitly declared in
/// [`ProcessSpec::env`].
const ALLOWED_AMBIENT_ENV_EXACT: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "COLORTERM",
    "TMPDIR",
    "TEMP",
    "TMP",
    "TZ",
    "LANG",
    "XDG_RUNTIME_DIR",
    "XDG_DATA_HOME",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "TEST_TMPDIR",
    "RUST_BACKTRACE",
    "RUST_LOG",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "CARGO_TARGET_DIR",
    "CARGO_BUILD_TARGET_DIR",
    "CARGO_INCREMENTAL",
    "SCCACHE_DIR",
    "SCCACHE_CACHE_SIZE",
    "SCCACHE_BASEDIRS",
];

/// Returns `true` when an ambient parent environment variable is permitted to pass through into a
/// spawned `proc://` / `stdio://` child process.
pub fn is_allowed_ambient_env_var(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || SCRUBBED_PARENT_ENV.contains(&trimmed)
        || SCRUBBED_FORK_ENV.contains(&trimmed)
        || is_sensitive_env_var(trimmed)
    {
        return false;
    }
    ALLOWED_AMBIENT_ENV_EXACT.contains(&trimmed)
        || trimmed.starts_with("LC_")
        || trimmed.starts_with("IMP_")
}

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

/// Spawns `spec` in a new process group with strict allowlist parent-env scrubbing and optional
/// log capture.
pub fn spawn_process_group(spec: &ProcessSpec) -> Result<ProcessChild, String> {
    spawn_process_group_with_env_remove(spec, &[])
}

/// Like [`spawn_process_group`], additionally dropping any ambient parent environment variable
/// listed in `env_remove` *before* applying explicit entries from [`ProcessSpec::env`].
pub(crate) fn spawn_process_group_with_env_remove(
    spec: &ProcessSpec,
    env_remove: &[String],
) -> Result<ProcessChild, String> {
    spawn_process_group_with_ambient(spec, env_remove, std::env::vars_os())
}

fn spawn_process_group_with_ambient<I>(
    spec: &ProcessSpec,
    env_remove: &[String],
    ambient: I,
) -> Result<ProcessChild, String>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    if spec.program.as_os_str().is_empty() {
        return Err("child program path must not be empty".into());
    }
    let survive = spec.survive_parent_shutdown && !spec.pipe_stdin;
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .current_dir(&spec.cwd)
        .stdin(if spec.pipe_stdin { Stdio::piped() } else { Stdio::null() })
        .env_clear();
    for (k, v) in ambient {
        if let Some(name) = k.to_str() {
            if is_allowed_ambient_env_var(name) && !env_remove.iter().any(|r| r == name) {
                cmd.env(&k, &v);
            }
        }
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

/// Returns `true` when a NUL-delimited `/proc/<pid>/environ` identifies a detached prefix-fork
/// child spawned with `survive_parent_shutdown` (`IMP_DIE_WITH_PARENT=0` plus non-empty
/// `IMP_FORK_OF` and `IMP_FORK_ORIGIN_THREAD`).
pub fn environ_is_detached_fork_child(raw: &[u8]) -> bool {
    let non_empty = |k: &str| environ_value(raw, k).is_some_and(|v| !v.trim().is_empty());
    environ_value(raw, "IMP_DIE_WITH_PARENT") == Some("0")
        && non_empty("IMP_FORK_OF")
        && non_empty("IMP_FORK_ORIGIN_THREAD")
}

#[cfg(target_os = "linux")]
struct ProcStat {
    state: char,
    ppid: u32,
    pgrp: u32,
}

#[cfg(target_os = "linux")]
fn read_proc_stat(pid: u32) -> Option<ProcStat> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = raw.rfind(')')?;
    let mut fields = raw.get(rparen + 1..)?.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let ppid = fields.next()?.parse::<u32>().ok()?;
    let pgrp = fields.next()?.parse::<u32>().ok()?;
    Some(ProcStat { state, ppid, pgrp })
}

#[cfg(target_os = "linux")]
fn is_alive_state(state: char) -> bool {
    !matches!(state, 'Z' | 'X' | 'x')
}

/// Returns `true` if `pid` currently has any live (non-zombie) OS child process or, when `pid` is
/// its own process-group leader, any other live member in process group `pid`.
pub fn has_live_child_processes(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        if pid == 0 {
            return false;
        }
        let self_pid = std::process::id();
        let self_pgrp = read_proc_stat(self_pid).map(|s| s.pgrp);
        if let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) {
            for task in tasks.flatten() {
                let children_path = task.path().join("children");
                if let Ok(raw) = std::fs::read_to_string(children_path) {
                    for tok in raw.split_whitespace() {
                        if let Ok(cpid) = tok.parse::<u32>() {
                            if cpid != pid
                                && read_proc_stat(cpid).is_some_and(|s| is_alive_state(s.state))
                            {
                                return true;
                            }
                        }
                    }
                }
            }
        }
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let Ok(ep) = name.parse::<u32>() else {
                    continue;
                };
                if ep == pid || ep == self_pid {
                    continue;
                }
                if let Some(st) = read_proc_stat(ep) {
                    if !is_alive_state(st.state) {
                        continue;
                    }
                    if st.ppid == pid || (st.pgrp == pid && self_pgrp != Some(pid)) {
                        return true;
                    }
                }
            }
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_permits_runtime_essentials_and_blocks_ambient_secrets() {
        for allowed in [
            "PATH",
            "HOME",
            "TMPDIR",
            "XDG_RUNTIME_DIR",
            "LANG",
            "LC_ALL",
            "IMP_STORE_PATH",
            "IMP_REPO_ROOT",
            "IMP_CARGO_POOL_SLOTS",
            "IMP_ARCH_BIN",
            "CARGO_INCREMENTAL",
            "CARGO_BUILD_TARGET_DIR",
            "RUSTUP_TOOLCHAIN",
            "SCCACHE_DIR",
            "SCCACHE_CACHE_SIZE",
            "SCCACHE_BASEDIRS",
        ] {
            assert!(is_allowed_ambient_env_var(allowed), "expected allowlist to keep {allowed}");
        }
        for blocked in [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "GITHUB_TOKEN",
            "IMP_STORE_ADMIN_TOKEN",
            "IMP_STORE_AUTH_TOKEN",
            "IMP_UI_AUTH_TOKEN",
            "IMP_FORK_OF",
            "DBUS_SESSION_BUS_ADDRESS",
            "RANDOM_UNDECLARED_VAR",
        ] {
            assert!(!is_allowed_ambient_env_var(blocked), "expected allowlist to drop {blocked}");
        }
    }

    #[test]
    fn spawn_process_group_scrubs_ambient_secrets_and_keeps_allowlist_and_explicit_role_env() {
        let tmp = tempfile::tempdir().unwrap();
        let out_file = tmp.path().join("child.env");
        let vars = [
            ("OPENAI_API_KEY", "sk-ambient-leak"),
            ("ANTHROPIC_API_KEY", "anth-ambient-leak"),
            ("AWS_SECRET_ACCESS_KEY", "aws-ambient-leak"),
            ("RANDOM_HOST_SECRET", "secret-ambient-leak"),
            ("IMP_UI_AUTH_TOKEN", "ui-tok-ambient-leak"),
            ("IMP_STORE_ADMIN_TOKEN", "admin-tok-ambient-leak"),
            ("IMP_STORE_AUTH_TOKEN", "auth-tok-ambient-leak"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/tmp/ambient-dbus"),
            ("IMP_NON_SECRET_HINT", "imp-ok"),
            ("XDG_RUNTIME_DIR", "/tmp/xdg-runtime-test"),
        ];
        let mut ambient: Vec<(OsString, OsString)> = vec![(
            OsString::from("PATH"),
            std::env::var_os("PATH").unwrap_or_else(|| OsString::from("/usr/bin:/bin")),
        )];
        ambient.extend(vars.into_iter().map(|(k, v)| (OsString::from(k), OsString::from(v))));

        // 1. Default spawn without explicit DBUS/role secrets drops all ambient secrets + DBUS.
        let script = format!("env > '{}'", out_file.display());
        let mut child_env = BTreeMap::new();
        child_env.insert("ROLE_EXPLICIT_VAR".into(), "role-ok".into());
        child_env.insert(ENV_STORE_ADMIN_TOKEN.into(), "admin-spec-must-drop".into());
        let spec = ProcessSpec {
            program: PathBuf::from("sh"),
            args: vec!["-c".into(), script.clone()],
            cwd: tmp.path().to_path_buf(),
            env: child_env,
            parent_id: "lead".into(),
            child_depth: 1,
            log_path: None,
            pipe_stdin: false,
            survive_parent_shutdown: false,
        };
        let mut child = spawn_process_group_with_ambient(&spec, &[], ambient.clone()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let dumped = fs::read_to_string(&out_file).unwrap();
        assert!(dumped.contains("PATH="), "PATH missing: {dumped}");
        assert!(dumped.contains("IMP_NON_SECRET_HINT=imp-ok"), "{dumped}");
        assert!(dumped.contains("XDG_RUNTIME_DIR=/tmp/xdg-runtime-test"), "{dumped}");
        assert!(dumped.contains("ROLE_EXPLICIT_VAR=role-ok"), "{dumped}");
        assert!(dumped.contains("IMP_PARENT_AGENT_ID=lead"), "{dumped}");
        for forbidden in [
            "OPENAI_API_KEY=",
            "ANTHROPIC_API_KEY=",
            "AWS_SECRET_ACCESS_KEY=",
            "RANDOM_HOST_SECRET=",
            "IMP_UI_AUTH_TOKEN=",
            "IMP_STORE_ADMIN_TOKEN=",
            "IMP_STORE_AUTH_TOKEN=",
            "DBUS_SESSION_BUS_ADDRESS=",
        ] {
            assert!(!dumped.contains(forbidden), "leaked {forbidden} in:\n{dumped}");
        }

        // 2. Explicitly forwarded `DBUS_SESSION_BUS_ADDRESS` in `spec.env` IS preserved.
        let out_file2 = tmp.path().join("child2.env");
        let mut spec2 = spec;
        spec2.args = vec!["-c".into(), format!("env > '{}'", out_file2.display())];
        spec2.env.insert("DBUS_SESSION_BUS_ADDRESS".into(), "unix:path=/tmp/explicit-dbus".into());
        let mut child2 = spawn_process_group_with_ambient(&spec2, &[], ambient).unwrap();
        let deadline2 = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline2 {
            if child2.try_wait().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let dumped2 = fs::read_to_string(&out_file2).unwrap();
        assert!(dumped2.contains("DBUS_SESSION_BUS_ADDRESS=unix:path=/tmp/explicit-dbus"), "{dumped2}");
    }

    #[test]
    fn spawn_process_group_with_env_remove_unsets_ambient_before_applying_spec_env() {
        let mut scrubbed = non_primary_scrubbed_store_env();
        append_backend_store_env_names("custom-db", &mut scrubbed);
        assert!(scrubbed.contains("IMP_STORE_TARGET"));
        assert!(scrubbed.contains("IMP_STORE_PATH"));
        for suffix in SCRUBBED_STORE_ENV_SUFFIXES {
            let key = format!("IMP_STORE_{suffix}");
            assert!(scrubbed.contains(&key), "missing {key}");
            assert!(is_allowed_ambient_env_var(&key), "{key} should need explicit removal");
        }
        for backend in ["POSTGRES", "CUSTOM_DB"] {
            for suffix in SCRUBBED_BACKEND_ENV_SUFFIXES {
                let key = format!("IMP_{backend}_{suffix}");
                assert!(scrubbed.contains(&key), "missing {key}");
                assert!(is_allowed_ambient_env_var(&key), "{key} should need explicit removal");
            }
        }
        let mut ambient: Vec<(OsString, OsString)> = vec![
            (
                OsString::from("PATH"),
                std::env::var_os("PATH").unwrap_or_else(|| OsString::from("/usr/bin:/bin")),
            ),
            (OsString::from(ENV_STORE_AUTH_TOKEN), OsString::from("ambient-auth-leak")),
            (OsString::from(ENV_STORE_ADMIN_TOKEN), OsString::from("ambient-admin-leak")),
        ];
        for key in &scrubbed {
            ambient.push((OsString::from(key), OsString::from("/tmp/ambient-personal")));
        }
        for (ns, val) in [("STORE", "/opt/bin/keep-store"), ("POSTGRES_STORE", "/opt/bin/keep-pg")] {
            let bin_key = format!("IMP_{ns}_BIN");
            assert!(!scrubbed.contains(&bin_key), "{bin_key} must stay preserved");
            assert!(is_allowed_ambient_env_var(&bin_key));
            ambient.push((OsString::from(bin_key), OsString::from(val)));
        }

        let tmp = tempfile::tempdir().unwrap();
        let out_file = tmp.path().join("child.env");
        let mut env = BTreeMap::new();
        env.insert("IMP_STORE_TARGET".into(), "/tmp/explicit-team-a.db".into());
        env.insert(ENV_STORE_ADMIN_TOKEN.into(), "spec-admin-leak".into());
        env.insert(ENV_PARENT_AGENT_ID.into(), "stale-parent".into());
        let spec = ProcessSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), format!("env > '{}'", out_file.display())],
            cwd: tmp.path().to_path_buf(),
            env,
            parent_id: "alice--lead".into(),
            child_depth: 1,
            log_path: None,
            pipe_stdin: false,
            survive_parent_shutdown: false,
        };
        let remove: Vec<String> = scrubbed.iter().cloned().collect();
        let mut child = spawn_process_group_with_ambient(&spec, &remove, ambient).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut status = None;
        while Instant::now() < deadline {
            if let Some(st) = child.try_wait().unwrap() {
                status = Some(st);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if status.is_none() {
            let _ = terminate_process_group(&mut child, Duration::from_millis(200));
        }
        assert!(status.is_some_and(|s| s.success()), "child did not exit cleanly: {status:?}");
        let dumped = fs::read_to_string(&out_file).unwrap();
        for expected in [
            "IMP_STORE_TARGET=/tmp/explicit-team-a.db",
            "IMP_STORE_BIN=/opt/bin/keep-store",
            "IMP_POSTGRES_STORE_BIN=/opt/bin/keep-pg",
            "IMP_PARENT_AGENT_ID=alice--lead",
        ] {
            assert!(dumped.lines().any(|l| l == expected), "missing {expected} in:\n{dumped}");
        }
        for key in scrubbed
            .iter()
            .map(String::as_str)
            .filter(|k| *k != "IMP_STORE_TARGET")
            .chain([ENV_STORE_AUTH_TOKEN, ENV_STORE_ADMIN_TOKEN])
        {
            let prefix = format!("{key}=");
            assert!(!dumped.lines().any(|l| l.starts_with(&prefix)), "leaked {prefix} in:\n{dumped}");
        }
    }
}
