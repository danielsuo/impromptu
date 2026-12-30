//! Per-session isolation primitives for the Linux virtual `desktop` backend:
//! `0700` `sun_path`-safe runtime dirs, CSPRNG `0600` `MIT-MAGIC-COOKIE-1`
//! `Xauthority` encoding/parsing (zero `xauth` shell-outs, zero secrets in
//! `argv` or `Debug`), strict allowlisted/scrubbed child environments,
//! collision-free high display allocation, bounded PGID subprocess execution,
//! and private user/mount/network namespace wrapping (`bwrap` / `unshare`).

use crate::config::{create_dir_0700, set_mode_0700};
use crate::local_io::{should_scrub_env_var, ChildProcessGroup};
use impromptu_core::redact::redact_secrets;
use impromptu_core::tool::ChildStdio;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub const XAUTH_PROTO_MIT_MAGIC_COOKIE: &str = "MIT-MAGIC-COOKIE-1";
pub const XAUTH_FAMILY_WILD: u16 = 0xffff;
pub const XAUTH_COOKIE_LEN: usize = 16;
pub const MAX_XAUTH_BYTES: usize = 64 * 1024;
const MAX_XAUTH_DATA_LEN: usize = 256;

/// High display range reserved for managed ephemeral Xvfb sessions so they
/// never collide with host `:0`/`:1`, SSH `:10+`, or common `:99` displays.
pub const MIN_EPHEMERAL_DISPLAY: u32 = 10_000;
pub const MAX_EPHEMERAL_DISPLAY: u32 = 59_999;
pub const MAX_DISPLAY_LOCK_ATTEMPTS: usize = 64;

/// Maximum `runtime_dir` byte length so nested `AF_UNIX` sockets (such as
/// `x11/X59999`, `wayland-0`, and `atspi.sock`) fit inside `sun_path` on both
/// Linux (108 bytes) and macOS (104 bytes).
pub const MAX_RUNTIME_DIR_LEN: usize = 80;

pub const DEFAULT_SAFE_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const DEFAULT_TERM: &str = "xterm-256color";
const SHORT_UNIX_TMP: &str = "/tmp";
pub const HOST_X11_SOCKET_DIR: &str = "/tmp/.X11-unix";

const TERM_GRACE: Duration = Duration::from_millis(1_500);
const KILL_WAIT: Duration = Duration::from_millis(2_000);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const NS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Strict allowlist of non-secret host environment keys forwarded into isolated
/// desktop children (every entry is also checked with `should_scrub_env_var`).
/// Ambient `DISPLAY`, `WAYLAND_DISPLAY`, `XAUTHORITY`, `HOME`,
/// `XDG_RUNTIME_DIR`, `DBUS_*`, `AT_SPI_BUS_ADDRESS`, `SSH_AUTH_SOCK`, proxies,
/// `LD_*`, and all secret/token variables are unconditionally dropped.
pub const ALLOWED_INHERITED_ENV_KEYS: &[&str] = &[
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "TZ",
    "TERM",
];

/// Zeroize-on-drop X11 authorization cookie whose `Debug` output never reveals
/// cookie bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct XauthCookie {
    name: String,
    data: Zeroizing<Vec<u8>>,
}

impl XauthCookie {
    pub fn new(name: impl Into<String>, data: Vec<u8>) -> Result<Self, String> {
        let name = name.into();
        if name != XAUTH_PROTO_MIT_MAGIC_COOKIE {
            return Err(format!("unsupported X11 auth protocol '{name}'"));
        }
        if data.is_empty() || data.len() > MAX_XAUTH_DATA_LEN {
            return Err(format!(
                "invalid X11 auth cookie length {} (expected 1..={MAX_XAUTH_DATA_LEN})",
                data.len()
            ));
        }
        Ok(Self {
            name,
            data: Zeroizing::new(data),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }
}

impl std::fmt::Debug for XauthCookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("XauthCookie")
            .field("name", &self.name)
            .field("data", &"[REDACTED]")
            .finish()
    }
}

/// Reads `out.len()` cryptographically random bytes from `/dev/urandom`,
/// failing closed rather than falling back to a weak PRNG.
pub fn fill_csprng(out: &mut [u8]) -> Result<(), String> {
    let mut f = File::open("/dev/urandom")
        .map_err(|e| format!("open /dev/urandom for CSPRNG bytes: {e}"))?;
    f.read_exact(out)
        .map_err(|e| format!("read /dev/urandom for CSPRNG bytes: {e}"))
}

