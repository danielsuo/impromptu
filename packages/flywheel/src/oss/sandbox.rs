//! Isolated temporary `HOME` sandbox, `supervise.sock` IPC, orphan-process detection, and RAII
//! cleanup guard for `impromptu-flywheel oss`.

use crate::child::{run_command_pgid, ChildProcessGroup, CommandRunOutcome};
use crate::config::paths_alias_or_nest;
use crate::scrub_flywheel_child_env;
use crate::ui_latency_health::cdp::ManagedChrome;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio_util::sync::CancellationToken;

/// Default live Impromptu ports that the isolated OSS loop refuses to bind or probe.
pub const FORBIDDEN_LIVE_PORTS: &[u16] = &[7700, 7701];

/// Environment marker injected into synthetic `vB` candidate processes to verify live triad swaps.
pub(crate) const ENV_OSS_SLOT_MARKER: &str = "IMP_OSS_SLOT_MARKER";

/// Environment marker identifying one isolated `impromptu-flywheel oss` run.
pub(crate) const ENV_OSS_RUN_ID: &str = "IMP_FLYWHEEL_OSS_RUN";

/// Conservative Unix domain socket `sun_path` limit (below macOS 104 and Linux 108 bytes).
pub const MAX_UNIX_SOCKET_PATH_LEN: usize = 100;

/// Byte budget for `/imp-fw-oss-XXXXXX/s/impromptu/run/supervise.sock` under the temp parent.
const SOCKET_SUFFIX_BUDGET: usize = 52;
const MAX_IPC_LINE_BYTES: u64 = 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const KILL_REAP_WAIT: Duration = Duration::from_secs(1);
const IPC_QUICK_TIMEOUT: Duration = Duration::from_secs(2);
const LOG_TAIL_BYTES: usize = 4096;

static RUN_SEQ: AtomicU64 = AtomicU64::new(1);

/// Returns `true` if an inherited environment key must be stripped before spawning isolated `imp`.
pub fn should_strip_oss_env(key: &str) -> bool {
    key.starts_with("IMP_")
        || key.starts_with("IMPROMPTU_")
        || matches!(
            key,
            "HOME"
                | "XDG_CONFIG_HOME"
                | "XDG_STATE_HOME"
                | "XDG_DATA_HOME"
                | "XDG_CACHE_HOME"
                | "XDG_RUNTIME_DIR"
                | "DBUS_SESSION_BUS_ADDRESS"
                | "DATABASE_URL"
                | "PGPASSWORD"
                | "PGPASSFILE"
                | "HTTP_PROXY"
                | "HTTPS_PROXY"
                | "ALL_PROXY"
                | "http_proxy"
                | "https_proxy"
                | "all_proxy"
                | "CLICOLOR_FORCE"
                | "FORCE_COLOR"
                | "NO_COLOR"
                | "DISPLAY"
                | "WAYLAND_DISPLAY"
        )
}

/// Validates that `port` is non-zero and never collides with [`FORBIDDEN_LIVE_PORTS`].
pub fn validate_ephemeral_loopback_port(port: u16) -> Result<u16, String> {
    if port == 0 {
        return Err("resolved UI port must be non-zero".to_string());
    }
    if FORBIDDEN_LIVE_PORTS.contains(&port) {
        return Err(format!(
            "refusing to use reserved live port {port}; isolated OSS loop requires an ephemeral port"
        ));
    }
    Ok(port)
}

/// Parses an `http://127.0.0.1:<port>` (or `localhost`) URL and validates its ephemeral port.
pub fn parse_loopback_port(url: &str) -> Result<u16, String> {
    let parsed = reqwest::Url::parse(url.trim())
        .map_err(|e| format!("invalid loopback URL '{url}': {e}"))?;
    if parsed.scheme() != "http" {
        return Err(format!("expected http:// loopback URL, got '{url}'"));
    }
    let host = parsed.host_str().unwrap_or("");
    if host != "127.0.0.1" && host != "localhost" {
        return Err(format!("expected loopback host (127.0.0.1/localhost), got '{url}'"));
    }
    let port = parsed
        .port()
        .ok_or_else(|| format!("loopback URL '{url}' is missing an explicit port"))?;
    validate_ephemeral_loopback_port(port)
}

