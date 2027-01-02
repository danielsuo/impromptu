//! Shared `impromptu-store` Unix-socket daemon discovery, PID/lock path resolution, and
//! top-level `open_store_path` / `open_store_target` entrypoints.

use crate::adapter::{is_remote_store_target, StoreBackendKind};
use crate::rpc_backend::{RpcStoreOpener, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV};
use crate::store::{Store, StoreOpener, StoreTarget};
use impromptu_core::pkg::runtime::opt_trimmed;
use local_io::{resolve_path, ChildProcessGroup};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub use impromptu_core::state::{
    resolve_shared_store_socket_path_with, resolve_store_sidecar_path_with,
    sibling_store_file_path, STORE_LEGACY_CONFIG_ENV, STORE_PLUGIN_ROOTS_ENV,
};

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
    impromptu_core::state::canonical_store_path_str_with(store_path, |dir| {
        std::fs::canonicalize(dir).ok()
    })
}

/// Computes a `sun_path`-safe Unix domain socket path for a SQLite store path (or hashes remote
/// store URIs after password redaction so credentials never appear in socket paths).
pub fn resolve_shared_store_socket_path(db_path: &Path) -> PathBuf {
    resolve_shared_store_socket_path_with(
        db_path,
        |dir| std::fs::canonicalize(dir).ok(),
        std::env::temp_dir,
    )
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
/// `IMP_STATE_DIR` before the default XDG state directory) so embedded
/// credentials never appear on disk and paths stay stable across password
/// rotation.
pub fn resolve_store_sidecar_path(store_path: &Path, filename: &str) -> PathBuf {
    resolve_store_sidecar_path_with(store_path, filename, || {
        std::env::var("IMP_STATE_DIR")
            .ok()
            .and_then(|v| opt_trimmed(Some(&v)))
            .map(PathBuf::from)
            .unwrap_or_else(local_io::state_dir)
    })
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
            cmd.env(STORE_PLUGIN_ROOTS_ENV, joined);
        }
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(cfg) = cfg_path {
        cmd.env(STORE_LEGACY_CONFIG_ENV, cfg);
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
            cmd.env(STORE_LEGACY_CONFIG_ENV, cfg);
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

pub use impromptu_core::state::is_noop_target;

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
            local_io::resolve_config_path(None)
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

/// Seeds `principal` as an active `owner` row in a local filesystem SQLite store at `path`
/// (in-process when compiled with `feature = "sqlite"`, otherwise via `impromptu-store seed-owner`).
pub fn seed_store_owner_path(path: impl AsRef<Path>, principal: &str) -> Result<(), String> {
    let path = path.as_ref();
    #[cfg(feature = "sqlite")]
    {
        let backend = crate::sqlite::SqliteBackend::open(path)?;
        crate::backend::seed_store_owner(&backend, principal)
    }
    #[cfg(not(feature = "sqlite"))]
    {
        let bin = RpcStoreOpener::default()
            .resolve_plugin_cmd(&StoreBackendKind::Sqlite)
            .map(|(prog, _)| prog)
            .unwrap_or_else(|| {
                crate::rpc_backend::resolve_bare_store_exe("impromptu-store", false)
            });
        let out = std::process::Command::new(&bin)
            .arg("seed-owner")
            .arg("--dest")
            .arg(path)
            .arg("--owner")
            .arg(principal)
            .output()
            .map_err(|e| format!("failed to run '{}' seed-owner: {e}", bin.display()))?;
        if !out.status.success() {
            return Err(format!(
                "'{}' seed-owner failed ({}): {}",
                bin.display(),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(())
    }
}

/// Crate-local, zero-`unsafe` config/path I/O, process-group supervision, sensitive-env
/// scrubbing, and death/shutdown signal helpers (kept inside `daemon.rs` to respect the frozen
/// `state/store/src/` module list while `core/` drops legacy I/O modules).
pub(crate) mod local_io {
    use impromptu_core::pkg::runtime::{lookup_config_value, parse_config_str, ConfigFormat};
    #[cfg(unix)]
    use process_wrap::std::ProcessGroup;
    use process_wrap::std::{ChildWrapper, CommandWrap};
    #[cfg(windows)]
    use process_wrap::std::{CreationFlags, JobObject};
    use serde::de::DeserializeOwned;
    use serde_json::Value;
    use std::io;
    use std::path::{Component, Path, PathBuf};
    use std::process::{Command, ExitStatus, Stdio};
    use std::time::Duration;
    use tokio::process::{
        ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin,
        ChildStdout as TokioChildStdout,
    };
    use tokio::task::JoinHandle;
    use tokio_util::sync::CancellationToken;

    pub(crate) fn resolve_path(raw: &str) -> Option<PathBuf> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        let s = shellexpand::full_with_context_no_errors(
            raw,
            || std::env::var("HOME").ok(),
            |k| std::env::var(k).ok(),
        );
        if let (Ok(r), Some(t)) = (std::env::var("IMP_REPO_ROOT"), s.strip_prefix("//")) {
            return Some(Path::new(&r).join(t));
        }
        Some(PathBuf::from(s.as_ref()))
    }

    fn parse_config_file(path: &Path, raw: &str) -> Result<Value, String> {
        let fmt = ConfigFormat::from_path(path);
        parse_config_str(Some(fmt.as_str()), raw).map_err(|e| {
            if let Some(rest) = e.strip_prefix("invalid JSON5: ") {
                format!("invalid JSON5 in {}: {rest}", path.display())
            } else if let Some(rest) = e.strip_prefix("invalid TOML: ") {
                format!("invalid TOML in {}: {rest}", path.display())
            } else if e == "config root must be a table/object" {
                format!("config root in {} must be a table/object", path.display())
            } else {
                format!("invalid config in {}: {e}", path.display())
            }
        })
    }

    pub(crate) fn load_config_json(path: &Path) -> Result<Value, String> {
        let raw = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Value::Object(serde_json::Map::new()));
            }
            Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
        };
        if raw.trim().is_empty() {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        parse_config_file(path, &raw)
    }

    pub(crate) fn try_load_config_section<T: DeserializeOwned + Default>(
        path: &Path,
        key: &str,
    ) -> Result<T, String> {
        let raw = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
            Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
        };
        let root = parse_config_file(path, &raw)?;
        match lookup_config_value(&root, key) {
            None => Ok(T::default()),
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
        }
    }

    fn xdg(env: &str, fb: Option<PathBuf>, def: &str, sub: &str) -> PathBuf {
        std::env::var_os(env)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or(fb)
            .unwrap_or_else(|| PathBuf::from(def))
            .join(sub)
    }

    fn default_config_path() -> PathBuf {
        xdg("XDG_CONFIG_HOME", dirs::config_dir(), ".config", "impromptu/config.toml")
    }

    pub(crate) fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
        explicit
            .map(Path::to_path_buf)
            .or_else(|| Some(default_config_path()).filter(|p| p.exists()))
    }

    pub(crate) fn state_dir() -> PathBuf {
        let fb = dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")));
        xdg("XDG_STATE_HOME", fb, "/tmp", "impromptu")
    }

    /// Lexically folds `.` and `..` components on `path` confined inside canonical `jail_root`,
    /// canonicalizing existing prefixes and rejecting `..` past `jail_root` or after a missing
    /// segment.
    pub(crate) fn fold_lex_path_in_root(path: &Path, jail_root: &Path) -> Result<PathBuf, String> {
        let cr = std::fs::canonicalize(jail_root).map_err(|e| format!("root: {e}"))?;
        let raw = path.to_string_lossy();
        let esc = || format!("Path '{raw}' escapes root");
        if path.is_absolute() && !path.starts_with(jail_root) && !path.starts_with(&cr) {
            return Err(esc());
        }
        let rel = path
            .strip_prefix(jail_root)
            .or_else(|_| path.strip_prefix(&cr))
            .unwrap_or(path);
        let mut cur = cr.clone();
        let mut miss = false;
        for c in rel.components() {
            match c {
                Component::CurDir => {}
                Component::ParentDir => {
                    if miss || cur == cr {
                        return Err(esc());
                    }
                    cur.pop();
                }
                Component::Normal(s) => {
                    cur.push(s);
                    if !miss {
                        match std::fs::symlink_metadata(&cur) {
                            Ok(_) => {
                                cur =
                                    std::fs::canonicalize(&cur).map_err(|e| format!("{raw}: {e}"))?;
                                if !cur.starts_with(&cr) {
                                    return Err(esc());
                                }
                            }
                            Err(e) if e.kind() == io::ErrorKind::NotFound => miss = true,
                            Err(e) => return Err(format!("{raw}: {e}")),
                        }
                    }
                }
                _ => {}
            }
        }
        if !cur.starts_with(&cr) {
            return Err(esc());
        }
        Ok(cur)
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

    /// Spawns `cmd` from a process-lifetime thread on Linux so that a child arming
    /// `PR_SET_PDEATHSIG(SIGTERM)` (via [`arm_parent_death_signal`]) is signaled when the parent
    /// process exits rather than when a short-lived caller thread exits.
    #[cfg(target_os = "linux")]
    fn spawn_on_lifetime_thread(cmd: Command) -> io::Result<Box<dyn ChildWrapper>> {
        use std::sync::mpsc::{self, Sender, SyncSender};
        use std::sync::Mutex;

        type SpawnReq = (Command, SyncSender<io::Result<Box<dyn ChildWrapper>>>);
        static SPAWNER: Mutex<Option<Sender<SpawnReq>>> = Mutex::new(None);

        let tx = {
            let mut guard = impromptu_core::lock_or_recover(&SPAWNER);
            if let Some(ref existing) = *guard {
                existing.clone()
            } else {
                let (tx, rx) = mpsc::channel::<SpawnReq>();
                std::thread::Builder::new()
                    .name("imp-store-spawner".into())
                    .spawn(move || {
                        while let Ok((req_cmd, reply)) = rx.recv() {
                            let _ = reply.send(spawn_command_wrap(req_cmd));
                        }
                    })?;
                *guard = Some(tx.clone());
                tx
            }
        };

        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        tx.send((cmd, reply_tx))
            .map_err(|_| io::Error::other("imp-store-spawner thread is unavailable"))?;
        reply_rx
            .recv()
            .map_err(|_| io::Error::other("imp-store-spawner thread exited before replying"))?
    }

    /// Owns a child spawned into its own process group and reaps the entire group on drop unless
    /// [`Self::disarm`] is called after clean exit.
    pub(crate) struct ChildProcessGroup {
        child: Option<Box<dyn ChildWrapper>>,
        pid: u32,
        kill_on_drop: bool,
    }

    impl ChildProcessGroup {
        pub(crate) fn spawn(cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
            #[cfg(target_os = "linux")]
            let child = if kill_on_drop {
                spawn_on_lifetime_thread(cmd)?
            } else {
                spawn_command_wrap(cmd)?
            };
            #[cfg(not(target_os = "linux"))]
            let child = spawn_command_wrap(cmd)?;
            let pid = child.id();
            Ok(Self { child: Some(child), pid, kill_on_drop })
        }

        pub(crate) fn id(&self) -> u32 {
            self.pid
        }

        pub(crate) fn take_tokio_pipes(
            &mut self,
        ) -> io::Result<(
            Option<TokioChildStdin>,
            Option<TokioChildStdout>,
            Option<TokioChildStderr>,
        )> {
            let Some(child) = self.child.as_mut() else {
                return Ok((None, None, None));
            };
            let stdin =
                child.inner_mut().stdin().take().map(TokioChildStdin::from_std).transpose()?;
            let stdout =
                child.inner_mut().stdout().take().map(TokioChildStdout::from_std).transpose()?;
            let stderr =
                child.inner_mut().stderr().take().map(TokioChildStderr::from_std).transpose()?;
            Ok((stdin, stdout, stderr))
        }

        pub(crate) fn signal_term(&self) {
            let Some(child) = self.child.as_ref() else {
                return;
            };
            #[cfg(unix)]
            let _ = child.signal(15);
            #[cfg(not(unix))]
            let _ = child;
        }

        pub(crate) fn kill_group(&mut self) {
            if let Some(child) = self.child.as_mut() {
                if child.kill().is_err() {
                    let _ = child.try_wait();
                }
            }
            #[cfg(unix)]
            if self.pid > 1 {
                if let Ok(raw) = i32::try_from(self.pid) {
                    let _ = nix::sys::signal::killpg(
                        nix::unistd::Pid::from_raw(raw),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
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
                None => Err(io::Error::new(io::ErrorKind::InvalidInput, "child already reaped")),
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

    pub(crate) enum CommandRunOutcome {
        Exited { code: i32, stdout: Vec<u8>, stderr: Vec<u8> },
        TimedOut,
        Cancelled,
    }

    fn read_pipe_to_end<R>(pipe: Option<R>) -> JoinHandle<Vec<u8>>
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

    pub(crate) async fn run_command_pgid(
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
        let mut out_task = read_pipe_to_end(stdout);
        let mut err_task = read_pipe_to_end(stderr);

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
            tokio::join!(&mut out_task, &mut err_task)
        })
        .await
        {
            Ok((o, e)) => (o.unwrap_or_default(), e.unwrap_or_default()),
            Err(_) => {
                out_task.abort();
                err_task.abort();
                (Vec::new(), Vec::new())
            }
        };
        Ok(CommandRunOutcome::Exited { code: exit_code.unwrap_or(1), stdout, stderr })
    }

    const SENSITIVE_ENV_EXACT: &[&str] =
        &["API_KEY", "TOKEN", "SECRET", "PASSWORD", "AUTHORIZATION"];
    const SENSITIVE_ENV_SUFFIXES: &[&str] = &[
        "_KEY",
        "_APIKEY",
        "_TOKEN",
        "_TOKENS",
        "_SECRET",
        "_SECRETS",
        "_PASSWORD",
        "_PASS",
        "_PASSWD",
        "_AUTH",
        "_BEARER",
    ];
    const SENSITIVE_ENV_PREFIXES: &[&str] =
        &["OPENAI_", "ANTHROPIC_", "GEMINI_", "AWS_", "CREDENTIAL"];
    const NON_PASSTHROUGH_ENV_EXACT: &[&str] = &[
        "IMP_STORE_ADMIN_TOKEN",
        "IMP_STORE_AUTH_TOKEN",
        "IMP_STORE_SCOPE_TOKEN",
    ];

    pub(crate) fn should_scrub_env_var(name: &str) -> bool {
        let u = name.trim().to_ascii_uppercase();
        if NON_PASSTHROUGH_ENV_EXACT.contains(&u.as_str()) {
            return true;
        }
        !u.is_empty()
            && (SENSITIVE_ENV_EXACT.contains(&u.as_str())
                || SENSITIVE_ENV_SUFFIXES.iter().any(|s| u.ends_with(s))
                || SENSITIVE_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
                || u.contains("_CREDENTIAL"))
    }

    /// Removes all sensitive inherited parent environment variables from `cmd` (no passthrough).
    pub(crate) fn scrub_std_child_env(cmd: &mut Command) {
        for (k, _) in std::env::vars_os() {
            if let Some(name) = k.to_str() {
                if should_scrub_env_var(name) {
                    cmd.env_remove(&k);
                }
            }
        }
    }

    const EXIT_SIGINT: i32 = 130;

    struct ShutdownSignals {
        #[cfg(unix)]
        sigint: Option<tokio::signal::unix::Signal>,
        #[cfg(unix)]
        sigterm: Option<tokio::signal::unix::Signal>,
    }

    impl ShutdownSignals {
        fn new() -> Self {
            Self {
                #[cfg(unix)]
                sigint: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
                    .ok(),
                #[cfg(unix)]
                sigterm: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .ok(),
            }
        }

        #[cfg(unix)]
        async fn recv_sigint(sigint: &mut Option<tokio::signal::unix::Signal>) {
            match sigint.as_mut() {
                Some(s) => {
                    if s.recv().await.is_none() {
                        std::future::pending::<()>().await;
                    }
                }
                None => {
                    if tokio::signal::ctrl_c().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
            }
        }

        async fn recv_interrupt(&mut self) {
            #[cfg(unix)]
            Self::recv_sigint(&mut self.sigint).await;
            #[cfg(not(unix))]
            if tokio::signal::ctrl_c().await.is_err() {
                std::future::pending::<()>().await;
            }
        }

        async fn recv_any(&mut self) {
            #[cfg(unix)]
            {
                let term_fut = async {
                    match self.sigterm.as_mut() {
                        Some(s) => {
                            if s.recv().await.is_none() {
                                std::future::pending::<()>().await;
                            }
                        }
                        None => std::future::pending::<()>().await,
                    }
                };
                tokio::select! {
                    () = Self::recv_sigint(&mut self.sigint) => {}
                    () = term_fut => {}
                }
            }
            #[cfg(not(unix))]
            self.recv_interrupt().await;
        }
    }

    #[cfg(unix)]
    pub(crate) fn is_die_with_parent_enabled() -> bool {
        std::env::var("IMP_DIE_WITH_PARENT")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    }

    #[cfg(unix)]
    pub(crate) fn parent_pid() -> u32 {
        nix::unistd::getppid().as_raw().max(0) as u32
    }

    pub(crate) fn arm_parent_death_signal(shutdown: &CancellationToken) {
        #[cfg(unix)]
        {
            if !is_die_with_parent_enabled() {
                return;
            }
            #[cfg(target_os = "linux")]
            {
                let _ = nix::sys::prctl::set_pdeathsig(Some(nix::sys::signal::Signal::SIGTERM));
            }
            if parent_pid() <= 1 {
                shutdown.cancel();
            }
        }
        #[cfg(not(unix))]
        let _ = shutdown;
    }

    /// Arms `SIGINT` and (on Unix) `SIGTERM` synchronously, cancels `shutdown` on the first
    /// signal, and force-exits (`130`) if a subsequent `SIGINT` (`Ctrl-C`) arrives while
    /// draining. Duplicate `SIGTERM` stays idempotent so Linux `PR_SET_PDEATHSIG` (which can
    /// deliver `SIGTERM` twice during multi-threaded parent `exit_group`) and supervisors do
    /// not bypass socket/guard cleanup. Callers must abort the returned handle once graceful
    /// shutdown completes.
    pub(crate) fn spawn_signal_shutdown(shutdown: &CancellationToken) -> JoinHandle<()> {
        let tok = shutdown.clone();
        let mut signals = ShutdownSignals::new();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                () = tok.cancelled() => return,
                () = signals.recv_any() => tok.cancel(),
            }
            // `tokio::signal` keeps its OS handler installed after the first signal,
            // so a second Ctrl-C during a stalled drain must force-exit explicitly.
            signals.recv_interrupt().await;
            std::process::exit(EXIT_SIGINT);
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn config_loading_handles_missing_blank_dotted_and_malformed_roots() {
            let dir = tempfile::tempdir().unwrap();
            let missing = dir.path().join("missing.toml");
            assert_eq!(load_config_json(&missing).unwrap(), serde_json::json!({}));
            let def: std::collections::BTreeMap<String, String> =
                try_load_config_section(&missing, "store").unwrap();
            assert!(def.is_empty());

            let blank_json = dir.path().join("blank.json");
            std::fs::write(&blank_json, "   \n").unwrap();
            assert_eq!(load_config_json(&blank_json).unwrap(), serde_json::json!({}));
            assert!(
                try_load_config_section::<Value>(&blank_json, "store").is_err(),
                "empty JSON5 must fail try_load_config_section"
            );

            let arr_json = dir.path().join("arr.jsonc");
            std::fs::write(&arr_json, "[1, 2]").unwrap();
            assert!(load_config_json(&arr_json)
                .unwrap_err()
                .contains("must be a table/object"));
            assert!(try_load_config_section::<Value>(&arr_json, "store").is_err());

            let dotted = dir.path().join("dotted.json");
            std::fs::write(&dotted, r#"{"a.b": "exact", "a": {"b": "nested", "c": "deep"}}"#)
                .unwrap();
            assert_eq!(
                try_load_config_section::<String>(&dotted, "a.b").unwrap(),
                "exact"
            );
            assert_eq!(
                try_load_config_section::<String>(&dotted, "a.c").unwrap(),
                "deep"
            );
        }

        #[test]
        fn should_scrub_env_var_covers_all_sensitive_sets() {
            for key in [
                "API_KEY",
                "token",
                "SECRET",
                "PASSWORD",
                "AUTHORIZATION",
                "FOO_KEY",
                "FOO_APIKEY",
                "FOO_TOKEN",
                "FOO_TOKENS",
                "FOO_SECRET",
                "FOO_SECRETS",
                "FOO_PASSWORD",
                "FOO_PASS",
                "FOO_PASSWD",
                "FOO_AUTH",
                "FOO_BEARER",
                "OPENAI_ORG",
                "ANTHROPIC_BASE_URL",
                "GEMINI_MODEL",
                "AWS_REGION",
                "CREDENTIAL_FILE",
                "MY_CREDENTIAL_PATH",
                "IMP_STORE_ADMIN_TOKEN",
                "imp_store_auth_token",
                "IMP_STORE_SCOPE_TOKEN",
                "imp_store_scope_token",
            ] {
                assert!(should_scrub_env_var(key), "expected scrub for {key}");
            }
            assert!(NON_PASSTHROUGH_ENV_EXACT.contains(&"IMP_STORE_SCOPE_TOKEN"));
            for key in ["", "   ", "PATH", "HOME", "IMP_CONFIG_PATH", "IMP_STATE_DIR", "KEYRING"] {
                assert!(!should_scrub_env_var(key), "unexpected scrub for {key}");
            }
        }
    }
}
