//! Owner-only per-session Unix domain socket rendezvous bridging live agent
//! `impromptu-computer` OOP sessions to the Workbench UI server
//! (`specs/computer-use.md` §2.4) with `0 LOC` in `core/` or `imp/`.
//!
//! Layout under a single store-scoped `0700` root `<root>`:
//! - `<root>/cs-<12-hex>/` (`0700`, `create_new`, non-symlink, `uid == euid`)
//!   - `ctl.sock` (`0600`, `UnixListener`, `UCred` `uid == euid` checked on accept)
//!   - `ctl.token` (`0600`, 256-bit CSPRNG hex capability token, constant-time checked)
//!   - `lease.json` (`0600`, atomic rename, non-secret discovery metadata)
//!
//! All files and the session directory are removed on session close or `Drop`.

use crate::backend::BackendKind;
use crate::config::set_mode_0700;
use crate::contract::{
    LiveA11yParams, LiveA11yResult, LiveFrameParams, LiveFrameResult, SessionControlParams,
    SessionState, TakeoverInputParams, TakeoverInputResult, METHOD_COMPUTER_A11Y,
    METHOD_COMPUTER_CONTROL, METHOD_COMPUTER_FRAME, METHOD_COMPUTER_SESSIONS,
    METHOD_COMPUTER_TAKEOVER_INPUT,
};
use crate::desktop::isolation::write_file_0600_new;
use crate::session::SessionManager;
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::state::{canonical_store_path_str_with, is_human_principal, is_noop_target};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use zeroize::{Zeroize, Zeroizing};

/// Fixed interior suffix length `/cs-0123456789ab/ctl.sock` (25 bytes).
pub const RENDEZVOUS_SUFFIX_LEN: usize = 25;
/// Maximum total `sun_path` budget leaving margin for macOS (104 B) and Linux (108 B).
pub const MAX_RENDEZVOUS_SUN_PATH: usize = 100;
/// Maximum NDJSON request line accepted over `ctl.sock` (64 KiB).
pub const MAX_CTL_REQ_BYTES: usize = 64 * 1024;
const CTL_IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONCURRENT_CTL_CONNS: usize = 64;
const CTL_SOCK_NAME: &str = "ctl.sock";
const CTL_TOKEN_NAME: &str = "ctl.token";
const LEASE_FILE_NAME: &str = "lease.json";
const MAX_ID_ATTEMPTS: usize = 32;
const SHORT_UNIX_TMP: &str = "/tmp";
const RUNTIME_DIR_ENV: &str = "XDG_RUNTIME_DIR";
const NOSTORE_TARGET: &str = "nostore";

/// Non-secret session discovery metadata persisted at `<root>/<session_id>/lease.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLease {
    pub session_id: String,
    pub store_target: String,
    pub owner_pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    pub backend: BackendKind,
    pub state: SessionState,
    pub opened_at_ms: i64,
    pub socket_path: String,
}

#[derive(Deserialize)]
struct CtlRequest {
    token: String,
    method: String,
    #[serde(default)]
    params: Value,
}

