//! Unix-socket `tailscaled` LocalAPI `whois` identity mapping, `SO_PEERCRED`
//! daemon-UID verification, and fail-closed `Tailscale-Funnel-Request` guard.

use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

/// Header stamped by Tailscale on public Funnel ingress (always rejected here).
pub const TAILSCALE_FUNNEL_HEADER: &str = "tailscale-funnel-request";
/// Advisory/consistency header stamped by `tailscale serve`.
pub const TAILSCALE_USER_LOGIN_HEADER: &str = "tailscale-user-login";
/// Default Linux `tailscaled` LocalAPI Unix socket path.
pub const DEFAULT_TAILSCALED_SOCKET: &str = "/var/run/tailscale/tailscaled.sock";
/// Default bounded timeout for a single `tailscaled` LocalAPI `whois` query.
pub const DEFAULT_WHOIS_TIMEOUT: Duration = Duration::from_secs(2);

const MAX_WHOIS_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_TAILSCALE_LOGIN_BYTES: usize = 254;

/// Verified peer credentials attached to connections accepted on a Tailscale
/// Serve Unix domain socket (`SO_PEERCRED` / `LOCAL_PEERCRED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailscaleUnixPeerCred {
    pub uid: u32,
    pub gid: u32,
    pub pid: Option<i32>,
}

/// Verified identity returned by `tailscaled` LocalAPI `/localapi/v0/whois`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleWhoisIdentity {
    pub login_name: String,
    pub display_name: Option<String>,
    pub user_id: Option<u64>,
    pub node_id: Option<u64>,
    pub node_stable_id: Option<String>,
    pub node_name: Option<String>,
    pub tags: Vec<String>,
}

/// Access level granted to an authenticated Tailscale user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailscaleAccessLevel {
    Full,
    ReadOnly,
}

/// Outcome of authenticating a request received over the Tailscale Serve Unix socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedTailscaleCaller {
    pub identity: TailscaleWhoisIdentity,
    pub access: TailscaleAccessLevel,
    pub client_ip: IpAddr,
}

/// Fail-closed Tailscale Unix-socket / `whois` authentication errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailscaleAuthError {
    FunnelRejected,
    UntrustedPeer(String),
    MissingForwardedIp,
    TaggedNodeForbidden,
    IdentityMismatch,
    UserNotAllowed(String),
    WhoisFailed(String),
}

impl std::fmt::Display for TailscaleAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FunnelRejected => write!(f, "Tailscale Funnel requests are not accepted"),
            Self::UntrustedPeer(m) => write!(f, "untrusted Unix socket peer: {m}"),
            Self::MissingForwardedIp => {
                write!(f, "single-IP X-Forwarded-For header is required on Serve Unix socket")
            }
            Self::TaggedNodeForbidden => {
                write!(f, "tagged Tailscale nodes cannot authenticate as human users")
            }
            Self::IdentityMismatch => {
                write!(f, "Tailscale-User-Login header does not match tailscaled whois identity")
            }
            Self::UserNotAllowed(u) => write!(f, "Tailscale user '{u}' is not in allowlist"),
            Self::WhoisFailed(m) => write!(f, "tailscaled whois failed: {m}"),
        }
    }
}

impl std::error::Error for TailscaleAuthError {}

