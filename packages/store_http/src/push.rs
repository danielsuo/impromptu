//! Domain-free Web Push subscriptions, VAPID key/config management, SSRF URL
//! validation, and bounded ACL-filtered `GET /api/push/delta` (`<= 64 KiB`).

use crate::auth::AuthContext;
use crate::config::{ApiError, HelloPush};
use crate::device_auth::{enforce_mode_0600, open_lock_file, verify_auth_dir, DeviceAuthStore, FileStamp};
use crate::etag::{
    compute_qhash, compute_viewer_tag, format_weak_etag, if_none_match_matches,
    not_modified_response, stamp_etag_headers, stamp_sync_headers,
};
use crate::handlers::json_no_store;
use crate::server::{run_blocking, AppState};
use axum::body::Bytes;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    epoch_now_ms, normalize_tag, StoreBackend, StoreEvent, StoreRead, StoreReadResult,
    StoreSyncMeta,
};
use impromptu_store::generate_store_secret;
use p256::elliptic_curve::sec1::ToEncodedPoint as _;
use p256::{PublicKey, SecretKey};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs::{File, Metadata};
use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const VAPID_KEY_FILENAME: &str = "vapid.key";
const VAPID_LOCK_FILENAME: &str = "vapid.key.lock";
pub const PUSH_DB_FILENAME: &str = "push_subscriptions.db";
const PUSH_LOCK_FILENAME: &str = ".push_subscriptions.db.lock";
const PUSH_DB_VERSION: u32 = 1;
const MAX_PUSH_DB_BYTES: u64 = 8 * 1024 * 1024;
const MAX_VAPID_KEY_FILE_BYTES: u64 = 4096;

pub const ENC_ALG_HPKE_P256_AES256GCM: &str = "hpke-p256-hkdf-sha256-aes256gcm";
pub const MAX_PUSH_SUB_BODY_BYTES: usize = 64 * 1024;
pub const MAX_PUSH_DELTA_BYTES: usize = 64 * 1024;
pub const MAX_SUBSCRIPTION_ID_BYTES: usize = 64;
pub const MAX_PUSH_SUBSCRIPTIONS_TOTAL: usize = 1024;
pub const MAX_PUSH_SUBSCRIPTIONS_PER_PRINCIPAL: usize = 32;
pub const MAX_MUTED_CHANNELS: usize = 512;
pub const MAX_RELAY_TOKEN_BYTES: usize = 2048;
pub const MAX_ROUTE_ID_BYTES: usize = 128;
pub const MAX_RELAY_URL_BYTES: usize = 1024;
pub const MAX_WEBPUSH_ENDPOINT_BYTES: usize = 2048;
pub const MAX_VAPID_SUBJECT_BYTES: usize = 256;
pub const MAX_ALLOWED_RELAYS: usize = 16;
const DEFAULT_DELTA_LIMIT: usize = 50;
const MAX_DELTA_LIMIT: usize = 100;
const P256_UNCOMPRESSED_LEN: usize = 65;
const P256_SCALAR_LEN: usize = 32;
const WEBPUSH_AUTH_LEN: usize = 16;
const SENDER_TAG_BYTES: usize = 16;

/// `[store.http.push]` configuration section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PushConfig {
    /// Enables push subscription endpoints and `/api/hello` `push` metadata.
    pub enabled: bool,
    /// Explicit canonical HTTPS relay base URLs permitted for `transport = "relay"`.
    pub allowed_relays: Vec<String>,
    /// RFC 8292 VAPID `sub` contact URI (`mailto:` or public `https://` URL).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vapid_subject: Option<String>,
}

impl PushConfig {
    /// Validates and canonicalizes `[store.http.push]` under strict HTTPS rules.
    pub fn validated(&self) -> Result<Self, String> {
        self.validated_with_opts(false)
    }

    pub(crate) fn validated_with_opts(&self, allow_loopback_http: bool) -> Result<Self, String> {
        let allowed_relays = normalize_allowed_relays(&self.allowed_relays, allow_loopback_http)?;
        let vapid_subject = match &self.vapid_subject {
            Some(raw) => Some(validate_vapid_subject(raw)?),
            None => None,
        };
        Ok(Self {
            enabled: self.enabled,
            allowed_relays,
            vapid_subject,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VapidKeyFile {
    v: u32,
    alg: String,
    crv: String,
    d: String,
}

/// NIST P-256 VAPID signing keypair (RFC 8292).
#[derive(Clone)]
pub struct VapidKeyPair {
    public_bytes: [u8; P256_UNCOMPRESSED_LEN],
    public_b64url: String,
}

impl fmt::Debug for VapidKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VapidKeyPair")
            .field("public_key_b64url", &self.public_b64url)
            .finish_non_exhaustive()
    }
}

impl VapidKeyPair {
    /// Generates a fresh NIST P-256 VAPID keypair from OS CSPRNG entropy.
    pub fn generate() -> Result<Self, String> {
        let sk = generate_p256_secret()?;
        Self::from_secret_key(sk)
    }

    /// Constructs a VAPID keypair from a raw 32-byte big-endian P-256 scalar.
    pub fn from_secret_bytes(raw: &[u8]) -> Result<Self, String> {
        let sk = parse_p256_secret(raw)?;
        Self::from_secret_key(sk)
    }

    fn from_secret_key(sk: SecretKey) -> Result<Self, String> {
        let public_bytes = encode_uncompressed_pubkey(&sk.public_key())?;
        let public_b64url = URL_SAFE_NO_PAD.encode(public_bytes);
        Ok(Self {
            public_bytes,
            public_b64url,
        })
    }

    pub fn public_key_bytes(&self) -> [u8; P256_UNCOMPRESSED_LEN] {
        self.public_bytes
    }

    pub fn public_key_b64url(&self) -> &str {
        &self.public_b64url
    }

    /// Loads an existing `0600` `<auth_dir>/vapid.key` or atomically creates one.
    pub fn load_or_create(auth_dir: &Path) -> Result<Self, String> {
        verify_auth_dir(auth_dir)?;
        let lock_path = auth_dir.join(VAPID_LOCK_FILENAME);
        let _flock = open_lock_file(&lock_path, true)?;
        let key_path = auth_dir.join(VAPID_KEY_FILENAME);
        match std::fs::symlink_metadata(&key_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    return Err(format!(
                        "refusing non-regular or symlinked vapid.key '{}'",
                        key_path.display()
                    ));
                }
                if meta.len() > MAX_VAPID_KEY_FILE_BYTES {
                    return Err(format!(
                        "vapid.key '{}' exceeds maximum size ({MAX_VAPID_KEY_FILE_BYTES} bytes)",
                        key_path.display()
                    ));
                }
                enforce_mode_0600(&key_path, &meta)?;
                let mut raw = Vec::new();
                File::open(&key_path)
                    .and_then(|mut f| f.read_to_end(&mut raw))
                    .map_err(|e| format!("failed to read vapid.key '{}': {e}", key_path.display()))?;
                let parsed: VapidKeyFile = serde_json::from_slice(&raw)
                    .map_err(|_| format!("corrupt vapid.key '{}'", key_path.display()))?;
                if parsed.v != 1 || parsed.alg != "ES256" || parsed.crv != "P-256" {
                    return Err(format!("unsupported vapid.key format in '{}'", key_path.display()));
                }
                let scalar = URL_SAFE_NO_PAD
                    .decode(parsed.d.trim().as_bytes())
                    .map_err(|_| format!("invalid vapid.key scalar in '{}'", key_path.display()))?;
                Self::from_secret_bytes(&scalar)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let sk = generate_p256_secret()?;
                let kp = Self::from_secret_key(sk.clone())?;
                let raw_scalar = sk.to_bytes();
                let payload = serde_json::to_vec(&VapidKeyFile {
                    v: 1,
                    alg: "ES256".into(),
                    crv: "P-256".into(),
                    d: URL_SAFE_NO_PAD.encode(raw_scalar.as_slice()),
                })
                .map_err(|e| format!("serialize vapid.key: {e}"))?;
                let mut tmp = tempfile::NamedTempFile::new_in(auth_dir)
                    .map_err(|e| format!("create temp vapid.key: {e}"))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    tmp.as_file()
                        .set_permissions(std::fs::Permissions::from_mode(0o600))
                        .map_err(|e| format!("chmod temp vapid.key: {e}"))?;
                }
                tmp.write_all(&payload)
                    .and_then(|()| tmp.write_all(b"\n"))
                    .and_then(|()| tmp.as_file().sync_all())
                    .map_err(|e| format!("write temp vapid.key: {e}"))?;
                let persisted = tmp
                    .persist(&key_path)
                    .map_err(|pe| format!("persist vapid.key: {}", pe.error))?;
                let meta = persisted
                    .metadata()
                    .map_err(|e| format!("stat vapid.key: {e}"))?;
                enforce_mode_0600(&key_path, &meta)?;
                Ok(kp)
            }
            Err(e) => Err(format!("failed to inspect vapid.key '{}': {e}", key_path.display())),
        }
    }
}

