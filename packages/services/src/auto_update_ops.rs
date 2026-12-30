use super::{BinaryStamp, EXEC_MAGIC};
use crate::inbox::{AttentionReason, InboxItemKind, InboxItemStatus, InboxNode, INBOX_NODE_KIND};
use crate::local_io::config::write_file_atomic_mode;
use crate::secrets::{SecretStore, SetSecretOptions};
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::state::{
    Caller, CommitError, CommitMeta, CommitOp, Precondition, StoreBackend, StoreBackendExt,
    TypedNode,
};
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub const DEFAULT_SYNC_LOCK_TIMEOUT_SECS: u64 = 900;
pub const LOCK_BUSY_EXIT_CODE: u8 = 75;
pub const MAX_CMD_CAPTURE_BYTES: usize = 64 * 1024;

/// Shared executable header & stat helpers (`dev`, `ino`, `len`, `mtime_ns`).
pub fn read_binary_stamp(path: &Path) -> Option<BinaryStamp> {
    let meta = fs::metadata(path).ok().filter(|m| m.is_file() && m.len() > 0)?;
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        (meta.permissions().mode() & 0o111 != 0).then(|| (meta.dev(), meta.ino()))?
    };
    #[cfg(not(unix))]
    let (dev, ino) = (0, 0);
    let ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((dev, ino, meta.len(), ns))
}

pub fn is_valid_executable_header(path: &Path) -> bool {
    let mut m = [0u8; 4];
    let ok = File::open(path).and_then(|mut f| f.read(&mut m));
    ok.is_ok_and(|n| (n >= 2 && m[..2] == *b"#!") || (n == 4 && EXEC_MAGIC.contains(&m)))
}

pub async fn wait_for_binary_update(
    path: &Path,
    init: Option<BinaryStamp>,
    poll_iv: Duration,
    stop: CancellationToken,
) -> Option<PathBuf> {
    let poll = poll_iv.max(Duration::from_millis(25));
    stop.run_until_cancelled(async {
        loop {
            tokio::time::sleep(poll).await;
            if let Some(s) = read_binary_stamp(path).filter(|s| init != Some(*s)) {
                tokio::time::sleep(Duration::from_millis(80)).await;
                if read_binary_stamp(path) == Some(s) && is_valid_executable_header(path) {
                    return path.to_path_buf();
                }
            }
        }
    })
    .await
}

pub fn default_state_dir() -> PathBuf {
    crate::local_io::config::state_dir()
}

pub fn default_head_sync_lock_path() -> PathBuf {
    default_state_dir().join("head_sync.lock")
}

/// Exclusive advisory `flock` serializing concurrent builds/syncs on a shared workspace.
#[derive(Debug)]
pub struct HeadSyncLock {
    _flock: Flock<File>,
    pub path: PathBuf,
}

/// Snapshot of an actively held [`HeadSyncLock`] read non-blockingly by status probes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadSyncActivity {
    pub holder: String,
    pub started_at_ms: Option<i64>,
}

/// Non-blockingly check whether another process currently holds an exclusive `flock` on `lock_path`.
pub fn read_active_head_sync_lock(lock_path: &Path) -> Option<HeadSyncActivity> {
    let file = File::open(lock_path).ok()?;
    match Flock::lock(file, FlockArg::LockSharedNonblock) {
        Ok(fl) => {
            drop(fl);
            None
        }
        Err((_, Errno::EAGAIN | Errno::EACCES)) => {
            let holder = describe_lock_holder(lock_path);
            let started_at_ms = fs::metadata(lock_path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64);
            Some(HeadSyncActivity { holder, started_at_ms })
        }
        Err(_) => None,
    }
}

/// Typed error returned by [`acquire_head_sync_lock_status_async`], distinguishing transient
/// lock contention from hard I/O / OS errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockAcquireError {
    Busy { path: PathBuf, holder: String },
    Other(String),
}

impl std::fmt::Display for LockAcquireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy { path, holder } => write!(
                f,
                "timed out acquiring shared head sync lock {} (holder: {holder})",
                path.display()
            ),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for LockAcquireError {}

enum LockAttempt {
    Acquired(HeadSyncLock),
    Busy,
}

fn describe_lock_holder(lock_path: &Path) -> String {
    match fs::read_to_string(lock_path) {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                "empty".to_string()
            } else {
                trimmed.to_string()
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            "none (lock file missing)".to_string()
        }
        Err(e) => {
            eprintln!(
                "[services] warning: failed to read lock holder from '{}': {e}",
                lock_path.display()
            );
            format!("unreadable ({e})")
        }
    }
}

fn try_acquire_head_sync_lock_once(
    lock_path: &Path,
    holder: &str,
) -> Result<LockAttempt, LockAcquireError> {
    if let Some(parent) = lock_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| {
            LockAcquireError::Other(format!("failed creating lock dir {}: {e}", parent.display()))
        })?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
        .map_err(|e| {
            LockAcquireError::Other(format!("failed opening lock {}: {e}", lock_path.display()))
        })?;
    match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
        Ok(mut fl) => {
            let _ = fl.set_len(0);
            let _ = fl.seek(std::io::SeekFrom::Start(0));
            let _ = writeln!(fl, "{holder} pid={}", std::process::id());
            let _ = fl.sync_data();
            Ok(LockAttempt::Acquired(HeadSyncLock { _flock: fl, path: lock_path.to_path_buf() }))
        }
        Err((_, Errno::EAGAIN | Errno::EACCES)) => Ok(LockAttempt::Busy),
        Err((_, errno)) => {
            let owner = describe_lock_holder(lock_path);
            Err(LockAcquireError::Other(format!(
                "failed acquiring shared head sync lock {} ({errno}; holder: {owner})",
                lock_path.display(),
            )))
        }
    }
}

pub fn acquire_head_sync_lock(
    lock_path: &Path,
    holder: &str,
    timeout: Duration,
) -> Result<HeadSyncLock, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match try_acquire_head_sync_lock_once(lock_path, holder).map_err(|e| e.to_string())? {
            LockAttempt::Acquired(l) => return Ok(l),
            LockAttempt::Busy if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(200));
            }
            LockAttempt::Busy => {
                let owner = describe_lock_holder(lock_path);
                return Err(LockAcquireError::Busy {
                    path: lock_path.to_path_buf(),
                    holder: owner,
                }
                .to_string());
            }
        }
    }
}

pub async fn acquire_head_sync_lock_status_async(
    lock_path: &Path,
    holder: &str,
    timeout: Duration,
) -> Result<HeadSyncLock, LockAcquireError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let lp = lock_path.to_path_buf();
        let h = holder.to_string();
        let attempt = tokio::task::spawn_blocking(move || try_acquire_head_sync_lock_once(&lp, &h))
            .await
            .map_err(|e| LockAcquireError::Other(format!("lock task failed: {e}")))??;
        match attempt {
            LockAttempt::Acquired(l) => return Ok(l),
            LockAttempt::Busy if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            LockAttempt::Busy => {
                let lp = lock_path.to_path_buf();
                let owner =
                    match tokio::task::spawn_blocking(move || describe_lock_holder(&lp)).await {
                        Ok(s) => s,
                        Err(e) => {
                            eprintln!("[services] warning: lock holder read task failed: {e}");
                            format!("unavailable ({e})")
                        }
                    };
                return Err(LockAcquireError::Busy {
                    path: lock_path.to_path_buf(),
                    holder: owner,
                });
            }
        }
    }
}

pub async fn acquire_head_sync_lock_async(
    lock_path: &Path,
    holder: &str,
    timeout: Duration,
) -> Result<HeadSyncLock, String> {
    acquire_head_sync_lock_status_async(lock_path, holder, timeout).await.map_err(|e| e.to_string())
}

pub fn validate_binary_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.ends_with(".prev")
        || name.ends_with(".failed")
    {
        return Err(format!("invalid binary name: '{name}'"));
    }
    Ok(())
}

pub fn ensure_executable_file(path: &Path) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| format!("missing binary {}: {e}", path.display()))?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(format!("invalid binary {}: expected non-empty file", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(format!("binary {} is not executable", path.display()));
        }
    }
    Ok(())
}

