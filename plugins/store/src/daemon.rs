//! Shared `impromptu-store` Unix-socket daemon discovery, PID/lock path resolution, and
//! top-level `open_store_path` / `open_store_target` entrypoints.

use crate::adapter::{
    is_memory_target, is_remote_store_target, redact_store_uri, StoreBackendKind,
};
use crate::rpc_backend::{RpcStoreOpener, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV};
use crate::store::{Store, StoreOpener, StoreTarget};
use impromptu_core::config::{opt_trimmed, resolve_path};
use impromptu_core::child::ChildProcessGroup;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Environment variable carrying path-separated store-scoped plugin manifest roots
/// forwarded to a shared `store` daemon.
pub const STORE_PLUGIN_ROOTS_ENV: &str = "IMP_STORE_PLUGIN_ROOTS";
/// Legacy config-path environment variable forwarded to shared `store` daemons.
pub const STORE_LEGACY_CONFIG_ENV: &str = "IMP_CONFIG";

pub(crate) fn active_shared_sockets() -> &'static Mutex<HashSet<PathBuf>> {
    static SOCKETS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    SOCKETS.get_or_init(|| Mutex::new(HashSet::new()))
}

pub(crate) fn active_shared_socket_for_db(db_path: &Path) -> Option<PathBuf> {
    let sock = resolve_shared_store_socket_path(db_path);
    if let Ok(guard) = active_shared_sockets().lock() {
        if guard.contains(&sock) {
            return Some(sock);
        }
    }
    #[cfg(unix)]
    if sock.exists() && std::os::unix::net::UnixStream::connect(&sock).is_ok() {
        return Some(sock);
    }
    None
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Returns a canonicalized filesystem path string for local SQLite stores, or a
/// password-redacted URI string for remote store targets (safe for discovery JSON and logs).
pub fn canonical_store_path_str(store_path: &Path) -> String {
    let raw = store_path.to_string_lossy();
    if is_memory_target(&raw) {
        return raw.into_owned();
    }
    if is_remote_store_target(&raw) {
        return redact_store_uri(&raw);
    }
    let abs = match (store_path.parent(), store_path.file_name()) {
        (Some(parent), Some(name)) => {
            let dir = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
            std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()).join(name)
        }
        _ => store_path.to_path_buf(),
    };
    abs.to_string_lossy().into_owned()
}

/// Computes a `sun_path`-safe Unix domain socket path for a SQLite store path (or hashes remote
/// store URIs after password redaction so credentials never appear in socket paths).
pub fn resolve_shared_store_socket_path(db_path: &Path) -> PathBuf {
    let abs = canonical_store_path_str(db_path);
    if !is_remote_store_target(&abs) {
        let direct = PathBuf::from(format!("{abs}.sock"));
        if direct.as_os_str().len() <= 96 {
            return direct;
        }
    }
    let hash = fnv1a_64(abs.as_bytes());
    std::env::temp_dir().join(format!("imp-store-{hash:016x}.sock"))
}

/// Computes the per-store UI peer discovery descriptor path (`<store_path>.ui.json`).
pub fn resolve_ui_discovery_path(store_path: &Path) -> PathBuf {
    let abs = canonical_store_path_str(store_path);
    if is_remote_store_target(&abs) {
        let hash = fnv1a_64(abs.as_bytes());
        return std::env::temp_dir().join(format!("imp-ui-{hash:016x}.json"));
    }
    let abs_path = Path::new(&abs);
    let name_len = abs_path.file_name().map_or(0, |s| s.to_string_lossy().len());
    if name_len <= 220 {
        return PathBuf::from(format!("{abs}.ui.json"));
    }
    let hash = fnv1a_64(abs.as_bytes());
    abs_path.parent().unwrap_or_else(|| Path::new(".")).join(format!("imp-ui-{hash:016x}.json"))
}

