use super::{BinaryStamp, EXEC_MAGIC};
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use serde::Serialize;
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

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
    impromptu_host::config::state_dir()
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
}