/// Generates a fresh 128-bit `MIT-MAGIC-COOKIE-1` from `/dev/urandom`.
pub fn generate_xauth_cookie() -> Result<XauthCookie, String> {
    let mut raw = Zeroizing::new([0u8; XAUTH_COOKIE_LEN]);
    fill_csprng(raw.as_mut_slice())?;
    XauthCookie::new(XAUTH_PROTO_MIT_MAGIC_COOKIE, raw.to_vec())
}

/// Encodes one standard Xau binary record (`FamilyWild`, big-endian `u16`
/// length-prefixed fields) into a zeroize-on-drop buffer.
pub fn encode_xauthority_entry(
    display_num: Option<u32>,
    cookie: &XauthCookie,
) -> Result<Zeroizing<Vec<u8>>, String> {
    let number = display_num.map_or_else(String::new, |n| n.to_string());
    let mut buf = Zeroizing::new(Vec::with_capacity(64));
    buf.extend_from_slice(&XAUTH_FAMILY_WILD.to_be_bytes());
    push_xau_field(&mut buf, b"")?;
    push_xau_field(&mut buf, number.as_bytes())?;
    push_xau_field(&mut buf, cookie.name().as_bytes())?;
    push_xau_field(&mut buf, cookie.data())?;
    Ok(buf)
}

fn push_xau_field(buf: &mut Vec<u8>, bytes: &[u8]) -> Result<(), String> {
    let len = u16::try_from(bytes.len())
        .map_err(|_| format!("Xauthority field length {} exceeds u16", bytes.len()))?;
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(bytes);
    Ok(())
}

/// Writes a fresh `0600` file exclusively (`O_CREAT | O_EXCL`), failing if the
/// target already exists (preventing symlink clobbering).
pub fn write_file_0600_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("create 0600 file '{}': {e}", path.display()))?;
    file.write_all(bytes)
        .map_err(|e| format!("write 0600 file '{}': {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod 0600 '{}': {e}", path.display()))?;
    }
    Ok(())
}

/// Writes a `0600` per-session `Xauthority` file directly without invoking
/// `xauth` or placing the cookie in `argv`.
pub fn write_xauthority_0600(
    path: &Path,
    display_num: u32,
    cookie: &XauthCookie,
) -> Result<(), String> {
    let encoded = encode_xauthority_entry(Some(display_num), cookie)?;
    write_file_0600_new(path, &encoded)
}

/// Strictly parses a binary `Xauthority` payload (never echoing raw bytes in
/// errors) and selects the best matching `MIT-MAGIC-COOKIE-1` entry for
/// `display_hint` (exact display number first, then wildcard empty number, then
/// first entry when `display_hint` is `None`).
pub fn parse_xauthority(
    bytes: &[u8],
    display_hint: Option<u32>,
) -> Result<Option<XauthCookie>, String> {
    if bytes.len() > MAX_XAUTH_BYTES {
        return Err(format!(
            "Xauthority payload exceeds max {MAX_XAUTH_BYTES} bytes"
        ));
    }
    let hint_str = display_hint.map(|n| n.to_string());
    let mut pos = 0usize;
    let mut wildcard: Option<XauthCookie> = None;
    let mut first_any: Option<XauthCookie> = None;

    while pos < bytes.len() {
        let _family = read_be_u16(bytes, &mut pos)?;
        let _addr = read_xau_field(bytes, &mut pos)?;
        let number = read_xau_field(bytes, &mut pos)?;
        let name = read_xau_field(bytes, &mut pos)?;
        let data = read_xau_field(bytes, &mut pos)?;
        if name != XAUTH_PROTO_MIT_MAGIC_COOKIE.as_bytes() {
            continue;
        }
        let cookie = XauthCookie::new(XAUTH_PROTO_MIT_MAGIC_COOKIE, data.to_vec())?;
        if let Some(ref want) = hint_str {
            if number == want.as_bytes() {
                return Ok(Some(cookie));
            }
            if number.is_empty() && wildcard.is_none() {
                wildcard = Some(cookie);
            }
        } else if number.is_empty() && wildcard.is_none() {
            wildcard = Some(cookie);
        } else if first_any.is_none() {
            first_any = Some(cookie);
        }
    }

    Ok(wildcard.or(first_any))
}

fn read_be_u16(bytes: &[u8], pos: &mut usize) -> Result<u16, String> {
    let end = pos
        .checked_add(2)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "truncated Xauthority record header".to_string())?;
    let val = u16::from_be_bytes([bytes[*pos], bytes[*pos + 1]]);
    *pos = end;
    Ok(val)
}