pub fn copy_atomic_executable(src: &Path, dst: &Path, tag: &str) -> Result<(), String> {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
    let name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid destination path {}", dst.display()))?;
    let tmp = parent.join(format!(".{name}.{tag}.tmp.{}", std::process::id()));
    let res = (|| -> Result<(), String> {
        fs::copy(src, &tmp)
            .map_err(|e| format!("copy {} -> {} failed: {e}", src.display(), tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&tmp)
                .map_err(|e| format!("stat {}: {e}", tmp.display()))?
                .permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&tmp, perms)
                .map_err(|e| format!("chmod {}: {e}", tmp.display()))?;
        }
        File::open(&tmp)
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("fsync {}: {e}", tmp.display()))?;
        fs::rename(&tmp, dst)
            .map_err(|e| format!("rename {} -> {} failed: {e}", tmp.display(), dst.display()))?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SwappedBinary {
    pub name: String,
    pub src: PathBuf,
    pub dst: PathBuf,
    pub backup: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RestoredBinary {
    pub name: String,
    pub backup: PathBuf,
    pub dst: PathBuf,
}

pub fn atomic_swap_binaries(
    source_dir: &Path,
    bin_dir: &Path,
    names: &[String],
    dry_run: bool,
) -> Result<Vec<SwappedBinary>, String> {
    let mut planned = Vec::with_capacity(names.len());
    for name in names {
        validate_binary_name(name)?;
        let src = source_dir.join(name);
        ensure_executable_file(&src)?;
        let dst = bin_dir.join(name);
        let backup = dst.exists().then(|| bin_dir.join(format!("{name}.prev")));
        planned.push(SwappedBinary { name: name.clone(), src, dst, backup });
    }
    if dry_run {
        return Ok(planned);
    }
    fs::create_dir_all(bin_dir)
        .map_err(|e| format!("failed creating {}: {e}", bin_dir.display()))?;
    for item in &planned {
        if let Some(backup) = item.backup.as_ref() {
            copy_atomic_executable(&item.dst, backup, "prev")?;
        }
        copy_atomic_executable(&item.src, &item.dst, "swap")?;
    }
    Ok(planned)
}

pub fn rollback_binaries(
    bin_dir: &Path,
    names: &[String],
    dry_run: bool,
) -> Result<Vec<RestoredBinary>, String> {
    let mut planned = Vec::new();
    for name in names {
        validate_binary_name(name)?;
        let backup = bin_dir.join(format!("{name}.prev"));
        if backup.is_file() {
            ensure_executable_file(&backup)?;
            planned.push(RestoredBinary { name: name.clone(), backup, dst: bin_dir.join(name) });
        }
    }
    if planned.is_empty() {
        return Err(format!("no *.prev backups found in {}", bin_dir.display()));
    }
    if !dry_run {
        for item in &planned {
            copy_atomic_executable(&item.backup, &item.dst, "rollback")?;
        }
    }
    Ok(planned)
}

pub async fn run_command_streaming_with_stdin(
    argv: &[String],
    workdir: Option<&Path>,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    log_tx: Option<&mpsc::UnboundedSender<String>>,
) -> Result<(i32, String, String), String> {
    let Some((prog, args)) = argv.split_first() else {
        return Err("command argv must not be empty".into());
    };
    if prog.trim().is_empty() {
        return Err("command program must not be empty".into());
    }
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(if stdin_bytes.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = workdir {
        cmd.current_dir(dir);
    }
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(|e| format!("failed to spawn {prog}: {e}"))?;
    let child_pid = child.id();
    if let (Some(bytes), Some(mut stdin)) = (stdin_bytes, child.stdin.take()) {
        let payload = bytes.to_vec();
        tokio::spawn(async move {
            let _ = stdin.write_all(&payload).await;
            let _ = stdin.shutdown().await;
        });
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (line_tx, mut line_rx) = mpsc::unbounded_channel::<(bool, String)>();
    if let Some(out) = stdout {
        let tx = line_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send((false, line)).is_err() {
                    break;
                }
            }
        });
    }
    if let Some(err) = stderr {
        let tx = line_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send((true, line)).is_err() {
                    break;
                }
            }
        });
    }
    drop(line_tx);

    let collect = async {
        let mut stdout_buf = String::new();
        let mut stderr_buf = String::new();
        while let Some((is_err, line)) = line_rx.recv().await {
            if let Some(tx) = log_tx {
                let _ = tx.send(line.clone());
            }
            let target = if is_err { &mut stderr_buf } else { &mut stdout_buf };
            if target.len() < MAX_CMD_CAPTURE_BYTES {
                if !target.is_empty() {
                    target.push('\n');
                }
                let rem = MAX_CMD_CAPTURE_BYTES.saturating_sub(target.len());
                if line.len() <= rem {
                    target.push_str(&line);
                } else {
                    let mut end = rem;
                    while end > 0 && !line.is_char_boundary(end) {
                        end -= 1;
                    }
                    target.push_str(&line[..end]);
                }
            }
        }
        let st = child.wait().await.map_err(|e| format!("wait {prog}: {e}"))?;
        Ok::<_, String>((st.code().unwrap_or(-1), stdout_buf, stderr_buf))
    };

    match tokio::time::timeout(timeout, collect).await {
        Ok(res) => res,
        Err(_) => {
            #[cfg(unix)]
            if let Some(pid) = child_pid {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(pid as i32),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
            Err(format!("{prog} timed out after {}s", timeout.as_secs()))
        }
    }
}

pub async fn run_command_streaming(
    argv: &[String],
    workdir: Option<&Path>,
    timeout: Duration,
    log_tx: Option<&mpsc::UnboundedSender<String>>,
) -> Result<(i32, String), String> {
    let (code, stdout, stderr) =
        run_command_streaming_with_stdin(argv, workdir, None, timeout, log_tx).await?;
    let combined = if stdout.is_empty() { stderr } else { stdout };
    Ok((code, combined))
}

pub fn is_agent_actively_working(agent: &Value) -> bool {
    if agent.get("online").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    if let Some(status) = agent.get("live_status").and_then(Value::as_str) {
        return status == "working";
    }
    let stale = agent.get("stale").and_then(Value::as_bool) == Some(true);
    !stale && agent.get("working_on").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
}

pub fn extract_busy_agents_from_state(state: &Value) -> Vec<String> {
    state
        .get("agents")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|a| is_agent_actively_working(a))
                .filter_map(|a| a.get("id").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

pub fn resolve_auth_token(path: Option<&Path>) -> Result<Option<String>, String> {
    let Some(path) = path else {
        return Ok(None);
    };
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed reading auth token {}: {e}", path.display()))?;
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        return Err(format!("auth token file {} is empty", path.display()));
    }
    Ok(Some(trimmed))
}

pub(super) fn loopback_http_client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .map_err(|e| format!("failed building HTTP client: {e}"))
}

pub async fn probe_busy_live_agents(
    state_url: &str,
    auth_token_file: Option<&Path>,
) -> Result<Vec<String>, String> {
    let client = loopback_http_client(Duration::from_secs(3))?;
    let mut req = client.get(state_url);
    if let Some(tok) = resolve_auth_token(auth_token_file)? {
        req = req.bearer_auth(tok);
    }
    let Ok(resp) = req.send().await else {
        return Ok(Vec::new());
    };
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let Ok(val) = resp.json::<Value>().await else {
        return Ok(Vec::new());
    };
    Ok(extract_busy_agents_from_state(&val))
}

pub async fn wait_for_readyz(
    readyz_url: &str,
    timeout: Duration,
    exclude_boot_id: Option<&str>,
    auth_token: Option<&str>,
) -> Result<Option<String>, String> {
    let client = loopback_http_client(Duration::from_secs(3))?;
    let deadline = Instant::now() + timeout;
    loop {
        let mut req = client.get(readyz_url);
        if let Some(tok) = auth_token {
            req = req.bearer_auth(tok);
        }
        if let Ok(resp) = req.send().await {
            if resp.status().is_success() {
                let boot_id = resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v.get("boot_id").and_then(Value::as_str).map(str::to_string));
                let matches_old =
                    exclude_boot_id.zip(boot_id.as_deref()).is_some_and(|(old, cur)| old == cur);
                if !matches_old {
                    return Ok(boot_id);
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for readyz at {readyz_url}"));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

// ---------------------------------------------------------------------------
// Cloud Health (`system:cloud_health`), Monthly Egress Meter & Conserve Guard,
// Launch Catalog Validation & SSRF-Guarded Target Probe (`specs/cloud.md`, `INV-CLOUD-03`)
// ---------------------------------------------------------------------------

/// Singleton Store node ID storing the projected [`CloudHealthSnapshot`].
pub const SYSTEM_CLOUD_HEALTH_NODE_ID: &str = "system:cloud_health";
/// Tag applied to the singleton `system:cloud_health` node.
pub const SYSTEM_CLOUD_HEALTH_TAG: &str = "cloud_health";
/// Wire schema version for [`CloudHealthSnapshot`] and [`EgressMeter`].
pub const CLOUD_HEALTH_SCHEMA_VERSION: u32 = 1;
/// Out-of-band snapshot filename under `<state_dir>/run/`.
pub const CLOUD_HEALTH_FILENAME: &str = "cloud_health.json";
/// Out-of-band monthly egress ledger filename under `<state_dir>/run/`.
pub const EGRESS_METER_FILENAME: &str = "egress_meter.json";
/// Out-of-band user preferences filename under `<state_dir>/run/` (conserve toggle, notice dismissal).
pub const CLOUD_PREFS_FILENAME: &str = "cloud_prefs.json";
/// Out-of-band credential-free pinned cloud target registry under `<state_dir>/run/`.
pub const CLOUD_TARGETS_FILENAME: &str = "cloud_targets.json";
/// Default billing timezone matching GCP Always-Free monthly egress resets.
pub const EGRESS_BILLING_TIMEZONE: &str = "America/Los_Angeles";
/// GCP Always-Free monthly outbound egress allowance (`1,024 MiB` = `1_073_741_824` bytes).
pub const GCP_FREE_TIER_EGRESS_CAP_BYTES: u64 = 1_073_741_824;
/// Warning threshold numerator over `1024` (`750 MiB` on a `1,024 MiB` cap).
pub const EGRESS_WARNING_NUMERATOR: u64 = 750;
/// Conserve threshold numerator over `1024` (`900 MiB` on a `1,024 MiB` cap).
pub const EGRESS_CONSERVE_NUMERATOR: u64 = 900;
/// Days before a 12-month free-tier anniversary when the dismissible notice activates.
pub const FREE_TIER_NOTICE_WINDOW_DAYS: i64 = 30;
/// Structured error code when background outbound traffic is paused by the egress conserve guard.
pub const E_EGRESS_CONSERVE_PAUSED: &str = "E_EGRESS_CONSERVE_PAUSED";
/// Structured error code when a `cloud.target_probe` / `cloud.target_connect` target is blocked by SSRF policy.
pub const E_CLOUD_TARGET_BLOCKED: &str = "E_CLOUD_TARGET_BLOCKED";
/// Structured error code when an HPKE-sealed envelope cannot yet be unsealed on this host.
pub const E_SEALED_ENVELOPE_UNAVAILABLE: &str = "E_SEALED_ENVELOPE_UNAVAILABLE";
/// Tag attached to the monthly egress warning `InboxNode`.
pub const CLOUD_EGRESS_WARNING_TAG: &str = "cloud_egress_warning";
/// Tag attached to the 30-day dismissible free-tier expiry `InboxNode`.
pub const CLOUD_FREE_TIER_EXPIRY_TAG: &str = "cloud_free_tier_expiry";

const MIB: u64 = 1024 * 1024;
const SECS_PER_DAY: i64 = 86_400;
const MAX_CLOUD_JSON_BYTES: u64 = 512 * 1024;
const MAX_CLOUD_PROBE_BYTES: usize = 64 * 1024;
const MAX_CLOUD_TARGET_URL_LEN: usize = 2048;
const DEFAULT_CLOUD_SETTINGS_ROUTE: &str = "settings/cloud";

/// Monthly outbound egress budget state (`specs/cloud.md` §2.4, `INV-CLOUD-03`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressState {
    #[default]
    Normal,
    Warning,
    Conserve,
}

/// Outbound traffic classification evaluated by [`evaluate_egress_guard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressTrafficClass {
    Interactive,
    Auth,
    Tailscale,
    UserInitiatedMigration,
    BackgroundBlobTransfer,
    VerboseTraceExport,
}

/// Result of checking an outbound operation against the monthly egress conserve guard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressGuardDecision {
    pub allowed: bool,
    pub state: EgressState,
    pub conserve_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_bytes: Option<u64>,
}

/// Computes `(warning_bytes, conserve_bytes, state)` for `(used_bytes, cap_bytes)`.
pub fn classify_egress(used_bytes: u64, cap_bytes: u64) -> (u64, u64, EgressState) {
    if cap_bytes == 0 {
        return (0, 0, EgressState::Normal);
    }
    let warn = ((u128::from(cap_bytes) * u128::from(EGRESS_WARNING_NUMERATOR)) / 1024) as u64;
    let conserve = ((u128::from(cap_bytes) * u128::from(EGRESS_CONSERVE_NUMERATOR)) / 1024) as u64;
    let state = if used_bytes >= conserve {
        EgressState::Conserve
    } else if used_bytes >= warn {
        EgressState::Warning
    } else {
        EgressState::Normal
    };
    (warn, conserve, state)
}

/// Evaluates the GCP 1 GB/month egress conserve guard (`specs/cloud.md` §2.4, `INV-CLOUD-03`).
///
/// When `conserve_enabled` and `state == Conserve`, pauses background non-essential outbound blob
/// transfers and verbose trace exports while keeping interactive Workbench, Tailscale, auth, and
/// user-initiated `imp state mirror` / `migrate` unblocked (emitting a warning when an outbound
/// migration exceeds remaining free egress or runs during `warning`/`conserve`).
pub fn evaluate_egress_guard(
    used_bytes: u64,
    cap_bytes: u64,
    conserve_enabled: bool,
    traffic_class: EgressTrafficClass,
    estimated_bytes: u64,
) -> EgressGuardDecision {
    let (_warn, _conserve, state) = classify_egress(used_bytes, cap_bytes);
    let conserve_active = conserve_enabled && state == EgressState::Conserve;
    let remaining_bytes = (cap_bytes > 0).then(|| cap_bytes.saturating_sub(used_bytes));
    let remaining_mib = remaining_bytes.map_or(0, |b| b / MIB);

    match traffic_class {
        EgressTrafficClass::BackgroundBlobTransfer | EgressTrafficClass::VerboseTraceExport
            if conserve_active =>
        {
            EgressGuardDecision {
                allowed: false,
                state,
                conserve_active,
                code: Some(E_EGRESS_CONSERVE_PAUSED.to_string()),
                warning: Some(format!(
                    "Background outbound transfer paused by monthly egress conserve guard ({remaining_mib} MiB free remaining; excess ~$0.08-$0.12/GB)."
                )),
                remaining_bytes,
            }
        }
        EgressTrafficClass::UserInitiatedMigration => {
            let warning = match remaining_bytes {
                Some(rem) if estimated_bytes > rem => Some(format!(
                    "Estimated outbound transfer ({} MiB) exceeds remaining monthly free egress ({remaining_mib} MiB; excess ~$0.08-$0.12/GB).",
                    estimated_bytes.div_ceil(MIB)
                )),
                Some(_) if state != EgressState::Normal => Some(format!(
                    "Monthly free egress is in {state:?} state ({remaining_mib} MiB remaining; excess ~$0.08-$0.12/GB)."
                )),
                _ => None,
            };
            EgressGuardDecision {
                allowed: true,
                state,
                conserve_active,
                code: None,
                warning,
                remaining_bytes,
            }
        }
        _ => EgressGuardDecision {
            allowed: true,
            state,
            conserve_active,
            code: None,
            warning: None,
            remaining_bytes,
        },
    }
}

/// Persistent `run/egress_meter.json` ledger (wire-compatible with `impromptu-health.service`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressMeter {
    pub schema_version: u32,
    pub billing_timezone: String,
    pub month: String,
    pub boot_id: String,
    pub iface: String,
    pub last_tx_bytes: u64,
    pub egress_used_bytes: u64,
    pub egress_cap_bytes: u64,
    pub egress_state: EgressState,
    pub updated_at_utc: String,
}