/// Selects a temporary parent directory honoring `SWARM_TMP_ROOT` / `TEST_TMPDIR` / `TMPDIR`,
/// falling back to `/tmp` on Unix only when the candidate would overflow `sun_path`.
pub fn select_sandbox_tmp_parent(candidates: &[PathBuf]) -> PathBuf {
    for cand in candidates {
        if cand.is_dir()
            && cand.as_os_str().len().saturating_add(SOCKET_SUFFIX_BUDGET)
                <= MAX_UNIX_SOCKET_PATH_LEN
        {
            return cand.clone();
        }
    }
    let short = PathBuf::from("/tmp");
    if short.is_dir() {
        return short;
    }
    candidates.first().cloned().unwrap_or_else(std::env::temp_dir)
}

fn default_tmp_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for key in ["SWARM_TMP_ROOT", "TEST_TMPDIR"] {
        if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            out.push(PathBuf::from(val));
        }
    }
    out.push(std::env::temp_dir());
    out
}

/// Checks that `127.0.0.1:<port>` has no active TCP listener by binding and immediately dropping.
pub fn is_loopback_port_released(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

/// Waits up to `timeout` for `127.0.0.1:<port>` to become bindable again.
pub(crate) async fn wait_for_port_released(port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if is_loopback_port_released(port) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// Filesystem layout for a single isolated OSS dogfood run (short subdirs keep `sun_path` small).
#[derive(Debug, Clone)]
pub struct IsolatedOssEnv {
    pub run_id: String,
    pub root_dir: PathBuf,
    pub home_dir: PathBuf,
    pub install_bin_dir: PathBuf,
    pub installed_imp_bin: PathBuf,
    pub xdg_config: PathBuf,
    pub config_path: PathBuf,
    pub xdg_state: PathBuf,
    pub state_dir: PathBuf,
    pub store_path: PathBuf,
    pub slots_dir: PathBuf,
    pub supervise_sock: PathBuf,
    pub store_auth_path: PathBuf,
    pub xdg_data: PathBuf,
    pub xdg_cache: PathBuf,
    pub xdg_runtime: PathBuf,
    pub chrome_home: PathBuf,
    pub chrome_profile: PathBuf,
    pub candidates_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub screenshot_dir: PathBuf,
}

impl IsolatedOssEnv {
    fn from_root(root_dir: PathBuf, out_dir: Option<&Path>) -> Result<Self, String> {
        let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
        let run_id = format!("oss-{}-{seq}", std::process::id());
        let home_dir = root_dir.join("h");
        let install_bin_dir = home_dir.join(".local").join("bin");
        let installed_imp_bin = install_bin_dir.join("imp");
        let xdg_config = root_dir.join("c");
        let config_path = xdg_config.join("impromptu").join("config.toml");
        let xdg_state = root_dir.join("s");
        let state_dir = xdg_state.join("impromptu");
        let store_path = state_dir.join("store.db");
        let slots_dir = state_dir.join("slots");
        let run_dir = state_dir.join("run");
        let supervise_sock = run_dir.join("supervise.sock");
        let store_auth_path = run_dir.join("store_auth.toml");
        let xdg_data = root_dir.join("d");
        let xdg_cache = root_dir.join("k");
        let xdg_runtime = root_dir.join("r");
        let chrome_home = root_dir.join("ch");
        let chrome_profile = root_dir.join("cp");
        let candidates_dir = root_dir.join("cand");
        let logs_dir = root_dir.join("logs");
        let screenshot_dir = match out_dir {
            Some(dir) => dir.to_path_buf(),
            None => root_dir.join("shots"),
        };

        if supervise_sock.as_os_str().len() > MAX_UNIX_SOCKET_PATH_LEN {
            return Err(format!(
                "isolated supervise.sock path '{}' is {} bytes (max {MAX_UNIX_SOCKET_PATH_LEN})",
                supervise_sock.display(),
                supervise_sock.as_os_str().len()
            ));
        }

        // Leave `c/impromptu` and `s/impromptu` uncreated so `imp up` bootstraps zero-config.
        for dir in [
            &root_dir,
            &home_dir,
            &install_bin_dir,
            &xdg_config,
            &xdg_state,
            &xdg_data,
            &xdg_cache,
            &xdg_runtime,
            &chrome_home,
            &chrome_profile,
            &candidates_dir,
            &logs_dir,
        ] {
            fs::create_dir_all(dir)
                .map_err(|e| format!("create sandbox dir '{}': {e}", dir.display()))?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("chmod sandbox dir '{}': {e}", dir.display()))?;
        }
        fs::create_dir_all(&screenshot_dir)
            .map_err(|e| format!("create screenshot dir '{}': {e}", screenshot_dir.display()))?;

        Ok(Self {
            run_id,
            root_dir,
            home_dir,
            install_bin_dir,
            installed_imp_bin,
            xdg_config,
            config_path,
            xdg_state,
            state_dir,
            store_path,
            slots_dir,
            supervise_sock,
            store_auth_path,
            xdg_data,
            xdg_cache,
            xdg_runtime,
            chrome_home,
            chrome_profile,
            candidates_dir,
            logs_dir,
            screenshot_dir,
        })
    }

    /// Copies `src` into `<home>/.local/bin/imp` (`0755`) so the caller's binary is never mutated.
    pub(crate) fn install_imp_binary(&self, src: &Path) -> Result<(), String> {
        copy_executable(src, &self.installed_imp_bin)
    }

    /// Builds a scrubbed `Command` strictly isolated to this sandbox's `HOME` and `XDG_*` dirs.
    pub fn build_imp_command(&self, bin: &Path) -> Command {
        let mut cmd = Command::new(bin);
        cmd.current_dir(&self.home_dir);
        scrub_flywheel_child_env(&mut cmd);
        for (key, _) in std::env::vars_os() {
            if key.to_str().is_some_and(should_strip_oss_env) {
                cmd.env_remove(&key);
            }
        }
        cmd.env("HOME", &self.home_dir)
            .env("XDG_CONFIG_HOME", &self.xdg_config)
            .env("XDG_STATE_HOME", &self.xdg_state)
            .env("XDG_DATA_HOME", &self.xdg_data)
            .env("XDG_CACHE_HOME", &self.xdg_cache)
            .env("XDG_RUNTIME_DIR", &self.xdg_runtime)
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("no_proxy", "127.0.0.1,localhost")
            .env("IMP_DIE_WITH_PARENT", "1")
            .env(ENV_OSS_RUN_ID, &self.run_id);
        if let Some(path_env) = prepend_path(&self.install_bin_dir) {
            cmd.env("PATH", path_env);
        }
        cmd
    }
}

fn prepend_path(dir: &Path) -> Option<OsString> {
    let mut entries = vec![dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        entries.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(entries).ok()
}

pub(crate) fn copy_executable(src: &Path, dst: &Path) -> Result<(), String> {
    let resolved = fs::canonicalize(src)
        .map_err(|e| format!("resolve executable '{}': {e}", src.display()))?;
    let meta = fs::metadata(&resolved)
        .map_err(|e| format!("stat executable '{}': {e}", src.display()))?;
    if !meta.is_file() || (meta.permissions().mode() & 0o111) == 0 {
        return Err(format!("'{}' is not an executable regular file", src.display()));
    }
    fs::copy(&resolved, dst).map_err(|e| {
        format!("copy executable '{}' -> '{}': {e}", resolved.display(), dst.display())
    })?;
    fs::set_permissions(dst, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("chmod 0755 '{}': {e}", dst.display()))?;
    Ok(())
}

fn verify_not_in_caller_impromptu_dirs(root: &Path) -> Result<(), String> {
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let home = PathBuf::from(home);
        for protected in [
            home.join(".config").join("impromptu"),
            home.join(".local").join("state").join("impromptu"),
        ] {
            if paths_alias_or_nest(&root.to_string_lossy(), &protected.to_string_lossy()) {
                return Err(format!(
                    "refusing sandbox root '{}' overlapping caller directory '{}'",
                    root.display(),
                    protected.display()
                ));
            }
        }
    }
    Ok(())
}

/// Process entry returned by `supervise.sock` `status` / `ps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SuperviseProcSnapshot {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) pid: Option<u32>,
    #[serde(default)]
    pub(crate) running: bool,
}