fn read_xau_field<'a>(bytes: &'a [u8], pos: &mut usize) -> Result<&'a [u8], String> {
    let len = usize::from(read_be_u16(bytes, pos)?);
    let end = pos
        .checked_add(len)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "truncated Xauthority record field".to_string())?;
    let slice = &bytes[*pos..end];
    *pos = end;
    Ok(slice)
}

/// Reads and parses an explicit `Xauthority` file without following symlinks
/// (`O_NOFOLLOW` on Unix), enforcing a strict `64 KiB` bound and zeroizing the
/// raw buffer on drop.
pub fn read_xauthority_file(
    path: &Path,
    display_hint: Option<u32>,
) -> Result<Option<XauthCookie>, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("stat Xauthority file '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "refusing symlinked Xauthority file '{}'",
            path.display()
        ));
    }
    if !meta.is_file() {
        return Err(format!(
            "Xauthority path '{}' is not a regular file",
            path.display()
        ));
    }
    if meta.len() > MAX_XAUTH_BYTES as u64 {
        return Err(format!(
            "Xauthority file '{}' exceeds max {MAX_XAUTH_BYTES} bytes",
            path.display()
        ));
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(
            (nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits(),
        );
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("open Xauthority file '{}': {e}", path.display()))?;
    let fmeta = file
        .metadata()
        .map_err(|e| format!("fstat Xauthority file '{}': {e}", path.display()))?;
    if !fmeta.is_file() {
        return Err(format!(
            "Xauthority path '{}' is not a regular file",
            path.display()
        ));
    }
    let mut buf = Zeroizing::new(Vec::new());
    file.take((MAX_XAUTH_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read Xauthority file '{}': {e}", path.display()))?;
    parse_xauthority(&buf, display_hint)
}

/// Owned `0700` ephemeral runtime directory tree for one `desktop` session.
pub struct RuntimeDir {
    dir: Option<TempDir>,
    root: PathBuf,
    home: PathBuf,
    x11: PathBuf,
    config: PathBuf,
    cache: PathBuf,
    data: PathBuf,
    state: PathBuf,
    tmp: PathBuf,
}

impl RuntimeDir {
    /// Creates a `0700` ephemeral runtime directory with isolated `home`, `x11`,
    /// `config`, `cache`, `data`, `state`, and `tmp` subdirectories, keeping the
    /// root path short enough for `AF_UNIX` `sun_path`.
    pub fn create() -> Result<Self, String> {
        let mut td = tempfile::Builder::new()
            .prefix("imp-cd-")
            .tempdir()
            .map_err(|e| format!("create ephemeral desktop runtime dir: {e}"))?;
        #[cfg(unix)]
        if td.path().as_os_str().len() > MAX_RUNTIME_DIR_LEN {
            let short_base = Path::new(SHORT_UNIX_TMP);
            if short_base.is_dir() {
                drop(td);
                td = tempfile::Builder::new()
                    .prefix("imp-cd-")
                    .tempdir_in(short_base)
                    .map_err(|e| format!("create short ephemeral desktop runtime dir: {e}"))?;
            }
        }
        #[cfg(not(unix))]
        let _ = SHORT_UNIX_TMP;
        if td.path().as_os_str().len() > MAX_RUNTIME_DIR_LEN {
            return Err(format!(
                "desktop runtime dir path '{}' ({} bytes) exceeds AF_UNIX limit {MAX_RUNTIME_DIR_LEN}",
                td.path().display(),
                td.path().as_os_str().len()
            ));
        }
        let root = td.path().to_path_buf();
        set_mode_0700(&root)?;
        let home = root.join("home");
        let x11 = root.join("x11");
        let config = root.join("config");
        let cache = root.join("cache");
        let data = root.join("data");
        let state = root.join("state");
        let tmp = root.join("tmp");
        for sub in [&home, &x11, &config, &cache, &data, &state, &tmp] {
            create_dir_0700(sub)?;
        }
        Ok(Self {
            dir: Some(td),
            root,
            home,
            x11,
            config,
            cache,
            data,
            state,
            tmp,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn x11_dir(&self) -> &Path {
        &self.x11
    }

    pub fn config_dir(&self) -> &Path {
        &self.config
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache
    }

    pub fn data_dir(&self) -> &Path {
        &self.data
    }

    pub fn state_dir(&self) -> &Path {
        &self.state
    }

    pub fn tmp_dir(&self) -> &Path {
        &self.tmp
    }

    /// Removes the entire runtime directory tree immediately (idempotent).
    pub fn cleanup(&mut self) {
        if let Some(td) = self.dir.take() {
            let path = td.path().to_path_buf();
            if td.close().is_err() {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }
}

impl Drop for RuntimeDir {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// Display-specific bindings injected into an isolated desktop child env.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionDisplayEnv {
    X11 {
        display: String,
        xauthority: PathBuf,
    },
    Wayland {
        /// `None` while launching a compositor so it creates a fresh socket in
        /// `xdg_runtime_dir` instead of nesting inside another compositor.
        wayland_display: Option<String>,
        /// Optional override (used only for attached Wayland sockets so
        /// `libwayland` finds the socket while `HOME`/`TMPDIR` stay private).
        xdg_runtime_dir_override: Option<PathBuf>,
        headless_wlroots: bool,
        swaysock: Option<PathBuf>,
    },
    None,
}

/// Specification for [`build_isolated_env`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEnvSpec {
    pub runtime_root: PathBuf,
    pub home_dir: PathBuf,
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub tmp_dir: PathBuf,
    pub display: SessionDisplayEnv,
    pub atspi_bus_address: Option<String>,
}

impl SessionEnvSpec {
    pub fn from_runtime(
        rt: &RuntimeDir,
        display: SessionDisplayEnv,
        atspi_bus_address: Option<String>,
    ) -> Self {
        Self {
            runtime_root: rt.root().to_path_buf(),
            home_dir: rt.home().to_path_buf(),
            config_dir: rt.config_dir().to_path_buf(),
            cache_dir: rt.cache_dir().to_path_buf(),
            data_dir: rt.data_dir().to_path_buf(),
            state_dir: rt.state_dir().to_path_buf(),
            tmp_dir: rt.tmp_dir().to_path_buf(),
            display,
            atspi_bus_address,
        }
    }
}

/// Builds a strictly allowlisted, secret-scrubbed environment map for an
/// isolated desktop child process. Never reads or forwards ambient `DISPLAY`,
/// `WAYLAND_DISPLAY`, `XAUTHORITY`, `HOME`, `XDG_RUNTIME_DIR`, or `DBUS_*`.
pub fn build_isolated_env(
    parent_env: &BTreeMap<String, String>,
    spec: &SessionEnvSpec,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for &key in ALLOWED_INHERITED_ENV_KEYS {
        if should_scrub_env_var(key) {
            continue;
        }
        if let Some(val) = parent_env.get(key) {
            if !val.is_empty() && !val.contains('\0') {
                env.insert(key.to_string(), val.clone());
            }
        }
    }
    env.entry("PATH".to_string())
        .or_insert_with(|| DEFAULT_SAFE_PATH.to_string());
    env.entry("TERM".to_string())
        .or_insert_with(|| DEFAULT_TERM.to_string());

    env.insert("HOME".into(), spec.home_dir.to_string_lossy().into_owned());
    env.insert(
        "XDG_RUNTIME_DIR".into(),
        spec.runtime_root.to_string_lossy().into_owned(),
    );
    env.insert(
        "XDG_CONFIG_HOME".into(),
        spec.config_dir.to_string_lossy().into_owned(),
    );
    env.insert(
        "XDG_CACHE_HOME".into(),
        spec.cache_dir.to_string_lossy().into_owned(),
    );
    env.insert(
        "XDG_DATA_HOME".into(),
        spec.data_dir.to_string_lossy().into_owned(),
    );
    env.insert(
        "XDG_STATE_HOME".into(),
        spec.state_dir.to_string_lossy().into_owned(),
    );
    env.insert("TMPDIR".into(), spec.tmp_dir.to_string_lossy().into_owned());

    match &spec.display {
        SessionDisplayEnv::X11 {
            display,
            xauthority,
        } => {
            env.insert("DISPLAY".into(), display.clone());
            env.insert(
                "XAUTHORITY".into(),
                xauthority.to_string_lossy().into_owned(),
            );
            env.insert("XDG_SESSION_TYPE".into(), "x11".into());
        }
        SessionDisplayEnv::Wayland {
            wayland_display,
            xdg_runtime_dir_override,
            headless_wlroots,
            swaysock,
        } => {
            if let Some(dir) = xdg_runtime_dir_override {
                env.insert("XDG_RUNTIME_DIR".into(), dir.to_string_lossy().into_owned());
            }
            if let Some(wd) = wayland_display {
                env.insert("WAYLAND_DISPLAY".into(), wd.clone());
            }
            env.insert("XDG_SESSION_TYPE".into(), "wayland".into());
            if *headless_wlroots {
                env.insert("WLR_BACKENDS".into(), "headless".into());
                env.insert("WLR_LIBINPUT_NO_DEVICES".into(), "1".into());
                env.insert("WLR_RENDERER".into(), "pixman".into());
                env.insert("WLR_HEADLESS_OUTPUTS".into(), "1".into());
            }
            if let Some(sock) = swaysock {
                env.insert("SWAYSOCK".into(), sock.to_string_lossy().into_owned());
            }
        }
        SessionDisplayEnv::None => {}
    }

    if let Some(ref addr) = spec.atspi_bus_address {
        env.insert("DBUS_SESSION_BUS_ADDRESS".into(), addr.clone());
        env.insert("AT_SPI_BUS_ADDRESS".into(), addr.clone());
        env.insert("GTK_A11Y".into(), "atspi".into());
        env.insert("QT_LINUX_ACCESSIBILITY_ALWAYS_ON".into(), "1".into());
    } else {
        env.insert("NO_AT_BRIDGE".into(), "1".into());
    }

    env
}

/// Replaces `cmd`'s entire inherited environment with [`build_isolated_env`],
/// reading only [`ALLOWED_INHERITED_ENV_KEYS`] from the current process.
pub fn apply_isolated_env(cmd: &mut Command, spec: &SessionEnvSpec) {
    let mut parent = BTreeMap::new();
    for &key in ALLOWED_INHERITED_ENV_KEYS {
        if let Ok(val) = std::env::var(key) {
            parent.insert(key.to_string(), val);
        }
    }
    let env = build_isolated_env(&parent, spec);
    cmd.env_clear();
    cmd.envs(env);
}

/// Picks a random display number in `MIN_EPHEMERAL_DISPLAY..=MAX_EPHEMERAL_DISPLAY`.
pub fn pick_display_number() -> Result<u32, String> {
    let mut raw = [0u8; 4];
    fill_csprng(&mut raw)?;
    let span = MAX_EPHEMERAL_DISPLAY - MIN_EPHEMERAL_DISPLAY + 1;
    Ok(MIN_EPHEMERAL_DISPLAY + (u32::from_le_bytes(raw) % span))
}

/// Atomic `O_CREAT | O_EXCL` reservation for `/tmp/.X<N>-lock` used only when
/// running Xvfb without a private mount namespace. Never unlinks a pre-existing
/// lock or socket owned by another process.
pub struct DisplayLock {
    display_num: u32,
    lock_path: PathBuf,
    socket_path: PathBuf,
    token: String,
    owns_socket: bool,
    released: bool,
}

impl DisplayLock {
    pub fn display_num(&self) -> u32 {
        self.display_num
    }

    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Marks `socket_path` as created by our managed Xvfb instance so `release`
    /// removes it after the server exits (e.g. following `SIGKILL`).
    pub fn mark_socket_owned(&mut self) {
        self.owns_socket = true;
    }

    /// Releases the owned socket (if marked) and lock file (only when its
    /// contents still match our written PID token). Idempotent.
    pub fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        if self.owns_socket && is_unix_socket(&self.socket_path) {
            let _ = std::fs::remove_file(&self.socket_path);
        }
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(
                (nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits(),
            );
        }
        if let Ok(file) = opts.open(&self.lock_path) {
            let is_small_regular = file
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= 64);
            if is_small_regular {
                let mut content = String::new();
                if file.take(65).read_to_string(&mut content).is_ok() && content == self.token {
                    let _ = std::fs::remove_file(&self.lock_path);
                }
            }
        }
    }
}

impl Drop for DisplayLock {
    fn drop(&mut self) {
        self.release();
    }
}

/// Atomically reserves an unused high X11 display number in `lock_dir` /
/// `socket_dir` without touching any existing lock file or socket.
pub fn allocate_display_lock(lock_dir: &Path, socket_dir: &Path) -> Result<DisplayLock, String> {
    let token = format!("{:>10}\n", std::process::id());
    for _ in 0..MAX_DISPLAY_LOCK_ATTEMPTS {
        let num = pick_display_number()?;
        if let Some(lock) = try_reserve_display(lock_dir, socket_dir, num, &token)? {
            return Ok(lock);
        }
    }
    Err(format!(
        "failed to reserve a free X11 display in {MIN_EPHEMERAL_DISPLAY}..={MAX_EPHEMERAL_DISPLAY} \
         after {MAX_DISPLAY_LOCK_ATTEMPTS} attempts"
    ))
}

/// Attempts to reserve a specific display number atomically (`Ok(None)` if the
/// lock file or socket already exists).
pub fn try_reserve_display(
    lock_dir: &Path,
    socket_dir: &Path,
    display_num: u32,
    token: &str,
) -> Result<Option<DisplayLock>, String> {
    if !(MIN_EPHEMERAL_DISPLAY..=MAX_EPHEMERAL_DISPLAY).contains(&display_num) {
        return Err(format!(
            "ephemeral display :{display_num} outside {MIN_EPHEMERAL_DISPLAY}..={MAX_EPHEMERAL_DISPLAY}"
        ));
    }
    let lock_path = lock_dir.join(format!(".X{display_num}-lock"));
    let socket_path = socket_dir.join(format!("X{display_num}"));
    if std::fs::symlink_metadata(&socket_path).is_ok() {
        return Ok(None);
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = match opts.open(&lock_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(None),
        Err(e) => {
            return Err(format!(
                "create X11 display lock '{}': {e}",
                lock_path.display()
            ));
        }
    };
    if let Err(e) = file.write_all(token.as_bytes()) {
        let _ = std::fs::remove_file(&lock_path);
        return Err(format!(
            "write X11 display lock '{}': {e}",
            lock_path.display()
        ));
    }
    // Re-check the socket after claiming the lock in case a `-nolock` server
    // created it concurrently.
    if std::fs::symlink_metadata(&socket_path).is_ok() {
        let _ = std::fs::remove_file(&lock_path);
        return Ok(None);
    }
    Ok(Some(DisplayLock {
        display_num,
        lock_path,
        socket_path,
        token: token.to_string(),
        owns_socket: false,
        released: false,
    }))
}

/// Returns `true` when `path` is a non-symlink Unix domain socket.
pub fn is_unix_socket(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// Returns `true` when `path` resolves to a regular executable file.
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    true
}

/// Resolves an executable from an optional explicit override, `PATH`, or fixed
/// fallback locations.
pub fn find_executable(
    explicit: Option<&str>,
    names: &[&str],
    fixed: &[&str],
) -> Option<PathBuf> {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(raw);
        if p.components().count() > 1 || p.is_absolute() {
            return is_executable_file(&p).then_some(p);
        }
        return find_on_path(&[raw]);
    }
    if let Some(found) = find_on_path(names) {
        return Some(found);
    }
    fixed
        .iter()
        .map(PathBuf::from)
        .find(|p| is_executable_file(p))
}

fn find_on_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let cand = dir.join(name);
            if is_executable_file(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

/// Gracefully terminates (`SIGTERM`), escalates to `SIGKILL` for the entire
/// PGID if any descendant survives, and reaps the leader.
pub(crate) async fn shutdown_child_group(mut child: ChildProcessGroup) {
    let already_exited = child.try_wait().ok().flatten().is_some();
    if !already_exited {
        child.signal_term();
        let deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < deadline {
            if !child.is_group_alive() {
                break;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }
    if child.is_group_alive() {
        child.kill_group();
        let deadline = Instant::now() + KILL_WAIT;
        while Instant::now() < deadline {
            if !child.is_group_alive() {
                break;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    } else {
        child.disarm();
    }
    let _ = child.try_wait();
}

/// Ordered stack of managed child process groups belonging to one desktop
/// session (display server first, companions/apps after). Shut down and dropped
/// in strict reverse launch order so apps exit before their display server.
#[derive(Default)]
pub struct SessionChildren {
    groups: Vec<ChildProcessGroup>,
}

impl SessionChildren {
    #[cfg(target_os = "linux")]
    pub(crate) fn push(&mut self, group: ChildProcessGroup) -> u32 {
        let pid = group.id();
        self.groups.push(group);
        pid
    }

    pub fn primary_pid(&self) -> Option<u32> {
        self.groups.first().map(ChildProcessGroup::id)
    }

    pub fn pids(&self) -> Vec<u32> {
        self.groups.iter().map(ChildProcessGroup::id).collect()
    }

    pub async fn shutdown_all(&mut self) {
        while let Some(group) = self.groups.pop() {
            shutdown_child_group(group).await;
        }
    }
}

impl Drop for SessionChildren {
    fn drop(&mut self) {
        while let Some(mut group) = self.groups.pop() {
            group.kill_group();
            let _ = group.try_wait();
        }
    }
}

/// Bounded output returned by [`run_bounded_command`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedOutput {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// Runs `cmd` inside its own `ChildProcessGroup` with optional stdin bytes,
/// strict stdout/stderr byte ceilings (preventing OOM), timeout, and
/// cancellation, killing the entire PGID on exit, oversize, timeout, or cancel.
pub async fn run_bounded_command(
    cmd: Command,
    stdin_bytes: Option<&[u8]>,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<BoundedOutput, String> {
    if cancel.is_cancelled() {
        return Err("command cancelled".into());
    }
    let stdin_mode = if stdin_bytes.is_some() {
        ChildStdio::Piped
    } else {
        ChildStdio::Null
    };
    let mut group = ChildProcessGroup::spawn_with_stdio(
        cmd,
        true,
        Some(stdin_mode),
        Some(ChildStdio::Piped),
        Some(ChildStdio::Piped),
    )
    .map_err(|e| format!("spawn command: {e}"))?;
    let (stdin, stdout, stderr) = group
        .take_tokio_pipes()
        .map_err(|e| format!("attach command pipes: {e}"))?;

    let in_task = match (stdin_bytes, stdin) {
        (Some(bytes), Some(mut w)) => {
            let owned = Zeroizing::new(bytes.to_vec());
            Some(tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let _ = w.write_all(&owned).await;
                let _ = w.shutdown().await;
            }))
        }
        _ => None,
    };
    let mut out_task = tokio::spawn(read_pipe_bounded(stdout, max_stdout_bytes));
    let err_task = tokio::spawn(read_pipe_bounded(stderr, max_stderr_bytes));
    let mut early_out: Option<Result<(Vec<u8>, bool), String>> = None;

    let deadline = Instant::now() + timeout;
    let exit_res: Result<i32, String> = loop {
        match group.try_wait() {
            Ok(Some(st)) => break Ok(st.code().unwrap_or(1)),
            Ok(None) => {}
            Err(e) => break Err(format!("poll command: {e}")),
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break Err("command cancelled".into()),
            _ = tokio::time::sleep_until(deadline) => {
                break Err(format!("command timed out after {} ms", timeout.as_millis()));
            }
            joined = &mut out_task, if early_out.is_none() => {
                let res = joined.map_err(|e| format!("join stdout reader: {e}")).and_then(|r| r);
                if matches!(res, Ok((_, true))) {
                    break Err(format!("command stdout exceeded max {max_stdout_bytes} bytes"));
                }
                early_out = Some(res);
            }
            _ = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    };

    if let Some(t) = in_task {
        t.abort();
    }
    group.kill_group();
    let _ = group.wait();
    group.disarm();

    let code = match exit_res {
        Ok(c) => c,
        Err(e) => {
            out_task.abort();
            err_task.abort();
            return Err(e);
        }
    };

    let (out_res, err_res) = tokio::time::timeout(Duration::from_millis(500), async {
        let out = match early_out {
            Some(r) => r,
            None => out_task
                .await
                .map_err(|e| format!("join stdout reader: {e}"))
                .and_then(|r| r),
        };
        let err = err_task
            .await
            .map_err(|e| format!("join stderr reader: {e}"))
            .and_then(|r| r);
        (out, err)
    })
    .await
    .map_err(|_| "timed out draining command output".to_string())?;

    let (stdout_buf, out_over) = out_res?;
    if out_over {
        return Err(format!(
            "command stdout exceeded max {max_stdout_bytes} bytes"
        ));
    }
    let (stderr_buf, _) = err_res?;
    let stderr_str = redact_secrets(&String::from_utf8_lossy(&stderr_buf));
    Ok(BoundedOutput {
        code,
        stdout: stdout_buf,
        stderr: stderr_str,
    })
}

async fn read_pipe_bounded<R>(pipe: Option<R>, limit: usize) -> Result<(Vec<u8>, bool), String>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(r) = pipe else {
        return Ok((Vec::new(), false));
    };
    let cap = limit.saturating_add(1);
    let mut buf = Vec::new();
    r.take(cap as u64)
        .read_to_end(&mut buf)
        .await
        .map_err(|e| format!("read command pipe: {e}"))?;
    if buf.len() > limit {
        buf.truncate(limit);
        Ok((buf, true))
    } else {
        Ok((buf, false))
    }
}

/// Verified Linux namespace wrapper pairing a private mount namespace (which
/// bind-mounts `<session>/x11` onto `/tmp/.X11-unix`) with an optional private
/// network namespace.
///
/// Pairing mountns with netns is essential for Xvfb: inside a bare `--net`
/// namespace on a shared `/tmp/.X11-unix`, Xvfb's abstract-socket check misses
/// servers in other network namespaces and can overwrite their pathname socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamespaceMode {
    Bwrap {
        bin: PathBuf,
        isolate_net: bool,
        isolate_pid: bool,
    },
    UnshareMount {
        unshare_bin: PathBuf,
        sh_bin: PathBuf,
        isolate_net: bool,
    },
    None,
}

impl NamespaceMode {
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Bwrap { .. } => "bwrap",
            Self::UnshareMount { .. } => "unshare",
            Self::None => "none",
        }
    }

    pub const fn isolates_x11_dir(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub const fn isolates_network(&self) -> bool {
        match self {
            Self::Bwrap { isolate_net, .. } | Self::UnshareMount { isolate_net, .. } => {
                *isolate_net
            }
            Self::None => false,
        }
    }

    /// Builds a [`Command`] running `program` with `args` inside this namespace
    /// mode, bind-mounting `private_x11_dir` onto `/tmp/.X11-unix` when active.
    pub fn wrap_command(
        &self,
        private_x11_dir: &Path,
        program: &Path,
        args: &[String],
    ) -> Command {
        match self {
            Self::Bwrap {
                bin,
                isolate_net,
                isolate_pid,
            } => {
                let mut cmd = Command::new(bin);
                cmd.arg("--unshare-user");
                if *isolate_pid {
                    cmd.arg("--unshare-pid");
                }
                if *isolate_net {
                    cmd.arg("--unshare-net");
                }
                cmd.args(["--dev-bind", "/", "/"]);
                if *isolate_pid {
                    cmd.args(["--proc", "/proc"]);
                }
                cmd.arg("--bind");
                cmd.arg(private_x11_dir);
                cmd.arg(HOST_X11_SOCKET_DIR);
                cmd.args(["--die-with-parent", "--"]);
                cmd.arg(program);
                cmd.args(args);
                cmd
            }
            Self::UnshareMount {
                unshare_bin,
                sh_bin,
                isolate_net,
            } => {
                let mut cmd = Command::new(unshare_bin);
                cmd.args(["--user", "--map-root-user", "--mount", "--propagation", "private"]);
                if *isolate_net {
                    cmd.arg("--net");
                }
                cmd.arg("--");
                cmd.arg(sh_bin);
                cmd.args([
                    "-c",
                    "if [ ! -d \"$2\" ]; then mkdir -p \"$2\"; fi && mount --bind \"$1\" \"$2\" && shift 2 && exec \"$@\"",
                    "imp-ns",
                ]);
                cmd.arg(private_x11_dir);
                cmd.arg(HOST_X11_SOCKET_DIR);
                cmd.arg(program);
                cmd.args(args);
                cmd
            }
            Self::None => {
                let mut cmd = Command::new(program);
                cmd.args(args);
                cmd
            }
        }
    }
}

/// Probes whether the host supports private user + mount (+ optional network
/// and PID) namespaces via `bwrap` or `unshare` (non-interactive, bounded to a
/// single `<= 2 s` combined deadline). Always returns [`NamespaceMode::None`]
/// on non-Linux hosts.
pub async fn probe_namespace_mode(isolate_net: bool) -> NamespaceMode {
    if !cfg!(target_os = "linux") {
        return NamespaceMode::None;
    }
    let Ok(td) = tempfile::Builder::new().prefix("imp-ns-").tempdir() else {
        return NamespaceMode::None;
    };
    let Some(true_bin) = find_executable(None, &["true"], &["/usr/bin/true", "/bin/true"]) else {
        return NamespaceMode::None;
    };
    let cancel = CancellationToken::new();
    let deadline = Instant::now() + NS_PROBE_TIMEOUT;

    if let Some(bwrap) = find_executable(None, &["bwrap"], &["/usr/bin/bwrap"]) {
        for isolate_pid in [true, false] {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem < Duration::from_millis(50) {
                return NamespaceMode::None;
            }
            let mode = NamespaceMode::Bwrap {
                bin: bwrap.clone(),
                isolate_net,
                isolate_pid,
            };
            if probe_candidate(&mode, td.path(), &true_bin, rem, &cancel).await {
                return mode;
            }
        }
    }

    let rem = deadline.saturating_duration_since(Instant::now());
    if rem >= Duration::from_millis(50) {
        if let (Some(unshare_bin), Some(sh_bin)) = (
            find_executable(None, &["unshare"], &["/usr/bin/unshare"]),
            find_executable(None, &["sh"], &["/bin/sh", "/usr/bin/sh"]),
        ) {
            let mode = NamespaceMode::UnshareMount {
                unshare_bin,
                sh_bin,
                isolate_net,
            };
            if probe_candidate(&mode, td.path(), &true_bin, rem, &cancel).await {
                return mode;
            }
        }
    }

    NamespaceMode::None
}

async fn probe_candidate(
    mode: &NamespaceMode,
    private_x11_dir: &Path,
    true_bin: &Path,
    timeout: Duration,
    cancel: &CancellationToken,
) -> bool {
    let mut cmd = mode.wrap_command(private_x11_dir, true_bin, &[]);
    cmd.env_clear();
    cmd.env("PATH", DEFAULT_SAFE_PATH);
    run_bounded_command(cmd, None, 1024, 1024, timeout, cancel)
        .await
        .is_ok_and(|out| out.code == 0)
}