/// Single NIC `tx_bytes` sample fed into [`sample_egress_meter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressSample {
    pub now_unix_secs: i64,
    pub boot_id: String,
    pub iface: String,
    pub tx_bytes: u64,
    pub cap_bytes: u64,
}

/// Howard Hinnant proleptic Gregorian calendar conversions (1970-01-01 == day 0).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 30,
    }
}

fn nth_sunday_day(year: i64, month: u32, nth: i64) -> i64 {
    let first = days_from_civil(year, month, 1);
    let weekday = (first + 4).rem_euclid(7); // 0 = Sunday
    let to_sunday = (7 - weekday) % 7;
    first + to_sunday + (nth - 1) * 7
}

/// Returns the `YYYY-MM` billing month key in `America/Los_Angeles` (US PST/PDT rules).
pub fn america_los_angeles_month_key(unix_secs: i64) -> String {
    let (utc_year, _, _) = civil_from_days(unix_secs.div_euclid(SECS_PER_DAY));
    // 2nd Sunday of March 02:00 PST (10:00 UTC) .. 1st Sunday of November 02:00 PDT (09:00 UTC).
    let dst_start_utc = nth_sunday_day(utc_year, 3, 2) * SECS_PER_DAY + 10 * 3600;
    let dst_end_utc = nth_sunday_day(utc_year, 11, 1) * SECS_PER_DAY + 9 * 3600;
    let offset = if unix_secs >= dst_start_utc && unix_secs < dst_end_utc {
        -7 * 3600
    } else {
        -8 * 3600
    };
    let local_days = (unix_secs + offset).div_euclid(SECS_PER_DAY);
    let (y, m, _) = civil_from_days(local_days);
    format!("{y:04}-{m:02}")
}

/// Formats a Unix epoch timestamp (seconds) as canonical UTC RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_utc_rfc3339(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(SECS_PER_DAY);
    let tod = unix_secs.rem_euclid(SECS_PER_DAY);
    let (y, m, d) = civil_from_days(days);
    let hh = tod / 3600;
    let mm = (tod % 3600) / 60;
    let ss = tod % 60;
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

fn parse_ascii_digits<T: std::str::FromStr>(slice: &str) -> Option<T> {
    if slice.is_empty() || !slice.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    slice.parse().ok()
}

/// Parses an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`) into Unix seconds.
pub fn parse_rfc3339_unix_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if !s.is_ascii() || s.len() < 20 {
        return None;
    }
    let b = s.as_bytes();
    if b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year: i64 = parse_ascii_digits(&s[0..4])?;
    let month: u32 = parse_ascii_digits(&s[5..7])?;
    let day: u32 = parse_ascii_digits(&s[8..10])?;
    let hour: i64 = parse_ascii_digits(&s[11..13])?;
    let min: i64 = parse_ascii_digits(&s[14..16])?;
    let sec: i64 = parse_ascii_digits(&s[17..19])?;
    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest = &after_dot[digits..];
    }
    let tz_offset_secs = if rest == "Z" || rest == "z" {
        0i64
    } else if rest.len() == 6
        && matches!(rest.as_bytes()[0], b'+' | b'-')
        && rest.as_bytes()[3] == b':'
    {
        let sign = if rest.as_bytes()[0] == b'+' { 1i64 } else { -1i64 };
        let oh: i64 = parse_ascii_digits(&rest[1..3])?;
        let om: i64 = parse_ascii_digits(&rest[4..6])?;
        if !(0..=23).contains(&oh) || !(0..=59).contains(&om) {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };
    let days = days_from_civil(year, month, day);
    Some(days * SECS_PER_DAY + hour * 3600 + min * 60 + sec.min(59) - tz_offset_secs)
}

fn add_months_utc(unix_secs: i64, months: u32) -> i64 {
    let days = unix_secs.div_euclid(SECS_PER_DAY);
    let tod = unix_secs.rem_euclid(SECS_PER_DAY);
    let (y, m, d) = civil_from_days(days);
    let total_m = (i64::from(m) - 1) + i64::from(months);
    let ny = y + total_m.div_euclid(12);
    let nm = (total_m.rem_euclid(12) + 1) as u32;
    let nd = d.min(days_in_month(ny, nm));
    days_from_civil(ny, nm, nd) * SECS_PER_DAY + tod
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Advances the monthly egress ledger across reboots (`boot_id`), NIC swaps, counter wraps, and
/// `America/Los_Angeles` calendar-month rollovers (matching `impromptu-health.service`).
pub fn sample_egress_meter(prev: Option<&EgressMeter>, sample: EgressSample) -> EgressMeter {
    let month_key = america_los_angeles_month_key(sample.now_unix_secs);
    let used = match prev {
        None => sample.tx_bytes,
        Some(p) if p.month != month_key => 0,
        Some(p)
            if p.boot_id != sample.boot_id
                || p.iface != sample.iface
                || sample.tx_bytes < p.last_tx_bytes =>
        {
            p.egress_used_bytes.saturating_add(sample.tx_bytes)
        }
        Some(p) => p
            .egress_used_bytes
            .saturating_add(sample.tx_bytes - p.last_tx_bytes),
    };
    let (_warn, _conserve, egress_state) = classify_egress(used, sample.cap_bytes);
    EgressMeter {
        schema_version: CLOUD_HEALTH_SCHEMA_VERSION,
        billing_timezone: EGRESS_BILLING_TIMEZONE.to_string(),
        month: month_key,
        boot_id: sample.boot_id,
        iface: sample.iface,
        last_tx_bytes: sample.tx_bytes,
        egress_used_bytes: used,
        egress_cap_bytes: sample.cap_bytes,
        egress_state,
        updated_at_utc: format_utc_rfc3339(sample.now_unix_secs),
    }
}

fn read_bounded_non_symlink_json<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<Option<T>, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed stating '{}': {e}", path.display())),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "refusing non-regular or symlinked cloud state file '{}'",
            path.display()
        ));
    }
    if meta.len() > MAX_CLOUD_JSON_BYTES {
        return Err(format!(
            "cloud state file '{}' exceeds {MAX_CLOUD_JSON_BYTES} bytes",
            path.display()
        ));
    }
    let file = File::open(path).map_err(|e| format!("failed opening '{}': {e}", path.display()))?;
    let mut buf = Vec::new();
    file.take(MAX_CLOUD_JSON_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed reading '{}': {e}", path.display()))?;
    if buf.len() as u64 > MAX_CLOUD_JSON_BYTES {
        return Err(format!(
            "cloud state file '{}' exceeds {MAX_CLOUD_JSON_BYTES} bytes",
            path.display()
        ));
    }
    serde_json::from_slice(&buf)
        .map(Some)
        .map_err(|e| format!("invalid JSON in '{}': {e}", path.display()))
}