/// FNV-1a 64-bit hash formatted as 16 lowercase hex chars (shared with the host UI relay).
pub fn fnv1a_64_hex(input: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in input {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// Canonicalizes a Store target via [`canonical_store_path_str_with`]
/// so agent OOP children and the host UI relay compute the exact same rendezvous
/// root and remote store URIs stay redacted.
pub fn canonical_store_target(raw: Option<&str>) -> String {
    let Some(trimmed) = opt_trimmed(raw) else {
        return NOSTORE_TARGET.to_string();
    };
    if trimmed == NOSTORE_TARGET || is_noop_target(&trimmed) {
        return trimmed;
    }
    canonical_store_path_str_with(Path::new(&trimmed), |dir| fs::canonicalize(dir).ok())
}

/// Computes the deterministic store-scoped rendezvous root directory
/// (`specs/computer-use.md` §2.4).
pub fn resolve_rendezvous_root(
    store_target: Option<&str>,
    env: &BTreeMap<String, String>,
) -> (PathBuf, String) {
    let canon_target = canonical_store_target(store_target);
    let store_key = fnv1a_64_hex(canon_target.as_bytes());
    let uid = current_uid();

    let runtime_override = match env.get(RUNTIME_DIR_ENV) {
        Some(v) => opt_trimmed(Some(v)),
        None => std::env::var(RUNTIME_DIR_ENV)
            .ok()
            .and_then(|s| opt_trimmed(Some(&s))),
    };
    if let Some(raw) = runtime_override {
        let p = PathBuf::from(raw);
        if p.is_absolute() && is_usable_runtime_dir(&p, uid) {
            let cand = p.join(format!("cu-{store_key}"));
            if root_fits_sun_path(&cand) {
                return (cand, canon_target);
            }
        }
    }

    let tmp_base = env
        .get("TMPDIR")
        .cloned()
        .or_else(|| std::env::var("TMPDIR").ok())
        .and_then(|s| opt_trimmed(Some(&s)))
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(std::env::temp_dir);
    let cand = tmp_base.join(format!("imp-cu-{uid}")).join(&store_key);
    if root_fits_sun_path(&cand) {
        return (cand, canon_target);
    }

    (
        PathBuf::from(SHORT_UNIX_TMP)
            .join(format!("imp-cu-{uid}"))
            .join(&store_key),
        canon_target,
    )
}

fn is_usable_runtime_dir(path: &Path, uid: u32) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.uid() == uid
            && (meta.mode() & 0o077) == 0
            && (meta.mode() & 0o700) == 0o700
            && nix::unistd::access(path, nix::unistd::AccessFlags::W_OK | nix::unistd::AccessFlags::X_OK).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = uid;
        false
    }
}

fn root_fits_sun_path(root: &Path) -> bool {
    root.as_os_str().len().saturating_add(RENDEZVOUS_SUFFIX_LEN) <= MAX_RENDEZVOUS_SUN_PATH
}

fn current_uid() -> u32 {
    #[cfg(unix)]
    {
        nix::unistd::geteuid().as_raw()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// Generates a globally unique `cs-<12-hex>` session ID (48 CSPRNG bits).
pub fn mint_session_id() -> Result<String, String> {
    let mut bytes = [0u8; 6];
    fill_csprng(&mut bytes)?;
    Ok(format!("cs-{}", hex::encode(bytes)))
}

/// Returns `true` when `id` matches `cs-<12-hex>`.
pub fn is_valid_session_id(id: &str) -> bool {
    let Some(hex_part) = id.strip_prefix("cs-") else {
        return false;
    };
    hex_part.len() == 12
        && hex_part
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn mint_token_hex256() -> Result<Zeroizing<String>, String> {
    let mut bytes = [0u8; 32];
    fill_csprng(&mut bytes)?;
    let out = Zeroizing::new(hex::encode(bytes));
    bytes.zeroize();
    Ok(out)
}

fn fill_csprng(buf: &mut [u8]) -> Result<(), String> {
    #[cfg(unix)]
    {
        let mut f = fs::File::open("/dev/urandom")
            .map_err(|e| format!("open /dev/urandom for rendezvous CSPRNG: {e}"))?;
        f.read_exact(buf)
            .map_err(|e| format!("read /dev/urandom for rendezvous CSPRNG: {e}"))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        Err("rendezvous CSPRNG requires Unix /dev/urandom".into())
    }
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn ensure_owned_0700_dir(path: &Path) -> Result<(), String> {
    for _ in 0..2 {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(format!(
                        "rendezvous directory '{}' must be a real non-symlink directory",
                        path.display()
                    ));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if meta.uid() != current_uid() {
                        return Err(format!(
                            "rendezvous directory '{}' is not owned by current uid",
                            path.display()
                        ));
                    }
                }
                return set_mode_0700(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    if is_imp_cu_dir(parent) {
                        ensure_owned_0700_dir(parent)?;
                    } else if !parent.exists() {
                        fs::create_dir_all(parent).map_err(|pe| {
                            format!("create rendezvous parent '{}': {pe}", parent.display())
                        })?;
                    }
                }
                match create_new_0700_dir(path) {
                    Ok(()) => return Ok(()),
                    Err(ce) if ce.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(ce) => {
                        return Err(format!("create rendezvous dir '{}': {ce}", path.display()));
                    }
                }
            }
            Err(e) => return Err(format!("stat rendezvous dir '{}': {e}", path.display())),
        }
    }
    Err(format!(
        "rendezvous directory '{}' changed concurrently",
        path.display()
    ))
}

fn is_imp_cu_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("imp-cu-"))
}

