//! NDJSON `core::rpc` server transport runners (`io`, `stdio`, Unix socket) and
//! in-process duplex test connectors for [`super`].

use super::{
    build_store_registry, build_store_registry_with_auth, StoreInitFn, StoreServerAuth,
    StoreServerOpener,
};
use crate::rpc::StoreOpenParams;
use crate::daemon::local_io::{arm_parent_death_signal, spawn_signal_shutdown};
#[cfg(unix)]
use crate::daemon::local_io::{is_die_with_parent_enabled, parent_pid};
use impromptu_core::rpc::RpcPeer;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn apply_store_init(auth: StoreServerAuth, init: Option<StoreInitFn>) -> StoreServerAuth {
    match init {
        Some(init) => auth.with_store_initializer(init),
        None => auth,
    }
}

/// Runs an in-process NDJSON `core::rpc` store server over `(reader, writer)` using a
/// caller-configured [`StoreServerAuth`] without installing process-wide signal handlers
/// or `PR_SET_PDEATHSIG`.
pub async fn run_io_store_server_with_auth<R, W>(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    auth: StoreServerAuth,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let shutdown = CancellationToken::new();
    let reg = build_store_registry_with_auth(
        plugin_name,
        plugin_version,
        opener,
        auth,
        shutdown.clone(),
    )?;
    let _ = RpcPeer::serve(tokio::io::BufReader::new(reader), writer, reg, Some(shutdown.clone()))
        .await;
    shutdown.cancel();
    Ok(())
}

/// Runs an in-process NDJSON `core::rpc` store server over `(reader, writer)` using per-instance
/// `env` without installing process-wide signal handlers or `PR_SET_PDEATHSIG`.
pub async fn run_io_store_server_with_env<R, W>(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    env: &std::collections::BTreeMap<String, String>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    run_io_store_server_with_env_and_init(
        plugin_name,
        plugin_version,
        opener,
        env,
        None,
        reader,
        writer,
    )
    .await
}

/// Variant of [`run_io_store_server_with_env`] attaching an authoritative [`StoreInitFn`] (e.g.
/// registering first-party graph schemas and strict `GraphSchemaRegistry` enforcement on opened
/// stores).
pub async fn run_io_store_server_with_env_and_init<R, W>(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    env: &std::collections::BTreeMap<String, String>,
    store_initializer: Option<StoreInitFn>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let auth = apply_store_init(StoreServerAuth::from_env_map(env), store_initializer);
    run_io_store_server_with_auth(plugin_name, plugin_version, opener, auth, reader, writer).await
}

pub async fn run_stdio_store_server(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
) -> Result<(), String> {
    run_stdio_store_server_with_init(plugin_name, plugin_version, opener, None).await
}

pub async fn run_stdio_store_server_with_init(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    store_initializer: Option<StoreInitFn>,
) -> Result<(), String> {
    run_stdio_store_server_with_auth(plugin_name, plugin_version, opener, |auth| {
        apply_store_init(auth, store_initializer)
    })
    .await
}

const STDIO_READ_BUF_BYTES: usize = 8 * 1024;
const STDIO_CHANNEL_CAPACITY: usize = 8;
const STORE_SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

/// `AsyncRead` backed by a detached OS thread reading `stdin` so an idle
/// `read(0)` never stays pinned on Tokio's `spawn_blocking` pool and blocks
/// runtime shutdown after `SIGINT`/`SIGTERM`.
struct DetachedStdinReader {
    rx: tokio::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    buf: Vec<u8>,
    pos: usize,
}

impl tokio::io::AsyncRead for DetachedStdinReader {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        out: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        use std::task::Poll;
        if out.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        loop {
            if self.pos < self.buf.len() {
                let n = (self.buf.len() - self.pos).min(out.remaining());
                out.put_slice(&self.buf[self.pos..self.pos + n]);
                self.pos += n;
                if self.pos == self.buf.len() {
                    self.buf.clear();
                    self.pos = 0;
                }
                return Poll::Ready(Ok(()));
            }
            match self.rx.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Err(e)),
                Poll::Ready(Some(Ok(chunk))) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    self.buf = chunk;
                    self.pos = 0;
                }
            }
        }
    }
}