fn write_json_0600<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating '{}': {e}", parent.display()))?;
    }
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    write_file_atomic_mode(path, &bytes, true)
}

/// Reads `<run_dir>/egress_meter.json`, rejecting symlinks and malformed JSON.
pub fn read_egress_meter(run_dir: &Path) -> Result<Option<EgressMeter>, String> {
    read_bounded_non_symlink_json(&run_dir.join(EGRESS_METER_FILENAME))
}

/// Atomically writes `<run_dir>/egress_meter.json` with mode `0600`.
pub fn write_egress_meter(run_dir: &Path, meter: &EgressMeter) -> Result<(), String> {
    write_json_0600(&run_dir.join(EGRESS_METER_FILENAME), meter)
}

/// Reads an arbitrary bounded, non-symlink JSON state file under `run_dir` (e.g. `mirror_state.json`).
pub fn read_cloud_run_json(path: &Path) -> Result<Option<Value>, String> {
    read_bounded_non_symlink_json(path)
}

/// Persisted owner preferences for egress conserve mode and free-tier expiry dismissal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CloudPrefs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress_conserve_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_tier_notice_dismissed_at_utc: Option<String>,
}

/// Reads `<run_dir>/cloud_prefs.json` (returns defaults when absent).
pub fn read_cloud_prefs(run_dir: &Path) -> Result<CloudPrefs, String> {
    Ok(read_bounded_non_symlink_json(&run_dir.join(CLOUD_PREFS_FILENAME))?.unwrap_or_default())
}

/// Atomically updates `<run_dir>/cloud_prefs.json` (`0600`).
pub fn update_cloud_prefs(
    run_dir: &Path,
    egress_conserve_enabled: Option<bool>,
    dismiss_free_tier_notice: Option<bool>,
    now_unix_secs: Option<i64>,
) -> Result<CloudPrefs, String> {
    let mut prefs = read_cloud_prefs(run_dir)?;
    if let Some(enabled) = egress_conserve_enabled {
        prefs.egress_conserve_enabled = Some(enabled);
    }
    if let Some(dismiss) = dismiss_free_tier_notice {
        prefs.free_tier_notice_dismissed_at_utc = if dismiss {
            Some(format_utc_rfc3339(now_unix_secs.unwrap_or_else(current_unix_secs)))
        } else {
            None
        };
    }
    write_json_0600(&run_dir.join(CLOUD_PREFS_FILENAME), &prefs)?;
    Ok(prefs)
}

/// Credential-free PostgreSQL pool configuration projected from `[store.postgres]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostgresPoolSummary {
    pub schema: String,
    pub scope: String,
    pub max_connections: u32,
    pub statement_cache_capacity: u32,
    pub listen: bool,
}

/// 30-day dismissible free-tier expiry notice (`specs/cloud.md` §2.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreeTierExpiryNotice {
    pub expires_months: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployed_at_utc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_utc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_remaining: Option<i64>,
    pub notice_active: bool,
    pub dismissible: bool,
    pub dismissed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_at_utc: Option<String>,
    pub action_route: String,
}

impl Default for FreeTierExpiryNotice {
    fn default() -> Self {
        Self {
            expires_months: 0,
            deployed_at_utc: None,
            expires_at_utc: None,
            days_remaining: None,
            notice_active: false,
            dismissible: true,
            dismissed: false,
            dismissed_at_utc: None,
            action_route: DEFAULT_CLOUD_SETTINGS_ROUTE.to_string(),
        }
    }
}

/// Computes the 30-day dismissible free-tier expiry notice for a deployment.
pub fn compute_free_tier_expiry(
    expires_months: u32,
    deployed_at_utc: Option<&str>,
    dismissed_at_utc: Option<&str>,
    now_unix_secs: i64,
) -> FreeTierExpiryNotice {
    let dismissed = dismissed_at_utc.is_some();
    if expires_months == 0 {
        return FreeTierExpiryNotice {
            expires_months: 0,
            deployed_at_utc: deployed_at_utc.map(str::to_string),
            dismissed,
            dismissed_at_utc: dismissed_at_utc.map(str::to_string),
            ..FreeTierExpiryNotice::default()
        };
    }
    let Some(dep_raw) = deployed_at_utc.map(str::trim).filter(|s| !s.is_empty()) else {
        return FreeTierExpiryNotice {
            expires_months,
            dismissed,
            dismissed_at_utc: dismissed_at_utc.map(str::to_string),
            ..FreeTierExpiryNotice::default()
        };
    };
    let Some(dep_secs) = parse_rfc3339_unix_secs(dep_raw) else {
        return FreeTierExpiryNotice {
            expires_months,
            deployed_at_utc: Some(dep_raw.to_string()),
            dismissed,
            dismissed_at_utc: dismissed_at_utc.map(str::to_string),
            ..FreeTierExpiryNotice::default()
        };
    };
    let exp_secs = add_months_utc(dep_secs, expires_months);
    let delta = exp_secs - now_unix_secs;
    let days_remaining = if delta >= 0 {
        (delta + SECS_PER_DAY - 1) / SECS_PER_DAY
    } else {
        delta.div_euclid(SECS_PER_DAY)
    };
    let notice_active = !dismissed && delta <= FREE_TIER_NOTICE_WINDOW_DAYS * SECS_PER_DAY;
    FreeTierExpiryNotice {
        expires_months,
        deployed_at_utc: Some(dep_raw.to_string()),
        expires_at_utc: Some(format_utc_rfc3339(exp_secs)),
        days_remaining: Some(days_remaining),
        notice_active,
        dismissible: true,
        dismissed,
        dismissed_at_utc: dismissed_at_utc.map(str::to_string),
        action_route: DEFAULT_CLOUD_SETTINGS_ROUTE.to_string(),
    }
}

/// Canonical `system:cloud_health` snapshot (superset of `run/cloud_health.json` emitted by
/// `impromptu-health.service`, `specs/cloud.md` §2.4, §6.3, `INV-CLOUD-03`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudHealthSnapshot {
    pub schema_version: u32,
    pub sampled_at_utc: String,
    pub backend: String,
    pub cloud_provider: String,
    pub connect_mode: String,
    pub ingress_mode: String,
    pub postgres_mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub postgres_pool: Option<PostgresPoolSummary>,
    pub free_tier_expires_months: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployed_at_utc: Option<String>,
    pub free_tier_expiry: FreeTierExpiryNotice,
    pub mem_total_bytes: u64,
    pub mem_available_bytes: u64,
    pub mem_used_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_free_bytes: u64,
    pub swap_used_bytes: u64,
    pub zram_active: bool,
    pub swapfile_active: bool,
    pub disk_total_bytes: u64,
    pub disk_free_bytes: u64,
    pub disk_used_bytes: u64,
    pub egress_billing_timezone: String,
    pub egress_month: String,
    pub egress_used_bytes: u64,
    pub egress_cap_bytes: u64,
    pub egress_warning_bytes: u64,
    pub egress_conserve_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress_remaining_bytes: Option<u64>,
    pub egress_state: EgressState,
    pub egress_conserve_enabled: bool,
    pub egress_conserve_active: bool,
    pub reboot_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_backup_utc: Option<String>,
}

impl Default for CloudHealthSnapshot {
    fn default() -> Self {
        Self {
            schema_version: CLOUD_HEALTH_SCHEMA_VERSION,
            sampled_at_utc: String::new(),
            backend: "sqlite".to_string(),
            cloud_provider: "unknown".to_string(),
            connect_mode: "unknown".to_string(),
            ingress_mode: "unknown".to_string(),
            postgres_mode: "local".to_string(),
            postgres_pool: None,
            free_tier_expires_months: 0,
            deployed_at_utc: None,
            free_tier_expiry: FreeTierExpiryNotice::default(),
            mem_total_bytes: 0,
            mem_available_bytes: 0,
            mem_used_bytes: 0,
            swap_total_bytes: 0,
            swap_free_bytes: 0,
            swap_used_bytes: 0,
            zram_active: false,
            swapfile_active: false,
            disk_total_bytes: 0,
            disk_free_bytes: 0,
            disk_used_bytes: 0,
            egress_billing_timezone: EGRESS_BILLING_TIMEZONE.to_string(),
            egress_month: String::new(),
            egress_used_bytes: 0,
            egress_cap_bytes: 0,
            egress_warning_bytes: 0,
            egress_conserve_bytes: 0,
            egress_remaining_bytes: None,
            egress_state: EgressState::Normal,
            egress_conserve_enabled: false,
            egress_conserve_active: false,
            reboot_required: false,
            last_backup_utc: None,
        }
    }
}

impl CloudHealthSnapshot {
    /// Read-only topology summary exposed to authenticated non-Owner callers (`specs/cloud.md` §6.2–6.3).
    pub fn topology_summary(&self) -> Value {
        json!({
            "schema_version": self.schema_version,
            "full_metrics": false,
            "sampled_at_utc": self.sampled_at_utc,
            "backend": self.backend,
            "cloud_provider": self.cloud_provider,
            "connect_mode": self.connect_mode,
            "ingress_mode": self.ingress_mode,
            "postgres_mode": self.postgres_mode,
            "egress_state": self.egress_state,
            "egress_conserve_active": self.egress_conserve_active,
            "reboot_required": self.reboot_required,
        })
    }

    /// Evaluates the monthly egress conserve guard against this snapshot.
    pub fn check_egress(
        &self,
        traffic_class: EgressTrafficClass,
        estimated_bytes: u64,
    ) -> EgressGuardDecision {
        evaluate_egress_guard(
            self.egress_used_bytes,
            self.egress_cap_bytes,
            self.egress_conserve_enabled,
            traffic_class,
            estimated_bytes,
        )
    }
}

/// Inputs controlling [`collect_cloud_health`].
#[derive(Debug, Clone)]
pub struct CloudHealthCollectOpts {
    pub state_dir: PathBuf,
    pub config_path: Option<PathBuf>,
    pub proc_root: PathBuf,
    pub sys_net: PathBuf,
    pub reboot_flag: PathBuf,
    pub iface: Option<String>,
    pub cloud_provider: Option<String>,
    pub connect_mode: Option<String>,
    pub postgres_mode: Option<String>,
    pub egress_cap_bytes: Option<u64>,
    pub egress_conserve_enabled: Option<bool>,
    pub free_tier_expires_months: Option<u32>,
    pub deployed_at_utc: Option<String>,
    pub now_unix_secs: Option<i64>,
    /// When `true`, reads live NIC `tx_bytes` and updates `run/egress_meter.json`.
    pub sample_egress: bool,
    /// When `true`, atomically writes the resulting snapshot to `run/cloud_health.json`.
    pub persist_snapshot: bool,
}