fn ensure_rendezvous_root(root: &Path) -> Result<(), String> {
    if let Some(parent) = root.parent().filter(|p| !p.as_os_str().is_empty()) {
        // Ensure parent `imp-cu-<uid>` is also 0700-owned when inside tmpdir.
        if is_imp_cu_dir(parent) {
            ensure_owned_0700_dir(parent)?;
        } else {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "create rendezvous root parent '{}': {e}",
                    parent.display()
                )
            })?;
        }
    }
    ensure_owned_0700_dir(root)
}

fn create_new_0700_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut b = fs::DirBuilder::new();
        b.mode(0o700);
        b.create(path)?;
        let _ = set_mode_0700(path);
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path)
    }
}

/// Active per-session rendezvous server handle. Dropping or calling `shutdown()`
/// cancels the accept loop and removes `<root>/<session_id>/` (socket, token,
/// and lease).
pub struct SessionRendezvousHandle {
    dir: PathBuf,
    lease_path: PathBuf,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
    lease: std::sync::Mutex<SessionLease>,
}

impl SessionRendezvousHandle {
    /// Atomically allocates a `cs-<12-hex>` session directory under `root`,
    /// binds `ctl.sock` (`0600`), writes `ctl.token` (`0600`) and `lease.json`
    /// (`0600`), and spawns the authenticated NDJSON control server.
    pub fn start(
        root: &Path,
        store_target: String,
        agent_id: Option<String>,
        principal: Option<String>,
        backend: BackendKind,
        manager: SessionManager,
    ) -> Result<(String, Self), String> {
        ensure_rendezvous_root(root)?;
        let mut chosen_id = None;
        let mut chosen_dir = None;
        for _ in 0..MAX_ID_ATTEMPTS {
            let sid = mint_session_id()?;
            let dir = root.join(&sid);
            match create_new_0700_dir(&dir) {
                Ok(()) => {
                    chosen_id = Some(sid);
                    chosen_dir = Some(dir);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Another session may have just pruned the empty root dir on shutdown.
                    ensure_rendezvous_root(root)?;
                    continue;
                }
                Err(e) => {
                    return Err(format!(
                        "create rendezvous session dir '{}': {e}",
                        dir.display()
                    ));
                }
            }
        }
        let (session_id, dir) = match (chosen_id, chosen_dir) {
            (Some(s), Some(d)) => (s, d),
            _ => return Err("failed to allocate unique rendezvous session ID".into()),
        };

        let cleanup_on_err = remove_session_dir_and_empty_parents;

        let token = match mint_token_hex256() {
            Ok(t) => t,
            Err(e) => {
                cleanup_on_err(&dir);
                return Err(e);
            }
        };
        let token_path = dir.join(CTL_TOKEN_NAME);
        if let Err(e) = write_file_0600_new(&token_path, token.as_bytes()) {
            cleanup_on_err(&dir);
            return Err(format!("write ctl.token: {e}"));
        }

        let sock_path = dir.join(CTL_SOCK_NAME);
        let listener = match UnixListener::bind(&sock_path) {
            Ok(l) => l,
            Err(e) => {
                cleanup_on_err(&dir);
                return Err(format!("bind rendezvous socket '{}': {e}", sock_path.display()));
            }
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)) {
                drop(listener);
                cleanup_on_err(&dir);
                return Err(format!("chmod 0600 ctl.sock: {e}"));
            }
        }

        let lease = SessionLease {
            session_id: session_id.clone(),
            store_target,
            owner_pid: std::process::id(),
            agent_id,
            principal,
            backend,
            state: SessionState::Active,
            opened_at_ms: now_epoch_ms(),
            socket_path: sock_path.to_string_lossy().into_owned(),
        };
        let lease_path = dir.join(LEASE_FILE_NAME);
        if let Err(e) = write_lease_atomic(&dir, &lease_path, &lease) {
            drop(listener);
            cleanup_on_err(&dir);
            return Err(e);
        }

        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let sid_for_task = session_id.clone();
        let token_arc = Arc::new(token);
        let task = tokio::spawn(async move {
            serve_listener(listener, sid_for_task, token_arc, manager, task_cancel).await;
        });

        Ok((
            session_id,
            Self {
                dir,
                lease_path,
                cancel,
                task: Some(task),
                lease: std::sync::Mutex::new(lease),
            },
        ))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn socket_path(&self) -> PathBuf {
        self.dir.join(CTL_SOCK_NAME)
    }

    pub fn token_path(&self) -> PathBuf {
        self.dir.join(CTL_TOKEN_NAME)
    }

    pub fn update_state(&self, state: SessionState) {
        let updated = {
            let mut g = impromptu_core::lock_or_recover(&self.lease);
            if g.state == state {
                return;
            }
            g.state = state;
            g.clone()
        };
        let _ = write_lease_atomic(&self.dir, &self.lease_path, &updated);
    }

    pub async fn shutdown(&mut self) {
        self.cancel.cancel();
        if let Some(t) = self.task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), t).await;
        }
        remove_session_dir_and_empty_parents(&self.dir);
    }
}