/// Optional supervised `lead` agent snapshot returned by `supervise.sock` `status` / `ps`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SuperviseLeadSnapshot {
    #[serde(default)]
    pub(crate) state: String,
    #[serde(default)]
    pub(crate) pid: Option<u32>,
}

/// Subset of the `supervise.sock` JSON-line response consumed by the black-box OSS loop.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub(crate) struct SuperviseIpcResponse {
    pub(crate) ok: bool,
    #[serde(default)]
    pub(crate) error: Option<String>,
    #[serde(default)]
    pub(crate) supervisor_pid: Option<u32>,
    #[serde(default)]
    pub(crate) ui_url: Option<String>,
    #[serde(default)]
    pub(crate) store_url: Option<String>,
    #[serde(default)]
    pub(crate) active_slot: Option<String>,
    #[serde(default)]
    pub(crate) ready: Option<bool>,
    #[serde(default)]
    pub(crate) processes: Option<Vec<SuperviseProcSnapshot>>,
    #[serde(default)]
    pub(crate) lead: Option<SuperviseLeadSnapshot>,
}

/// Sends a single `{"op":"<op>"}` request over `supervise.sock` with a bounded timeout and line cap.
pub(crate) async fn send_supervise_op(
    sock_path: &Path,
    op: &str,
    timeout: Duration,
) -> Result<SuperviseIpcResponse, String> {
    tokio::time::timeout(timeout, async {
        let mut stream = UnixStream::connect(sock_path)
            .await
            .map_err(|e| format!("connect '{}': {e}", sock_path.display()))?;
        let mut payload = serde_json::to_vec(&json!({ "op": op }))
            .map_err(|e| format!("encode supervise op '{op}': {e}"))?;
        payload.push(b'\n');
        stream
            .write_all(&payload)
            .await
            .map_err(|e| format!("write supervise op '{op}': {e}"))?;
        stream.flush().await.map_err(|e| format!("flush supervise op '{op}': {e}"))?;

        let mut reader = BufReader::new(stream.take(MAX_IPC_LINE_BYTES + 1));
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| format!("read supervise reply for '{op}': {e}"))?;
        if n == 0 {
            return Err(format!("supervisor closed socket without replying to '{op}'"));
        }
        if (n as u64) > MAX_IPC_LINE_BYTES {
            return Err(format!("supervisor reply for '{op}' exceeded {MAX_IPC_LINE_BYTES} bytes"));
        }
        serde_json::from_str::<SuperviseIpcResponse>(line.trim())
            .map_err(|e| format!("invalid supervisor JSON for '{op}': {e}"))
    })
    .await
    .map_err(|_| format!("supervise op '{op}' timed out after {:.1}s", timeout.as_secs_f64()))?
}