impl CloudHealthCollectOpts {
    pub fn for_state_dir(state_dir: impl Into<PathBuf>, config_path: Option<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            config_path,
            proc_root: PathBuf::from("/proc"),
            sys_net: PathBuf::from("/sys/class/net"),
            reboot_flag: PathBuf::from("/var/run/reboot-required"),
            iface: None,
            cloud_provider: None,
            connect_mode: None,
            postgres_mode: None,
            egress_cap_bytes: None,
            egress_conserve_enabled: None,
            free_tier_expires_months: None,
            deployed_at_utc: None,
            now_unix_secs: None,
            sample_egress: false,
            persist_snapshot: false,
        }
    }
}

fn read_meminfo_bytes(proc_root: &Path) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    let Ok(text) = fs::read_to_string(proc_root.join("meminfo")) else {
        return out;
    };
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(key), Some(val)) = (parts.next(), parts.next()) {
            if let (Some(name), Ok(kib)) = (key.strip_suffix(':'), val.parse::<u64>()) {
                out.insert(name.to_string(), kib.saturating_mul(1024));
            }
        }
    }
    out
}

fn detect_primary_iface(proc_root: &Path, sys_net: &Path) -> String {
    if let Ok(route) = fs::read_to_string(proc_root.join("net/route")) {
        for line in route.lines().skip(1) {
            let mut cols = line.split_whitespace();
            if let (Some(iface), Some(dest)) = (cols.next(), cols.next()) {
                if dest == "00000000" && iface != "lo" && !iface.starts_with("tailscale") {
                    return iface.to_string();
                }
            }
        }
    }
    if let Ok(rd) = fs::read_dir(sys_net) {
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                (name != "lo"
                    && !name.starts_with("tailscale")
                    && e.path().join("statistics/tx_bytes").is_file())
                .then_some(name)
            })
            .collect();
        names.sort();
        if let Some(first) = names.into_iter().next() {
            return first;
        }
    }
    String::new()
}

#[cfg(unix)]
fn widen_u64<T: Into<u64>>(v: T) -> u64 {
    v.into()
}

fn read_disk_usage(path: &Path) -> (u64, u64) {
    #[cfg(unix)]
    {
        if let Ok(st) = nix::sys::statvfs::statvfs(path) {
            // `fsblkcnt_t` is `u32` on Darwin and `u64` on 64-bit Linux.
            let frsize = widen_u64(st.fragment_size());
            return (
                frsize.saturating_mul(widen_u64(st.blocks())),
                frsize.saturating_mul(widen_u64(st.blocks_available())),
            );
        }
    }
    let _ = path;
    (0, 0)
}

fn latest_backup_utc(backups_dir: &Path) -> Option<String> {
    let mut best: Option<i64> = None;
    for dir in [backups_dir.to_path_buf(), backups_dir.join("postgres")] {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name.ends_with(".lock") {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if !meta.file_type().is_file() {
                continue;
            }
            if let Ok(mtime) = meta.modified() {
                if let Ok(dur) = mtime.duration_since(UNIX_EPOCH) {
                    let secs = i64::try_from(dur.as_secs()).unwrap_or(i64::MAX);
                    best = Some(best.map_or(secs, |cur| cur.max(secs)));
                }
            }
        }
    }
    best.map(format_utc_rfc3339)
}

struct ConfigCloudHints {
    backend: Option<String>,
    postgres_pool: Option<PostgresPoolSummary>,
    tailscale_identity_auth: bool,
}