fn generate_p256_secret() -> Result<SecretKey, String> {
    for _ in 0..16 {
        let raw = generate_store_secret()?;
        if let Ok(sk) = SecretKey::from_slice(&raw) {
            return Ok(sk);
        }
    }
    Err("failed to generate valid P-256 scalar".into())
}

fn parse_p256_secret(raw: &[u8]) -> Result<SecretKey, String> {
    if raw.len() != P256_SCALAR_LEN {
        return Err(format!("P-256 secret key must be {P256_SCALAR_LEN} bytes"));
    }
    SecretKey::from_slice(raw).map_err(|_| "invalid P-256 secret key scalar".into())
}

fn encode_uncompressed_pubkey(pk: &PublicKey) -> Result<[u8; P256_UNCOMPRESSED_LEN], String> {
    let pt = pk.to_encoded_point(false);
    let bytes = pt.as_bytes();
    if bytes.len() != P256_UNCOMPRESSED_LEN || bytes[0] != 0x04 {
        return Err("expected 65-byte uncompressed P-256 point".into());
    }
    let mut out = [0u8; P256_UNCOMPRESSED_LEN];
    out.copy_from_slice(bytes);
    Ok(out)
}

fn parse_uncompressed_p256_pubkey(raw: &[u8]) -> Result<PublicKey, String> {
    if raw.len() != P256_UNCOMPRESSED_LEN || raw[0] != 0x04 {
        return Err("expected 65-byte uncompressed P-256 public key".into());
    }
    PublicKey::from_sec1_bytes(raw).map_err(|_| "invalid P-256 public key point".into())
}

fn embedded_ipv4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return Some(v4);
    }
    let segs = v6.segments();
    if (segs[..6] == [0, 0, 0, 0, 0, 0] && (segs[6] != 0 || segs[7] > 1))
        || segs[..6] == [0x0064, 0xff9b, 0, 0, 0, 0]
        || segs[..6] == [0, 0, 0, 0, 0xffff, 0]
    {
        let hi = segs[6].to_be_bytes();
        let lo = segs[7].to_be_bytes();
        return Some(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    if segs[0] == 0x2002 {
        let hi = segs[1].to_be_bytes();
        let lo = segs[2].to_be_bytes();
        return Some(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    None
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || a == 0
                || a >= 240
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 192 && b == 88 && c == 99)
                || (a == 198 && (b == 18 || b == 19))
                || v4 == Ipv4Addr::new(169, 254, 169, 254)
                || v4 == Ipv4Addr::new(169, 254, 170, 2)
                || v4 == Ipv4Addr::new(100, 100, 100, 200)
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            let s0 = segs[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s0 & 0xfe00) == 0xfc00
                || (s0 & 0xffc0) == 0xfe80
                || (s0 & 0xffc0) == 0xfec0
                || segs[..4] == [0x0100, 0, 0, 0]
                || (s0 == 0x2001 && segs[1] == 0x0db8)
                || (s0 == 0x3fff && (segs[1] & 0xf000) == 0)
                || (s0 == 0x2001 && segs[1] == 0)
                || (s0 == 0x2001 && segs[1] == 0x0002 && segs[2] == 0)
                || (s0 == 0x0064 && segs[1] == 0xff9b && segs[2] == 1)
                || v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)
                || embedded_ipv4(v6).is_some_and(|v4| is_blocked_ip(IpAddr::V4(v4)))
        }
    }
}

fn normalize_host(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn is_blocked_host(host: &str) -> bool {
    let h = normalize_host(host);
    if h.is_empty() || is_loopback_host(&h) {
        return true;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        return is_blocked_ip(ip);
    }
    if matches!(
        h.as_str(),
        "metadata"
            | "metadata.google.internal"
            | "metadata.goog"
            | "instance-data"
            | "instance-data.ec2.internal"
    ) {
        return true;
    }
    !h.contains('.')
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".localdomain")
        || h.ends_with(".internal")
}

fn format_origin(scheme: &str, host: &str, port: u16) -> String {
    let default_port = if scheme == "https" { 443 } else { 80 };
    let host_fmt = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    if port == default_port {
        format!("{scheme}://{host_fmt}")
    } else {
        format!("{scheme}://{host_fmt}:{port}")
    }
}

fn has_bad_raw_url_chars(raw: &str) -> bool {
    raw.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b'\\')
}

struct ValidatedPushUrl {
    url: Url,
    origin: String,
}

fn parse_push_url(
    raw: &str,
    max_bytes: usize,
    allow_loopback_http: bool,
    label: &str,
) -> Result<ValidatedPushUrl, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if trimmed.len() > max_bytes {
        return Err(format!("{label} exceeds {max_bytes} bytes"));
    }
    if has_bad_raw_url_chars(trimmed) {
        return Err(format!(
            "{label} must not contain whitespace, control chars, or backslashes"
        ));
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        if !allow_loopback_http {
            return Err(format!("{label} must use https://"));
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') {
            return Err(format!("{label} has invalid authority or embedded credentials"));
        }
        let url = Url::parse(trimmed).map_err(|_| format!("{label} is malformed"))?;
        if url.scheme() != "http"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(format!(
                "{label} must be a plain loopback http:// URL without credentials or fragment"
            ));
        }
        let host_raw = url
            .host_str()
            .ok_or_else(|| format!("{label} is missing a host"))?;
        let host = normalize_host(host_raw);
        if !matches!(host.as_str(), "127.0.0.1" | "::1" | "localhost") {
            return Err(format!(
                "{label} http:// is permitted only for loopback hosts in tests"
            ));
        }
        let port = url.port_or_known_default().unwrap_or(80);
        if port == 0 {
            return Err(format!("{label} port must be non-zero"));
        }
        let origin = format_origin("http", &host, port);
        return Ok(ValidatedPushUrl { url, origin });
    }

    let Some(rest) = trimmed.strip_prefix("https://") else {
        return Err(format!("{label} must use strict https://"));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.starts_with('.') || authority.contains('@') {
        return Err(format!("{label} has invalid authority or embedded credentials"));
    }
    let url = Url::parse(trimmed).map_err(|_| format!("{label} is malformed"))?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(format!(
            "{label} must use https:// without credentials or fragment"
        ));
    }
    let host_raw = url
        .host_str()
        .ok_or_else(|| format!("{label} is missing a host"))?;
    let host = normalize_host(host_raw);
    if is_blocked_host(&host) {
        return Err(format!(
            "{label} host is loopback, private, internal, or metadata"
        ));
    }
    let port = url.port_or_known_default().unwrap_or(443);
    if port == 0 {
        return Err(format!("{label} port must be non-zero"));
    }
    let origin = format_origin("https", &host, port);
    Ok(ValidatedPushUrl { url, origin })
}

/// Validates a production Web Push endpoint URL (strict HTTPS, zero private/loopback/metadata hosts).
pub fn validate_webpush_endpoint(raw: &str) -> Result<String, String> {
    Ok(parse_push_url(raw, MAX_WEBPUSH_ENDPOINT_BYTES, false, "webpush endpoint")?
        .url
        .to_string())
}

/// Validates and canonicalizes a production push relay base URL (strict HTTPS, no query/fragment).
pub fn validate_relay_url(raw: &str) -> Result<String, String> {
    validate_relay_url_with_opts(raw, false)
}

fn validate_relay_url_with_opts(raw: &str, allow_loopback_http: bool) -> Result<String, String> {
    let parsed = parse_push_url(raw, MAX_RELAY_URL_BYTES, allow_loopback_http, "relay_url")?;
    if parsed.url.query().is_some() || raw.contains('?') {
        return Err("relay_url must not contain a query string".into());
    }
    let raw_path = raw
        .trim()
        .split_once("://")
        .and_then(|(_, rest)| rest.find('/').map(|i| &rest[i..]))
        .unwrap_or("");
    if raw_path.contains("//") {
        return Err("relay_url path must not contain '//'".into());
    }
    for seg in raw_path.split('/').filter(|s| !s.is_empty()) {
        if seg == "." || seg == ".." {
            return Err("relay_url path must not contain dot segments".into());
        }
    }
    let clean_path = parsed.url.path().trim_end_matches('/');
    if clean_path.is_empty() {
        Ok(parsed.origin)
    } else {
        Ok(format!("{}{clean_path}", parsed.origin))
    }
}

