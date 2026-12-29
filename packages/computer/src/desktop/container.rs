//! Pre-isolated container/VM display endpoint parsing, confined socket and
//! `Xauthority` path validation, and ambient host-display denylist checks.
//!
//! `backend = "desktop"` never reads ambient `DISPLAY`, `WAYLAND_DISPLAY`,
//! `XAUTHORITY`, or `~/.Xauthority` as a target or fallback. In `mode =
//! "attach"`, [`AmbientHostDisplay`] is used strictly as a fail-closed denylist
//! so an attach call cannot accidentally or maliciously drive the operator's
//! host desktop (which belongs exclusively to `computer_host`).

use crate::config::has_dot_segment;
use crate::contract::POLICY_BLOCKED_PREFIX;
use crate::desktop::isolation::{HOST_X11_SOCKET_DIR, MAX_XAUTH_BYTES};
use reqwest::Url;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

const X11_TCP_BASE_PORT: u32 = 6000;

/// Parsed (pre-policy) container/VM display attach endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerEndpoint {
    X11Unix { socket_path: PathBuf },
    WaylandUnix { socket_path: PathBuf },
    X11Tcp { host: String, port: u16 },
}

impl ContainerEndpoint {
    /// Returns a display-safe label (never contains credentials or query args).
    pub fn display_label(&self) -> String {
        match self {
            Self::X11Unix { socket_path } => format!("x11+unix://{}", socket_path.display()),
            Self::WaylandUnix { socket_path } => {
                format!("wayland+unix://{}", socket_path.display())
            }
            Self::X11Tcp { host, port } => {
                if host.contains(':') {
                    format!("x11://[{host}]:{port}")
                } else {
                    format!("x11://{host}:{port}")
                }
            }
        }
    }

    /// Best-effort X11 display number hint used when selecting an entry from an
    /// explicit `Xauthority` file (e.g. `X99` -> `99`, port `6099` -> `99`).
    pub fn x11_display_hint(&self) -> Option<u32> {
        match self {
            Self::X11Unix { socket_path } => socket_path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|s| s.strip_prefix('X'))
                .and_then(|d| d.parse::<u32>().ok()),
            Self::X11Tcp { port, .. } => u32::from(*port).checked_sub(X11_TCP_BASE_PORT),
            Self::WaylandUnix { .. } => None,
        }
    }

    pub const fn is_wayland(&self) -> bool {
        matches!(self, Self::WaylandUnix { .. })
    }
}

/// Policy-verified container/VM display endpoint with canonicalized local paths
/// or DNS-pinned remote `SocketAddr`s (preventing DNS rebinding).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedDesktopEndpoint {
    pub endpoint: ContainerEndpoint,
    pub pinned_addrs: Vec<SocketAddr>,
    pub xauthority_path: Option<PathBuf>,
}

/// Snapshot of ambient host display/auth identifiers used strictly as a
/// fail-closed denylist during `mode = "attach"`. Never connected to or
/// forwarded to any child process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AmbientHostDisplay {
    pub display: Option<String>,
    pub wayland_display: Option<String>,
    pub xdg_runtime_dir: Option<PathBuf>,
    pub xauthority: Option<PathBuf>,
    pub home: Option<PathBuf>,
}

impl AmbientHostDisplay {
    /// Captures ambient host display/auth variables solely for attach-time
    /// denylist rejection.
    pub fn from_env() -> Self {
        let non_empty = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        Self {
            display: non_empty("DISPLAY"),
            wayland_display: non_empty("WAYLAND_DISPLAY"),
            xdg_runtime_dir: non_empty("XDG_RUNTIME_DIR").map(PathBuf::from),
            xauthority: non_empty("XAUTHORITY").map(PathBuf::from),
            home: non_empty("HOME").map(PathBuf::from),
        }
    }