fn read_config_cloud_hints(config_path: Option<&Path>) -> Result<ConfigCloudHints, String> {
    let mut hints = ConfigCloudHints {
        backend: None,
        postgres_pool: None,
        tailscale_identity_auth: false,
    };
    let Some(path) = config_path else {
        return Ok(hints);
    };
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(hints),
        Err(e) => return Err(format!("failed reading '{}': {e}", path.display())),
    };
    let doc = parse_toml_str::<toml::Value>(&raw)
        .map_err(|e| format!("failed parsing '{}': {e}", path.display()))?;
    let Some(store) = doc.get("store") else {
        return Ok(hints);
    };
    hints.backend = store
        .get("backend")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(pg) = store.get("postgres") {
        hints.postgres_pool = Some(PostgresPoolSummary {
            schema: pg
                .get("schema")
                .and_then(toml::Value::as_str)
                .unwrap_or("public")
                .to_string(),
            scope: pg
                .get("scope")
                .and_then(toml::Value::as_str)
                .unwrap_or("default")
                .to_string(),
            max_connections: pg
                .get("max_connections")
                .and_then(toml::Value::as_integer)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(8),
            statement_cache_capacity: pg
                .get("statement_cache_capacity")
                .and_then(toml::Value::as_integer)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(64),
            listen: pg.get("listen").and_then(toml::Value::as_bool).unwrap_or(true),
        });
    }
    hints.tailscale_identity_auth = store
        .get("http")
        .and_then(|h| h.get("auth"))
        .and_then(|a| a.get("tailscale"))
        .and_then(|t| t.get("identity_auth"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    Ok(hints)
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Collects and normalizes a [`CloudHealthSnapshot`] from `run/cloud_health.json` (when present)
/// or live OS probes, overlays `run/egress_meter.json`, `run/cloud_prefs.json`, and credential-free
/// `[store]`/`[store.postgres]` config metadata, and optionally samples/persists egress & health.
pub fn collect_cloud_health(opts: &CloudHealthCollectOpts) -> Result<CloudHealthSnapshot, String> {
    let now_secs = opts.now_unix_secs.unwrap_or_else(current_unix_secs);
    let run_dir = opts.state_dir.join("run");
    let disk_snap: Option<CloudHealthSnapshot> =
        read_bounded_non_symlink_json(&run_dir.join(CLOUD_HEALTH_FILENAME))?;
    let prefs = read_cloud_prefs(&run_dir)?;
    let hints = read_config_cloud_hints(opts.config_path.as_deref())?;

    let mut snap = disk_snap.clone().unwrap_or_default();
    let sample_live = opts.sample_egress || disk_snap.is_none();

    if let Some(p) = opts
        .cloud_provider
        .clone()
        .or_else(|| env_non_empty("IMP_CLOUD_PROVIDER"))
    {
        snap.cloud_provider = p;
    }
    if let Some(m) = opts
        .connect_mode
        .clone()
        .or_else(|| env_non_empty("IMP_CONNECT_MODE"))
    {
        snap.connect_mode = m;
    } else if snap.connect_mode == "unknown" && hints.tailscale_identity_auth {
        snap.connect_mode = "tailscale".to_string();
    }
    snap.ingress_mode = match snap.connect_mode.as_str() {
        "tailscale" => "tailscale".to_string(),
        "pairing" => "auto_tls_pairing".to_string(),
        other if snap.ingress_mode == "unknown" => other.to_string(),
        _ => snap.ingress_mode.clone(),
    };
    if let Some(pm) = opts
        .postgres_mode
        .clone()
        .or_else(|| env_non_empty("IMP_POSTGRES_MODE"))
    {
        snap.postgres_mode = pm;
    }
    if let Some(b) = hints.backend {
        snap.backend = b;
    } else if hints.postgres_pool.is_some() || opts.state_dir.join("config/postgres.env").is_file() {
        snap.backend = "postgres".to_string();
    }
    if hints.postgres_pool.is_some() {
        snap.postgres_pool = hints.postgres_pool;
    }

    if let Some(months) = opts.free_tier_expires_months.or_else(|| {
        env_non_empty("IMP_FREE_TIER_EXPIRES_MONTHS").and_then(|s| s.parse::<u32>().ok())
    }) {
        snap.free_tier_expires_months = months;
    }
    if let Some(dep) = opts
        .deployed_at_utc
        .clone()
        .or_else(|| env_non_empty("IMP_DEPLOYED_AT_UTC"))
    {
        snap.deployed_at_utc = Some(dep);
    }

    if sample_live {
        snap.sampled_at_utc = format_utc_rfc3339(now_secs);
        let mem = read_meminfo_bytes(&opts.proc_root);
        snap.mem_total_bytes = mem.get("MemTotal").copied().unwrap_or(0);
        snap.mem_available_bytes = mem.get("MemAvailable").copied().unwrap_or(0);
        snap.swap_total_bytes = mem.get("SwapTotal").copied().unwrap_or(0);
        snap.swap_free_bytes = mem.get("SwapFree").copied().unwrap_or(0);
        let swaps_txt = fs::read_to_string(opts.proc_root.join("swaps")).unwrap_or_else(|_| String::new());
        snap.zram_active = swaps_txt.contains("/dev/zram0");
        snap.swapfile_active = swaps_txt.contains("/var/swap/impromptu.swap");
        let (disk_total, disk_free) = read_disk_usage(&opts.state_dir);
        snap.disk_total_bytes = disk_total;
        snap.disk_free_bytes = disk_free;
        snap.reboot_required = opts.reboot_flag.exists();
    } else if snap.sampled_at_utc.is_empty() {
        snap.sampled_at_utc = format_utc_rfc3339(now_secs);
    }

    if let Some(latest) = latest_backup_utc(&opts.state_dir.join("backups")) {
        snap.last_backup_utc = Some(latest);
    }

    let prev_meter = read_egress_meter(&run_dir)?;
    let env_cap = env_non_empty("IMP_EGRESS_CAP_MB")
        .and_then(|s| s.parse::<u64>().ok())
        .map(|mb| mb.saturating_mul(MIB));
    let cap_bytes = opts
        .egress_cap_bytes
        .or(env_cap)
        .or_else(|| prev_meter.as_ref().map(|m| m.egress_cap_bytes).filter(|&c| c > 0))
        .or_else(|| (snap.egress_cap_bytes > 0).then_some(snap.egress_cap_bytes))
        .unwrap_or_else(|| {
            if snap.cloud_provider == "gcp" {
                GCP_FREE_TIER_EGRESS_CAP_BYTES
            } else {
                0
            }
        });

    let active_meter = if opts.sample_egress {
        let boot_id = fs::read_to_string(opts.proc_root.join("sys/kernel/random/boot_id"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        let iface = opts
            .iface
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| detect_primary_iface(&opts.proc_root, &opts.sys_net));
        let tx_bytes = if iface.is_empty() {
            0
        } else {
            fs::read_to_string(opts.sys_net.join(&iface).join("statistics/tx_bytes"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0)
        };
        let next = sample_egress_meter(
            prev_meter.as_ref(),
            EgressSample {
                now_unix_secs: now_secs,
                boot_id,
                iface,
                tx_bytes,
                cap_bytes,
            },
        );
        write_egress_meter(&run_dir, &next)?;
        Some(next)
    } else {
        prev_meter
    };

    if let Some(meter) = active_meter {
        snap.egress_billing_timezone = meter.billing_timezone;
        snap.egress_month = meter.month;
        snap.egress_used_bytes = meter.egress_used_bytes;
        snap.egress_cap_bytes = cap_bytes;
    } else {
        snap.egress_billing_timezone = EGRESS_BILLING_TIMEZONE.to_string();
        if snap.egress_month.is_empty() {
            snap.egress_month = america_los_angeles_month_key(now_secs);
        }
        snap.egress_cap_bytes = cap_bytes;
    }

    let (warn_bytes, conserve_bytes, egress_state) =
        classify_egress(snap.egress_used_bytes, snap.egress_cap_bytes);
    snap.egress_warning_bytes = warn_bytes;
    snap.egress_conserve_bytes = conserve_bytes;
    snap.egress_state = egress_state;
    snap.egress_remaining_bytes =
        (snap.egress_cap_bytes > 0).then(|| snap.egress_cap_bytes.saturating_sub(snap.egress_used_bytes));

    let env_conserve =
        env_non_empty("IMP_EGRESS_CONSERVE").map(|s| s.eq_ignore_ascii_case("true"));
    let conserve_default = if disk_snap.is_some() {
        snap.egress_conserve_enabled
    } else {
        snap.cloud_provider == "gcp"
    };
    snap.egress_conserve_enabled = prefs
        .egress_conserve_enabled
        .or(opts.egress_conserve_enabled)
        .or(env_conserve)
        .unwrap_or(conserve_default);
    snap.egress_conserve_active =
        snap.egress_conserve_enabled && snap.egress_state == EgressState::Conserve;

    snap.mem_used_bytes = snap.mem_total_bytes.saturating_sub(snap.mem_available_bytes);
    snap.swap_used_bytes = snap.swap_total_bytes.saturating_sub(snap.swap_free_bytes);
    snap.disk_used_bytes = snap.disk_total_bytes.saturating_sub(snap.disk_free_bytes);
    snap.free_tier_expiry = compute_free_tier_expiry(
        snap.free_tier_expires_months,
        snap.deployed_at_utc.as_deref(),
        prefs.free_tier_notice_dismissed_at_utc.as_deref(),
        now_secs,
    );
    snap.schema_version = CLOUD_HEALTH_SCHEMA_VERSION;

    if opts.persist_snapshot {
        write_json_0600(&run_dir.join(CLOUD_HEALTH_FILENAME), &snap)?;
    }
    Ok(snap)
}

/// Outcome of [`sync_cloud_health_to_store`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudHealthSyncReport {
    pub updated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress_inbox_node_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiry_inbox_node_id: Option<String>,
}

fn emit_deduped_cloud_inbox_node(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    tag: &str,
    title: &str,
    extra: BTreeMap<String, Value>,
) -> Result<Option<String>, String> {
    if store
        .node_get(node_id)
        .map_err(|e| format!("read {node_id}: {e}"))?
        .is_some()
    {
        return Ok(None);
    }
    let mut inbox = InboxNode {
        inbox_kind: InboxItemKind::Digest,
        status: InboxItemStatus::Pending,
        attention_reason: AttentionReason::Triage,
        blocked_kind: tag.to_string(),
        payload: Default::default(),
    };
    inbox.payload.insert("title".into(), json!(title));
    inbox.payload.insert("dismissible".into(), json!(true));
    inbox
        .payload
        .insert("action_route".into(), json!(DEFAULT_CLOUD_SETTINGS_ROUTE));
    inbox
        .payload
        .insert("created_at".into(), json!(current_unix_secs() * 1000));
    for (k, v) in extra {
        inbox.payload.insert(k, v);
    }
    let body = inbox.to_body()?;
    let tags = vec![
        INBOX_NODE_KIND.to_string(),
        InboxItemStatus::Pending.status_tag().to_string(),
        AttentionReason::Triage.to_tag(),
        tag.to_string(),
    ];
    match store.commit_with_meta(
        &caller.principal,
        &[Precondition::NodeVersion {
            id: node_id.to_string(),
            expected: 0,
        }],
        &[CommitOp::PutNode {
            id: Some(node_id.to_string()),
            tags,
            owner: caller.principal.clone(),
            body,
        }],
        &CommitMeta::default(),
    ) {
        Ok(_) => Ok(Some(node_id.to_string())),
        Err(CommitError::PreconditionFailed(_)) => Ok(None),
        Err(e) => Err(format!("commit {node_id}: {e}")),
    }
}

fn sanitize_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .take(32)
        .collect()
}

/// Idempotently projects `snapshot` onto `system:cloud_health` and raises deduplicated,
/// dismissible `InboxNode`s for monthly egress `warning`/`conserve` and the 30-day free-tier
/// expiry window (`specs/cloud.md` §2.4–2.5, `INV-CLOUD-03`).
pub fn sync_cloud_health_to_store(
    store: &dyn StoreBackend,
    caller: &Caller,
    snapshot: &CloudHealthSnapshot,
) -> Result<CloudHealthSyncReport, String> {
    let body = serde_json::to_value(snapshot)
        .map_err(|e| format!("serialize CloudHealthSnapshot: {e}"))?;
    let expected_tags = vec![SYSTEM_CLOUD_HEALTH_TAG.to_string(), "system".to_string()];
    let mut updated = false;
    for attempt in 0..2 {
        let existing = store
            .node_get(SYSTEM_CLOUD_HEALTH_NODE_ID)
            .map_err(|e| format!("read {SYSTEM_CLOUD_HEALTH_NODE_ID}: {e}"))?;
        if let Some(ref node) = existing {
            let same_tags = node.tags.len() == expected_tags.len()
                && expected_tags.iter().all(|t| node.has_tag(t));
            if !node.deleted && node.body == body && same_tags {
                break;
            }
        }
        let expected_ver = existing.as_ref().map_or(0, |n| n.version);
        let owner = existing
            .as_ref()
            .filter(|n| !n.deleted)
            .map_or_else(|| caller.principal.clone(), |n| n.owner.clone());
        match store.commit_with_meta(
            &caller.principal,
            &[Precondition::NodeVersion {
                id: SYSTEM_CLOUD_HEALTH_NODE_ID.to_string(),
                expected: expected_ver,
            }],
            &[CommitOp::PutNode {
                id: Some(SYSTEM_CLOUD_HEALTH_NODE_ID.to_string()),
                tags: expected_tags.clone(),
                owner,
                body: body.clone(),
            }],
            &CommitMeta::default(),
        ) {
            Ok(_) => {
                updated = true;
                break;
            }
            Err(CommitError::PreconditionFailed(_)) if attempt == 0 => continue,
            Err(e) => return Err(format!("commit {SYSTEM_CLOUD_HEALTH_NODE_ID}: {e}")),
        }
    }

    let mut report = CloudHealthSyncReport {
        updated,
        ..CloudHealthSyncReport::default()
    };
    if snapshot.egress_cap_bytes > 0
        && matches!(snapshot.egress_state, EgressState::Warning | EgressState::Conserve)
    {
        let month_slug = if snapshot.egress_month.is_empty() {
            "current".to_string()
        } else {
            sanitize_slug(&snapshot.egress_month)
        };
        let node_id = format!("inbox_cloud_egress_{month_slug}");
        let rem_mib = snapshot
            .egress_cap_bytes
            .saturating_sub(snapshot.egress_used_bytes)
            / MIB;
        let extra = BTreeMap::from([
            ("egress_month".into(), json!(snapshot.egress_month)),
            ("egress_state".into(), json!(snapshot.egress_state)),
            ("egress_used_bytes".into(), json!(snapshot.egress_used_bytes)),
            ("egress_cap_bytes".into(), json!(snapshot.egress_cap_bytes)),
            ("egress_remaining_mib".into(), json!(rem_mib)),
            ("excess_rate_note".into(), json!("~$0.08-$0.12/GB")),
            ("conserve_active".into(), json!(snapshot.egress_conserve_active)),
        ]);
        report.egress_inbox_node_id = emit_deduped_cloud_inbox_node(
            store,
            caller,
            &node_id,
            CLOUD_EGRESS_WARNING_TAG,
            &format!(
                "Monthly free egress notice: {rem_mib} MiB remaining (excess ~$0.08-$0.12/GB)"
            ),
            extra,
        )?;
    }

    if snapshot.free_tier_expiry.notice_active {
        let exp_slug = snapshot
            .free_tier_expiry
            .expires_at_utc
            .as_deref()
            .map(|s| {
                let prefix: String = s.chars().take(10).collect();
                sanitize_slug(&prefix)
            })
            .unwrap_or_else(|| "upcoming".to_string());
        let node_id = format!("inbox_cloud_free_tier_expiry_{exp_slug}");
        let days = snapshot.free_tier_expiry.days_remaining.unwrap_or(0);
        let extra = BTreeMap::from([
            ("cloud_provider".into(), json!(snapshot.cloud_provider)),
            ("expires_at_utc".into(), json!(snapshot.free_tier_expiry.expires_at_utc)),
            ("days_remaining".into(), json!(days)),
        ]);
        report.expiry_inbox_node_id = emit_deduped_cloud_inbox_node(
            store,
            caller,
            &node_id,
            CLOUD_FREE_TIER_EXPIRY_TAG,
            &format!(
                "Free-tier anniversary in {days} day(s) — review Settings -> Cloud & Migration"
            ),
            extra,
        )?;
    }

    Ok(report)
}

/// Reads the persisted [`CloudHealthSnapshot`] from `system:cloud_health`, if present and live.
pub fn read_cloud_health_from_store(
    store: &dyn StoreBackend,
) -> Result<Option<CloudHealthSnapshot>, String> {
    let Some(node) = store
        .node_get(SYSTEM_CLOUD_HEALTH_NODE_ID)
        .map_err(|e| format!("read {SYSTEM_CLOUD_HEALTH_NODE_ID}: {e}"))?
    else {
        return Ok(None);
    };
    if node.deleted {
        return Ok(None);
    }
    serde_json::from_value(node.body)
        .map(Some)
        .map_err(|e| format!("invalid {SYSTEM_CLOUD_HEALTH_NODE_ID} body: {e}"))
}

/// Validates embedded `tools/deploy/cloud/manifest.json` before serving `cloud.launch_catalog`.
pub fn validate_cloud_launch_catalog(raw_json: &str) -> Result<Value, String> {
    let doc: Value = serde_json::from_str(raw_json)
        .map_err(|e| format!("invalid cloud launch manifest JSON: {e}"))?;
    if doc.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Err("cloud launch manifest schema_version must be 1".into());
    }
    let tag = doc
        .get("release_tag")
        .and_then(Value::as_str)
        .ok_or_else(|| "cloud launch manifest missing release_tag".to_string())?;
    super::catalog::validate_release_tag(tag)?;
    let base_url = doc
        .get("release_base_url")
        .and_then(Value::as_str)
        .ok_or_else(|| "cloud launch manifest missing release_base_url".to_string())?;
    super::catalog::validate_release_base_url(base_url, false)?;
    if doc
        .get("signing")
        .and_then(|s| s.get("algorithm"))
        .and_then(Value::as_str)
        != Some("ed25519")
    {
        return Err("cloud launch manifest signing.algorithm must be 'ed25519'".into());
    }
    let providers = doc
        .get("providers")
        .and_then(Value::as_object)
        .ok_or_else(|| "cloud launch manifest missing providers object".to_string())?;
    for required in ["aws", "gcp", "azure"] {
        if !providers.contains_key(required) {
            return Err(format!("cloud launch manifest missing provider '{required}'"));
        }
    }
    let modes = doc
        .get("connect_modes")
        .and_then(Value::as_array)
        .ok_or_else(|| "cloud launch manifest missing connect_modes array".to_string())?;
    if modes.is_empty() {
        return Err("cloud launch manifest connect_modes must be non-empty".into());
    }
    Ok(doc)
}

fn is_tailscale_cgnat_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    // 100.64.0.0/10, excluding Quad100 (100.100.100.100) and cloud IMDS (100.100.100.200).
    o[0] == 100
        && (64..=127).contains(&o[1])
        && o != [100, 100, 100, 100]
        && o != [100, 100, 100, 200]
}