/// Validates and normalizes a Tailscale login name (e.g. `alice@example.com`).
pub fn sanitize_tailscale_login(raw: &str) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TAILSCALE_LOGIN_BYTES || trimmed.contains("..") {
        return None;
    }
    let valid_local = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && !s.ends_with('.')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-'))
    };
    if let Some((local, domain)) = trimmed.split_once('@') {
        if !valid_local(local) || domain.is_empty() || domain.contains('@') {
            return None;
        }
        let domain_ok = domain.split('.').all(|lbl| {
            !lbl.is_empty()
                && lbl.len() <= 63
                && !lbl.starts_with('-')
                && !lbl.ends_with('-')
                && lbl.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
        domain_ok.then(|| trimmed.to_ascii_lowercase())
    } else {
        valid_local(trimmed).then(|| trimmed.to_ascii_lowercase())
    }
}

fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ()> {
    let mut vals = headers.get_all(name).iter();
    let Some(first) = vals.next() else {
        return Ok(None);
    };
    if vals.next().is_some() {
        return Err(());
    }
    first.to_str().map(Some).map_err(|_| ())
}

/// Parses a single-IP `X-Forwarded-For` header (rejecting multi-hop lists or duplicates).
pub fn parse_single_forwarded_ip(headers: &HeaderMap) -> Result<SocketAddr, TailscaleAuthError> {
    let Ok(Some(raw)) = single_header(headers, "x-forwarded-for") else {
        return Err(TailscaleAuthError::MissingForwardedIp);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(',') {
        return Err(TailscaleAuthError::MissingForwardedIp);
    }
    if let Ok(sa) = trimmed.parse::<SocketAddr>() {
        return Ok(sa);
    }
    let ip: IpAddr = trimmed
        .parse()
        .map_err(|_| TailscaleAuthError::MissingForwardedIp)?;
    Ok(SocketAddr::new(ip, 0))
}

/// Verifies via `SO_PEERCRED` (`LOCAL_PEERCRED` on BSD/macOS via Tokio) that the
/// connected Unix socket peer belongs to `expected_uid`.
pub fn verify_unix_peer_uid(
    stream: &UnixStream,
    expected_uid: u32,
) -> Result<TailscaleUnixPeerCred, TailscaleAuthError> {
    #[cfg(unix)]
    {
        let cred = stream
            .peer_cred()
            .map_err(|e| TailscaleAuthError::UntrustedPeer(e.to_string()))?;
        if cred.uid() != expected_uid {
            return Err(TailscaleAuthError::UntrustedPeer(format!(
                "peer uid {} != expected uid {expected_uid}",
                cred.uid()
            )));
        }
        Ok(TailscaleUnixPeerCred {
            uid: cred.uid(),
            gid: cred.gid(),
            pid: cred.pid(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (stream, expected_uid);
        Err(TailscaleAuthError::UntrustedPeer(
            "Unix peer credentials are only supported on Unix platforms".into(),
        ))
    }
}

/// [`axum::serve::Listener`] wrapper over [`tokio::net::UnixListener`] that
/// enforces `peer_cred().uid() == expected_uid` at accept time before any HTTP
/// bytes are parsed.
pub struct TailscaleServeUnixListener {
    inner: UnixListener,
    expected_uid: u32,
    socket_path: PathBuf,
}

impl TailscaleServeUnixListener {
    /// Binds a fresh `0600`/`0660` Unix domain socket for `tailscale serve`.
    pub fn bind(path: impl AsRef<Path>, expected_uid: u32) -> io::Result<Self> {
        let socket_path = path.as_ref().to_path_buf();
        if let Some(parent) = socket_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::symlink_metadata(&socket_path) {
            Ok(meta) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::FileTypeExt;
                    if !meta.file_type().is_socket() {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            "refusing to remove non-socket file at serve_socket path",
                        ));
                    }
                }
                std::fs::remove_file(&socket_path)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let inner = UnixListener::bind(&socket_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o660));
        }
        Ok(Self {
            inner,
            expected_uid,
            socket_path,
        })
    }

    pub fn from_listener(inner: UnixListener, socket_path: PathBuf, expected_uid: u32) -> Self {
        Self {
            inner,
            expected_uid,
            socket_path,
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

impl Drop for TailscaleServeUnixListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl axum::serve::Listener for TailscaleServeUnixListener {
    type Io = UnixStream;
    type Addr = TailscaleUnixPeerCred;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, _)) => match verify_unix_peer_uid(&stream, self.expected_uid) {
                    Ok(cred) => return (stream, cred),
                    Err(_) => {
                        drop(stream);
                    }
                },
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        #[cfg(unix)]
        {
            // Return the expected daemon UID metadata as a synthetic address handle.
            Ok(TailscaleUnixPeerCred {
                uid: self.expected_uid,
                gid: 0,
                pid: None,
            })
        }
        #[cfg(not(unix))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Unix sockets are unsupported on this platform",
            ))
        }
    }
}

#[derive(Deserialize)]
struct LocalApiWhoisJson {
    #[serde(rename = "Node")]
    node: Option<LocalApiWhoisNode>,
    #[serde(rename = "UserProfile")]
    user_profile: Option<LocalApiWhoisUser>,
}