/// Returns the trailing bytes of `path` formatted as a compact diagnostic suffix.
pub(crate) fn read_log_tail(path: &Path) -> String {
    let Ok(bytes) = fs::read(path) else {
        return String::new();
    };
    if bytes.is_empty() {
        return String::new();
    }
    let start = bytes.len().saturating_sub(LOG_TAIL_BYTES);
    let text = String::from_utf8_lossy(&bytes[start..]);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!(" [log tail: {trimmed}]")
    }
}

/// Parses `ui_url` and optional `store_url` from an `imp up` stdout log (JSON or text banner).
pub fn parse_triad_ready_urls(log_text: &str) -> Option<(String, Option<String>)> {
    for line in log_text.lines().rev() {
        let trimmed = line.trim();
        if trimmed.starts_with('{') {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                if val.get("event").and_then(serde_json::Value::as_str) == Some("triad_ready") {
                    if let Some(ui) = val.get("ui_url").and_then(serde_json::Value::as_str) {
                        let store = val
                            .get("store_url")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string);
                        return Some((ui.to_string(), store));
                    }
                }
            }
        }
        if let Some(rest) = trimmed.strip_prefix("Impromptu triad ready:") {
            let mut ui = None;
            let mut store = None;
            for tok in rest.split_whitespace() {
                if let Some(v) = tok.strip_prefix("ui=") {
                    ui = Some(v.to_string());
                } else if let Some(v) = tok.strip_prefix("store=") {
                    store = Some(v.to_string());
                }
            }
            if let Some(ui_url) = ui {
                return Some((ui_url, store));
            }
        }
    }
    None
}

/// Returns `true` if `pid` (`> 1`) exists and is not a zombie process, reusing
/// [`crate::stage::is_pid_alive`].
pub fn is_pid_alive(pid: u32) -> bool {
    pid > 1 && crate::stage::is_pid_alive(pid)
}