fn is_tailscale_ula_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    // fd7a:115c:a1e0::/48, excluding Tailscale IPv6 MagicDNS/Quad100 (fd7a:115c:a1e0::53).
    s[0] == 0xfd7a
        && s[1] == 0x115c
        && s[2] == 0xa1e0
        && s != [0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 0x0053]
}

fn is_allowed_cloud_target_v4(ip: Ipv4Addr) -> bool {
    if is_tailscale_cgnat_v4(ip) {
        return true;
    }
    let o = ip.octets();
    if ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast()
        || o[0] == 0
        || (o[0] == 100 && (64..=127).contains(&o[1]))
        || o == [168, 63, 129, 16] // Azure WireServer
        || (o[0] == 192 && o[1] == 0 && (o[2] == 0 || o[2] == 2))
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || o[0] >= 240
    {
        return false;
    }
    true
}

/// Returns `true` when `ip` is permitted for `cloud.target_probe` / `cloud.target_connect`:
/// blocks RFC1918, loopback, link-local, IMDS, Azure WireServer, multicast, reserved, and ULA
/// **except** Tailscale CGNAT `100.64.0.0/10` (minus Quad100/IMDS) and ULA `fd7a:115c:a1e0::/48`
/// (`specs/cloud.md` §6.3).
pub fn is_allowed_cloud_target_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_allowed_cloud_target_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_allowed_cloud_target_v4(mapped);
            }
            if is_tailscale_ula_v6(v6) {
                return true;
            }
            let s = v6.segments();
            if v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
                || (s[0] & 0xfe00) == 0xfc00 // ULA fc00::/7 (includes fd00:ec2::254 IMDS)
                || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
                || (s[0] == 0x0064 && s[1] == 0xff9b) // NAT64
                || (s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0)
            {
                return false;
            }
            true
        }
    }
}

fn is_blocked_cloud_target_hostname(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty()
        || h == "localhost"
        || h == "metadata"
        || h == "metadata.azure.com"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".localdomain")
        || h.ends_with(".internal")
        || h.ends_with(".goog")
        || h.ends_with(".corp")
    {
        return true;
    }
    if let Ok(ip) = h.trim_matches(|c| c == '[' || c == ']').parse::<IpAddr>() {
        return !is_allowed_cloud_target_ip(ip);
    }
    !h.contains('.')
}