#[derive(Deserialize)]
struct LocalApiWhoisNode {
    #[serde(rename = "ID")]
    id: Option<u64>,
    #[serde(rename = "StableID")]
    stable_id: Option<String>,
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "Tags", default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
struct LocalApiWhoisUser {
    #[serde(rename = "ID")]
    id: Option<u64>,
    #[serde(rename = "LoginName")]
    login_name: Option<String>,
    #[serde(rename = "DisplayName")]
    display_name: Option<String>,
}

fn percent_encode_query_val(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(char::from_digit((b >> 4) as u32, 16).unwrap_or('0').to_ascii_uppercase());
            out.push(char::from_digit((b & 0x0f) as u32, 16).unwrap_or('0').to_ascii_uppercase());
        }
    }
    out
}

fn decode_chunked_body(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut pos = 0usize;
    let mut out = Vec::new();
    loop {
        let Some(rel_end) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            return Err("truncated chunked whois response".into());
        };
        let line = std::str::from_utf8(&raw[pos..pos + rel_end])
            .map_err(|_| "non-UTF-8 chunk size".to_string())?;
        let hex_len = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex_len, 16)
            .map_err(|_| "invalid chunk size in whois response".to_string())?;
        pos += rel_end + 2;
        if size == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(size) > MAX_WHOIS_RESPONSE_BYTES {
            return Err("whois response exceeds maximum size".into());
        }
        let end = pos
            .checked_add(size)
            .filter(|&e| e + 2 <= raw.len())
            .ok_or_else(|| "truncated chunk payload in whois response".to_string())?;
        out.extend_from_slice(&raw[pos..end]);
        if &raw[end..end + 2] != b"\r\n" {
            return Err("malformed chunk terminator in whois response".into());
        }
        pos = end + 2;
    }
}

fn parse_http_json_response(buf: &[u8]) -> Result<Vec<u8>, TailscaleAuthError> {
    let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(TailscaleAuthError::WhoisFailed(
            "malformed HTTP response from tailscaled".into(),
        ));
    };
    let head_str = std::str::from_utf8(&buf[..hdr_end])
        .map_err(|_| TailscaleAuthError::WhoisFailed("non-UTF-8 response header".into()))?;
    let mut lines = head_str.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| TailscaleAuthError::WhoisFailed("missing HTTP status".into()))?;
    if status_code != 200 {
        return Err(TailscaleAuthError::WhoisFailed(format!(
            "localapi whois returned HTTP {status_code}"
        )));
    }
    let mut is_chunked = false;
    let mut content_len: Option<usize> = None;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if name.trim().eq_ignore_ascii_case("content-length") {
                content_len = val.trim().parse::<usize>().ok();
            }
        }
    }
    let body = &buf[hdr_end + 4..];
    if is_chunked {
        decode_chunked_body(body).map_err(TailscaleAuthError::WhoisFailed)
    } else if let Some(len) = content_len {
        body.get(..len)
            .map(|s| s.to_vec())
            .ok_or_else(|| TailscaleAuthError::WhoisFailed("truncated whois body".into()))
    } else {
        Ok(body.to_vec())
    }
}