impl Drop for SessionRendezvousHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(t) = self.task.take() {
            t.abort();
        }
        remove_session_dir_and_empty_parents(&self.dir);
    }
}

/// Removes `<root>/<session_id>/` and best-effort prunes empty owned rendezvous
/// parent directories (`cu-<store_key>` or `imp-cu-<uid>/<store_key>`) so
/// shutdown leaves zero empty directories in `TMPDIR` without disturbing
/// sibling active sessions or caller-owned temp roots.
fn remove_session_dir_and_empty_parents(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
    let Some(root) = dir.parent() else {
        return;
    };
    let root_name = root.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let parent = root.parent();
    let parent_is_imp_cu = parent
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("imp-cu-"));
    if parent_is_imp_cu || root_name.starts_with("cu-") {
        let _ = fs::remove_dir(root);
    }
    if parent_is_imp_cu {
        if let Some(p) = parent {
            let _ = fs::remove_dir(p);
        }
    }
}

fn write_lease_atomic(dir: &Path, lease_path: &Path, lease: &SessionLease) -> Result<(), String> {
    let bytes = serde_json::to_vec(lease).map_err(|e| format!("serialize lease: {e}"))?;
    let mut suffix = [0u8; 4];
    let _ = fill_csprng(&mut suffix);
    let tmp = dir.join(format!(".lease.{}.tmp", hex::encode(suffix)));
    write_file_0600_new(&tmp, &bytes)?;
    if let Err(e) = fs::rename(&tmp, lease_path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("rename lease.json: {e}"));
    }
    Ok(())
}

async fn serve_listener(
    listener: UnixListener,
    session_id: String,
    expected_token: Arc<Zeroizing<String>>,
    manager: SessionManager,
    cancel: CancellationToken,
) {
    let permits = Arc::new(Semaphore::new(MAX_CONCURRENT_CTL_CONNS));
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            accepted = listener.accept() => {
                let Ok((stream, _addr)) = accepted else {
                    if cancel.is_cancelled() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    continue;
                };
                if !verify_peer_uid(&stream) {
                    continue;
                }
                let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                    continue;
                };
                let sid = session_id.clone();
                let tok = Arc::clone(&expected_token);
                let mgr = manager.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let _ = handle_connection(stream, &sid, &tok, &mgr).await;
                });
            }
        }
    }
}