/// Validates a strict-HTTPS, SSRF-guarded cloud target base URL (no credentials, query, or fragment).
pub fn validate_cloud_target_url(raw: &str) -> Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_CLOUD_TARGET_URL_LEN
        || trimmed.contains('\\')
        || trimmed.bytes().any(|b| !(0x21..=0x7e).contains(&b))
    {
        return Err(format!(
            "{E_CLOUD_TARGET_BLOCKED}: target URL must be 1..={MAX_CLOUD_TARGET_URL_LEN} visible ASCII bytes without backslashes"
        ));
    }
    let url = reqwest::Url::parse(trimmed)
        .map_err(|_| format!("{E_CLOUD_TARGET_BLOCKED}: malformed target URL"))?;
    if url.scheme() != "https" {
        return Err(format!(
            "{E_CLOUD_TARGET_BLOCKED}: target URL must use strict https://"
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!(
            "{E_CLOUD_TARGET_BLOCKED}: target URL must not contain embedded credentials"
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(format!(
            "{E_CLOUD_TARGET_BLOCKED}: target URL must not contain query parameters or fragments"
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| format!("{E_CLOUD_TARGET_BLOCKED}: target URL is missing a host"))?;
    if url.port_or_known_default().is_none_or(|p| p == 0) {
        return Err(format!("{E_CLOUD_TARGET_BLOCKED}: target URL port must be non-zero"));
    }
    if is_blocked_cloud_target_hostname(host) {
        return Err(format!(
            "{E_CLOUD_TARGET_BLOCKED}: target host is blocked by SSRF policy"
        ));
    }
    Ok(url)
}

/// Structured result of `cloud.target_probe` (`GET /readyz` + `GET /.well-known/impromptu`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudTargetProbeReport {
    pub target_url: String,
    pub ready: bool,
    pub readyz_status: u16,
    pub hello_status: u16,
    pub store_ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_uid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
}

async fn build_pinned_cloud_target_client(
    url: &reqwest::Url,
    timeout: Duration,
) -> Result<(reqwest::Client, String), String> {
    let host = url
        .host_str()
        .ok_or_else(|| format!("{E_CLOUD_TARGET_BLOCKED}: missing host"))?
        .trim_matches(|c| c == '[' || c == ']');
    let port = url.port_or_known_default().unwrap_or(443);
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(timeout.min(Duration::from_secs(5)))
        .timeout(timeout);
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !is_allowed_cloud_target_ip(ip) {
            return Err(format!(
                "{E_CLOUD_TARGET_BLOCKED}: target IP is blocked by SSRF policy"
            ));
        }
    } else {
        let dns_timeout = timeout.min(Duration::from_secs(5));
        let resolved: Vec<SocketAddr> =
            tokio::time::timeout(dns_timeout, tokio::net::lookup_host((host, port)))
                .await
                .map_err(|_| "timed out resolving cloud target host".to_string())?
                .map_err(|e| format!("failed resolving cloud target host: {e}"))?
                .collect();
        if resolved.is_empty() {
            return Err("cloud target host resolved to zero addresses".into());
        }
        if resolved.iter().any(|sa| !is_allowed_cloud_target_ip(sa.ip())) {
            return Err(format!(
                "{E_CLOUD_TARGET_BLOCKED}: target host resolved to a blocked IP address"
            ));
        }
        builder = builder.resolve_to_addrs(host, &resolved);
    }
    let client = builder
        .build()
        .map_err(|e| format!("failed building cloud target HTTP client: {e}"))?;
    let base = url.as_str().trim_end_matches('/').to_string();
    Ok((client, base))
}

async fn probe_cloud_target_with_client(
    client: &reqwest::Client,
    base: &str,
) -> Result<CloudTargetProbeReport, String> {
    let readyz_resp = client
        .get(format!("{base}/readyz"))
        .send()
        .await
        .map_err(|e| format!("target /readyz probe failed: {e}"))?;
    let readyz_status = readyz_resp.status().as_u16();
    let readyz_bytes = super::catalog::read_bounded_bytes(readyz_resp, MAX_CLOUD_PROBE_BYTES).await?;
    let readyz_json: Value = serde_json::from_slice(&readyz_bytes).unwrap_or(Value::Null);

    let hello_resp = client
        .get(format!("{base}/.well-known/impromptu"))
        .send()
        .await
        .map_err(|e| format!("target /.well-known/impromptu probe failed: {e}"))?;
    let hello_status = hello_resp.status().as_u16();
    let hello_bytes = super::catalog::read_bounded_bytes(hello_resp, MAX_CLOUD_PROBE_BYTES).await?;
    let hello_json: Value = serde_json::from_slice(&hello_bytes).unwrap_or(Value::Null);

    let store_ok = readyz_json
        .get("store_ok")
        .and_then(Value::as_bool)
        .unwrap_or(readyz_status == 200);
    let pick_str = |a: &Value, b: &Value, key: &str| -> Option<String> {
        a.get(key)
            .or_else(|| b.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .map(str::to_string)
    };
    Ok(CloudTargetProbeReport {
        target_url: base.to_string(),
        ready: readyz_status == 200 && store_ok,
        readyz_status,
        hello_status,
        store_ok,
        store_uid: pick_str(&readyz_json, &hello_json, "store_uid"),
        instance_id: pick_str(&hello_json, &readyz_json, "instance_id"),
        protocol_version: hello_json.get("protocol_version").and_then(Value::as_u64),
        version: pick_str(&hello_json, &readyz_json, "version"),
        boot_id: pick_str(&readyz_json, &hello_json, "boot_id"),
    })
}

/// Executes a strict-HTTPS, DNS-pinned, zero-redirect, SSRF-guarded probe of `raw_url`'s
/// `/readyz` and `/.well-known/impromptu` endpoints (`specs/cloud.md` §6.3).
pub async fn probe_cloud_target(
    raw_url: &str,
    timeout: Duration,
) -> Result<CloudTargetProbeReport, String> {
    let url = validate_cloud_target_url(raw_url)?;
    let (client, base) = build_pinned_cloud_target_client(&url, timeout).await?;
    probe_cloud_target_with_client(&client, &base).await
}

/// Credential-free record persisted in `0600` `run/cloud_targets.json` after `cloud.target_connect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedCloudTarget {
    pub target_url: String,
    pub instance_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_uid: Option<String>,
    pub secret_key: String,
    pub connected_at_utc: String,
}

/// Request payload for [`connect_cloud_target`] (secrets wrapped in `Zeroizing`, never echoed).
pub struct CloudTargetConnectRequest {
    pub target_url: String,
    pub pairing_token: Option<Zeroizing<String>>,
    pub bearer_token: Option<Zeroizing<String>>,
    pub expected_instance_id: Option<String>,
    pub expected_store_uid: Option<String>,
    pub label: Option<String>,
}

/// Structured error code when `cloud.target_connect` lacks a valid single credential input.
pub const E_CLOUD_TARGET_INVALID_INPUT: &str = "E_CLOUD_TARGET_INVALID_INPUT";

enum ConnectCredential {
    Bearer(Zeroizing<String>),
    Pairing(Zeroizing<String>),
}

fn validate_connect_credential(
    bearer_token: Option<Zeroizing<String>>,
    pairing_token: Option<Zeroizing<String>>,
) -> Result<ConnectCredential, String> {
    match (bearer_token, pairing_token) {
        (Some(b), None) if !b.trim().is_empty() => {
            Ok(ConnectCredential::Bearer(Zeroizing::new(b.trim().to_string())))
        }
        (None, Some(p)) if !p.trim().is_empty() => {
            Ok(ConnectCredential::Pairing(Zeroizing::new(p.trim().to_string())))
        }
        _ => Err(format!(
            "{E_CLOUD_TARGET_INVALID_INPUT}: provide exactly one of pairing_token or bearer_token (non-empty)"
        )),
    }
}

fn build_loopback_http_cloud_client(
    raw: &str,
    timeout: Duration,
) -> Result<Option<(reqwest::Client, String)>, String> {
    let trimmed = raw.trim();
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return Ok(None);
    };
    if url.scheme() != "http" {
        return Ok(None);
    }
    let Some(host) = url.host_str() else {
        return Ok(None);
    };
    let is_loopback_ip = host
        .trim_matches(|c| c == '[' || c == ']')
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback());
    if !is_loopback_ip {
        return Ok(None);
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(format!(
            "{E_CLOUD_TARGET_BLOCKED}: target URL must not contain userinfo, query, or fragment"
        ));
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(timeout.min(Duration::from_secs(5)))
        .timeout(timeout)
        .build()
        .map_err(|e| format!("failed building loopback cloud target HTTP client: {e}"))?;
    Ok(Some((client, url.as_str().trim_end_matches('/').to_string())))
}

/// Probes a strict-HTTPS SSRF-guarded cloud target, optionally redeems a one-time pairing token
/// via `POST /api/auth/pair/exchange` (or accepts an explicit Bearer token over HTTPS), pins
/// `instance_id` + `store_uid`, and saves the Bearer token in `0600` [`SecretStore`] at `state_dir`.
pub async fn connect_cloud_target(
    state_dir: &Path,
    req: CloudTargetConnectRequest,
    timeout: Duration,
) -> Result<PinnedCloudTarget, String> {
    connect_cloud_target_with_options(state_dir, req, timeout, false).await
}

/// Variant of [`connect_cloud_target`] that optionally permits literal loopback `http://`
/// (`127.0.0.1` / `[::1]`) for hermetic integration tests.
pub async fn connect_cloud_target_with_options(
    state_dir: &Path,
    req: CloudTargetConnectRequest,
    timeout: Duration,
    allow_loopback_http: bool,
) -> Result<PinnedCloudTarget, String> {
    let credential = validate_connect_credential(req.bearer_token, req.pairing_token)?;
    let (client, base) = if allow_loopback_http {
        if let Some(pair) = build_loopback_http_cloud_client(&req.target_url, timeout)? {
            pair
        } else {
            let url = validate_cloud_target_url(&req.target_url)?;
            build_pinned_cloud_target_client(&url, timeout).await?
        }
    } else {
        let url = validate_cloud_target_url(&req.target_url)?;
        build_pinned_cloud_target_client(&url, timeout).await?
    };
    let probe = probe_cloud_target_with_client(&client, &base).await?;
    if !probe.ready {
        return Err(format!(
            "cloud target is not ready (readyz HTTP {}, store_ok={})",
            probe.readyz_status, probe.store_ok
        ));
    }
    let instance_id = probe
        .instance_id
        .clone()
        .ok_or_else(|| "cloud target did not advertise instance_id".to_string())?;
    if let Some(ref exp) = req.expected_instance_id {
        if exp.trim() != instance_id {
            return Err("cloud target instance_id does not match expected pin".into());
        }
    }
    if let Some(ref exp_uid) = req.expected_store_uid {
        if probe.store_uid.as_deref() != Some(exp_uid.trim()) {
            return Err("cloud target store_uid does not match expected pin".into());
        }
    }

    let token: Zeroizing<String> = match credential {
        ConnectCredential::Bearer(b) => b,
        ConnectCredential::Pairing(pair) => {
            let label = req
                .label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 64)
                .unwrap_or("impromptu-cloud-connect");
            let resp = client
                .post(format!("{base}/api/auth/pair/exchange"))
                .json(&json!({ "code": pair.as_str(), "device_label": label }))
                .send()
                .await
                .map_err(|_| "cloud target pairing request failed".to_string())?;
            let status = resp.status();
            let bytes =
                super::catalog::read_bounded_bytes(resp, MAX_CLOUD_PROBE_BYTES).await?;
            if !status.is_success() {
                return Err(format!(
                    "cloud target pairing rejected with HTTP {}",
                    status.as_u16()
                ));
            }
            let body: Value = serde_json::from_slice(&bytes)
                .map_err(|_| "cloud target pairing returned invalid JSON".to_string())?;
            let returned_instance_id = body
                .get("instance_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "cloud target pairing response did not include instance_id".to_string()
                })?;
            if returned_instance_id != instance_id {
                return Err(
                    "cloud target pairing response instance_id does not match pinned instance_id"
                        .into(),
                );
            }
            let raw_tok = body
                .get("access_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "cloud target pairing response did not include access_token".to_string()
                })?;
            Zeroizing::new(raw_tok.to_string())
        }
    };

    let digest = hex::encode(Sha256::digest(format!("{base}\0{instance_id}").as_bytes()));
    let secret_key = format!("CLOUD_TARGET_TOKEN_{}", digest[..16].to_ascii_uppercase());
    let secrets = SecretStore::default_host_in(state_dir.to_path_buf());
    secrets.set_secret(
        &secret_key,
        token.as_str(),
        SetSecretOptions::global(None, BTreeSet::new()),
    )?;

    let pinned = PinnedCloudTarget {
        target_url: base.clone(),
        instance_id,
        store_uid: probe.store_uid,
        secret_key,
        connected_at_utc: format_utc_rfc3339(current_unix_secs()),
    };
    let targets_path = state_dir.join("run").join(CLOUD_TARGETS_FILENAME);
    let mut targets: BTreeMap<String, PinnedCloudTarget> =
        read_bounded_non_symlink_json(&targets_path)?.unwrap_or_default();
    targets.insert(base, pinned.clone());
    write_json_0600(&targets_path, &targets)?;
    Ok(pinned)
}

#[cfg(test)]
mod tests {
    use super::describe_lock_holder;
    use std::fs;

    #[test]
    fn describe_lock_holder_reports_missing_empty_and_unreadable_explicitly() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing.lock");
        assert_eq!(describe_lock_holder(&missing), "none (lock file missing)");

        let empty = tmp.path().join("empty.lock");
        fs::write(&empty, "   \n").unwrap();
        assert_eq!(describe_lock_holder(&empty), "empty");

        let held = tmp.path().join("held.lock");
        fs::write(&held, "sync-worker pid=42\n").unwrap();
        assert_eq!(describe_lock_holder(&held), "sync-worker pid=42");

        let corrupt = tmp.path().join("corrupt.lock");
        fs::write(&corrupt, [0xff, 0xfe]).unwrap();
        let desc = describe_lock_holder(&corrupt);
        assert!(desc.starts_with("unreadable ("), "unexpected holder desc: {desc}");
    }

    #[test]
    fn parse_rfc3339_rejects_non_ascii_and_signed_fields_without_panicking() {
        use super::parse_rfc3339_unix_secs;
        assert_eq!(parse_rfc3339_unix_secs("2026-12-26T19:30:00Z"), Some(1_798_313_400));
        assert_eq!(
            parse_rfc3339_unix_secs("2026-12-26T11:30:00.500-08:00"),
            Some(1_798_313_400)
        );
        for bad in [
            "2026-01-01T00:00:0éZ",
            "2026-01-01T00:00:00é",
            "+026-01-01T00:00:00Z",
            "-001-01-01T00:00:00Z",
            "2026-+1-01T00:00:00Z",
            "2026-01-01T+0:00:00Z",
            "2026-01-01T00:00:00++1:00",
            "2026-01-01T00:00:00+01:-0",
            "2026-01-01T00:00:00.Z",
        ] {
            assert_eq!(parse_rfc3339_unix_secs(bad), None, "must reject {bad:?}");
        }
    }

    #[test]
    fn widen_u64_and_config_hints_and_tailscale_ipv6_quad100() {
        #[cfg(unix)]
        {
            // Mirrors Darwin `fsblkcnt_t` (`u32`) alongside 64-bit `fragment_size` (`u64`).
            let frsize = super::widen_u64(4096_u64);
            let blocks = super::widen_u64(u32::MAX);
            assert_eq!(frsize.saturating_mul(blocks), 4096_u64 * u64::from(u32::MAX));
        }

        assert!(super::is_allowed_cloud_target_ip(
            "fd7a:115c:a1e0::1".parse().unwrap()
        ));
        assert!(!super::is_allowed_cloud_target_ip(
            "fd7a:115c:a1e0::53".parse().unwrap()
        ));

        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing.toml");
        assert!(super::read_config_cloud_hints(Some(&missing)).is_ok());
        let bad = tmp.path().join("bad.toml");
        fs::write(&bad, "[store\nbackend = ").unwrap();
        assert!(super::read_config_cloud_hints(Some(&bad)).is_err());
    }
}