/// Queries `tailscaled` LocalAPI `/localapi/v0/whois?addr=<addr>` over its Unix socket.
pub async fn query_tailscaled_whois(
    socket_path: &Path,
    remote_addr: SocketAddr,
    timeout: Duration,
) -> Result<TailscaleWhoisIdentity, TailscaleAuthError> {
    if socket_path.as_os_str().is_empty() {
        return Err(TailscaleAuthError::WhoisFailed(
            "tailscaled socket path must not be empty".into(),
        ));
    }
    let addr_param = if remote_addr.port() == 0 {
        remote_addr.ip().to_string()
    } else {
        remote_addr.to_string()
    };
    let enc = percent_encode_query_val(&addr_param);
    let req = format!(
        "GET /localapi/v0/whois?addr={enc} HTTP/1.1\r\nHost: local-tailscaled.sock\r\nSec-Tailscale: localapi\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    let path_owned = socket_path.to_path_buf();
    let raw = tokio::time::timeout(timeout, async move {
        let mut stream = UnixStream::connect(&path_owned)
            .await
            .map_err(|e| TailscaleAuthError::WhoisFailed(format!("connect: {e}")))?;
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| TailscaleAuthError::WhoisFailed(format!("write: {e}")))?;
        let mut buf = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        loop {
            let n = stream
                .read(&mut chunk)
                .await
                .map_err(|e| TailscaleAuthError::WhoisFailed(format!("read: {e}")))?;
            if n == 0 {
                break;
            }
            if buf.len().saturating_add(n) > MAX_WHOIS_RESPONSE_BYTES {
                return Err(TailscaleAuthError::WhoisFailed(
                    "whois response exceeds limit".into(),
                ));
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        Ok(buf)
    })
    .await
    .map_err(|_| TailscaleAuthError::WhoisFailed("tailscaled whois timed out".into()))??;

    let body = parse_http_json_response(&raw)?;
    let parsed: LocalApiWhoisJson = serde_json::from_slice(&body)
        .map_err(|e| TailscaleAuthError::WhoisFailed(format!("invalid whois JSON: {e}")))?;
    let node = parsed.node;
    let tags = node
        .as_ref()
        .map(|n| {
            n.tags
                .iter()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if !tags.is_empty() {
        return Err(TailscaleAuthError::TaggedNodeForbidden);
    }
    let user = parsed
        .user_profile
        .ok_or_else(|| TailscaleAuthError::WhoisFailed("missing UserProfile in whois".into()))?;
    let login_name = user
        .login_name
        .as_deref()
        .and_then(sanitize_tailscale_login)
        .ok_or_else(|| TailscaleAuthError::WhoisFailed("missing or invalid LoginName".into()))?;
    let display_name = user
        .display_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control));
    Ok(TailscaleWhoisIdentity {
        login_name,
        display_name,
        user_id: user.id,
        node_id: node.as_ref().and_then(|n| n.id),
        node_stable_id: node.as_ref().and_then(|n| n.stable_id.clone()),
        node_name: node.as_ref().and_then(|n| n.name.clone()),
        tags,
    })
}

/// Authenticates an HTTP request received over the Tailscale Serve Unix socket
/// using `SO_PEERCRED` + `tailscaled` LocalAPI `whois`.
///
/// Unconditionally rejects `Tailscale-Funnel-Request`, non-Unix / untrusted-UID
/// peers, tagged nodes, header/whois mismatches, and users outside `allow_users`
/// / `read_only_users`.
pub async fn authenticate_tailscale_unix_request(
    peer_cred: Option<TailscaleUnixPeerCred>,
    expected_uid: u32,
    headers: &HeaderMap,
    tailscaled_socket: &Path,
    allow_users: &[String],
    read_only_users: &[String],
    timeout: Duration,
) -> Result<VerifiedTailscaleCaller, TailscaleAuthError> {
    if headers.contains_key(TAILSCALE_FUNNEL_HEADER) {
        return Err(TailscaleAuthError::FunnelRejected);
    }
    let Some(cred) = peer_cred else {
        return Err(TailscaleAuthError::UntrustedPeer(
            "Tailscale Unix identity auth requires a verified Unix socket peer".into(),
        ));
    };
    if cred.uid != expected_uid {
        return Err(TailscaleAuthError::UntrustedPeer(format!(
            "peer uid {} != expected uid {expected_uid}",
            cred.uid
        )));
    }
    let client_addr = parse_single_forwarded_ip(headers)?;
    let identity = query_tailscaled_whois(tailscaled_socket, client_addr, timeout).await?;

    if let Ok(Some(hdr_login_raw)) = single_header(headers, TAILSCALE_USER_LOGIN_HEADER) {
        let Some(hdr_login) = sanitize_tailscale_login(hdr_login_raw) else {
            return Err(TailscaleAuthError::IdentityMismatch);
        };
        if !hdr_login.eq_ignore_ascii_case(&identity.login_name) {
            return Err(TailscaleAuthError::IdentityMismatch);
        }
    } else if headers.contains_key(TAILSCALE_USER_LOGIN_HEADER) {
        return Err(TailscaleAuthError::IdentityMismatch);
    }

    let in_ro = read_only_users
        .iter()
        .any(|u| u.trim().eq_ignore_ascii_case(&identity.login_name));
    let in_full = allow_users
        .iter()
        .any(|u| u.trim().eq_ignore_ascii_case(&identity.login_name));

    let access = if in_ro {
        TailscaleAccessLevel::ReadOnly
    } else if in_full {
        TailscaleAccessLevel::Full
    } else {
        return Err(TailscaleAuthError::UserNotAllowed(identity.login_name));
    };

    Ok(VerifiedTailscaleCaller {
        identity,
        access,
        client_ip: client_addr.ip(),
    })
}