fn normalize_allowed_relays(raw: &[String], allow_loopback_http: bool) -> Result<Vec<String>, String> {
    if raw.len() > MAX_ALLOWED_RELAYS {
        return Err(format!(
            "store.http.push.allowed_relays exceeds maximum of {MAX_ALLOWED_RELAYS} entries"
        ));
    }
    let mut out = Vec::with_capacity(raw.len());
    for (idx, item) in raw.iter().enumerate() {
        let norm = validate_relay_url_with_opts(item, allow_loopback_http)
            .map_err(|e| format!("store.http.push.allowed_relays[{idx}]: {e}"))?;
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    Ok(out)
}

fn is_valid_email_local(local: &str) -> bool {
    if local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
    {
        return false;
    }
    local.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'.' | b'!' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'=' | b'^'
                    | b'_' | b'`' | b'{' | b'|' | b'}' | b'~'
            )
    })
}

fn is_valid_email_domain(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 253 || is_blocked_host(domain) {
        return false;
    }
    let mut labels = 0usize;
    for label in domain.split('.') {
        labels += 1;
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    labels >= 2
}

/// Validates and normalizes an RFC 8292 VAPID `sub` claim (`mailto:` or public `https://` URL).
pub fn validate_vapid_subject(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("store.http.push.vapid_subject must not be empty".into());
    }
    if trimmed.len() > MAX_VAPID_SUBJECT_BYTES {
        return Err(format!(
            "store.http.push.vapid_subject exceeds {MAX_VAPID_SUBJECT_BYTES} bytes"
        ));
    }
    if has_bad_raw_url_chars(trimmed) {
        return Err(
            "store.http.push.vapid_subject must not contain whitespace, control chars, or backslashes"
                .into(),
        );
    }
    if trimmed.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:")) {
        let addr = &trimmed[7..];
        let Some((local, domain_raw)) = addr.split_once('@') else {
            return Err("store.http.push.vapid_subject mailto: must contain a single '@'".into());
        };
        if domain_raw.contains('@') {
            return Err("store.http.push.vapid_subject mailto: must contain a single '@'".into());
        }
        let domain = domain_raw.to_ascii_lowercase();
        if !is_valid_email_local(local) || !is_valid_email_domain(&domain) {
            return Err("store.http.push.vapid_subject mailto: address is invalid".into());
        }
        return Ok(format!("mailto:{local}@{domain}"));
    }
    let parsed = parse_push_url(
        trimmed,
        MAX_VAPID_SUBJECT_BYTES,
        false,
        "store.http.push.vapid_subject",
    )?;
    Ok(parsed.url.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RelayPushMode {
    E2ee,
    Wake,
}

impl RelayPushMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::E2ee => "e2ee",
            Self::Wake => "wake",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub(crate) enum PushTransportConfig {
    Webpush {
        endpoint: String,
        endpoint_origin: String,
        p256dh: String,
        auth: String,
    },
    Relay {
        relay_url: String,
        relay_token: String,
        route_id: String,
        mode: RelayPushMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enc_alg: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enc_pubkey: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender_tag: Option<String>,
        #[serde(default)]
        silent_enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        live_activity_token: Option<String>,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PushSubscriptionRecord {
    id: String,
    principal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    version: u64,
    created_at_ms: i64,
    updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    muted_channels: Vec<String>,
    #[serde(flatten)]
    transport: PushTransportConfig,
}

/// Secret-free view returned by `GET/POST/PUT /api/push/subscriptions*`.
#[derive(Debug, Clone, Serialize)]
pub struct PushSubscriptionView {
    pub id: String,
    pub principal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub transport: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enc_alg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enc_pubkey: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_sha256: Option<String>,
    pub silent_enabled: bool,
    pub has_live_activity_token: bool,
    pub muted_channels: Vec<String>,
    pub version: u64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl PushSubscriptionRecord {
    fn to_view(&self) -> PushSubscriptionView {
        match &self.transport {
            PushTransportConfig::Webpush {
                endpoint,
                endpoint_origin,
                ..
            } => PushSubscriptionView {
                id: self.id.clone(),
                principal: self.principal.clone(),
                device_id: self.device_id.clone(),
                transport: "webpush",
                mode: None,
                relay_url: None,
                route_id: None,
                enc_alg: None,
                enc_pubkey: None,
                endpoint_origin: Some(endpoint_origin.clone()),
                endpoint_sha256: Some(hex::encode(Sha256::digest(endpoint.as_bytes()))),
                silent_enabled: false,
                has_live_activity_token: false,
                muted_channels: self.muted_channels.clone(),
                version: self.version,
                created_at_ms: self.created_at_ms,
                updated_at_ms: self.updated_at_ms,
            },
            PushTransportConfig::Relay {
                relay_url,
                route_id,
                mode,
                enc_alg,
                enc_pubkey,
                silent_enabled,
                live_activity_token,
                ..
            } => PushSubscriptionView {
                id: self.id.clone(),
                principal: self.principal.clone(),
                device_id: self.device_id.clone(),
                transport: "relay",
                mode: Some(mode.as_str()),
                relay_url: Some(relay_url.clone()),
                route_id: Some(route_id.clone()),
                enc_alg: enc_alg.clone(),
                enc_pubkey: enc_pubkey.clone(),
                endpoint_origin: None,
                endpoint_sha256: None,
                silent_enabled: *silent_enabled,
                has_live_activity_token: live_activity_token.is_some(),
                muted_channels: self.muted_channels.clone(),
                version: self.version,
                created_at_ms: self.created_at_ms,
                updated_at_ms: self.updated_at_ms,
            },
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case", deny_unknown_fields)]
enum PushSubscriptionPutReq {
    Webpush {
        endpoint: String,
        p256dh: String,
        auth: String,
        #[serde(default)]
        muted_channels: Vec<String>,
    },
    Relay {
        relay_url: String,
        relay_token: String,
        route_id: String,
        mode: RelayPushMode,
        #[serde(default)]
        enc_alg: Option<String>,
        #[serde(default)]
        enc_pubkey: Option<String>,
        #[serde(default)]
        sender_tag: Option<String>,
        #[serde(default)]
        silent_enabled: bool,
        #[serde(default)]
        live_activity_token: Option<String>,
        #[serde(default)]
        muted_channels: Vec<String>,
    },
}

#[derive(Deserialize)]
struct PushSubscriptionPostWrapper {
    #[serde(default)]
    id: Option<String>,
    #[serde(flatten)]
    inner: PushSubscriptionPutReq,
}

fn validate_subscription_id(raw: &str) -> Result<String, ApiError> {
    let id = raw.trim();
    if id.is_empty()
        || id.len() > MAX_SUBSCRIPTION_ID_BYTES
        || matches!(id, "." | "..")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(ApiError::bad_request("invalid push subscription id"));
    }
    Ok(id.to_string())
}

fn normalize_channel_name(raw: &str) -> Result<String, String> {
    let lower = raw.trim().to_ascii_lowercase();
    let stripped = lower
        .strip_prefix("channel:")
        .or_else(|| lower.strip_prefix('#'))
        .or_else(|| lower.strip_prefix('>'))
        .unwrap_or(&lower)
        .trim();
    if stripped.is_empty()
        || stripped.len() > 64
        || !stripped
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(format!("invalid channel name '{stripped}'"));
    }
    Ok(stripped.to_string())
}

fn normalize_muted_channels(raw: &[String]) -> Result<Vec<String>, String> {
    if raw.len() > MAX_MUTED_CHANNELS {
        return Err(format!(
            "muted_channels exceeds maximum of {MAX_MUTED_CHANNELS} entries"
        ));
    }
    let mut set = BTreeSet::new();
    for item in raw {
        set.insert(normalize_channel_name(item)?);
    }
    Ok(set.into_iter().collect())
}

fn validate_opaque_token(raw: &str, max_bytes: usize, label: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > max_bytes {
        return Err(format!("{label} must be 1..={max_bytes} bytes"));
    }
    if !t
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("{label} contains invalid characters"));
    }
    Ok(t.to_string())
}

fn validate_b64url_fixed(raw: &str, expected_len: usize, label: &str) -> Result<String, String> {
    let t = raw.trim();
    let bytes = URL_SAFE_NO_PAD
        .decode(t.as_bytes())
        .map_err(|_| format!("{label} must be unpadded base64url"))?;
    if bytes.len() != expected_len {
        return Err(format!("{label} must decode to {expected_len} bytes"));
    }
    Ok(t.to_string())
}

fn validate_p256_pubkey_b64url(raw: &str, label: &str) -> Result<String, String> {
    let t = raw.trim();
    let bytes = URL_SAFE_NO_PAD
        .decode(t.as_bytes())
        .map_err(|_| format!("{label} must be unpadded base64url"))?;
    parse_uncompressed_p256_pubkey(&bytes).map_err(|e| format!("{label}: {e}"))?;
    Ok(t.to_string())
}

fn validate_put_request(
    req: PushSubscriptionPutReq,
    cfg: &PushConfig,
    allow_loopback_http: bool,
) -> Result<(PushTransportConfig, Vec<String>), ApiError> {
    match req {
        PushSubscriptionPutReq::Webpush {
            endpoint,
            p256dh,
            auth,
            muted_channels,
        } => {
            if cfg.vapid_subject.is_none() {
                return Err(ApiError::bad_request(
                    "webpush is not configured (set store.http.push.vapid_subject)",
                ));
            }
            let parsed =
                parse_push_url(&endpoint, MAX_WEBPUSH_ENDPOINT_BYTES, allow_loopback_http, "webpush endpoint")
                    .map_err(ApiError::bad_request)?;
            let p256dh =
                validate_p256_pubkey_b64url(&p256dh, "p256dh").map_err(ApiError::bad_request)?;
            let auth = validate_b64url_fixed(&auth, WEBPUSH_AUTH_LEN, "auth")
                .map_err(ApiError::bad_request)?;
            let muted = normalize_muted_channels(&muted_channels).map_err(ApiError::bad_request)?;
            Ok((
                PushTransportConfig::Webpush {
                    endpoint: parsed.url.to_string(),
                    endpoint_origin: parsed.origin,
                    p256dh,
                    auth,
                },
                muted,
            ))
        }
        PushSubscriptionPutReq::Relay {
            relay_url,
            relay_token,
            route_id,
            mode,
            enc_alg,
            enc_pubkey,
            sender_tag,
            silent_enabled,
            live_activity_token,
            muted_channels,
        } => {
            let norm_relay = validate_relay_url_with_opts(&relay_url, allow_loopback_http)
                .map_err(ApiError::bad_request)?;
            if !cfg.allowed_relays.iter().any(|r| r == &norm_relay) {
                return Err(ApiError::bad_request(
                    "relay_url is not in store.http.push.allowed_relays",
                ));
            }
            let relay_token =
                validate_opaque_token(&relay_token, MAX_RELAY_TOKEN_BYTES, "relay_token")
                    .map_err(ApiError::bad_request)?;
            let route_id = validate_opaque_token(&route_id, MAX_ROUTE_ID_BYTES, "route_id")
                .map_err(ApiError::bad_request)?;
            let live_activity_token = match live_activity_token.as_deref().map(str::trim) {
                None | Some("") => None,
                Some(tok) => Some(
                    validate_opaque_token(tok, MAX_RELAY_TOKEN_BYTES, "live_activity_token")
                        .map_err(ApiError::bad_request)?,
                ),
            };
            let (enc_alg, enc_pubkey, sender_tag) = match mode {
                RelayPushMode::E2ee => {
                    let alg = enc_alg.as_deref().map(str::trim).unwrap_or("");
                    if alg != ENC_ALG_HPKE_P256_AES256GCM {
                        return Err(ApiError::bad_request(format!(
                            "enc_alg must be '{ENC_ALG_HPKE_P256_AES256GCM}' for mode 'e2ee'"
                        )));
                    }
                    let pk_raw = enc_pubkey.as_deref().ok_or_else(|| {
                        ApiError::bad_request("enc_pubkey is required for mode 'e2ee'")
                    })?;
                    let pk = validate_p256_pubkey_b64url(pk_raw, "enc_pubkey")
                        .map_err(ApiError::bad_request)?;
                    let tag_raw = sender_tag.as_deref().ok_or_else(|| {
                        ApiError::bad_request("sender_tag is required for mode 'e2ee'")
                    })?;
                    let tag = validate_b64url_fixed(tag_raw, SENDER_TAG_BYTES, "sender_tag")
                        .map_err(ApiError::bad_request)?;
                    (Some(alg.to_string()), Some(pk), Some(tag))
                }
                RelayPushMode::Wake => {
                    if enc_alg.is_some() || enc_pubkey.is_some() || sender_tag.is_some() {
                        return Err(ApiError::bad_request(
                            "enc_alg, enc_pubkey, and sender_tag must be omitted for mode 'wake'",
                        ));
                    }
                    (None, None, None)
                }
            };
            let muted = normalize_muted_channels(&muted_channels).map_err(ApiError::bad_request)?;
            Ok((
                PushTransportConfig::Relay {
                    relay_url: norm_relay,
                    relay_token,
                    route_id,
                    mode,
                    enc_alg,
                    enc_pubkey,
                    sender_tag,
                    silent_enabled,
                    live_activity_token,
                },
                muted,
            ))
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct PushDb {
    version: u32,
    #[serde(default)]
    subscriptions: Vec<PushSubscriptionRecord>,
}

impl Default for PushDb {
    fn default() -> Self {
        Self {
            version: PUSH_DB_VERSION,
            subscriptions: Vec::new(),
        }
    }
}

struct PushOwner<'a> {
    principal: &'a str,
    device_id: Option<&'a str>,
    session_id: Option<&'a str>,
}

fn can_read_or_delete(rec: &PushSubscriptionRecord, owner: &PushOwner<'_>) -> bool {
    rec.principal == owner.principal
        && (owner.device_id.is_none() || rec.device_id.as_deref() == owner.device_id)
}

struct PushStoreState {
    db: PushDb,
    stamp: Option<FileStamp>,
}

struct PushDiskBacking {
    auth_dir: PathBuf,
    db_path: PathBuf,
    lock_path: PathBuf,
}

/// Persistent (`0600` `<auth_dir>/push_subscriptions.db`) or in-memory push
/// subscription store.
pub(crate) struct PushSubscriptionStore {
    disk: Option<PushDiskBacking>,
    device_auth: Option<DeviceAuthStore>,
    state: Mutex<PushStoreState>,
}

fn inspect_push_db_meta(db_path: &Path) -> Result<Option<Metadata>, String> {
    match std::fs::symlink_metadata(db_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(format!(
                    "refusing non-regular or symlinked push_subscriptions.db '{}'",
                    db_path.display()
                ));
            }
            if meta.len() > MAX_PUSH_DB_BYTES {
                return Err(format!(
                    "push_subscriptions.db '{}' exceeds maximum size",
                    db_path.display()
                ));
            }
            enforce_mode_0600(db_path, &meta)?;
            Ok(Some(meta))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("inspect push_subscriptions.db: {e}")),
    }
}

fn read_push_db(db_path: &Path) -> Result<(PushDb, FileStamp), String> {
    let meta = inspect_push_db_meta(db_path)?
        .ok_or_else(|| "push_subscriptions.db missing".to_string())?;
    let raw = std::fs::read(db_path).map_err(|e| format!("read push_subscriptions.db: {e}"))?;
    if raw.len() as u64 > MAX_PUSH_DB_BYTES {
        return Err("push_subscriptions.db exceeds max size".into());
    }
    let db: PushDb = serde_json::from_slice(&raw)
        .map_err(|_| "corrupt push_subscriptions.db".to_string())?;
    if db.version != PUSH_DB_VERSION {
        return Err("unsupported push_subscriptions.db version".into());
    }
    Ok((db, FileStamp::from_meta(&meta)))
}

fn write_push_db_atomic(
    auth_dir: &Path,
    db_path: &Path,
    db: &PushDb,
) -> Result<FileStamp, String> {
    let _ = inspect_push_db_meta(db_path)?;
    let encoded = serde_json::to_vec(db).map_err(|e| format!("serialize push_subscriptions.db: {e}"))?;
    if encoded.len() as u64 > MAX_PUSH_DB_BYTES {
        return Err("push_subscriptions.db exceeds max size".into());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(auth_dir)
        .map_err(|e| format!("create temp push_subscriptions.db: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod temp push_subscriptions.db: {e}"))?;
    }
    tmp.write_all(&encoded)
        .and_then(|()| tmp.write_all(b"\n"))
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| format!("write temp push_subscriptions.db: {e}"))?;
    let persisted = tmp
        .persist(db_path)
        .map_err(|pe| format!("persist push_subscriptions.db: {}", pe.error))?;
    let meta = persisted
        .metadata()
        .map_err(|e| format!("stat push_subscriptions.db: {e}"))?;
    enforce_mode_0600(db_path, &meta)?;
    if let Ok(dir_file) = File::open(auth_dir) {
        let _ = dir_file.sync_all();
    }
    Ok(FileStamp::from_meta(&meta))
}

impl PushSubscriptionStore {
    pub(crate) fn open_with_device_auth(device_auth: Option<&DeviceAuthStore>) -> Result<Self, String> {
        if let Some(dev) = device_auth {
            let auth_dir = dev.auth_dir().to_path_buf();
            verify_auth_dir(&auth_dir)?;
            let db_path = auth_dir.join(PUSH_DB_FILENAME);
            let lock_path = auth_dir.join(PUSH_LOCK_FILENAME);
            let _flock = open_lock_file(&lock_path, true)?;
            let (db, stamp) = match inspect_push_db_meta(&db_path)? {
                Some(_) => read_push_db(&db_path)?,
                None => {
                    let fresh = PushDb::default();
                    let st = write_push_db_atomic(&auth_dir, &db_path, &fresh)?;
                    (fresh, st)
                }
            };
            Ok(Self {
                disk: Some(PushDiskBacking {
                    auth_dir,
                    db_path,
                    lock_path,
                }),
                device_auth: Some(dev.clone()),
                state: Mutex::new(PushStoreState {
                    db,
                    stamp: Some(stamp),
                }),
            })
        } else {
            Ok(Self {
                disk: None,
                device_auth: None,
                state: Mutex::new(PushStoreState {
                    db: PushDb::default(),
                    stamp: None,
                }),
            })
        }
    }

    fn sync_read_locked(&self, inner: &mut PushStoreState) -> Result<(), ApiError> {
        let Some(ref disk) = self.disk else {
            return Ok(());
        };
        let meta = inspect_push_db_meta(&disk.db_path)
            .map_err(|_| ApiError::internal())?
            .ok_or_else(ApiError::internal)?;
        let cur = FileStamp::from_meta(&meta);
        if Some(cur) == inner.stamp {
            return Ok(());
        }
        let _flock = open_lock_file(&disk.lock_path, false).map_err(|_| ApiError::internal())?;
        let (db, stamp) = read_push_db(&disk.db_path).map_err(|_| ApiError::internal())?;
        inner.db = db;
        inner.stamp = Some(stamp);
        Ok(())
    }

    fn reload_exclusive_locked(&self, inner: &mut PushStoreState) -> Result<Option<File>, ApiError> {
        let Some(ref disk) = self.disk else {
            return Ok(None);
        };
        let flock = open_lock_file(&disk.lock_path, true).map_err(|_| ApiError::internal())?;
        if inspect_push_db_meta(&disk.db_path)
            .map_err(|_| ApiError::internal())?
            .is_some()
        {
            let (db, stamp) = read_push_db(&disk.db_path).map_err(|_| ApiError::internal())?;
            inner.db = db;
            inner.stamp = Some(stamp);
        }
        Ok(Some(flock))
    }

    fn persist_locked(
        &self,
        inner: &mut PushStoreState,
        flock: &Option<File>,
    ) -> Result<(), ApiError> {
        let Some(ref disk) = self.disk else {
            return Ok(());
        };
        if flock.is_none() {
            return Err(ApiError::internal());
        }
        let stamp = write_push_db_atomic(&disk.auth_dir, &disk.db_path, &inner.db)
            .map_err(|_| ApiError::internal())?;
        inner.stamp = Some(stamp);
        Ok(())
    }

    fn active_devices_set(&self) -> Result<Option<HashSet<String>>, ApiError> {
        let Some(ref dev) = self.device_auth else {
            return Ok(None);
        };
        dev.active_device_ids()
            .map(Some)
            .map_err(|_| ApiError::internal())
    }

    fn is_sub_device_active(active_devices: Option<&HashSet<String>>, rec: &PushSubscriptionRecord) -> bool {
        match (active_devices, rec.device_id.as_deref()) {
            (Some(set), Some(did)) => set.contains(did),
            _ => true,
        }
    }

    fn upsert(
        &self,
        id: &str,
        owner: &PushOwner<'_>,
        transport: PushTransportConfig,
        muted_channels: Vec<String>,
    ) -> Result<(PushSubscriptionView, bool), ApiError> {
        if let (Some(dev), Some(did)) = (self.device_auth.as_ref(), owner.device_id) {
            if !dev.is_device_active(did).map_err(|_| ApiError::internal())? {
                return Err(ApiError::unauthorized("device is revoked or expired"));
            }
        }
        let active_devices = self.active_devices_set()?;
        let now_ms = epoch_now_ms();
        let mut inner = lock_or_recover(&self.state);
        let flock = self.reload_exclusive_locked(&mut inner)?;
        if let Some(ref set) = active_devices {
            inner
                .db
                .subscriptions
                .retain(|s| s.device_id.as_deref().is_none_or(|d| set.contains(d)));
        }

        let (view, created) = if let Some(existing) = inner
            .db
            .subscriptions
            .iter_mut()
            .find(|s| s.id == id)
        {
            if existing.principal != owner.principal
                || existing.device_id.as_deref() != owner.device_id
            {
                return Err(ApiError::forbidden_reason(
                    "permission denied: push subscription belongs to another principal or device",
                ));
            }
            existing.session_id = owner.session_id.map(str::to_string);
            existing.version = existing.version.saturating_add(1);
            existing.updated_at_ms = now_ms;
            existing.muted_channels = muted_channels;
            existing.transport = transport;
            (existing.to_view(), false)
        } else {
            if inner.db.subscriptions.len() >= MAX_PUSH_SUBSCRIPTIONS_TOTAL {
                return Err(ApiError::conflict("push subscription capacity reached"));
            }
            let owned = inner
                .db
                .subscriptions
                .iter()
                .filter(|s| s.principal == owner.principal)
                .count();
            if owned >= MAX_PUSH_SUBSCRIPTIONS_PER_PRINCIPAL {
                return Err(ApiError::conflict(
                    "per-principal push subscription limit reached",
                ));
            }
            let rec = PushSubscriptionRecord {
                id: id.to_string(),
                principal: owner.principal.to_string(),
                device_id: owner.device_id.map(str::to_string),
                session_id: owner.session_id.map(str::to_string),
                version: 1,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
                muted_channels,
                transport,
            };
            let view = rec.to_view();
            inner.db.subscriptions.push(rec);
            (view, true)
        };
        self.persist_locked(&mut inner, &flock)?;
        Ok((view, created))
    }

    fn get(&self, id: &str, owner: &PushOwner<'_>) -> Result<Option<PushSubscriptionView>, ApiError> {
        let active_devices = self.active_devices_set()?;
        let mut inner = lock_or_recover(&self.state);
        self.sync_read_locked(&mut inner)?;
        Ok(inner
            .db
            .subscriptions
            .iter()
            .find(|s| {
                s.id == id
                    && can_read_or_delete(s, owner)
                    && Self::is_sub_device_active(active_devices.as_ref(), s)
            })
            .map(PushSubscriptionRecord::to_view))
    }

    fn list(&self, owner: &PushOwner<'_>) -> Result<Vec<PushSubscriptionView>, ApiError> {
        let active_devices = self.active_devices_set()?;
        let mut inner = lock_or_recover(&self.state);
        self.sync_read_locked(&mut inner)?;
        let mut out: Vec<PushSubscriptionView> = inner
            .db
            .subscriptions
            .iter()
            .filter(|s| {
                can_read_or_delete(s, owner)
                    && Self::is_sub_device_active(active_devices.as_ref(), s)
            })
            .map(PushSubscriptionRecord::to_view)
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    fn delete(&self, id: &str, owner: &PushOwner<'_>) -> Result<bool, ApiError> {
        let mut inner = lock_or_recover(&self.state);
        let flock = self.reload_exclusive_locked(&mut inner)?;
        let before = inner.db.subscriptions.len();
        inner
            .db
            .subscriptions
            .retain(|s| !(s.id == id && can_read_or_delete(s, owner)));
        let removed = inner.db.subscriptions.len() != before;
        if removed {
            self.persist_locked(&mut inner, &flock)?;
        }
        Ok(removed)
    }

    fn muted_channels_for_viewer(
        &self,
        owner: &PushOwner<'_>,
        subscription_id: Option<&str>,
    ) -> Result<BTreeSet<String>, ApiError> {
        let active_devices = self.active_devices_set()?;
        let mut inner = lock_or_recover(&self.state);
        self.sync_read_locked(&mut inner)?;
        let mut out = BTreeSet::new();
        if let Some(sid) = subscription_id {
            let rec = inner
                .db
                .subscriptions
                .iter()
                .find(|s| {
                    s.id == sid
                        && can_read_or_delete(s, owner)
                        && Self::is_sub_device_active(active_devices.as_ref(), s)
                })
                .ok_or_else(|| ApiError::not_found("push subscription not found"))?;
            out.extend(rec.muted_channels.iter().cloned());
            return Ok(out);
        }
        for rec in &inner.db.subscriptions {
            if rec.principal == owner.principal
                && rec.device_id.as_deref() == owner.device_id
                && Self::is_sub_device_active(active_devices.as_ref(), rec)
            {
                out.extend(rec.muted_channels.iter().cloned());
            }
        }
        Ok(out)
    }

    pub(crate) fn prune_for_device_logout(&self, device_id: &str) {
        let mut inner = lock_or_recover(&self.state);
        let Ok(flock) = self.reload_exclusive_locked(&mut inner) else {
            return;
        };
        let before = inner.db.subscriptions.len();
        inner
            .db
            .subscriptions
            .retain(|s| s.device_id.as_deref() != Some(device_id));
        if inner.db.subscriptions.len() != before {
            let _ = self.persist_locked(&mut inner, &flock);
        }
    }

    pub(crate) fn prune_inactive_devices(&self) {
        let Ok(Some(active)) = self.active_devices_set() else {
            return;
        };
        let mut inner = lock_or_recover(&self.state);
        let Ok(flock) = self.reload_exclusive_locked(&mut inner) else {
            return;
        };
        let before = inner.db.subscriptions.len();
        inner
            .db
            .subscriptions
            .retain(|s| s.device_id.as_deref().is_none_or(|d| active.contains(d)));
        if inner.db.subscriptions.len() != before {
            let _ = self.persist_locked(&mut inner, &flock);
        }
    }

    pub(crate) fn prune_for_member(&self, principal: &str) {
        let target = principal.trim();
        if target.is_empty() {
            return;
        }
        let agent_prefix = target
            .strip_prefix("human:")
            .map(|bare| format!("agent:{bare}--"));
        let mut inner = lock_or_recover(&self.state);
        let Ok(flock) = self.reload_exclusive_locked(&mut inner) else {
            return;
        };
        let before = inner.db.subscriptions.len();
        inner.db.subscriptions.retain(|s| {
            s.principal != target
                && !agent_prefix
                    .as_deref()
                    .is_some_and(|pfx| s.principal.starts_with(pfx))
        });
        if inner.db.subscriptions.len() != before {
            let _ = self.persist_locked(&mut inner, &flock);
        }
    }
}

/// Runtime state for push subscriptions & VAPID discovery metadata.
#[derive(Clone)]
pub(crate) struct PushRuntime {
    pub(crate) cfg: PushConfig,
    pub(crate) allow_loopback_http: bool,
    pub(crate) vapid: Option<VapidKeyPair>,
    pub(crate) store: Arc<PushSubscriptionStore>,
}

impl PushRuntime {
    pub(crate) fn new(
        cfg: PushConfig,
        allow_loopback_http: bool,
        vapid_override: Option<VapidKeyPair>,
        device_auth: Option<&DeviceAuthStore>,
    ) -> Result<Option<Self>, String> {
        let cfg = cfg.validated_with_opts(allow_loopback_http)?;
        if !cfg.enabled {
            return Ok(None);
        }
        let vapid = if cfg.vapid_subject.is_some() {
            Some(match vapid_override {
                Some(kp) => kp,
                None => match device_auth {
                    Some(dev) => VapidKeyPair::load_or_create(dev.auth_dir())?,
                    None => VapidKeyPair::generate()?,
                },
            })
        } else {
            None
        };
        let store = Arc::new(PushSubscriptionStore::open_with_device_auth(device_auth)?);
        Ok(Some(Self {
            cfg,
            allow_loopback_http,
            vapid,
            store,
        }))
    }

    pub(crate) fn discovery_metadata(&self) -> (HelloPush, Vec<&'static str>) {
        let mut modes = Vec::with_capacity(2);
        let mut caps = Vec::with_capacity(3);
        if !self.cfg.allowed_relays.is_empty() {
            modes.push("e2ee".to_string());
            modes.push("wake".to_string());
            caps.push("push.relay_e2ee_v1");
            caps.push("push.relay_wake_v1");
        }
        let webpush_vapid_pubkey = self.vapid.as_ref().map(|kp| {
            caps.push("push.webpush_v1");
            kp.public_key_b64url().to_string()
        });
        (
            HelloPush {
                enabled: true,
                modes,
                webpush_vapid_pubkey,
            },
            caps,
        )
    }
}

fn require_push_runtime(state: &AppState) -> Result<&PushRuntime, ApiError> {
    state
        .push
        .as_ref()
        .ok_or_else(|| ApiError::not_found("push notifications are disabled"))
}

fn require_human_caller(auth: &AuthContext) -> Result<(), ApiError> {
    if !auth.identity.principal.is_human() {
        return Err(ApiError::forbidden_reason(
            "permission denied: only human principals may access /api/push",
        ));
    }
    Ok(())
}

fn owner_from_auth(auth: &AuthContext) -> PushOwner<'_> {
    PushOwner {
        principal: auth.identity.principal.as_str(),
        device_id: auth.identity.device_id.as_deref(),
        session_id: auth.identity.session_id.as_deref(),
    }
}

fn parse_json_bytes<T: serde::de::DeserializeOwned>(bytes: &Bytes, label: &str) -> Result<T, ApiError> {
    if bytes.len() > MAX_PUSH_SUB_BODY_BYTES {
        return Err(ApiError::payload_too_large(format!(
            "{label} exceeds {MAX_PUSH_SUB_BODY_BYTES} bytes"
        )));
    }
    serde_json::from_slice(bytes)
        .map_err(|e| ApiError::bad_request(format!("invalid {label} JSON: {e}")))
}

/// `GET /api/push/subscriptions` — lists caller's scrubbed push subscriptions.
pub(crate) async fn handle_list_push_subscriptions(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_human_caller(&auth)?;
    let rt = require_push_runtime(&state)?;
    let store = Arc::clone(&rt.store);
    let subs = run_blocking(move || store.list(&owner_from_auth(&auth))).await?;
    Ok(json_no_store(
        StatusCode::OK,
        json!({ "ok": true, "subscriptions": subs }),
    ))
}

/// `POST /api/push/subscriptions` — creates or updates a push subscription
/// with an optional `id` (or generates `sub_<16-hex>`).
pub(crate) async fn handle_post_push_subscription_root(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require_human_caller(&auth)?;
    auth.require_write(state.config.read_only)?;
    let rt = require_push_runtime(&state)?;
    let wrapper: PushSubscriptionPostWrapper = parse_json_bytes(&bytes, "push subscription")?;
    let id = match wrapper.id {
        Some(ref raw) => validate_subscription_id(raw)?,
        None => {
            let rand = generate_store_secret().map_err(|_| ApiError::internal())?;
            format!("sub_{}", hex::encode(&rand[..8]))
        }
    };
    let (transport, muted) =
        validate_put_request(wrapper.inner, &rt.cfg, rt.allow_loopback_http)?;
    let store = Arc::clone(&rt.store);
    let (view, created) = run_blocking(move || {
        store.upsert(&id, &owner_from_auth(&auth), transport, muted)
    })
    .await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok(json_no_store(status, view))
}

/// `PUT /api/push/subscriptions/{id}` & `POST /api/push/subscriptions/{id}`
pub(crate) async fn handle_upsert_push_subscription(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    AxumPath(raw_id): AxumPath<String>,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require_human_caller(&auth)?;
    auth.require_write(state.config.read_only)?;
    let rt = require_push_runtime(&state)?;
    let id = validate_subscription_id(&raw_id)?;
    let req: PushSubscriptionPutReq = parse_json_bytes(&bytes, "push subscription")?;
    let (transport, muted) = validate_put_request(req, &rt.cfg, rt.allow_loopback_http)?;
    let store = Arc::clone(&rt.store);
    let (view, created) = run_blocking(move || {
        store.upsert(&id, &owner_from_auth(&auth), transport, muted)
    })
    .await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok(json_no_store(status, view))
}

/// `GET /api/push/subscriptions/{id}`
pub(crate) async fn handle_get_push_subscription(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    method: Method,
    AxumPath(raw_id): AxumPath<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_human_caller(&auth)?;
    let rt = require_push_runtime(&state)?;
    let id = validate_subscription_id(&raw_id)?;
    let store = Arc::clone(&rt.store);
    let auth_clone = auth.clone();
    let id_lookup = id.clone();
    let view = run_blocking(move || {
        store
            .get(&id_lookup, &owner_from_auth(&auth_clone))?
            .ok_or_else(|| ApiError::not_found("push subscription not found"))
    })
    .await?;
    let raw = serde_json::to_vec(&view).map_err(|_| ApiError::internal())?;
    let viewer = compute_viewer_tag(&auth.identity);
    let body_hash = hex::encode(&Sha256::digest(&raw)[..8]);
    let etag = format_weak_etag("push-sub", &state.rev_epoch, &viewer, view.version, 0, &body_hash);
    if method == Method::GET && if_none_match_matches(&headers, &etag) {
        let mut resp = axum::body::Body::empty().into_response();
        *resp.status_mut() = StatusCode::NOT_MODIFIED;
        stamp_etag_headers(&mut resp, &etag);
        return Ok(resp);
    }
    let mut resp = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        raw,
    )
        .into_response();
    stamp_etag_headers(&mut resp, &etag);
    Ok(resp)
}

/// `DELETE /api/push/subscriptions/{id}`
pub(crate) async fn handle_delete_push_subscription(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Response, ApiError> {
    require_human_caller(&auth)?;
    auth.require_write(state.config.read_only)?;
    let rt = require_push_runtime(&state)?;
    let id = validate_subscription_id(&raw_id)?;
    let store = Arc::clone(&rt.store);
    let removed = run_blocking(move || store.delete(&id, &owner_from_auth(&auth))).await?;
    if !removed {
        return Err(ApiError::not_found("push subscription not found"));
    }
    Ok(json_no_store(StatusCode::OK, json!({ "ok": true })))
}

fn parse_muted_query(raw: Option<&str>) -> Result<BTreeSet<String>, ApiError> {
    let mut out = BTreeSet::new();
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(out);
    };
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if out.len() >= MAX_MUTED_CHANNELS {
            return Err(ApiError::bad_request(format!(
                "muted exceeds {MAX_MUTED_CHANNELS} channels"
            )));
        }
        out.insert(normalize_channel_name(part).map_err(ApiError::bad_request)?);
    }
    Ok(out)
}