/// Guards tracked PIDs against PID reuse or foreign-UID processes before reporting or signaling.
/// On Linux, rejects foreign-UID PIDs and PIDs whose `/proc/<pid>/environ` reports a different
/// `HOME`. On non-Linux Unix, requires `kill(pid, 0)` to succeed (excluding `EPERM`).
fn pid_belongs_to_sandbox_home(pid: u32, home_dir: &Path) -> bool {
    if pid <= 1 || pid == std::process::id() {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = fs::metadata(format!("/proc/{pid}")) else {
            return false;
        };
        if meta.uid() != nix::unistd::geteuid().as_raw() {
            return false;
        }
        if let Some(home) = read_proc_env_var(pid, "HOME") {
            return Path::new(&home) == home_dir;
        }
        true
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = home_dir;
        i32::try_from(pid)
            .is_ok_and(|raw| nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None).is_ok())
    }
}

/// Reads the canonical executable path of `pid` on Linux (`/proc/<pid>/exe`).
pub(crate) fn read_proc_exe(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        fs::read_link(format!("/proc/{pid}/exe")).ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// Reads a single environment variable from `/proc/<pid>/environ` on Linux.
pub(crate) fn read_proc_env_var(pid: u32, key: &str) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let bytes = fs::read(format!("/proc/{pid}/environ")).ok()?;
        let prefix = format!("{key}=");
        for entry in bytes.split(|&b| b == 0) {
            if let Some(val) = entry.strip_prefix(prefix.as_bytes()) {
                return Some(String::from_utf8_lossy(val).into_owned());
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (pid, key);
        None
    }
}

/// Scans `/proc` (Linux) for live same-UID processes whose `HOME` equals `home_dir`.
pub(crate) fn find_processes_for_home(
    home_dir: &Path,
    exclude_pids: &BTreeSet<u32>,
) -> Vec<u32> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        let Ok(entries) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        let self_pid = std::process::id();
        let my_uid = nix::unistd::geteuid().as_raw();
        let mut needle = b"HOME=".to_vec();
        needle.extend_from_slice(home_dir.as_os_str().as_bytes());
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if pid <= 1 || pid == self_pid || exclude_pids.contains(&pid) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.uid() != my_uid || !is_pid_alive(pid) {
                continue;
            }
            let Ok(env_bytes) = fs::read(entry.path().join("environ")) else {
                continue;
            };
            if env_bytes.split(|&b| b == 0).any(|kv| kv == needle.as_slice()) {
                found.push(pid);
            }
        }
        found.sort_unstable();
        found
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (home_dir, exclude_pids);
        Vec::new()
    }
}

fn force_kill_pid_and_group(pid: u32) {
    if pid <= 1 || pid == std::process::id() {
        return;
    }
    let Ok(raw) = i32::try_from(pid) else {
        return;
    };
    let target = nix::unistd::Pid::from_raw(raw);
    let self_pgid = nix::unistd::getpgrp();
    if let Ok(pgid) = nix::unistd::getpgid(Some(target)) {
        if pgid.as_raw() > 1 && pgid != self_pgid {
            let _ = nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGKILL);
        }
    }
    let _ = nix::sys::signal::kill(target, nix::sys::signal::Signal::SIGKILL);
}

/// Mechanism used to request a clean `imp up` shutdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownMethod {
    ImpDown,
    SuperviseSocket,
    Sigterm,
    NotRunning,
}

impl ShutdownMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ImpDown => "imp_down",
            Self::SuperviseSocket => "supervise_socket",
            Self::Sigterm => "sigterm",
            Self::NotRunning => "not_running",
        }
    }
}

/// Result of tearing down a running `imp up` supervisor and its triad children.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeardownOutcome {
    pub method: ShutdownMethod,
    pub supervisor_exited_cleanly: bool,
    pub orphan_pids: Vec<u32>,
    pub unreaped_pids: Vec<u32>,
    pub command_error: Option<String>,
}

/// Result of final Stage 5 sandbox shutdown and temp-directory removal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupOutcome {
    pub imp_teardown: TeardownOutcome,
    pub remaining_imp_pids: Vec<u32>,
    pub remaining_chrome_pids: Vec<u32>,
    pub kept_tmp_dir: Option<PathBuf>,
    pub tmp_dir_removed: bool,
}