    /// Rejects `endpoint` if it targets the operator's ambient host X11 or
    /// Wayland display.
    pub fn reject_if_host_endpoint(&self, endpoint: &ContainerEndpoint) -> Result<(), String> {
        match endpoint {
            ContainerEndpoint::X11Unix { socket_path } => {
                if let Some(host_sock) = self.host_x11_socket() {
                    if paths_match(socket_path, &host_sock) {
                        return Err(format!(
                            "{POLICY_BLOCKED_PREFIX} refusing to attach backend=\"desktop\" to the \
                             ambient host X11 display (use the separate computer_host backend)"
                        ));
                    }
                }
            }
            ContainerEndpoint::X11Tcp { host, port } => {
                if let Some((h_opt, dnum)) = self.parsed_host_x11_display() {
                    if let Some(host_port) = X11_TCP_BASE_PORT
                        .checked_add(dnum)
                        .and_then(|p| u16::try_from(p).ok())
                    {
                        let target_loopback = is_local_host_label(host);
                        let host_matches = match h_opt {
                            None => target_loopback,
                            Some(ref h) if is_local_host_label(h) => target_loopback,
                            Some(ref h) => h
                                .trim_end_matches('.')
                                .eq_ignore_ascii_case(host.trim_end_matches('.')),
                        };
                        if host_matches && *port == host_port {
                            return Err(format!(
                                "{POLICY_BLOCKED_PREFIX} refusing to attach backend=\"desktop\" to \
                                 the ambient host X11 display port (use computer_host)"
                            ));
                        }
                    }
                }
            }
            ContainerEndpoint::WaylandUnix { socket_path } => {
                if let Some(host_sock) = self.host_wayland_socket() {
                    if paths_match(socket_path, &host_sock) {
                        return Err(format!(
                            "{POLICY_BLOCKED_PREFIX} refusing to attach backend=\"desktop\" to the \
                             ambient host Wayland display (use the separate computer_host backend)"
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Rejects `path` if it points to ambient `XAUTHORITY` or `$HOME/.Xauthority`.
    pub fn reject_if_host_xauthority(&self, path: &Path) -> Result<(), String> {
        if let Some(ref xa) = self.xauthority {
            if paths_match(path, xa) {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} refusing to read ambient host XAUTHORITY in \
                     backend=\"desktop\""
                ));
            }
        }
        if let Some(ref home) = self.home {
            let default_xa = home.join(".Xauthority");
            if paths_match(path, &default_xa) {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} refusing to read host ~/.Xauthority in \
                     backend=\"desktop\""
                ));
            }
        }
        Ok(())
    }

    fn parsed_host_x11_display(&self) -> Option<(Option<String>, u32)> {
        let raw = self.display.as_deref()?.trim();
        let (host_part, rest) = raw.rsplit_once(':')?;
        let dnum_str = rest.split('.').next()?;
        let dnum = dnum_str.parse::<u32>().ok()?;
        let host_clean = host_part
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.');
        if host_clean.is_empty() || host_clean.eq_ignore_ascii_case("unix") {
            Some((None, dnum))
        } else {
            Some((Some(host_clean.to_string()), dnum))
        }
    }

    fn host_x11_socket(&self) -> Option<PathBuf> {
        let raw = self.display.as_deref()?.trim();
        if raw.starts_with('/') {
            let path_part = raw.split(':').next().unwrap_or(raw);
            return Some(PathBuf::from(path_part));
        }
        let (host, dnum) = self.parsed_host_x11_display()?;
        if host.is_none() {
            Some(Path::new(HOST_X11_SOCKET_DIR).join(format!("X{dnum}")))
        } else {
            None
        }
    }

    fn host_wayland_socket(&self) -> Option<PathBuf> {
        let raw = self.wayland_display.as_deref()?.trim();
        let p = Path::new(raw);
        if p.is_absolute() {
            Some(p.to_path_buf())
        } else {
            self.xdg_runtime_dir.as_ref().map(|dir| dir.join(p))
        }
    }
}

fn is_local_host_label(host: &str) -> bool {
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if h == "unix" || impromptu_core::pkg::runtime::is_loopback_host(&h) {
        return true;
    }
    h.parse::<IpAddr>().is_ok_and(|ip| {
        let canon = crate::policy::canonical_ip_addr(ip);
        canon.is_loopback() || canon.is_unspecified()
    })
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let ca = canonicalize_best_effort(a);
    let cb = canonicalize_best_effort(b);
    if ca == cb {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (std::fs::metadata(&ca), std::fs::metadata(&cb)) {
            if ma.dev() == mb.dev() && ma.ino() == mb.ino() {
                return true;
            }
        }
    }
    false
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(c) = path.canonicalize() {
        return c;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if let Ok(cp) = parent.canonicalize() {
            return cp.join(name);
        }
    }
    path.to_path_buf()
}

/// Parses an explicit container/VM display attach endpoint:
/// - `x11+unix:///abs/path/to/socket`
/// - `wayland+unix:///abs/path/to/socket`
/// - `x11://host:port` (or `x11://[ipv6]:port`)
///
/// Bare displays (`:0`, `wayland-0`), userinfo, query strings, fragments,
/// relative paths, and `..` traversal are rejected fail-closed.
pub fn parse_container_endpoint(raw: &str) -> Result<ContainerEndpoint, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} container_endpoint must be non-empty without control characters"
        ));
    }
    if let Some(rest) = trimmed.strip_prefix("x11+unix://") {
        let socket_path = parse_strict_unix_path(rest, "x11+unix://")?;
        return Ok(ContainerEndpoint::X11Unix { socket_path });
    }
    if let Some(rest) = trimmed.strip_prefix("wayland+unix://") {
        let socket_path = parse_strict_unix_path(rest, "wayland+unix://")?;
        return Ok(ContainerEndpoint::WaylandUnix { socket_path });
    }
    if trimmed.starts_with("x11://") {
        let parsed = Url::parse(trimmed)
            .map_err(|e| format!("{POLICY_BLOCKED_PREFIX} invalid x11:// endpoint: {e}"))?;
        if parsed.scheme() != "x11" {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} unsupported container_endpoint scheme '{}://'",
                parsed.scheme()
            ));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} container_endpoint must not contain embedded credentials"
            ));
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} container_endpoint must not contain query or fragment"
            ));
        }
        if !matches!(parsed.path(), "" | "/") {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} x11:// endpoint must not include a path (expected x11://host:port)"
            ));
        }
        let raw_host = parsed
            .host_str()
            .ok_or_else(|| format!("{POLICY_BLOCKED_PREFIX} x11:// endpoint is missing a host"))?;
        let host = raw_host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if host.is_empty() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} x11:// endpoint host is empty"
            ));
        }
        let port = parsed.port().filter(|&p| p > 0).ok_or_else(|| {
            format!(
                "{POLICY_BLOCKED_PREFIX} x11:// endpoint requires an explicit port (1..=65535)"
            )
        })?;
        return Ok(ContainerEndpoint::X11Tcp { host, port });
    }
    Err(format!(
        "{POLICY_BLOCKED_PREFIX} unsupported container_endpoint (expected x11+unix:///abs/path, \
         wayland+unix:///abs/path, or x11://host:port; bare host displays are rejected)"
    ))
}