fn event_matches_muted_channel(
    backend: &dyn StoreBackend,
    ev: &StoreEvent,
    muted: &BTreeSet<String>,
) -> bool {
    if muted.is_empty() {
        return false;
    }
    if let Some(ch) = ev.payload.get("channel").and_then(Value::as_str) {
        if let Ok(norm) = normalize_channel_name(ch) {
            if muted.contains(&norm) {
                return true;
            }
        }
    }
    if let Some(tags) = ev.payload.get("tags").and_then(Value::as_array) {
        for tag in tags.iter().filter_map(Value::as_str) {
            if let Some(rest) = normalize_tag(tag).ok().and_then(|t| t.strip_prefix("channel:").map(str::to_string)) {
                if muted.contains(&rest) {
                    return true;
                }
            }
        }
    }
    if !ev.target.is_empty() {
        if let Ok(StoreReadResult::Node(Some(node))) = backend.read(StoreRead::Node {
            id: ev.target.clone(),
        }) {
            for tag in &node.tags {
                if let Some(rest) = tag.strip_prefix("channel:") {
                    if muted.contains(rest) {
                        return true;
                    }
                }
            }
            if let Some(ch) = node.body.get("channel").and_then(Value::as_str) {
                if let Ok(norm) = normalize_channel_name(ch) {
                    if muted.contains(&norm) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

#[derive(Serialize)]
struct PushDeltaBadges {
    unread: u32,
    mentions: u32,
    waiting: u32,
    decide: u32,
    needs_you: u32,
}

#[derive(Serialize)]
struct PushDeltaResponse<'a> {
    v: u32,
    instance_id: &'a str,
    store_id: &'a str,
    store_uid: &'a str,
    schema_version: u64,
    since_seq: u64,
    head_seq: u64,
    events_floor_seq: u64,
    next_since: u64,
    has_more: bool,
    truncated: bool,
    resync_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    resync_reason: Option<&'static str>,
    badges: PushDeltaBadges,
    messages: &'a [Value],
    threads: &'a [Value],
    inbox: &'a [Value],
    brief: &'a [Value],
    events: &'a [StoreEvent],
}

fn classify_delta_resync(since: u64, meta: &StoreSyncMeta, max_gap: u64) -> Option<&'static str> {
    if since > meta.head_seq {
        Some("cursor_ahead")
    } else if since < meta.events_floor_seq {
        Some("compacted")
    } else if meta.head_seq.saturating_sub(since) > max_gap {
        Some("gap_exceeded")
    } else {
        None
    }
}

struct DeltaPageState {
    since: u64,
    next_since: u64,
    has_more: bool,
    truncated: bool,
    resync_reason: Option<&'static str>,
}

fn encode_delta_bytes(
    instance_id: &str,
    meta: &StoreSyncMeta,
    page: DeltaPageState,
    events: &[StoreEvent],
) -> Result<Vec<u8>, ApiError> {
    serde_json::to_vec(&PushDeltaResponse {
        v: 1,
        instance_id,
        store_id: "default",
        store_uid: &meta.store_uid,
        schema_version: meta.schema_version,
        since_seq: page.since,
        head_seq: meta.head_seq,
        events_floor_seq: meta.events_floor_seq,
        next_since: page.next_since,
        has_more: page.has_more,
        truncated: page.truncated,
        resync_required: page.resync_reason.is_some(),
        resync_reason: page.resync_reason,
        badges: PushDeltaBadges {
            unread: 0,
            mentions: 0,
            waiting: 0,
            decide: 0,
            needs_you: 0,
        },
        messages: &[],
        threads: &[],
        inbox: &[],
        brief: &[],
        events,
    })
    .map_err(|_| ApiError::internal())
}

#[derive(Debug, Deserialize)]
pub(crate) struct PushDeltaQuery {
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    limit: Option<String>,
    #[serde(default)]
    subscription_id: Option<String>,
    #[serde(default)]
    muted: Option<String>,
}

/// `GET /api/push/delta` — bounded (`<= 64 KiB`), viewer-isolated incremental
/// Store event delta with muted-channel filtering and weak private ETag.
pub(crate) async fn handle_get_push_delta(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    method: Method,
    Query(query): Query<PushDeltaQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_human_caller(&auth)?;
    let since = match query.since.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => 0u64,
        Some(raw) => raw
            .parse::<u64>()
            .map_err(|_| ApiError::bad_request("invalid since cursor"))?,
    };
    let limit = match query.limit.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => DEFAULT_DELTA_LIMIT,
        Some(raw) => {
            let n = raw
                .parse::<usize>()
                .map_err(|_| ApiError::bad_request("invalid limit"))?;
            if n == 0 {
                return Err(ApiError::bad_request("limit must be >= 1"));
            }
            n.min(MAX_DELTA_LIMIT)
        }
    };
    let sub_id = match query
        .subscription_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(raw) => Some(validate_subscription_id(raw)?),
    };
    let mut muted = parse_muted_query(query.muted.as_deref())?;
    let push_rt = state.push.clone();
    let max_gap = state.config.sse_max_gap;
    let instance_id = state.auth_backend.instance_id().to_string();
    let viewer = compute_viewer_tag(&auth.identity);
    let rev_epoch = state.rev_epoch.clone();
    let backend = Arc::clone(state.store.backend());
    let policy = auth.session.read_policy();
    let auth_clone = auth.clone();
    let sub_id_str = sub_id.clone().unwrap_or_default();

    let (meta, muted_key, raw_bytes) = run_blocking(move || {
        if let Some(ref rt) = push_rt {
            muted.extend(rt.store.muted_channels_for_viewer(
                &owner_from_auth(&auth_clone),
                sub_id.as_deref(),
            )?);
        } else if sub_id.is_some() {
            return Err(ApiError::not_found("push subscription not found"));
        }
        let muted_key = muted.iter().cloned().collect::<Vec<_>>().join(",");
        let pre_meta = match backend
            .read(StoreRead::SyncMeta)
            .map_err(|_| ApiError::internal())?
        {
            StoreReadResult::SyncMeta(m) => m,
            _ => return Err(ApiError::internal()),
        };
        if let Some(reason) = classify_delta_resync(since, &pre_meta, max_gap) {
            let bytes = encode_delta_bytes(
                &instance_id,
                &pre_meta,
                DeltaPageState {
                    since,
                    next_since: pre_meta.head_seq,
                    has_more: false,
                    truncated: false,
                    resync_reason: Some(reason),
                },
                &[],
            )?;
            return Ok((pre_meta, muted_key, bytes));
        }

        let req = StoreRead::EventsSince {
            since_seq: since,
            limit: Some(max_gap as usize),
        };
        let snap = match backend
            .read(StoreRead::Snapshot {
                reads: vec![req.clone()],
            })
            .map_err(|_| ApiError::internal())?
        {
            StoreReadResult::Snapshot(s) => s,
            _ => return Err(ApiError::internal()),
        };
        let meta = StoreSyncMeta {
            store_uid: snap.store_uid,
            schema_version: snap.schema_version,
            head_seq: snap.seq,
            events_floor_seq: snap.events_floor_seq,
        };
        if let Some(reason) = classify_delta_resync(since, &meta, max_gap) {
            let bytes = encode_delta_bytes(
                &instance_id,
                &meta,
                DeltaPageState {
                    since,
                    next_since: meta.head_seq,
                    has_more: false,
                    truncated: false,
                    resync_reason: Some(reason),
                },
                &[],
            )?;
            return Ok((meta, muted_key, bytes));
        }
        let raw_res = snap.results.into_iter().next().ok_or_else(ApiError::internal)?;
        let mut cache = HashMap::new();
        let filtered = policy
            .filter_read_result(backend.as_ref(), &req, raw_res, &mut cache)
            .map_err(|_| ApiError::forbidden())?;
        let StoreReadResult::Events(all_events) = filtered else {
            return Err(ApiError::internal());
        };

        let mut selected = Vec::new();
        let mut has_more = false;
        let mut truncated = false;
        let mut est_bytes = 512usize;

        for ev in all_events {
            if ev.seq > meta.head_seq {
                continue;
            }
            if event_matches_muted_channel(backend.as_ref(), &ev, &muted) {
                continue;
            }
            if selected.len() >= limit {
                has_more = true;
                break;
            }
            let item_bytes = serde_json::to_vec(&ev).map_or(1024, |v| v.len() + 2);
            if !selected.is_empty() && est_bytes.saturating_add(item_bytes) > MAX_PUSH_DELTA_BYTES {
                has_more = true;
                truncated = true;
                break;
            }
            est_bytes = est_bytes.saturating_add(item_bytes);
            selected.push(ev);
        }

        loop {
            let next_since = if has_more {
                selected.last().map_or(since, |e| e.seq)
            } else {
                meta.head_seq
            };
            let bytes = encode_delta_bytes(
                &instance_id,
                &meta,
                DeltaPageState {
                    since,
                    next_since,
                    has_more,
                    truncated,
                    resync_reason: None,
                },
                &selected,
            )?;
            if bytes.len() <= MAX_PUSH_DELTA_BYTES || selected.is_empty() {
                return Ok((meta, muted_key, bytes));
            }
            selected.pop();
            has_more = true;
            truncated = true;
        }
    })
    .await?;

    let since_s = since.to_string();
    let limit_s = limit.to_string();
    let qhash = compute_qhash(
        &rev_epoch,
        &meta,
        &[
            ("since", &since_s),
            ("limit", &limit_s),
            ("sub", &sub_id_str),
            ("muted", &muted_key),
        ],
    );
    let etag = format_weak_etag(
        "push-delta",
        &meta.store_uid,
        &viewer,
        meta.head_seq,
        state.sse_hub.acl_epoch(),
        &qhash,
    );
    if method == Method::GET && if_none_match_matches(&headers, &etag) {
        return Ok(not_modified_response(&etag, &meta));
    }
    let mut resp = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        raw_bytes,
    )
        .into_response();
    stamp_etag_headers(&mut resp, &etag);
    stamp_sync_headers(&mut resp, &meta);
    Ok(resp)
}