/// Resolves a local sidecar file path (for example `traces.db`) adjacent to a
/// file-backed Store path. Remote store URIs are never treated as relative
/// filesystem paths; instead they map to
/// `<state_dir>/remote-stores/<fnv1a64(redacted_uri)>/<filename>` (honoring
/// `IMP_STATE_DIR` before [`impromptu_core::config::state_dir`]) so embedded
/// credentials never appear on disk and paths stay stable across password
/// rotation.
pub fn resolve_store_sidecar_path(store_path: &Path, filename: &str) -> PathBuf {
    let raw = store_path.to_string_lossy();
    let trimmed = raw.trim();
    if is_remote_store_target(trimmed) {
        let redacted = redact_store_uri(trimmed);
        let hash = fnv1a_64(redacted.as_bytes());
        let base = std::env::var("IMP_STATE_DIR")
            .ok()
            .and_then(|v| opt_trimmed(Some(&v)))
            .map(PathBuf::from)
            .unwrap_or_else(impromptu_core::config::state_dir);
        return base.join("remote-stores").join(format!("{hash:016x}")).join(filename);
    }
    impromptu_core::config::sibling_db_path_for_store(store_path, filename)
}

/// Computes the PID sidecar path for a shared store Unix socket.
pub fn resolve_shared_store_pid_path(socket_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.pid", socket_path.to_string_lossy()))
}

/// Computes the advisory `flock` lock path for serializing shared store daemon startup.
pub fn resolve_shared_store_lock_path(socket_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.lock", socket_path.to_string_lossy()))
}

/// Live `impromptu-store` daemon endpoint discovered or spawned via [`ensure_store_daemon`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorePeerEndpoint {
    pub socket_path: PathBuf,
    pub pid: Option<u32>,
    pub spawned: bool,
}

fn read_pid_file(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok().and_then(|s| s.trim().parse::<u32>().ok())
}

fn write_pid_file_0600(path: &Path, pid: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, format!("{pid}\n").as_bytes()));
    }
    #[cfg(not(unix))]
    let _ = std::fs::write(path, format!("{pid}\n"));
}

type DaemonCommand = (PathBuf, Vec<String>);

fn store_daemon_command_slot() -> &'static Mutex<Option<DaemonCommand>> {
    static SLOT: OnceLock<Mutex<Option<DaemonCommand>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