/// RAII guard owning the isolated sandbox directory, `imp up` supervisor, tracked triad PIDs
/// (which may live in separate PGIDs), and the persistent headless Chromium instance.
pub struct OssSandboxGuard {
    pub env: IsolatedOssEnv,
    imp_group: Option<ChildProcessGroup>,
    known_imp_pids: BTreeSet<u32>,
    pub(crate) chrome: Option<ManagedChrome>,
    keep_tmp: bool,
    temp_dir: Option<TempDir>,
    boot_seq: u32,
    pub(crate) last_imp_log: Option<PathBuf>,
}

impl OssSandboxGuard {
    /// Creates a new isolated sandbox directory and verifies it does not overlap caller state.
    pub fn create(keep_tmp: bool, out_dir: Option<&Path>) -> Result<Self, String> {
        let parent = select_sandbox_tmp_parent(&default_tmp_candidates());
        // Check a synthetic child path before creating anything so a parent inside
        // `~/.config/impromptu` or `~/.local/state/impromptu` is rejected upfront.
        verify_not_in_caller_impromptu_dirs(&parent.join("imp-fw-oss-probe"))?;
        let temp_dir = tempfile::Builder::new()
            .prefix("imp-fw-oss-")
            .tempdir_in(&parent)
            .map_err(|e| format!("create isolated sandbox in '{}': {e}", parent.display()))?;
        let root = temp_dir.path().to_path_buf();
        verify_not_in_caller_impromptu_dirs(&root)?;
        let env = IsolatedOssEnv::from_root(root, out_dir)?;
        Ok(Self {
            env,
            imp_group: None,
            known_imp_pids: BTreeSet::new(),
            chrome: None,
            keep_tmp,
            temp_dir: Some(temp_dir),
            boot_seq: 0,
            last_imp_log: None,
        })
    }

    /// Spawns `<home>/.local/bin/imp up --port <port>` in its own process group, logging to disk.
    pub(crate) fn spawn_imp_up(&mut self, port: u16) -> Result<(u32, PathBuf), String> {
        if port != 0 {
            validate_ephemeral_loopback_port(port)?;
        }
        self.boot_seq += 1;
        let log_path = self.env.logs_dir.join(format!("imp-up-{}.log", self.boot_seq));
        let log_out = File::create(&log_path)
            .map_err(|e| format!("create log '{}': {e}", log_path.display()))?;
        let log_err = log_out.try_clone().map_err(|e| format!("clone log fd: {e}"))?;

        let mut cmd = self.env.build_imp_command(&self.env.installed_imp_bin);
        cmd.args(["up", "--port", &port.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_out))
            .stderr(Stdio::from(log_err));

        let group = ChildProcessGroup::spawn(cmd, true).map_err(|e| {
            format!("spawn '{} up --port {port}': {e}", self.env.installed_imp_bin.display())
        })?;
        let pid = group.id();
        self.known_imp_pids.insert(pid);
        self.imp_group = Some(group);
        self.last_imp_log = Some(log_path.clone());
        Ok((pid, log_path))
    }

    /// Polls the supervised `imp up` process for an unexpected early exit.
    pub(crate) fn poll_imp_exit(&mut self) -> Option<String> {
        let group = self.imp_group.as_mut()?;
        match group.try_wait() {
            Ok(Some(status)) => {
                group.disarm();
                Some(status.to_string())
            }
            Ok(None) => None,
            Err(e) => Some(format!("poll error: {e}")),
        }
    }

    pub(crate) fn is_imp_running(&mut self) -> bool {
        self.imp_group.as_mut().is_some_and(|g| g.try_wait().ok().flatten().is_none())
    }

    /// Records a PID (e.g. a triad child in its own PGID) for orphan checks and RAII reaping.
    pub fn track_imp_pid(&mut self, pid: u32) {
        if pid > 1 && pid != std::process::id() {
            self.known_imp_pids.insert(pid);
        }
    }