/// Prunes push subscriptions bound to `device_id` when a device is revoked.
pub(crate) fn prune_push_on_device_revoked(state: &AppState, device_id: &str) {
    if let Some(ref rt) = state.push {
        rt.store.prune_for_device_logout(device_id);
    }
}

/// Prunes push subscriptions belonging to any revoked/expired devices after logout.
pub(crate) fn prune_push_inactive_devices(state: &AppState) {
    if let Some(ref rt) = state.push {
        rt.store.prune_inactive_devices();
    }
}

/// Prunes all push subscriptions (device-bound and `device_id: None`) belonging
/// to a revoked member (and any `agent:<id>--*` principal in their namespace).
pub(crate) fn prune_push_on_member_revoked(state: &AppState, principal: &str) {
    if let Some(ref rt) = state.push {
        rt.store.prune_for_member(principal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device_auth::{DeviceScope, PairExchangeInput, PairStartInput};
    use std::fs::OpenOptions;

    fn wake_transport(route_id: &str) -> PushTransportConfig {
        PushTransportConfig::Relay {
            relay_url: "https://relay.example.com/push".into(),
            relay_token: "tok".into(),
            route_id: route_id.into(),
            mode: RelayPushMode::Wake,
            enc_alg: None,
            enc_pubkey: None,
            sender_tag: None,
            silent_enabled: false,
            live_activity_token: None,
        }
    }

    fn pair_id(dev: &DeviceAuthStore, principal: &str) -> String {
        let offer = dev
            .start_pairing(PairStartInput {
                principal: principal.into(),
                scope: DeviceScope::Peer,
                label: None,
                ttl_secs: 300,
                base_url: None,
                instance_id: dev.instance_id().to_string(),
            })
            .unwrap();
        dev.exchange_pairing(
            PairExchangeInput {
                code: offer.code,
                ..Default::default()
            },
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            dev.instance_id(),
        )
        .unwrap()
        .device_id
    }

    #[test]
    fn persist_requires_held_exclusive_flock_and_prune_methods_persist() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = DeviceAuthStore::open(tmp.path()).unwrap();
        let store = PushSubscriptionStore::open_with_device_auth(Some(&dev)).unwrap();
        let bob_dev = pair_id(&dev, "human:bob");
        let carol_dev = pair_id(&dev, "human:carol");
        let dan_dev = pair_id(&dev, "human:dan");

        for (id, principal, device_id) in [
            ("bob-none", "human:bob", None),
            ("bob-dev", "human:bob", Some(bob_dev.as_str())),
            ("carol-dev", "human:carol", Some(carol_dev.as_str())),
            ("dan-dev", "human:dan", Some(dan_dev.as_str())),
            ("founder-none", "human:founder", None),
        ] {
            let owner = PushOwner {
                principal,
                device_id,
                session_id: None,
            };
            store.upsert(id, &owner, wake_transport(id), Vec::new()).unwrap();
        }

        {
            let mut inner = lock_or_recover(&store.state);
            assert!(store.persist_locked(&mut inner, &None).is_err());
            let flock = store.reload_exclusive_locked(&mut inner).unwrap();
            assert!(flock.is_some());
            let probe = OpenOptions::new()
                .read(true)
                .write(true)
                .open(tmp.path().join(PUSH_LOCK_FILENAME))
                .unwrap();
            assert!(probe.try_lock().is_err(), "exclusive lock must remain held");
            store.persist_locked(&mut inner, &flock).unwrap();
            assert!(probe.try_lock().is_err(), "exclusive lock held across persist");
            drop(flock);
            assert!(probe.try_lock().is_ok());
        }

        store.prune_for_device_logout(&carol_dev);
        dev.revoke_devices_for_principal("human:dan").unwrap();
        store.prune_inactive_devices();
        store.prune_for_member("human:bob");

        let (db, _) = read_push_db(&tmp.path().join(PUSH_DB_FILENAME)).unwrap();
        let ids: Vec<&str> = db.subscriptions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["founder-none"]);
    }
}