fn spawn_detached_stdin_reader() -> Result<DetachedStdinReader, String> {
    use std::io::{ErrorKind, Read};
    let (tx, rx) = tokio::sync::mpsc::channel(STDIO_CHANNEL_CAPACITY);
    std::thread::Builder::new()
        .name("store-stdin".into())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buf = [0u8; STDIO_READ_BUF_BYTES];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.blocking_send(Ok(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let _ = tx.blocking_send(Err(e));
                        break;
                    }
                }
            }
        })
        .map_err(|e| format!("failed to spawn stdio reader thread: {e}"))?;
    Ok(DetachedStdinReader {
        rx,
        buf: Vec::new(),
        pos: 0,
    })
}

/// Variant of [`run_stdio_store_server`] allowing the host to customize the
/// environment-loaded [`StoreServerAuth`] (e.g. `ReadAuthorizer`, `multi_user`,
/// `CommitAuthResolver`, and `StoreInitFn`).
pub async fn run_stdio_store_server_with_auth(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    configure_auth: impl FnOnce(StoreServerAuth) -> StoreServerAuth,
) -> Result<(), String> {
    let auth = configure_auth(StoreServerAuth::from_env());
    let shutdown = CancellationToken::new();
    let sig_task = spawn_signal_shutdown(&shutdown);
    arm_parent_death_signal(&shutdown);
    let res = if shutdown.is_cancelled() {
        Ok(())
    } else {
        match build_store_registry_with_auth(
            plugin_name,
            plugin_version,
            opener,
            auth,
            shutdown.clone(),
        )
        .and_then(|reg| spawn_detached_stdin_reader().map(|reader| (reg, reader)))
        {
            Ok((reg, reader)) => {
                let serve = RpcPeer::serve(
                    tokio::io::BufReader::new(reader),
                    tokio::io::stdout(),
                    reg,
                    Some(shutdown.clone()),
                );
                tokio::pin!(serve);
                tokio::select! {
                    () = &mut serve => {}
                    () = shutdown.cancelled() => {
                        let _ =
                            tokio::time::timeout(STORE_SHUTDOWN_DRAIN_TIMEOUT, &mut serve).await;
                    }
                }
                Ok(())
            }
            Err(e) => Err(e),
        }
    };
    shutdown.cancel();
    sig_task.abort();
    let _ = sig_task.await;
    res
}