fn verify_peer_uid(stream: &UnixStream) -> bool {
    #[cfg(unix)]
    {
        stream
            .peer_cred()
            .is_ok_and(|cred| cred.uid() == current_uid())
    }
    #[cfg(not(unix))]
    {
        let _ = stream;
        false
    }
}

fn zeroize_takeover_json(v: &mut Value) {
    if let Some(map) = v.as_object_mut() {
        for field in ["key", "text"] {
            if let Some(Value::String(s)) = map.get_mut(field) {
                s.zeroize();
            }
        }
    }
}

fn ct_token_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

async fn handle_connection(
    stream: UnixStream,
    session_id: &str,
    expected_token: &str,
    manager: &SessionManager,
) -> Result<(), String> {
    let (mut read_half, mut write_half) = stream.into_split();
    let mut line = Zeroizing::new(Vec::with_capacity(512));
    let n = tokio::time::timeout(
        CTL_IO_TIMEOUT,
        read_bounded_line(&mut read_half, &mut line, MAX_CTL_REQ_BYTES),
    )
    .await
    .map_err(|_| "read ctl request timed out".to_string())??;
    if n == 0 {
        return Ok(());
    }
    let parsed: Result<CtlRequest, _> = serde_json::from_slice(&line);
    // Zeroize raw request buffer immediately so takeover keystrokes never linger in heap memory.
    line.zeroize();
    let resp = match parsed {
        Err(_) => json!({ "ok": false, "code": "E_BAD_REQUEST", "error": "invalid control request JSON" }),
        Ok(mut req) => {
            let auth_ok = ct_token_eq(req.token.trim(), expected_token);
            req.token.zeroize();
            if !auth_ok {
                zeroize_takeover_json(&mut req.params);
                json!({ "ok": false, "code": "E_UNAUTHORIZED", "error": "invalid rendezvous capability token" })
            } else {
                dispatch_ctl_bounded(session_id, &req.method, req.params, manager).await
            }
        }
    };
    let mut out = serde_json::to_vec(&resp).map_err(|e| e.to_string())?;
    out.push(b'\n');
    tokio::time::timeout(CTL_IO_TIMEOUT, write_half.write_all(&out))
        .await
        .map_err(|_| "write ctl response timed out".to_string())?
        .map_err(|e| format!("write ctl response: {e}"))?;
    let _ = tokio::time::timeout(CTL_IO_TIMEOUT, write_half.shutdown()).await;
    Ok(())
}

async fn dispatch_ctl_bounded(
    session_id: &str,
    method: &str,
    params: Value,
    manager: &SessionManager,
) -> Value {
    // `handle_takeover_input` bounds its own lock wait and dispatch (and is
    // cancelled by Pause/Resume/Close); never drop it under an outer timeout
    // before its `release_all` cleanup finishes.
    if method == METHOD_COMPUTER_TAKEOVER_INPUT {
        return dispatch_ctl_method(session_id, method, params, manager).await;
    }
    let budget = if method == METHOD_COMPUTER_CONTROL {
        Duration::from_millis(manager.config().action_timeout_ms).saturating_add(CTL_IO_TIMEOUT)
    } else {
        CTL_IO_TIMEOUT
    };
    tokio::time::timeout(budget, dispatch_ctl_method(session_id, method, params, manager))
        .await
        .unwrap_or_else(|_| {
            json!({ "ok": false, "code": "E_TIMEOUT", "error": "control request timed out" })
        })
}

async fn read_bounded_line<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<usize, String> {
    // Each `ctl.sock` connection carries a single NDJSON request line; read
    // through a zeroized scratch buffer instead of `BufReader` so keystrokes
    // and tokens never linger in an un-zeroized reader buffer.
    let mut chunk = Zeroizing::new([0u8; 4096]);
    loop {
        let n = reader
            .read(&mut chunk[..])
            .await
            .map_err(|e| format!("read ctl request: {e}"))?;
        if n == 0 {
            return Ok(buf.len());
        }
        let avail = &chunk[..n];
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(pos) > max_bytes {
                buf.zeroize();
                return Err("ctl request exceeds 64 KiB cap".into());
            }
            buf.extend_from_slice(&avail[..pos]);
            return Ok(buf.len());
        }
        if buf.len().saturating_add(n) > max_bytes {
            buf.zeroize();
            return Err("ctl request exceeds 64 KiB cap".into());
        }
        buf.extend_from_slice(avail);
    }
}