pub(crate) fn registered_store_daemon_command() -> Option<DaemonCommand> {
    store_daemon_command_slot().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Registers the host executable and subcommand prefix (e.g. `(<current_exe>, ["store"])`) used
/// by [`ensure_store_daemon`] when no explicit `store_bin`, `IMP_STORE_BIN`, or `[plugins.store]`
/// external command override is configured.
pub fn register_store_daemon_command(program: PathBuf, args: Vec<String>) {
    let mut guard = store_daemon_command_slot().lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some((program, args));
}

#[cfg(unix)]
fn resolve_store_listen_cmd(
    store_bin: Option<&Path>,
    cfg_path: Option<&Path>,
    socket_path: &Path,
) -> Result<(PathBuf, Vec<String>), String> {
    let mut opener = RpcStoreOpener::from_config_path(cfg_path)?;
    if let Some(bin) = store_bin {
        opener = opener.with_store_bin(bin);
    }
    let registered = if opener.has_explicit_plugin_cmd(&StoreBackendKind::Sqlite) {
        None
    } else {
        registered_store_daemon_command()
    };
    let (program, mut args) = match registered {
        Some(cmd) => cmd,
        None => opener
            .resolve_plugin_cmd(&StoreBackendKind::Sqlite)
            .ok_or_else(|| "cannot resolve impromptu-store binary".to_string())?,
    };
    args.push("--listen".into());
    args.push(socket_path.to_string_lossy().into_owned());
    Ok((program, args))
}

/// Ensures a shared `impromptu-store --listen <socket_path>` peer daemon is running, reusing an
/// existing live daemon (without taking ownership) or spawning a new parent-bound one serialized
/// under `<socket_path>.lock` that exits cleanly when the spawning parent process terminates.
#[cfg(unix)]
pub fn ensure_store_daemon(
    store_bin: Option<&Path>,
    cfg_path: Option<&Path>,
    socket_path: &Path,
) -> Result<StorePeerEndpoint, String> {
    ensure_store_daemon_with_roots(store_bin, cfg_path, socket_path, &[])
}

#[cfg(unix)]
pub fn ensure_store_daemon_with_roots(
    store_bin: Option<&Path>,
    cfg_path: Option<&Path>,
    socket_path: &Path,
    store_plugin_roots: &[PathBuf],
) -> Result<StorePeerEndpoint, String> {
    ensure_store_daemon_for_target(store_bin, cfg_path, socket_path, None, store_plugin_roots)
}

#[cfg(unix)]
pub fn ensure_store_daemon_for_target(
    store_bin: Option<&Path>,
    cfg_path: Option<&Path>,
    socket_path: &Path,
    store_target: Option<&Path>,
    store_plugin_roots: &[PathBuf],
) -> Result<StorePeerEndpoint, String> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(parent) = socket_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create store socket parent {}: {e}", parent.display()))?;
    }
    let lock_path = resolve_shared_store_lock_path(socket_path);
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|e| format!("open store lock {}: {e}", lock_path.display()))?;
    lock_file.lock().map_err(|e| format!("lock store {}: {e}", lock_path.display()))?;

    let pid_path = resolve_shared_store_pid_path(socket_path);
    if socket_path.exists() && std::os::unix::net::UnixStream::connect(socket_path).is_ok() {
        return Ok(StorePeerEndpoint {
            socket_path: socket_path.to_path_buf(),
            pid: read_pid_file(&pid_path),
            spawned: false,
        });
    }
    let _ = std::fs::remove_file(socket_path);
    let _ = std::fs::remove_file(&pid_path);

    let (program, args) = resolve_store_listen_cmd(store_bin, cfg_path, socket_path)?;
    // Pre-create/preserve the `0600 <socket>.token` sidecar when `IMP_STORE_ADMIN_TOKEN` is unset
    // so `StoreServerAuth::for_unix_socket` loads it with `created_tok = None` and does not unlink
    // and rotate the HMAC secret on graceful daemon restart (keeping principal-scoped
    // `IMP_STORE_AUTH_TOKEN` valid for surviving detached pool children). Standalone
    // `run_unix_store_server*` / `SharedStoreServer` fixtures still clean up tokens they create.
    if crate::policy::read_admin_token_env().is_none() {
        let tok_path = crate::policy::socket_admin_token_path(socket_path);
        if crate::policy::read_admin_token_file(&tok_path).is_none() {
            let fresh = crate::policy::generate_store_secret()?;
            crate::policy::write_admin_token_file(&tok_path, &fresh)?;
        }
    }
    let mut cmd = Command::new(&program);
    cmd.args(&args)
        .env("IMP_DIE_WITH_PARENT", "1")
        .env_remove(STORE_SOCKET_ENV)
        .env_remove(STORE_SOCKET_BACKEND_ENV)
        .env_remove(crate::policy::STORE_AUTH_TOKEN_ENV)
        .stdin(Stdio::null());
    if let Some(cp) = cfg_path.filter(|p| p.is_file()) {
        cmd.env("IMP_CONFIG_PATH", cp);
    }
    let inherited_target_is_remote = std::env::var("IMP_STORE_TARGET")
        .ok()
        .is_some_and(|v| is_remote_store_target(&v) && !v.trim().starts_with("sqlite://"));
    if (std::env::var_os("IMP_STORE_TARGET").is_none() || inherited_target_is_remote)
        && std::env::var_os("IMP_STORE_PATH").is_none()
    {
        let implied = store_target
            .map(|p| {
                let raw = p.to_string_lossy();
                if is_remote_store_target(&raw) {
                    raw.into_owned()
                } else {
                    canonical_store_path_str(p)
                }
            })
            .or_else(|| {
                socket_path
                    .to_string_lossy()
                    .strip_suffix(".sock")
                    .filter(|s| s.ends_with(".db"))
                    .map(str::to_string)
            });
        if let Some(t) = implied {
            cmd.env("IMP_STORE_TARGET", t);
        }
    }
    if !store_plugin_roots.is_empty() {
        if let Ok(joined) = std::env::join_paths(store_plugin_roots) {
            cmd.env("IMP_STORE_PLUGIN_ROOTS", joined);
        }
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(cfg) = cfg_path {
        cmd.env("IMP_CONFIG", cfg);
    }
    let mut group = ChildProcessGroup::spawn(cmd, true)
        .map_err(|e| format!("spawn shared store '{}': {e}", program.display()))?;
    let pid = group.id();
    write_pid_file_0600(&pid_path, pid);

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if socket_path.exists() && std::os::unix::net::UnixStream::connect(socket_path).is_ok() {
            if let Err(e) = std::thread::Builder::new()
                .name("store-daemon-reap".into())
                .spawn(move || {
                    let _ = group.wait();
                    group.disarm();
                })
            {
                let _ = std::fs::remove_file(socket_path);
                let _ = std::fs::remove_file(&pid_path);
                return Err(format!("spawn store-daemon-reap thread: {e}"));
            }
            return Ok(StorePeerEndpoint {
                socket_path: socket_path.to_path_buf(),
                pid: Some(pid),
                spawned: true,
            });
        }
        if matches!(group.try_wait(), Ok(Some(_))) {
            group.disarm();
            let _ = std::fs::remove_file(&pid_path);
            return Err(format!("shared store '{}' exited before listening", program.display()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    group.signal_term();
    std::thread::sleep(Duration::from_millis(100));
    if matches!(group.try_wait(), Ok(None)) {
        group.kill_group();
    }
    let _ = group.wait();
    group.disarm();
    let _ = std::fs::remove_file(socket_path);
    let _ = std::fs::remove_file(&pid_path);
    Err(format!("timed out waiting for shared store socket '{}'", socket_path.display()))
}

#[cfg(not(unix))]
pub fn ensure_store_daemon_with_roots(
    _store_bin: Option<&Path>,
    _cfg_path: Option<&Path>,
    _socket_path: &Path,
    _store_plugin_roots: &[PathBuf],
) -> Result<StorePeerEndpoint, String> {
    Err("detached store socket daemon is only supported on unix platforms".into())
}

#[cfg(not(unix))]
pub fn ensure_store_daemon_for_target(
    _store_bin: Option<&Path>,
    _cfg_path: Option<&Path>,
    _socket_path: &Path,
    _store_target: Option<&Path>,
    _store_plugin_roots: &[PathBuf],
) -> Result<StorePeerEndpoint, String> {
    Err("detached store socket daemon is only supported on unix platforms".into())
}

#[cfg(not(unix))]
pub fn ensure_store_daemon(
    _store_bin: Option<&Path>,
    _cfg_path: Option<&Path>,
    _socket_path: &Path,
) -> Result<StorePeerEndpoint, String> {
    Err("detached store socket daemon is only supported on unix platforms".into())
}

/// Parent-owned `impromptu-store --listen <socket>` process used as a scoped test fixture.
pub struct SharedStoreServer {
    socket_path: PathBuf,
    group: Option<ChildProcessGroup>,
}

impl SharedStoreServer {
    #[cfg(unix)]
    pub fn spawn(
        store_bin: Option<&Path>,
        cfg_path: Option<&Path>,
        socket_path: &Path,
    ) -> Result<Self, String> {
        let (program, args) = resolve_store_listen_cmd(store_bin, cfg_path, socket_path)?;
        if socket_path.exists() {
            if std::os::unix::net::UnixStream::connect(socket_path).is_ok() {
                return Err(format!(
                    "shared store socket '{}' is already active",
                    socket_path.display()
                ));
            }
            let _ = std::fs::remove_file(socket_path);
        }
        if let Some(parent) = socket_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create store socket parent {}: {e}", parent.display()))?;
        }
        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .env("IMP_DIE_WITH_PARENT", "1")
            .env_remove(STORE_SOCKET_ENV)
            .env_remove(STORE_SOCKET_BACKEND_ENV)
            .env_remove(crate::policy::STORE_AUTH_TOKEN_ENV)
            .stdin(Stdio::null());
        if let Some(cp) = cfg_path.filter(|p| p.is_file()) {
            cmd.env("IMP_CONFIG_PATH", cp);
        }
        let inherited_target_is_remote = std::env::var("IMP_STORE_TARGET")
            .ok()
            .is_some_and(|v| is_remote_store_target(&v) && !v.trim().starts_with("sqlite://"));
        if (std::env::var_os("IMP_STORE_TARGET").is_none() || inherited_target_is_remote)
            && std::env::var_os("IMP_STORE_PATH").is_none()
        {
            if let Some(t) = socket_path
                .to_string_lossy()
                .strip_suffix(".sock")
                .filter(|s| s.ends_with(".db"))
            {
                cmd.env("IMP_STORE_TARGET", t);
            }
        }
        cmd.stdout(Stdio::null()).stderr(Stdio::inherit());
        if let Some(cfg) = cfg_path {
            cmd.env("IMP_CONFIG", cfg);
        }
        let group = ChildProcessGroup::spawn(cmd, true)
            .map_err(|e| format!("spawn shared store '{}': {e}", program.display()))?;
        let mut srv = Self { socket_path: socket_path.to_path_buf(), group: Some(group) };
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if socket_path.exists() && std::os::unix::net::UnixStream::connect(socket_path).is_ok()
            {
                if let Ok(mut guard) = active_shared_sockets().lock() {
                    guard.insert(socket_path.to_path_buf());
                }
                return Ok(srv);
            }
            if let Some(ref mut g) = srv.group {
                if let Ok(Some(status)) = g.try_wait() {
                    return Err(format!(
                        "shared store '{}' exited before listening ({status})",
                        program.display()
                    ));
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        Err(format!("timed out waiting for shared store socket '{}'", socket_path.display()))
    }

    #[cfg(not(unix))]
    pub fn spawn(
        _store_bin: Option<&Path>,
        _cfg_path: Option<&Path>,
        _socket_path: &Path,
    ) -> Result<Self, String> {
        Err("shared store socket server is only supported on unix platforms".into())
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn pid(&self) -> Option<u32> {
        self.group.as_ref().map(ChildProcessGroup::id)
    }
}

impl Drop for SharedStoreServer {
    fn drop(&mut self) {
        if let Ok(mut guard) = active_shared_sockets().lock() {
            guard.remove(&self.socket_path);
        }
        if let Some(mut g) = self.group.take() {
            g.signal_term();
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline {
                if matches!(g.try_wait(), Ok(Some(_))) {
                    g.disarm();
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            drop(g);
        }
        let _ = std::fs::remove_file(&self.socket_path);
        let _ = std::fs::remove_file(crate::policy::socket_admin_token_path(&self.socket_path));
    }
}

/// Returns `true` for in-process null-sink `"noop"` targets (`noop`, `noop://`, `:noop:`).
pub fn is_noop_target(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "noop" | "noop://" | ":noop:")
}

/// Opens a SQLite path, `memory`, `noop`, or `<scheme>://...` URI target via [`RpcStoreOpener`].
pub fn open_store_target(raw: &str, cfg_path: Option<&Path>) -> Result<Store, String> {
    if is_noop_target(raw) {
        return Ok(Store::noop());
    }
    let target = StoreTarget::parse(raw)?;
    let eff_cfg = cfg_path.map(Path::to_path_buf).or_else(|| {
        if let Some(p) = std::env::var("IMP_CONFIG_PATH")
            .ok()
            .and_then(|v| opt_trimmed(Some(&v)))
            .and_then(|v| resolve_path(&v))
        {
            Some(p)
        } else if matches!(target, StoreTarget::Uri(_)) {
            impromptu_core::config::resolve_config_path(None)
        } else {
            None
        }
    });
    let opener = RpcStoreOpener::from_config_path(eff_cfg.as_deref())?;
    opener.open(&target)
}

/// Opens a local filesystem SQLite store path out-of-process via `impromptu-store`.
pub fn open_store_path(path: impl AsRef<Path>) -> Result<Store, String> {
    let opener = RpcStoreOpener::default();
    opener.open(&StoreTarget::Sqlite(path.as_ref().to_path_buf()))
}