const DEFAULT_UNIX_STORE_WATCH_INTERVAL: Duration = Duration::from_millis(500);
#[cfg(unix)]
const DEFAULT_TEMP_STORE_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Liveness-watch and idle-exit options for [`run_unix_store_server_with_opts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnixStoreServerOpts {
    /// How often to check whether the bound socket was unlinked/replaced, whether
    /// the parent process changed (when `IMP_DIE_WITH_PARENT` is enabled), and
    /// whether `idle_timeout` has elapsed.
    pub watch_interval: Duration,
    /// Optional idle TTL: exit cleanly after this duration with zero active
    /// client connections. `None` disables idle exit.
    pub idle_timeout: Option<Duration>,
}

impl Default for UnixStoreServerOpts {
    fn default() -> Self {
        Self {
            watch_interval: DEFAULT_UNIX_STORE_WATCH_INTERVAL,
            idle_timeout: None,
        }
    }
}

#[cfg(unix)]
fn is_temp_socket_path(socket_path: &Path) -> bool {
    let temp_dir = std::env::temp_dir();
    let matches_root = |p: &Path| {
        p.starts_with(&temp_dir) || p.starts_with("/tmp") || p.starts_with("/var/tmp")
    };
    if matches_root(socket_path) {
        return true;
    }
    socket_path
        .parent()
        .and_then(|parent| std::fs::canonicalize(parent).ok())
        .is_some_and(|canon| matches_root(&canon))
}

#[cfg(unix)]
fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(unix)]
struct SocketCleanup {
    socket_path: PathBuf,
    socket_id: Option<(u64, u64)>,
    pid_path: PathBuf,
    created_tok: Option<(PathBuf, Option<(u64, u64)>)>,
    own_pid: u32,
}

#[cfg(unix)]
impl Drop for SocketCleanup {
    fn drop(&mut self) {
        let cur_sock_id = file_identity(&self.socket_path);
        if self.socket_id.is_some() && cur_sock_id == self.socket_id {
            let _ = std::fs::remove_file(&self.socket_path);
        }
        let sock_replaced = cur_sock_id.is_some() && cur_sock_id != self.socket_id;
        let pid_on_disk = std::fs::read_to_string(&self.pid_path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok());
        let owns_pid = pid_on_disk == Some(self.own_pid);
        if owns_pid && !sock_replaced {
            let _ = std::fs::remove_file(&self.pid_path);
        }
        if let Some((ref tok, tok_id)) = self.created_tok {
            if !sock_replaced
                && (owns_pid || pid_on_disk.is_none())
                && tok_id.is_some()
                && file_identity(tok) == tok_id
            {
                let _ = std::fs::remove_file(tok);
            }
        }
    }
}

/// Runs a multi-client NDJSON `core::rpc` server over a Unix domain socket at `socket_path`,
/// multiplexing concurrent clients onto one shared [`StoreServerOpener`].
#[cfg(unix)]
pub async fn run_unix_store_server(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    socket_path: &Path,
) -> Result<(), String> {
    run_unix_store_server_with_init(plugin_name, plugin_version, opener, socket_path, None).await
}

/// Runs a multi-client NDJSON `core::rpc` server over `socket_path` with an optional host-supplied
/// [`StoreInitFn`] applied to every opened authoritative hooked [`crate::Store`].
#[cfg(unix)]
pub async fn run_unix_store_server_with_init(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    socket_path: &Path,
    store_initializer: Option<StoreInitFn>,
) -> Result<(), String> {
    run_unix_store_server_with_auth(plugin_name, plugin_version, opener, socket_path, |auth| {
        apply_store_init(auth, store_initializer)
    })
    .await
}

/// Variant of [`run_unix_store_server`] customizing the [`StoreServerAuth`] produced by
/// [`StoreServerAuth::for_unix_socket`] while preserving `0600` sidecar token cleanup.
#[cfg(unix)]
pub async fn run_unix_store_server_with_auth(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    socket_path: &Path,
    configure_auth: impl FnOnce(StoreServerAuth) -> StoreServerAuth,
) -> Result<(), String> {
    let die_with_parent = is_die_with_parent_enabled();
    let opts = UnixStoreServerOpts {
        watch_interval: DEFAULT_UNIX_STORE_WATCH_INTERVAL,
        idle_timeout: (!die_with_parent && is_temp_socket_path(socket_path))
            .then_some(DEFAULT_TEMP_STORE_IDLE_TIMEOUT),
    };
    run_unix_store_server_with_opts_and_auth(
        plugin_name,
        plugin_version,
        opener,
        socket_path,
        opts,
        configure_auth,
    )
    .await
}

/// Runs a multi-client NDJSON `core::rpc` server over a Unix domain socket at `socket_path`
/// with explicit liveness-watch and idle-timeout options.
#[cfg(unix)]
pub async fn run_unix_store_server_with_opts(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    socket_path: &Path,
    opts: UnixStoreServerOpts,
) -> Result<(), String> {
    run_unix_store_server_with_opts_and_auth(
        plugin_name,
        plugin_version,
        opener,
        socket_path,
        opts,
        |auth| auth,
    )
    .await
}

/// Variant of [`run_unix_store_server_with_opts`] attaching an authoritative [`StoreInitFn`].
#[cfg(unix)]
pub async fn run_unix_store_server_with_opts_and_init(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    socket_path: &Path,
    opts: UnixStoreServerOpts,
    store_initializer: Option<StoreInitFn>,
) -> Result<(), String> {
    run_unix_store_server_with_opts_and_auth(
        plugin_name,
        plugin_version,
        opener,
        socket_path,
        opts,
        |auth| apply_store_init(auth, store_initializer),
    )
    .await
}

/// Variant of [`run_unix_store_server_with_opts`] customizing the [`StoreServerAuth`] produced by
/// [`StoreServerAuth::for_unix_socket`] while preserving `0600` sidecar token cleanup.
#[cfg(unix)]
pub async fn run_unix_store_server_with_opts_and_auth(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    opener: Arc<dyn StoreServerOpener>,
    socket_path: &Path,
    opts: UnixStoreServerOpts,
    configure_auth: impl FnOnce(StoreServerAuth) -> StoreServerAuth,
) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let initial_ppid = parent_pid();
    let die_with_parent = is_die_with_parent_enabled();
    if let Some(parent) = socket_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create store socket parent {}: {e}", parent.display()))?;
    }
    if socket_path.exists() {
        if std::os::unix::net::UnixStream::connect(socket_path).is_ok() {
            return Err(format!("store socket '{}' is already active", socket_path.display()));
        }
        let _ = std::fs::remove_file(socket_path);
    }
    let (server_auth, created_tok_path) = StoreServerAuth::for_unix_socket(socket_path)?;
    let created_tok = created_tok_path.map(|p| {
        let id = file_identity(&p);
        (p, id)
    });
    let server_auth = configure_auth(server_auth);
    let listener = match tokio::net::UnixListener::bind(socket_path) {
        Ok(l) => l,
        Err(e) => {
            if let Some((ref tok, tok_id)) = created_tok {
                if tok_id.is_some() && file_identity(tok) == tok_id {
                    let _ = std::fs::remove_file(tok);
                }
            }
            return Err(format!("bind store socket {}: {e}", socket_path.display()));
        }
    };
    let _ = std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600));
    let socket_id = file_identity(socket_path);
    let pid_path = crate::rpc_backend::resolve_shared_store_pid_path(socket_path);
    let own_pid = std::process::id();
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&pid_path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, format!("{own_pid}\n").as_bytes()));

    let cleanup = SocketCleanup {
        socket_path: socket_path.to_path_buf(),
        socket_id,
        pid_path,
        created_tok,
        own_pid,
    };

    let shutdown = CancellationToken::new();
    let server_auth = server_auth.with_shutdown(shutdown.clone());
    let sig_task = spawn_signal_shutdown(&shutdown);
    arm_parent_death_signal(&shutdown);
    let mut watch = tokio::time::interval(opts.watch_interval.max(Duration::from_millis(10)));
    watch.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    watch.tick().await;
    let mut idle_since = std::time::Instant::now();
    let mut conns: tokio::task::JoinSet<Result<(), String>> = tokio::task::JoinSet::new();
    let mut fatal_err: Option<String> = None;
    while !shutdown.is_cancelled() {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            _ = watch.tick() => {
                if socket_id.is_some() && file_identity(socket_path) != socket_id {
                    break;
                }
                if die_with_parent && initial_ppid > 1 && parent_pid() != initial_ppid {
                    break;
                }
                if let Some(idle_timeout) = opts.idle_timeout {
                    if conns.is_empty() && idle_since.elapsed() >= idle_timeout {
                        break;
                    }
                }
            }
            Some(res) = conns.join_next(), if !conns.is_empty() => {
                if let Ok(Err(e)) = res {
                    fatal_err = Some(e);
                    break;
                }
                if conns.is_empty() {
                    idle_since = std::time::Instant::now();
                }
            }
            accepted = listener.accept() => match accepted {
                Ok((stream, _addr)) => {
                    // Per-connection child token ensures one client's `plugin/shutdown`
                    // closes only its own connection without tearing down the shared server.
                    let conn_shutdown = shutdown.child_token();
                    let conn_opener = opener.clone();
                    let conn_auth = server_auth.clone();
                    conns.spawn(async move {
                        use tokio::io::AsyncBufReadExt;
                        let (r, w) = tokio::io::split(stream);
                        let mut reader = tokio::io::BufReader::new(r);
                        // Defer registry construction (JSON schema generation + `default_store()`)
                        // until the client sends its first byte so connect-and-close liveness
                        // probes do not stall the accept loop or reopen the default store.
                        let has_data = tokio::select! {
                            biased;
                            _ = conn_shutdown.cancelled() => false,
                            res = reader.fill_buf() => matches!(res, Ok(buf) if !buf.is_empty()),
                        };
                        if !has_data {
                            return Ok(());
                        }
                        let reg = build_store_registry_with_auth(
                            plugin_name,
                            plugin_version,
                            conn_opener,
                            conn_auth,
                            conn_shutdown.clone(),
                        )?;
                        RpcPeer::serve(reader, w, reg, Some(conn_shutdown)).await;
                        Ok(())
                    });
                }
                Err(e) => {
                    eprintln!("[store] accept error on {}: {e}", socket_path.display());
                    break;
                }
            }
        }
    }
    shutdown.cancel();
    drop(listener);
    drop(cleanup);
    let _ = tokio::time::timeout(STORE_SHUTDOWN_DRAIN_TIMEOUT, async {
        while conns.join_next().await.is_some() {}
    })
    .await;
    conns.abort_all();
    sig_task.abort();
    let _ = sig_task.await;
    match fatal_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(not(unix))]
pub async fn run_unix_store_server(
    _plugin_name: &'static str,
    _plugin_version: Option<&'static str>,
    _opener: Arc<dyn StoreServerOpener>,
    _socket_path: &Path,
) -> Result<(), String> {
    Err("unix socket store server is only supported on unix platforms".into())
}

#[cfg(not(unix))]
pub async fn run_unix_store_server_with_init(
    _plugin_name: &'static str,
    _plugin_version: Option<&'static str>,
    _opener: Arc<dyn StoreServerOpener>,
    _socket_path: &Path,
    _store_initializer: Option<StoreInitFn>,
) -> Result<(), String> {
    Err("unix socket store server is only supported on unix platforms".into())
}

#[cfg(not(unix))]
pub async fn run_unix_store_server_with_auth(
    _plugin_name: &'static str,
    _plugin_version: Option<&'static str>,
    _opener: Arc<dyn StoreServerOpener>,
    _socket_path: &Path,
    _configure_auth: impl FnOnce(StoreServerAuth) -> StoreServerAuth,
) -> Result<(), String> {
    Err("unix socket store server is only supported on unix platforms".into())
}

#[cfg(not(unix))]
pub async fn run_unix_store_server_with_opts(
    _plugin_name: &'static str,
    _plugin_version: Option<&'static str>,
    _opener: Arc<dyn StoreServerOpener>,
    _socket_path: &Path,
    _opts: UnixStoreServerOpts,
) -> Result<(), String> {
    Err("unix socket store server is only supported on unix platforms".into())
}

#[cfg(not(unix))]
pub async fn run_unix_store_server_with_opts_and_init(
    _plugin_name: &'static str,
    _plugin_version: Option<&'static str>,
    _opener: Arc<dyn StoreServerOpener>,
    _socket_path: &Path,
    _opts: UnixStoreServerOpts,
    _store_initializer: Option<StoreInitFn>,
) -> Result<(), String> {
    Err("unix socket store server is only supported on unix platforms".into())
}

#[cfg(not(unix))]
pub async fn run_unix_store_server_with_opts_and_auth(
    _plugin_name: &'static str,
    _plugin_version: Option<&'static str>,
    _opener: Arc<dyn StoreServerOpener>,
    _socket_path: &Path,
    _opts: UnixStoreServerOpts,
    _configure_auth: impl FnOnce(StoreServerAuth) -> StoreServerAuth,
) -> Result<(), String> {
    Err("unix socket store server is only supported on unix platforms".into())
}

/// Connects an [`crate::RpcStoreBackend`] in-process over a `tokio::io::duplex` pair to a
/// [`StoreServerOpener`] for parity tests with zero child process spawn.
pub fn connect_in_process_for_test(
    opener: Arc<dyn StoreServerOpener>,
    open: StoreOpenParams,
) -> Result<crate::RpcStoreBackend, String> {
    crate::RpcStoreBackend::connect_in_process_registry(
        move |shutdown| build_store_registry("store-test", Some("0.1.0"), opener, shutdown),
        open,
    )
}

/// Connects an [`crate::RpcStoreBackend`] in-process over a `tokio::io::duplex` pair to an
/// authenticated [`StoreServerOpener`] using `client_auth_token` (or `None` to test
/// unauthenticated rejection).
pub fn connect_in_process_authenticated_for_test(
    opener: Arc<dyn StoreServerOpener>,
    server_auth: StoreServerAuth,
    client_auth_token: Option<String>,
    open: StoreOpenParams,
) -> Result<crate::RpcStoreBackend, String> {
    crate::RpcStoreBackend::connect_in_process_registry_with_token(
        move |shutdown| {
            build_store_registry_with_auth(
                "store-test",
                Some("0.1.0"),
                opener,
                server_auth,
                shutdown,
            )
        },
        client_auth_token,
        open,
    )
}

#[cfg(all(test, unix))]
mod unix_store_server_tests {
    use super::is_temp_socket_path;
    use std::path::Path;

    #[test]
    fn temp_socket_path_classifies_temp_and_persistent_paths() {
        assert!(is_temp_socket_path(Path::new("/tmp/task_run/store.db.sock")));
        assert!(is_temp_socket_path(Path::new("/var/tmp/store.db.sock")));
        assert!(is_temp_socket_path(&std::env::temp_dir().join("sub/store.db.sock")));
        assert!(!is_temp_socket_path(Path::new(
            "/var/lib/impromptu/store.db.sock"
        )));
        assert!(!is_temp_socket_path(Path::new("/tmpdata/store.db.sock")));
    }
}