fn parse_strict_unix_path(raw: &str, label: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} {label} path must be non-empty without control characters"
        ));
    }
    if raw.contains(['?', '#']) {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} {label} path must not contain '?' or '#'"
        ));
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} {label} requires an absolute path"
        ));
    }
    if has_dot_segment(raw) {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} {label} path must not contain '.' or '..' segments"
        ));
    }
    if path.file_name().is_none() || path.parent().is_none() {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} {label} path must name a file/socket, not '/'"
        ));
    }
    Ok(path)
}

/// Validates that `raw_path` is a strict absolute non-symlink path (and, when
/// `allowed_dirs` is `Some`, strictly confined inside at least one canonical
/// allowed directory).
pub fn validate_confined_attach_path(
    raw_path: &Path,
    allowed_dirs: Option<&[String]>,
    label: &str,
) -> Result<PathBuf, String> {
    let raw_str = raw_path
        .to_str()
        .ok_or_else(|| format!("{POLICY_BLOCKED_PREFIX} {label} path must be valid UTF-8"))?;
    let clean = parse_strict_unix_path(raw_str, label)?;
    let parent = clean
        .parent()
        .ok_or_else(|| format!("{POLICY_BLOCKED_PREFIX} {label} has no parent directory"))?;
    let file_name = clean
        .file_name()
        .ok_or_else(|| format!("{POLICY_BLOCKED_PREFIX} {label} has no file name"))?;

    if let Some(dirs) = allowed_dirs {
        if dirs.is_empty() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {label} blocked: \
                 plugins.computer_policy.allow_attach_socket_dirs is empty"
            ));
        }
    }

    let canon_parent = parent.canonicalize().map_err(|e| {
        format!(
            "{POLICY_BLOCKED_PREFIX} cannot resolve {label} parent directory '{}': {e}",
            parent.display()
        )
    })?;
    let candidate = canon_parent.join(file_name);

    if let Some(dirs) = allowed_dirs {
        let confined = dirs.iter().any(|d| {
            Path::new(d.trim())
                .canonicalize()
                .is_ok_and(|root| candidate.starts_with(&root) && candidate != root)
        });
        if !confined {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {label} '{}' is outside \
                 plugins.computer_policy.allow_attach_socket_dirs",
                clean.display()
            ));
        }
    }

    if let Ok(meta) = std::fs::symlink_metadata(&candidate) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} refusing symlinked {label} '{}'",
                clean.display()
            ));
        }
    }
    Ok(candidate)
}

/// Validates an explicit `xauthority_path` for an attached X11 endpoint.
pub fn validate_attach_xauthority(
    raw: &str,
    allowed_dirs: Option<&[String]>,
    ambient: &AmbientHostDisplay,
) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} xauthority_path must be non-empty without surrounding whitespace"
        ));
    }
    let path = Path::new(trimmed);
    ambient.reject_if_host_xauthority(path)?;
    let candidate = validate_confined_attach_path(path, allowed_dirs, "xauthority_path")?;
    ambient.reject_if_host_xauthority(&candidate)?;
    let meta = std::fs::symlink_metadata(&candidate).map_err(|e| {
        format!(
            "{POLICY_BLOCKED_PREFIX} cannot stat xauthority_path '{}': {e}",
            candidate.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} xauthority_path '{}' must be a regular non-symlink file",
            candidate.display()
        ));
    }
    if meta.len() > MAX_XAUTH_BYTES as u64 {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} xauthority_path '{}' exceeds max {MAX_XAUTH_BYTES} bytes",
            candidate.display()
        ));
    }
    Ok(candidate)
}