async fn dispatch_ctl_method(
    session_id: &str,
    method: &str,
    params: Value,
    manager: &SessionManager,
) -> Value {
    match method {
        METHOD_COMPUTER_SESSIONS => {
            manager.reap_idle(None).await;
            match manager.session_summary(session_id) {
                Some(summary) => json!({ "ok": true, "result": summary }),
                None => json!({ "ok": false, "code": "E_NOT_FOUND", "error": "session not found" }),
            }
        }
        METHOD_COMPUTER_FRAME => {
            let parsed: Result<LiveFrameParams, _> = serde_json::from_value(params);
            let mut p = match parsed {
                Ok(p) => p,
                Err(e) => {
                    return json!({ "ok": false, "code": "E_INVALID_ARGS", "error": e.to_string() })
                }
            };
            if !p.actor.as_deref().is_some_and(is_human_principal) {
                return json!({ "ok": false, "code": "E_HUMAN_ONLY", "error": "human principal required for live frame" });
            }
            p.session_id = session_id.to_string();
            match manager.handle_live_frame(p).await {
                Ok(res) => match serde_json::to_value::<LiveFrameResult>(res) {
                    Ok(v) => json!({ "ok": true, "result": v }),
                    Err(e) => json!({ "ok": false, "code": "E_INTERNAL", "error": e.to_string() }),
                },
                Err(e) => err_json(&e),
            }
        }
        METHOD_COMPUTER_A11Y => {
            let parsed: Result<LiveA11yParams, _> = serde_json::from_value(params);
            let mut p = match parsed {
                Ok(p) => p,
                Err(e) => {
                    return json!({ "ok": false, "code": "E_INVALID_ARGS", "error": e.to_string() })
                }
            };
            if !p.actor.as_deref().is_some_and(is_human_principal) {
                return json!({ "ok": false, "code": "E_HUMAN_ONLY", "error": "human principal required for a11y inspection" });
            }
            p.session_id = session_id.to_string();
            match manager.handle_live_a11y(p).await {
                Ok(res) => match serde_json::to_value::<LiveA11yResult>(res) {
                    Ok(v) => json!({ "ok": true, "result": v }),
                    Err(e) => json!({ "ok": false, "code": "E_INTERNAL", "error": e.to_string() }),
                },
                Err(e) => err_json(&e),
            }
        }
        METHOD_COMPUTER_CONTROL => {
            let parsed: Result<SessionControlParams, _> = serde_json::from_value(params);
            let p = match parsed {
                Ok(p) => p,
                Err(e) => {
                    return json!({ "ok": false, "code": "E_INVALID_ARGS", "error": e.to_string() })
                }
            };
            if !p.actor.as_deref().is_some_and(is_human_principal) {
                return json!({ "ok": false, "code": "E_HUMAN_ONLY", "error": "human principal required for session control" });
            }
            match manager
                .control(
                    Some(session_id),
                    p.action,
                    p.reason.as_deref(),
                    p.actor.as_deref(),
                )
                .await
            {
                Ok(summary) => json!({ "ok": true, "result": summary }),
                Err(e) => err_json(&e),
            }
        }
        METHOD_COMPUTER_TAKEOVER_INPUT => {
            let mut raw_params = params;
            let parsed = TakeoverInputParams::deserialize(&raw_params);
            zeroize_takeover_json(&mut raw_params);
            let mut p = match parsed {
                Ok(p) => p,
                Err(_) => {
                    return json!({ "ok": false, "code": "E_INVALID_ARGS", "error": "invalid takeover_input payload" })
                }
            };
            p.session_id = session_id.to_string();
            let res = manager.handle_takeover_input(p).await;
            match res {
                Ok(r) => match serde_json::to_value::<TakeoverInputResult>(r) {
                    Ok(v) => json!({ "ok": true, "result": v }),
                    Err(_) => json!({ "ok": false, "code": "E_INTERNAL", "error": "failed to encode takeover result" }),
                },
                Err(e) => err_json(&e),
            }
        }
        _ => json!({ "ok": false, "code": "E_METHOD_NOT_FOUND", "error": "unknown rendezvous RPC method" }),
    }
}