    /// Queries `supervise.sock` `ps` (falling back to `status`), prunes exited/foreign PIDs, and
    /// records all triad child PIDs.
    pub(crate) async fn refresh_triad_pids(&mut self) -> Option<SuperviseIpcResponse> {
        let home_dir = self.env.home_dir.clone();
        self.known_imp_pids
            .retain(|&pid| is_pid_alive(pid) && pid_belongs_to_sandbox_home(pid, &home_dir));
        if !self.env.supervise_sock.exists() {
            return None;
        }
        let ps = send_supervise_op(&self.env.supervise_sock, "ps", IPC_QUICK_TIMEOUT)
            .await
            .ok()
            .filter(|r| r.ok);
        let resp = match ps {
            Some(r) => r,
            None => send_supervise_op(&self.env.supervise_sock, "status", IPC_QUICK_TIMEOUT)
                .await
                .ok()
                .filter(|r| r.ok)?,
        };
        if let Some(spid) = resp.supervisor_pid {
            self.track_imp_pid(spid);
        }
        if let Some(ref procs) = resp.processes {
            for p in procs {
                if let Some(pid) = p.pid {
                    self.track_imp_pid(pid);
                }
            }
        }
        if let Some(pid) = resp.lead.as_ref().and_then(|l| l.pid) {
            self.track_imp_pid(pid);
        }
        Some(resp)
    }

    fn chrome_exclude_set(&self) -> BTreeSet<u32> {
        let mut ex = BTreeSet::new();
        if let Some(pid) = self.chrome.as_ref().and_then(ManagedChrome::pid) {
            ex.insert(pid);
        }
        ex
    }

    /// Returns all live `imp` or triad-descendant PIDs (tracked PIDs + `HOME=<sandbox>/h` scan).
    pub fn find_imp_orphans(&self) -> Vec<u32> {
        let exclude = self.chrome_exclude_set();
        let mut live = BTreeSet::new();
        for &pid in &self.known_imp_pids {
            if !exclude.contains(&pid)
                && is_pid_alive(pid)
                && pid_belongs_to_sandbox_home(pid, &self.env.home_dir)
            {
                live.insert(pid);
            }
        }
        for pid in find_processes_for_home(&self.env.home_dir, &exclude) {
            live.insert(pid);
        }
        live.into_iter().collect()
    }

    fn force_kill_all_imp(&mut self) {
        if let Some(mut group) = self.imp_group.take() {
            group.kill_group();
            let _ = group.try_wait();
        }
        let exclude = self.chrome_exclude_set();
        let mut targets: BTreeSet<u32> = self
            .known_imp_pids
            .iter()
            .copied()
            .filter(|&pid| pid_belongs_to_sandbox_home(pid, &self.env.home_dir))
            .collect();
        targets.extend(find_processes_for_home(&self.env.home_dir, &exclude));
        for pid in targets {
            if !exclude.contains(&pid) {
                force_kill_pid_and_group(pid);
            }
        }
    }

    fn force_kill_chrome_home_stragglers(&self) {
        let empty = BTreeSet::new();
        for pid in find_processes_for_home(&self.env.chrome_home, &empty) {
            force_kill_pid_and_group(pid);
        }
    }

    /// Requests a clean `imp` shutdown, detects any lingering orphans, and force-kills stragglers.
    pub(crate) async fn teardown_imp(
        &mut self,
        use_imp_down: bool,
        grace: Duration,
        cancel: &CancellationToken,
    ) -> TeardownOutcome {
        let _ = self.refresh_triad_pids().await;
        let has_group = self.imp_group.is_some();
        let has_sock = self.env.supervise_sock.exists();
        if !has_group && !has_sock && self.find_imp_orphans().is_empty() {
            self.known_imp_pids.clear();
            return TeardownOutcome {
                method: ShutdownMethod::NotRunning,
                supervisor_exited_cleanly: true,
                orphan_pids: Vec::new(),
                unreaped_pids: Vec::new(),
                command_error: None,
            };
        }

        let mut command_error = None;
        let method = if use_imp_down {
            let mut cmd = self.env.build_imp_command(&self.env.installed_imp_bin);
            cmd.args(["down", "--data-dir"]).arg(&self.env.state_dir);
            match run_command_pgid(cmd, None, grace, Some(cancel)).await {
                Ok(CommandRunOutcome::Exited { code: 0, .. }) => {}
                Ok(CommandRunOutcome::Exited { code, stderr, stdout }) => {
                    let msg = String::from_utf8_lossy(&stderr).trim().to_string();
                    let out = String::from_utf8_lossy(&stdout).trim().to_string();
                    command_error = Some(format!("imp down exited {code}: {msg} {out}").trim().to_string());
                    self.request_socket_or_sigterm().await;
                }
                Ok(CommandRunOutcome::TimedOut) => {
                    command_error = Some(format!("imp down timed out after {:.1}s", grace.as_secs_f64()));
                    self.request_socket_or_sigterm().await;
                }
                Ok(CommandRunOutcome::Cancelled) => {
                    command_error = Some("imp down cancelled".to_string());
                    self.request_socket_or_sigterm().await;
                }
                Err(e) => {
                    command_error = Some(format!("spawn imp down failed: {e}"));
                    self.request_socket_or_sigterm().await;
                }
            }
            ShutdownMethod::ImpDown
        } else {
            self.request_socket_or_sigterm().await
        };

        let deadline = Instant::now() + grace;
        let mut supervisor_exited = self.imp_group.is_none();
        loop {
            if let Some(ref mut g) = self.imp_group {
                if matches!(g.try_wait(), Ok(Some(_))) {
                    g.disarm();
                    supervisor_exited = true;
                }
            }
            if supervisor_exited && self.find_imp_orphans().is_empty() {
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }

        let orphan_pids = self.find_imp_orphans();
        let mut unreaped_pids = Vec::new();
        if !supervisor_exited || !orphan_pids.is_empty() {
            self.force_kill_all_imp();
            let kill_deadline = Instant::now() + KILL_REAP_WAIT;
            loop {
                unreaped_pids = self.find_imp_orphans();
                if unreaped_pids.is_empty() || Instant::now() >= kill_deadline {
                    break;
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        } else {
            self.imp_group = None;
        }
        self.known_imp_pids.retain(|pid| unreaped_pids.contains(pid));

        TeardownOutcome {
            method,
            supervisor_exited_cleanly: supervisor_exited,
            orphan_pids,
            unreaped_pids,
            command_error,
        }
    }

    async fn request_socket_or_sigterm(&mut self) -> ShutdownMethod {
        if self.env.supervise_sock.exists() {
            if let Ok(resp) =
                send_supervise_op(&self.env.supervise_sock, "shutdown", IPC_QUICK_TIMEOUT).await
            {
                if resp.ok {
                    return ShutdownMethod::SuperviseSocket;
                }
            }
        }
        if let Some(ref g) = self.imp_group {
            g.signal_term();
        }
        ShutdownMethod::Sigterm
    }

    /// Shuts down `imp` and Chromium, reaps any stragglers, and removes (or keeps) `temp_dir`.
    pub(crate) async fn shutdown_all(
        &mut self,
        use_imp_down: bool,
        grace: Duration,
    ) -> CleanupOutcome {
        // Use a fresh token so cleanup still runs even after the outer run was cancelled.
        let cleanup_cancel = CancellationToken::new();
        let imp_teardown = self.teardown_imp(use_imp_down, grace, &cleanup_cancel).await;
        if let Some(mut chrome) = self.chrome.take() {
            chrome.shutdown().await;
        }
        self.force_kill_chrome_home_stragglers();
        let empty = BTreeSet::new();
        let kill_deadline = Instant::now() + KILL_REAP_WAIT;
        let mut remaining_chrome_pids;
        loop {
            remaining_chrome_pids = find_processes_for_home(&self.env.chrome_home, &empty);
            if remaining_chrome_pids.is_empty() || Instant::now() >= kill_deadline {
                break;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
        let remaining_imp_pids = self.find_imp_orphans();

        let (kept_tmp_dir, tmp_dir_removed) = match self.temp_dir.take() {
            Some(td) if self.keep_tmp => (Some(td.keep()), false),
            Some(td) => {
                let path = td.path().to_path_buf();
                if td.close().is_err() {
                    let _ = fs::remove_dir_all(&path);
                }
                (None, !path.exists())
            }
            None => (
                self.keep_tmp.then(|| self.env.root_dir.clone()),
                !self.env.root_dir.exists(),
            ),
        };

        CleanupOutcome {
            imp_teardown,
            remaining_imp_pids,
            remaining_chrome_pids,
            kept_tmp_dir,
            tmp_dir_removed,
        }
    }
}

impl Drop for OssSandboxGuard {
    fn drop(&mut self) {
        self.force_kill_all_imp();
        drop(self.chrome.take());
        self.force_kill_chrome_home_stragglers();
        if let Some(td) = self.temp_dir.take() {
            if self.keep_tmp {
                let _ = td.keep();
            } else {
                let path = td.path().to_path_buf();
                if td.close().is_err() {
                    let _ = fs::remove_dir_all(&path);
                }
            }
        }
    }
}