fn err_json(msg: &str) -> Value {
    let code = if msg.contains("E_HUMAN_ONLY") {
        "E_HUMAN_ONLY"
    } else if msg.contains("E_TAKEOVER_REQUIRED") {
        "E_TAKEOVER_REQUIRED"
    } else if msg.contains("E_HOST_DIRECT") {
        "E_HOST_DIRECT"
    } else if msg.contains("E_PAUSED_TAKEOVER") {
        "E_PAUSED_TAKEOVER"
    } else if msg.contains("E_HUMAN_TAKEOVER") {
        "E_HUMAN_TAKEOVER"
    } else if msg.contains("not found") || msg.contains("unknown computer session") {
        "E_NOT_FOUND"
    } else if msg.contains("is closed") || msg.contains("is already closed") {
        "E_CONFLICT"
    } else {
        "E_FAILED"
    };
    json!({ "ok": false, "code": code, "error": msg })
}

/// Discovers active, confined `lease.json` entries under `root` matching
/// `expected_store_target`, pruning stale directories whose `owner_pid` is dead.
pub fn discover_confined_leases(root: &Path, expected_store_target: &str) -> Vec<SessionLease> {
    let Ok(root_meta) = fs::symlink_metadata(root) else {
        return Vec::new();
    };
    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
        return Vec::new();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if root_meta.uid() != current_uid() || (root_meta.mode() & 0o077) != 0 {
            return Vec::new();
        }
    }
    let Ok(canon_root) = fs::canonicalize(root) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&canon_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_valid_session_id(name) {
            continue;
        }
        let Ok(dmeta) = fs::symlink_metadata(&dir) else {
            continue;
        };
        if dmeta.file_type().is_symlink() || !dmeta.file_type().is_dir() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if dmeta.uid() != current_uid() || (dmeta.mode() & 0o077) != 0 {
                continue;
            }
        }
        let lease_path = dir.join(LEASE_FILE_NAME);
        let Ok(lmeta) = fs::symlink_metadata(&lease_path) else {
            continue;
        };
        if lmeta.file_type().is_symlink() || !lmeta.is_file() || lmeta.len() > 16 * 1024 {
            continue;
        }
        let Ok(raw) = fs::read(&lease_path) else {
            continue;
        };
        let Ok(lease) = serde_json::from_slice::<SessionLease>(&raw) else {
            continue;
        };
        if lease.session_id != name || lease.store_target != expected_store_target {
            continue;
        }
        if !pid_is_alive(lease.owner_pid) {
            let _ = fs::remove_dir_all(&dir);
            continue;
        }
        let expected_sock = canon_root.join(name).join(CTL_SOCK_NAME);
        let Ok(smeta) = fs::symlink_metadata(&expected_sock) else {
            continue;
        };
        if smeta.file_type().is_symlink() {
            continue;
        }
        if Path::new(&lease.socket_path) != expected_sock.as_path()
            && fs::canonicalize(&lease.socket_path).ok().as_deref() != Some(expected_sock.as_path())
        {
            continue;
        }
        out.push(lease);
    }
    out.sort_by(|a, b| a.opened_at_ms.cmp(&b.opened_at_ms).then_with(|| a.session_id.cmp(&b.session_id)));
    out
}

fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let Ok(raw) = i32::try_from(pid) else {
            return false;
        };
        matches!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None),
            Ok(()) | Err(nix::errno::Errno::EPERM)
        )
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}
