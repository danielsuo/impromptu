//! Persistent, `Store`-isolated device pairing, rotating Bearer tokens, session-cookie bridge,
//! and `/api/auth/{pair/*,token,session,devices*}` handlers (`specs/mobile-native.md` §4.1–§4.2).
//!
//! State lives strictly inside the `0700` `[ui].auth_dir` at `<auth_dir>/devices.db` (mode `0600`),
//! outside every mounted `store.db` parent directory tree, and is never exposed over `Store` or
//! `core::rpc`. To preserve the `impromptu_ui` zero-`rusqlite` boundary, `devices.db` is a
//! versioned, symlink-rejecting JSON file serialized across processes by an advisory exclusive
//! `File::lock` on `<auth_dir>/.devices.db.lock` (`0600`) and updated via atomic
//! `NamedTempFile` + `sync_all` + `persist`. Only domain-separated SHA-256 digests of pairing
//! codes, access tokens, refresh tokens, and session cookies are ever written to disk.

use crate::asset_pack::fill_os_csprng;
use crate::auth::{
    client_ip_from_request, ct_eq, is_http_untrusted, resolve_http_caller, session_cookie_header,
    should_set_session_cookie_secure, AuthContext, AuthTransport, TrustedProxy,
};
use crate::frame::{is_hex128, resolve_request_origin_with};
use crate::server::{blocking, json_ok, ApiErr, AppState};
use crate::settings::validate_public_url;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, Path as AxumPath, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use impromptu_store::{epoch_now_ms, Caller};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{File, Metadata, OpenOptions};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tokio_util::sync::CancellationToken;

pub const DEVICES_DB_FILENAME: &str = "devices.db";
const DEVICES_LOCK_FILENAME: &str = ".devices.db.lock";
const DB_SCHEMA_VERSION: u32 = 1;
const MAX_DB_BYTES: u64 = 16 * 1024 * 1024;
const MAX_AUTH_BODY_BYTES: usize = 16 * 1024;

pub const DEFAULT_PAIR_TTL_SECS: u64 = 300;
pub const MIN_PAIR_TTL_SECS: u64 = 1;
pub const MAX_PAIR_TTL_SECS: u64 = 3_600;
pub const MAX_PAIR_FAILED_ATTEMPTS: u32 = 5;
pub const ACCESS_TOKEN_TTL_SECS: u64 = 900;
pub const REFRESH_TOKEN_TTL_SECS: u64 = 2_592_000;
pub const SESSION_TTL_SECS: u64 = 900;
pub const REFRESH_GRACE_WINDOW_MS: i64 = 10_000;

const DEAD_PAIRING_RETAIN_MS: i64 = 300_000;
const MAX_ACTIVE_PAIRINGS: usize = 64;
const MAX_DEAD_PAIRINGS: usize = 128;
const MAX_ACTIVE_DEVICES: usize = 256;
const MAX_REVOKED_DEVICES: usize = 256;
const MAX_SESSIONS_PER_DEVICE: usize = 16;
const MAX_RETIRED_REFRESH_PER_DEVICE: usize = 512;
const MAX_RATE_LIMIT_IPS: usize = 4_096;
const RATE_LIMIT_IDLE_RESET_MS: i64 = 900_000;
const RATE_LIMIT_WINDOW_MS: i64 = 60_000;

const MAX_LABEL_CHARS: usize = 128;
const MAX_PLATFORM_CHARS: usize = 32;
const MAX_APP_VERSION_CHARS: usize = 64;
const MAX_PAIR_CODE_INPUT_BYTES: usize = 64;

const QR_SECRET_BYTES: usize = 16;
const QR_SECRET_B64_LEN: usize = 22;
const OPAQUE_TOKEN_BYTES: usize = 32;
const OPAQUE_TOKEN_B64_LEN: usize = 43;
const SHORT_CODE_LEN: usize = 8;

const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

const DOMAIN_PAIR_QR: &[u8] = b"imp-pair-qr-v1:";
const DOMAIN_PAIR_SHORT: &[u8] = b"imp-pair-short-v1:";
const DOMAIN_ACCESS: &[u8] = b"imp-device-access-v1:";
const DOMAIN_REFRESH: &[u8] = b"imp-device-refresh-v1:";
const DOMAIN_SESSION: &[u8] = b"imp-device-session-v1:";

/// Authorization scope granted to a paired device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceScope {
    Owner,
    ReadOnly,
}

impl DeviceScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::ReadOnly => "read_only",
        }
    }
}

impl fmt::Display for DeviceScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DeviceScope {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "owner" => Ok(Self::Owner),
            "read_only" => Ok(Self::ReadOnly),
            _ => Err("scope must be 'owner' or 'read_only'".into()),
        }
    }
}

/// Parameters for starting a new single-use device pairing offer.
#[derive(Debug, Clone)]
pub struct PairStartInput {
    pub principal: String,
    pub scope: DeviceScope,
    pub label: Option<String>,
    pub ttl_secs: u64,
    pub base_url: Option<String>,
    pub instance_id: String,
}

/// Newly minted pairing offer returned once to the initiating operator (never persisted raw).
#[derive(Clone, Serialize)]
pub struct PairStartOutput {
    pub pairing_id: String,
    pub code: String,
    pub qr_code: String,
    pub qr_uri: Option<String>,
    pub instance_id: String,
    pub principal: String,
    pub scopes: Vec<DeviceScope>,
    pub label: Option<String>,
    pub expires_in: u64,
    pub expires_at_ms: i64,
}

impl fmt::Debug for PairStartOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairStartOutput")
            .field("pairing_id", &self.pairing_id)
            .field("instance_id", &self.instance_id)
            .field("principal", &self.principal)
            .field("scopes", &self.scopes)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish_non_exhaustive()
    }
}

/// Client payload submitted to redeem a pairing QR secret or 8-char Crockford short code.
#[derive(Clone, Default)]
pub struct PairExchangeInput {
    pub code: String,
    pub device_label: Option<String>,
    pub platform: Option<String>,
    pub app_version: Option<String>,
}

impl fmt::Debug for PairExchangeInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairExchangeInput")
            .field("device_label", &self.device_label)
            .field("platform", &self.platform)
            .field("app_version", &self.app_version)
            .finish_non_exhaustive()
    }
}

/// Token pair issued on pairing exchange or refresh rotation (`specs/mobile-native.md` §4.2).
#[derive(Clone, Serialize)]
pub struct TokenPairOutput {
    pub device_id: String,
    pub instance_id: String,
    pub principal: String,
    pub scopes: Vec<DeviceScope>,
    pub access_token: String,
    pub access_expires_in: u64,
    pub refresh_token: String,
    pub refresh_expires_in: u64,
}

impl fmt::Debug for TokenPairOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenPairOutput")
            .field("device_id", &self.device_id)
            .field("instance_id", &self.instance_id)
            .field("principal", &self.principal)
            .field("scopes", &self.scopes)
            .field("access_expires_in", &self.access_expires_in)
            .field("refresh_expires_in", &self.refresh_expires_in)
            .finish_non_exhaustive()
    }
}

/// Newly minted opaque `imp_ui_session` cookie credential (never serialized in JSON bodies).
#[derive(Clone)]
pub struct SessionOutput {
    pub session_token: String,
    pub device_id: String,
    pub principal: String,
    pub scopes: Vec<DeviceScope>,
    pub expires_in: u64,
    pub expires_at_ms: i64,
}

impl fmt::Debug for SessionOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionOutput")
            .field("device_id", &self.device_id)
            .field("principal", &self.principal)
            .field("scopes", &self.scopes)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish_non_exhaustive()
    }
}

/// Scrubbed device metadata returned by `GET /api/auth/devices` and `DeviceAuthStore::list_devices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceSummary {
    pub device_id: String,
    pub label: String,
    pub platform: Option<String>,
    pub app_version: Option<String>,
    pub principal: String,
    pub scopes: Vec<DeviceScope>,
    pub created_at_ms: i64,
    pub last_seen_ms: i64,
    pub refresh_expires_at_ms: i64,
    pub revoked_at_ms: Option<i64>,
    pub revoke_reason: Option<String>,
    pub current: bool,
}

/// Outcome of revoking a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevokeOutcome {
    pub already_revoked: bool,
}

/// Verified per-request device authentication context (stored as an Axum request extension).
#[derive(Clone)]
pub(crate) struct DeviceAuthContext {
    pub(crate) device_id: String,
    pub(crate) principal: String,
    pub(crate) scopes: Vec<DeviceScope>,
    pub(crate) via: AuthTransport,
    pub(crate) expires_at_ms: i64,
    pub(crate) store_revocation_gen: u64,
    pub(crate) device_revocation_gen: u64,
    pub(crate) session_hash: Option<String>,
    pub(crate) cancel: CancellationToken,
    pub(crate) session_cancel: Option<CancellationToken>,
}

impl fmt::Debug for DeviceAuthContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuthContext")
            .field("device_id", &self.device_id)
            .field("principal", &self.principal)
            .field("scopes", &self.scopes)
            .field("via", &self.via)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish_non_exhaustive()
    }
}

impl DeviceAuthContext {
    pub(crate) fn has_scope(&self, scope: DeviceScope) -> bool {
        self.scopes.contains(&scope)
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
            || self
                .session_cancel
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
    }
}

/// Typed, secret-free error returned by [`DeviceAuthStore`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceAuthError {
    BadRequest(&'static str),
    Unauthorized(&'static str),
    NotFound(&'static str),
    Conflict(&'static str),
    RateLimited { retry_after_secs: u64, message: &'static str },
    Storage(String),
}

impl fmt::Display for DeviceAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRequest(m) | Self::Unauthorized(m) | Self::NotFound(m) | Self::Conflict(m) => {
                f.write_str(m)
            }
            Self::RateLimited { message, .. } => f.write_str(message),
            Self::Storage(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for DeviceAuthError {}

impl DeviceAuthError {
    fn into_http_response(self) -> Response {
        match self {
            Self::BadRequest(m) => ApiErr::bad(m).into_response(),
            Self::Unauthorized(m) => {
                let mut resp = ApiErr(StatusCode::UNAUTHORIZED, m.into()).into_response();
                resp.headers_mut()
                    .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
                resp
            }
            Self::NotFound(m) => ApiErr::not_found(m).into_response(),
            Self::Conflict(m) => ApiErr(StatusCode::CONFLICT, m.into()).into_response(),
            Self::RateLimited {
                retry_after_secs,
                message,
            } => {
                let mut resp =
                    ApiErr(StatusCode::TOO_MANY_REQUESTS, message.into()).into_response();
                if let Ok(hv) = HeaderValue::from_str(&retry_after_secs.max(1).to_string()) {
                    resp.headers_mut().insert(header::RETRY_AFTER, hv);
                }
                resp
            }
            Self::Storage(msg) => {
                eprintln!("[ui] device auth storage error: {msg}");
                ApiErr(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "device auth storage unavailable".into(),
                )
                .into_response()
            }
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct DeviceDb {
    version: u32,
    #[serde(default)]
    revocation_gen: u64,
    #[serde(default)]
    pairings: Vec<PairingRecord>,
    #[serde(default)]
    devices: Vec<DeviceRecord>,
    #[serde(default)]
    access_tokens: Vec<TokenRecord>,
    #[serde(default)]
    sessions: Vec<TokenRecord>,
}

impl Default for DeviceDb {
    fn default() -> Self {
        Self {
            version: DB_SCHEMA_VERSION,
            revocation_gen: 1,
            pairings: Vec::new(),
            devices: Vec::new(),
            access_tokens: Vec::new(),
            sessions: Vec::new(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct PairingRecord {
    pairing_id: String,
    qr_secret_hash: String,
    short_code_hash: String,
    principal: String,
    scopes: Vec<DeviceScope>,
    label: Option<String>,
    created_at_ms: i64,
    expires_at_ms: i64,
    failed_attempts: u32,
    consumed_at_ms: Option<i64>,
    burned_at_ms: Option<i64>,
}

impl PairingRecord {
    fn is_active(&self, now_ms: i64) -> bool {
        self.consumed_at_ms.is_none()
            && self.burned_at_ms.is_none()
            && self.failed_attempts < MAX_PAIR_FAILED_ATTEMPTS
            && now_ms < self.expires_at_ms
    }

    fn dead_since_ms(&self) -> i64 {
        self.consumed_at_ms
            .or(self.burned_at_ms)
            .unwrap_or(self.expires_at_ms)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct RetiredRefresh {
    hash: String,
    rotated_at_ms: i64,
    expires_at_ms: i64,
}

#[derive(Clone, Serialize, Deserialize)]
struct DeviceRecord {
    device_id: String,
    label: String,
    platform: Option<String>,
    app_version: Option<String>,
    principal: String,
    scopes: Vec<DeviceScope>,
    created_at_ms: i64,
    last_seen_ms: i64,
    refresh_token_hash: String,
    refresh_expires_at_ms: i64,
    #[serde(default)]
    retired_refresh_tokens: Vec<RetiredRefresh>,
    #[serde(default)]
    revocation_gen: u64,
    revoked_at_ms: Option<i64>,
    revoke_reason: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct TokenRecord {
    token_hash: String,
    device_id: String,
    created_at_ms: i64,
    expires_at_ms: i64,
}

/// In-memory-only idempotent grace entry for the immediately preceding refresh token.
struct GraceEntry {
    device_id: String,
    grace_until_ms: i64,
    access_token: String,
    access_expires_at_ms: i64,
    refresh_token: String,
    refresh_token_hash: String,
    refresh_expires_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn from_meta(meta: &Metadata) -> Self {
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            dev,
            #[cfg(unix)]
            ino,
        }
    }
}

#[derive(Clone, Copy)]
struct IpBucket {
    failures: u32,
    blocked_until_ms: i64,
    last_seen_ms: i64,
    window_start_ms: i64,
    window_count: u32,
}

struct RateLimiter {
    backoff_after_failures: u32,
    base_backoff_ms: i64,
    max_backoff_ms: i64,
    max_per_minute: u32,
    buckets: HashMap<IpAddr, IpBucket>,
}

impl RateLimiter {
    fn new(
        backoff_after_failures: u32,
        base_backoff_ms: i64,
        max_backoff_ms: i64,
        max_per_minute: u32,
    ) -> Self {
        Self {
            backoff_after_failures,
            base_backoff_ms,
            max_backoff_ms,
            max_per_minute,
            buckets: HashMap::new(),
        }
    }

    fn evict_if_full(&mut self, now_ms: i64) {
        if self.buckets.len() < MAX_RATE_LIMIT_IPS {
            return;
        }
        self.buckets.retain(|_, b| {
            now_ms.saturating_sub(b.last_seen_ms) <= RATE_LIMIT_IDLE_RESET_MS
                || now_ms < b.blocked_until_ms
        });
        if self.buckets.len() >= MAX_RATE_LIMIT_IPS {
            if let Some(oldest_ip) = self
                .buckets
                .iter()
                .min_by_key(|(_, b)| b.last_seen_ms)
                .map(|(ip, _)| *ip)
            {
                self.buckets.remove(&oldest_ip);
            }
        }
    }

    fn check(&mut self, ip: IpAddr, now_ms: i64) -> Result<(), u64> {
        let ip = normalize_ip(ip);
        if !self.buckets.contains_key(&ip) {
            self.evict_if_full(now_ms);
        }
        let b = self.buckets.entry(ip).or_insert(IpBucket {
            failures: 0,
            blocked_until_ms: 0,
            last_seen_ms: now_ms,
            window_start_ms: now_ms,
            window_count: 0,
        });
        if now_ms.saturating_sub(b.last_seen_ms) > RATE_LIMIT_IDLE_RESET_MS
            && now_ms >= b.blocked_until_ms
        {
            b.failures = 0;
            b.blocked_until_ms = 0;
        }
        if now_ms < b.blocked_until_ms {
            return Err(ceil_secs(b.blocked_until_ms - now_ms));
        }
        if now_ms.saturating_sub(b.window_start_ms) >= RATE_LIMIT_WINDOW_MS {
            b.window_start_ms = now_ms;
            b.window_count = 0;
        }
        if b.window_count >= self.max_per_minute {
            let until = b.window_start_ms.saturating_add(RATE_LIMIT_WINDOW_MS);
            return Err(ceil_secs(until.saturating_sub(now_ms)));
        }
        b.window_count = b.window_count.saturating_add(1);
        b.last_seen_ms = now_ms;
        Ok(())
    }

    fn record_failure(&mut self, ip: IpAddr, now_ms: i64) {
        let ip = normalize_ip(ip);
        if !self.buckets.contains_key(&ip) {
            self.evict_if_full(now_ms);
        }
        let b = self.buckets.entry(ip).or_insert(IpBucket {
            failures: 0,
            blocked_until_ms: 0,
            last_seen_ms: now_ms,
            window_start_ms: now_ms,
            window_count: 0,
        });
        b.failures = b.failures.saturating_add(1);
        b.last_seen_ms = now_ms;
        if b.failures >= self.backoff_after_failures {
            let exp = (b.failures - self.backoff_after_failures).min(10);
            let delay = self
                .base_backoff_ms
                .saturating_mul(1i64 << exp)
                .min(self.max_backoff_ms);
            b.blocked_until_ms = now_ms.saturating_add(delay);
        }
    }

    fn record_success(&mut self, ip: IpAddr, now_ms: i64) {
        let ip = normalize_ip(ip);
        if let Some(b) = self.buckets.get_mut(&ip) {
            b.failures = 0;
            b.blocked_until_ms = 0;
            b.last_seen_ms = now_ms;
        }
    }
}

struct StoreInner {
    db: DeviceDb,
    stamp: FileStamp,
    grace_cache: HashMap<String, GraceEntry>,
    device_cancels: HashMap<String, (u64, CancellationToken)>,
    session_cancels: HashMap<String, (String, CancellationToken)>,
    last_seen_mem: HashMap<String, i64>,
    pair_limits: RateLimiter,
    token_limits: RateLimiter,
}

/// Persistent, cross-process-safe device auth database rooted at `<auth_dir>/devices.db`.
pub struct DeviceAuthStore {
    auth_dir: PathBuf,
    db_path: PathBuf,
    lock_path: PathBuf,
    revocation_gen: AtomicU64,
    inner: Mutex<StoreInner>,
}

impl fmt::Debug for DeviceAuthStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuthStore")
            .field("db_path", &self.db_path)
            .field("revocation_gen", &self.revocation_gen.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

fn ceil_secs(ms: i64) -> u64 {
    ((ms.max(1) + 999) / 1000) as u64
}

fn remaining_secs(expires_at_ms: i64, now_ms: i64) -> u64 {
    (expires_at_ms.saturating_sub(now_ms).max(0) / 1000) as u64
}

fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}

fn hash_domain(domain: &[u8], value: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(domain);
    h.update(value);
    hex::encode(h.finalize())
}

fn mint_prefixed_id(prefix: &str) -> Result<String, DeviceAuthError> {
    let mut buf = [0u8; 16];
    fill_os_csprng(&mut buf).map_err(DeviceAuthError::Storage)?;
    Ok(format!("{prefix}{}", hex::encode(buf)))
}

fn mint_b64url<const N: usize>() -> Result<String, DeviceAuthError> {
    let mut buf = [0u8; N];
    fill_os_csprng(&mut buf).map_err(DeviceAuthError::Storage)?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

fn mint_crockford_short_code() -> Result<(String, String), DeviceAuthError> {
    let mut buf = [0u8; 5];
    fill_os_csprng(&mut buf).map_err(DeviceAuthError::Storage)?;
    let bits: u64 = ((buf[0] as u64) << 32)
        | ((buf[1] as u64) << 24)
        | ((buf[2] as u64) << 16)
        | ((buf[3] as u64) << 8)
        | (buf[4] as u64);
    let mut canonical = String::with_capacity(SHORT_CODE_LEN);
    for i in (0..SHORT_CODE_LEN).rev() {
        let idx = ((bits >> (i * 5)) & 0x1f) as usize;
        canonical.push(CROCKFORD_ALPHABET[idx] as char);
    }
    let formatted = format!("{}-{}", &canonical[..4], &canonical[4..]);
    Ok((canonical, formatted))
}

/// Normalizes an 8-character Crockford Base32 device code (case-insensitive, optional hyphens or
/// spaces, mapping `O -> 0` and `I`/`L -> 1`, rejecting `U` and non-alphabet characters).
pub fn normalize_crockford_short_code(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 16 {
        return None;
    }
    let mut out = String::with_capacity(SHORT_CODE_LEN);
    for b in trimmed.bytes() {
        if b == b'-' || b == b' ' {
            continue;
        }
        let mapped = match b.to_ascii_uppercase() {
            b'O' => b'0',
            b'I' | b'L' => b'1',
            c if CROCKFORD_ALPHABET.contains(&c) => c,
            _ => return None,
        };
        if out.len() >= SHORT_CODE_LEN {
            return None;
        }
        out.push(mapped as char);
    }
    (out.len() == SHORT_CODE_LEN).then_some(out)
}

fn is_valid_b64url_fixed(raw: &str, expected_len: usize, expected_bytes: usize) -> bool {
    if raw.len() != expected_len
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return false;
    }
    URL_SAFE_NO_PAD
        .decode(raw)
        .is_ok_and(|decoded| decoded.len() == expected_bytes)
}

pub(crate) fn is_valid_opaque_token(raw: &str) -> bool {
    is_valid_b64url_fixed(raw, OPAQUE_TOKEN_B64_LEN, OPAQUE_TOKEN_BYTES)
}

fn is_valid_device_id_param(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_valid_canonical_device_id(raw: &str) -> bool {
    raw.strip_prefix("dev_").is_some_and(is_hex128)
}

fn percent_encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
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

fn build_pair_qr_uri(base_url: &str, qr_code: &str, instance_id: &str) -> String {
    let enc_url = percent_encode_component(base_url);
    if instance_id.is_empty() {
        format!("impromptu://pair?v=1&url={enc_url}&code={qr_code}")
    } else {
        let enc_iid = percent_encode_component(instance_id);
        format!("impromptu://pair?v=1&url={enc_url}&code={qr_code}&iid={enc_iid}")
    }
}

fn clean_opt_meta(
    raw: Option<&str>,
    max_chars: usize,
    err_msg: &'static str,
) -> Result<Option<String>, DeviceAuthError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    if s.chars().any(char::is_control) {
        return Err(DeviceAuthError::BadRequest(err_msg));
    }
    let t = s.trim();
    if t.is_empty() {
        return Ok(None);
    }
    if t.chars().count() > max_chars {
        return Err(DeviceAuthError::BadRequest(err_msg));
    }
    Ok(Some(t.to_string()))
}

fn validate_principal(raw: &str) -> Result<String, DeviceAuthError> {
    let t = raw.trim();
    if impromptu_store::is_store_principal(t) {
        return Err(DeviceAuthError::BadRequest("invalid pairing principal"));
    }
    if t == "human" {
        return Ok(impromptu_store::human_caller().principal);
    }
    Caller::from_external(t)
        .map(|c| c.principal)
        .map_err(|_| DeviceAuthError::BadRequest("invalid pairing principal"))
}

fn enforce_mode_0600(path: &Path, meta: &Metadata) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o777 != 0o600 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("failed to enforce 0600 mode on '{}': {e}", path.display()))?;
        }
    }
    #[cfg(not(unix))]
    let _ = (path, meta);
    Ok(())
}

fn verify_auth_dir(auth_dir: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(auth_dir)
        .map_err(|e| format!("failed to inspect auth_dir '{}': {e}", auth_dir.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "auth_dir '{}' must be a real directory (not a symlink or file)",
            auth_dir.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o777 != 0o700 {
            std::fs::set_permissions(auth_dir, std::fs::Permissions::from_mode(0o700)).map_err(
                |e| {
                    format!(
                        "failed to enforce 0700 mode on auth_dir '{}': {e}",
                        auth_dir.display()
                    )
                },
            )?;
        }
    }
    Ok(())
}

fn open_lock_file(lock_path: &Path, exclusive: bool) -> Result<File, String> {
    match std::fs::symlink_metadata(lock_path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
            return Err(format!(
                "refusing non-regular or symlinked lock file '{}'",
                lock_path.display()
            ));
        }
        Ok(meta) => enforce_mode_0600(lock_path, &meta)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "failed to inspect lock file '{}': {e}",
                lock_path.display()
            ));
        }
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts
        .open(lock_path)
        .map_err(|e| format!("failed to open lock file '{}': {e}", lock_path.display()))?;
    let fmeta = file
        .metadata()
        .map_err(|e| format!("failed to stat lock file '{}': {e}", lock_path.display()))?;
    if !fmeta.file_type().is_file() {
        return Err(format!(
            "refusing non-regular lock file '{}'",
            lock_path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let lmeta = std::fs::symlink_metadata(lock_path)
            .map_err(|e| format!("failed to re-stat lock file '{}': {e}", lock_path.display()))?;
        if lmeta.file_type().is_symlink() || lmeta.dev() != fmeta.dev() || lmeta.ino() != fmeta.ino()
        {
            return Err(format!(
                "refusing symlinked or swapped lock file '{}'",
                lock_path.display()
            ));
        }
    }
    enforce_mode_0600(lock_path, &fmeta)?;
    if exclusive {
        file.lock()
            .map_err(|e| format!("failed to lock '{}': {e}", lock_path.display()))?;
    } else {
        file.lock_shared()
            .map_err(|e| format!("failed to shared-lock '{}': {e}", lock_path.display()))?;
    }
    Ok(file)
}

fn inspect_db_meta(db_path: &Path) -> Result<Option<Metadata>, String> {
    match std::fs::symlink_metadata(db_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(format!(
                    "refusing non-regular or symlinked devices.db '{}'",
                    db_path.display()
                ));
            }
            if meta.len() > MAX_DB_BYTES {
                return Err(format!(
                    "devices.db '{}' exceeds maximum size ({MAX_DB_BYTES} bytes)",
                    db_path.display()
                ));
            }
            enforce_mode_0600(db_path, &meta)?;
            Ok(Some(meta))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "failed to inspect devices.db '{}': {e}",
            db_path.display()
        )),
    }
}

fn read_db_file(db_path: &Path) -> Result<(DeviceDb, FileStamp), String> {
    let meta = inspect_db_meta(db_path)?
        .ok_or_else(|| format!("devices.db '{}' does not exist", db_path.display()))?;
    let raw = std::fs::read(db_path)
        .map_err(|e| format!("failed to read devices.db '{}': {e}", db_path.display()))?;
    if raw.len() as u64 > MAX_DB_BYTES {
        return Err(format!(
            "devices.db '{}' exceeds maximum size ({MAX_DB_BYTES} bytes)",
            db_path.display()
        ));
    }
    let db: DeviceDb = serde_json::from_slice(&raw)
        .map_err(|_| format!("corrupt devices.db '{}'", db_path.display()))?;
    if db.version != DB_SCHEMA_VERSION {
        return Err(format!(
            "unsupported devices.db schema version {} in '{}' (expected {DB_SCHEMA_VERSION})",
            db.version,
            db_path.display()
        ));
    }
    Ok((db, FileStamp::from_meta(&meta)))
}

fn write_db_atomic(auth_dir: &Path, db_path: &Path, db: &DeviceDb) -> Result<FileStamp, String> {
    let _ = inspect_db_meta(db_path)?;
    let encoded = serde_json::to_vec(db).map_err(|e| format!("serialize devices.db: {e}"))?;
    if encoded.len() as u64 > MAX_DB_BYTES {
        return Err("devices.db payload exceeds maximum size".into());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(auth_dir)
        .map_err(|e| format!("failed to create temp devices.db in '{}': {e}", auth_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("failed to set 0600 mode on temp devices.db: {e}"))?;
    }
    tmp.write_all(&encoded)
        .and_then(|()| tmp.write_all(b"\n"))
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| format!("failed to write temp devices.db: {e}"))?;
    let persisted = tmp
        .persist(db_path)
        .map_err(|pe| format!("failed to persist devices.db '{}': {}", db_path.display(), pe.error))?;
    let meta = persisted
        .metadata()
        .map_err(|e| format!("failed to stat persisted devices.db '{}': {e}", db_path.display()))?;
    enforce_mode_0600(db_path, &meta)?;
    if let Ok(dir_file) = File::open(auth_dir) {
        let _ = dir_file.sync_all();
    }
    Ok(FileStamp::from_meta(&meta))
}

fn prune_db(db: &mut DeviceDb, now_ms: i64) {
    db.pairings.retain(|p| {
        p.is_active(now_ms) || now_ms.saturating_sub(p.dead_since_ms()) < DEAD_PAIRING_RETAIN_MS
    });
    let dead_count = db.pairings.iter().filter(|p| !p.is_active(now_ms)).count();
    if dead_count > MAX_DEAD_PAIRINGS {
        let mut dead_indices: Vec<(usize, i64)> = db
            .pairings
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.is_active(now_ms))
            .map(|(i, p)| (i, p.dead_since_ms()))
            .collect();
        dead_indices.sort_by_key(|(_, ts)| *ts);
        let drop_set: HashSet<usize> = dead_indices
            .into_iter()
            .take(dead_count - MAX_DEAD_PAIRINGS)
            .map(|(i, _)| i)
            .collect();
        let mut idx = 0usize;
        db.pairings.retain(|_| {
            let keep = !drop_set.contains(&idx);
            idx += 1;
            keep
        });
    }

    let revoked_count = db.devices.iter().filter(|d| d.revoked_at_ms.is_some()).count();
    if revoked_count > MAX_REVOKED_DEVICES {
        let mut rev: Vec<(usize, i64)> = db
            .devices
            .iter()
            .enumerate()
            .filter_map(|(i, d)| d.revoked_at_ms.map(|ts| (i, ts)))
            .collect();
        rev.sort_by_key(|(_, ts)| *ts);
        let drop_set: HashSet<usize> = rev
            .into_iter()
            .take(revoked_count - MAX_REVOKED_DEVICES)
            .map(|(i, _)| i)
            .collect();
        let mut idx = 0usize;
        db.devices.retain(|_| {
            let keep = !drop_set.contains(&idx);
            idx += 1;
            keep
        });
    }

    let active_devices: HashSet<String> = db
        .devices
        .iter()
        .filter(|d| d.revoked_at_ms.is_none())
        .map(|d| d.device_id.clone())
        .collect();
    db.access_tokens
        .retain(|t| now_ms < t.expires_at_ms && active_devices.contains(&t.device_id));
    db.sessions
        .retain(|s| now_ms < s.expires_at_ms && active_devices.contains(&s.device_id));
    for dev in &mut db.devices {
        dev.retired_refresh_tokens.retain(|r| now_ms < r.expires_at_ms);
        if dev.retired_refresh_tokens.len() > MAX_RETIRED_REFRESH_PER_DEVICE {
            let excess = dev.retired_refresh_tokens.len() - MAX_RETIRED_REFRESH_PER_DEVICE;
            dev.retired_refresh_tokens.drain(0..excess);
        }
    }
}

fn revoke_device_in_db(db: &mut DeviceDb, device_id: &str, now_ms: i64, reason: &str) -> Option<bool> {
    let dev = db.devices.iter_mut().find(|d| d.device_id == device_id)?;
    let already = dev.revoked_at_ms.is_some();
    if !already {
        dev.revoked_at_ms = Some(now_ms);
        dev.revoke_reason = Some(reason.to_string());
        dev.revocation_gen = dev.revocation_gen.saturating_add(1);
        dev.refresh_token_hash.clear();
        dev.retired_refresh_tokens.clear();
        db.revocation_gen = db.revocation_gen.saturating_add(1);
    }
    db.access_tokens.retain(|t| t.device_id != device_id);
    db.sessions.retain(|s| s.device_id != device_id);
    Some(already)
}

fn cancel_device_handles(inner: &mut StoreInner, device_id: &str) {
    if let Some((_, tok)) = inner.device_cancels.remove(device_id) {
        tok.cancel();
    }
    let stale_sessions: Vec<String> = inner
        .session_cancels
        .iter()
        .filter(|(_, (did, _))| did == device_id)
        .map(|(sh, _)| sh.clone())
        .collect();
    for sh in stale_sessions {
        if let Some((_, tok)) = inner.session_cancels.remove(&sh) {
            tok.cancel();
        }
    }
    inner.grace_cache.retain(|_, g| g.device_id != device_id);
}

fn find_token_ct<'a>(records: &'a [TokenRecord], target_hash: &str) -> Option<&'a TokenRecord> {
    let tb = target_hash.as_bytes();
    let mut found = None;
    for rec in records {
        if ct_eq(rec.token_hash.as_bytes(), tb) {
            found = Some(rec);
        }
    }
    found
}

impl DeviceAuthStore {
    /// Opens or initializes `<auth_dir>/devices.db` (`0600`) inside an existing real `0700`
    /// `auth_dir`. Callers must validate `auth_dir` via
    /// [`crate::validate_auth_dir_outside_stores`] before opening.
    pub fn open(auth_dir: &Path) -> Result<Self, String> {
        verify_auth_dir(auth_dir)?;
        let db_path = auth_dir.join(DEVICES_DB_FILENAME);
        let lock_path = auth_dir.join(DEVICES_LOCK_FILENAME);
        let _lock = open_lock_file(&lock_path, true)?;
        let (db, stamp) = match inspect_db_meta(&db_path)? {
            Some(_) => read_db_file(&db_path)?,
            None => {
                let fresh = DeviceDb::default();
                let stamp = write_db_atomic(auth_dir, &db_path, &fresh)?;
                (fresh, stamp)
            }
        };
        let rev_gen = db.revocation_gen.max(1);
        Ok(Self {
            auth_dir: auth_dir.to_path_buf(),
            db_path,
            lock_path,
            revocation_gen: AtomicU64::new(rev_gen),
            inner: Mutex::new(StoreInner {
                db,
                stamp,
                grace_cache: HashMap::new(),
                device_cancels: HashMap::new(),
                session_cancels: HashMap::new(),
                last_seen_mem: HashMap::new(),
                pair_limits: RateLimiter::new(1, 1_000, 300_000, 60),
                token_limits: RateLimiter::new(4, 1_000, 300_000, 60),
            }),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn revocation_gen(&self) -> u64 {
        self.revocation_gen.load(Ordering::Acquire)
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, StoreInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bump_revocation_gen(&self, db_gen: u64, force_advance: bool) -> u64 {
        let prev = self.revocation_gen.load(Ordering::Acquire);
        let mut next = prev.max(db_gen);
        if force_advance && next == prev {
            next = next.saturating_add(1);
        }
        self.revocation_gen.store(next, Ordering::Release);
        next
    }

    fn reconcile_locked(&self, inner: &mut StoreInner, now_ms: i64) {
        let active: HashMap<&str, (u64, &str)> = inner
            .db
            .devices
            .iter()
            .filter(|d| d.revoked_at_ms.is_none())
            .map(|d| (d.device_id.as_str(), (d.revocation_gen, d.refresh_token_hash.as_str())))
            .collect();
        let mut any_cancelled = false;
        let dead_devs: Vec<String> = inner
            .device_cancels
            .iter()
            .filter(|(did, (gen, _))| active.get(did.as_str()).is_none_or(|(ag, _)| *ag != *gen))
            .map(|(did, _)| did.clone())
            .collect();
        for did in dead_devs {
            if let Some((_, tok)) = inner.device_cancels.remove(&did) {
                tok.cancel();
                any_cancelled = true;
            }
        }
        let live_sessions: HashSet<&str> = inner
            .db
            .sessions
            .iter()
            .filter(|s| now_ms < s.expires_at_ms && active.contains_key(s.device_id.as_str()))
            .map(|s| s.token_hash.as_str())
            .collect();
        let dead_sessions: Vec<String> = inner
            .session_cancels
            .keys()
            .filter(|sh| !live_sessions.contains(sh.as_str()))
            .cloned()
            .collect();
        for sh in dead_sessions {
            if let Some((_, tok)) = inner.session_cancels.remove(&sh) {
                tok.cancel();
                any_cancelled = true;
            }
        }
        inner.grace_cache.retain(|_, g| {
            now_ms < g.grace_until_ms
                && active
                    .get(g.device_id.as_str())
                    .is_some_and(|(_, cur_rh)| ct_eq(cur_rh.as_bytes(), g.refresh_token_hash.as_bytes()))
        });
        let db_gen = inner.db.revocation_gen;
        drop(live_sessions);
        drop(active);
        self.bump_revocation_gen(db_gen, any_cancelled);
    }

    fn sync_from_disk_locked(&self, inner: &mut StoreInner, now_ms: i64) -> Result<(), String> {
        let meta = inspect_db_meta(&self.db_path)?
            .ok_or_else(|| format!("devices.db '{}' is missing", self.db_path.display()))?;
        let cur_stamp = FileStamp::from_meta(&meta);
        if cur_stamp == inner.stamp {
            inner.grace_cache.retain(|_, g| now_ms < g.grace_until_ms);
            return Ok(());
        }
        let _flock = open_lock_file(&self.lock_path, false)?;
        let (db, stamp) = read_db_file(&self.db_path)?;
        inner.db = db;
        inner.stamp = stamp;
        self.reconcile_locked(inner, now_ms);
        Ok(())
    }

    fn reload_under_exclusive_lock(
        &self,
        inner: &mut StoreInner,
        now_ms: i64,
    ) -> Result<File, DeviceAuthError> {
        let flock = open_lock_file(&self.lock_path, true).map_err(DeviceAuthError::Storage)?;
        let (db, stamp) = read_db_file(&self.db_path).map_err(DeviceAuthError::Storage)?;
        inner.db = db;
        inner.stamp = stamp;
        self.reconcile_locked(inner, now_ms);
        Ok(flock)
    }

    fn flush_last_seen_into_db(inner: &mut StoreInner) {
        for dev in &mut inner.db.devices {
            if let Some(&seen) = inner.last_seen_mem.get(&dev.device_id) {
                if seen > dev.last_seen_ms {
                    dev.last_seen_ms = seen;
                }
            }
        }
        inner.last_seen_mem.clear();
    }

    fn persist_locked(&self, inner: &mut StoreInner, now_ms: i64) -> Result<(), DeviceAuthError> {
        Self::flush_last_seen_into_db(inner);
        prune_db(&mut inner.db, now_ms);
        let stamp = write_db_atomic(&self.auth_dir, &self.db_path, &inner.db)
            .map_err(DeviceAuthError::Storage)?;
        inner.stamp = stamp;
        self.reconcile_locked(inner, now_ms);
        Ok(())
    }

    /// Mints a new single-use pairing QR secret (128-bit) and 8-char Crockford Base32 short code.
    pub fn start_pairing(&self, input: PairStartInput) -> Result<PairStartOutput, DeviceAuthError> {
        self.start_pairing_at(input, epoch_now_ms())
    }

    pub(crate) fn start_pairing_at(
        &self,
        input: PairStartInput,
        now_ms: i64,
    ) -> Result<PairStartOutput, DeviceAuthError> {
        if !(MIN_PAIR_TTL_SECS..=MAX_PAIR_TTL_SECS).contains(&input.ttl_secs) {
            return Err(DeviceAuthError::BadRequest(
                "ttl_secs must be between 1 and 3600",
            ));
        }
        let principal = validate_principal(&input.principal)?;
        let label = clean_opt_meta(input.label.as_deref(), MAX_LABEL_CHARS, "invalid pairing label")?;
        let base_url = match input.base_url.as_deref() {
            Some(raw) => Some(
                validate_public_url(raw)
                    .map_err(|_| DeviceAuthError::BadRequest("invalid pairing url"))?,
            ),
            None => None,
        };

        let pairing_id = mint_prefixed_id("pair_")?;
        let qr_code = mint_b64url::<QR_SECRET_BYTES>()?;
        let (short_canon, short_display) = mint_crockford_short_code()?;
        let qr_secret_hash = hash_domain(DOMAIN_PAIR_QR, qr_code.as_bytes());
        let short_code_hash = hash_domain(DOMAIN_PAIR_SHORT, short_canon.as_bytes());
        let expires_at_ms = now_ms.saturating_add((input.ttl_secs as i64).saturating_mul(1000));
        let scopes = vec![input.scope];

        let mut inner = self.lock_inner();
        let _flock = self.reload_under_exclusive_lock(&mut inner, now_ms)?;
        prune_db(&mut inner.db, now_ms);
        let active_count = inner.db.pairings.iter().filter(|p| p.is_active(now_ms)).count();
        if active_count >= MAX_ACTIVE_PAIRINGS {
            return Err(DeviceAuthError::RateLimited {
                retry_after_secs: 60,
                message: "too many active pairing codes",
            });
        }
        inner.db.pairings.push(PairingRecord {
            pairing_id: pairing_id.clone(),
            qr_secret_hash,
            short_code_hash,
            principal: principal.clone(),
            scopes: scopes.clone(),
            label: label.clone(),
            created_at_ms: now_ms,
            expires_at_ms,
            failed_attempts: 0,
            consumed_at_ms: None,
            burned_at_ms: None,
        });
        self.persist_locked(&mut inner, now_ms)?;

        let qr_uri = base_url
            .as_deref()
            .map(|u| build_pair_qr_uri(u, &qr_code, &input.instance_id));
        Ok(PairStartOutput {
            pairing_id,
            code: short_display,
            qr_code,
            qr_uri,
            instance_id: input.instance_id,
            principal,
            scopes,
            label,
            expires_in: input.ttl_secs,
            expires_at_ms,
        })
    }

    /// Exchanges a single-use pairing QR secret or 8-char Crockford short code for a device token
    /// pair, enforcing per-IP exponential backoff and burning active pairings after 5 failures.
    pub fn exchange_pairing(
        &self,
        input: PairExchangeInput,
        client_ip: IpAddr,
        instance_id: &str,
    ) -> Result<TokenPairOutput, DeviceAuthError> {
        self.exchange_pairing_at(input, client_ip, instance_id, epoch_now_ms())
    }

    pub(crate) fn exchange_pairing_at(
        &self,
        input: PairExchangeInput,
        client_ip: IpAddr,
        instance_id: &str,
        now_ms: i64,
    ) -> Result<TokenPairOutput, DeviceAuthError> {
        let mut inner = self.lock_inner();
        if let Err(retry_after_secs) = inner.pair_limits.check(client_ip, now_ms) {
            return Err(DeviceAuthError::RateLimited {
                retry_after_secs,
                message: "too many pairing attempts; retry later",
            });
        }
        let raw_code = input.code.trim();
        if raw_code.is_empty()
            || raw_code.len() > MAX_PAIR_CODE_INPUT_BYTES
            || raw_code.chars().any(char::is_control)
        {
            inner.pair_limits.record_failure(client_ip, now_ms);
            return Err(DeviceAuthError::BadRequest("invalid pairing code format"));
        }
        let req_label = clean_opt_meta(
            input.device_label.as_deref(),
            MAX_LABEL_CHARS,
            "invalid device_label",
        )?;
        let platform = clean_opt_meta(
            input.platform.as_deref(),
            MAX_PLATFORM_CHARS,
            "invalid platform",
        )?;
        let app_version = clean_opt_meta(
            input.app_version.as_deref(),
            MAX_APP_VERSION_CHARS,
            "invalid app_version",
        )?;

        let qr_hash = is_valid_b64url_fixed(raw_code, QR_SECRET_B64_LEN, QR_SECRET_BYTES)
            .then(|| hash_domain(DOMAIN_PAIR_QR, raw_code.as_bytes()));
        let short_hash = normalize_crockford_short_code(raw_code)
            .map(|canon| hash_domain(DOMAIN_PAIR_SHORT, canon.as_bytes()));

        let _flock = self.reload_under_exclusive_lock(&mut inner, now_ms)?;

        // Constant-time scan over every pairing record (no early return on match).
        let mut matched_active: Option<usize> = None;
        let mut matched_dead_msg: Option<&'static str> = None;
        for (idx, rec) in inner.db.pairings.iter().enumerate() {
            let qr_ok = qr_hash
                .as_deref()
                .is_some_and(|h| ct_eq(rec.qr_secret_hash.as_bytes(), h.as_bytes()));
            let short_ok = short_hash
                .as_deref()
                .is_some_and(|h| ct_eq(rec.short_code_hash.as_bytes(), h.as_bytes()));
            if qr_ok || short_ok {
                if rec.is_active(now_ms) {
                    matched_active = Some(idx);
                } else if rec.consumed_at_ms.is_some() {
                    matched_dead_msg = Some("pairing code already used");
                } else if rec.burned_at_ms.is_some()
                    || rec.failed_attempts >= MAX_PAIR_FAILED_ATTEMPTS
                {
                    matched_dead_msg = Some("pairing code burned after too many failed attempts");
                } else {
                    matched_dead_msg = Some("pairing code expired");
                }
            }
        }

        let Some(idx) = matched_active else {
            let mut mutated = false;
            if matched_dead_msg.is_none() {
                for rec in &mut inner.db.pairings {
                    if rec.is_active(now_ms) {
                        rec.failed_attempts = rec.failed_attempts.saturating_add(1);
                        if rec.failed_attempts >= MAX_PAIR_FAILED_ATTEMPTS {
                            rec.burned_at_ms = Some(now_ms);
                        }
                        mutated = true;
                    }
                }
            }
            if mutated {
                self.persist_locked(&mut inner, now_ms)?;
            }
            inner.pair_limits.record_failure(client_ip, now_ms);
            return Err(DeviceAuthError::Unauthorized(
                matched_dead_msg.unwrap_or("invalid or expired pairing code"),
            ));
        };

        let active_devices = inner
            .db
            .devices
            .iter()
            .filter(|d| d.revoked_at_ms.is_none())
            .count();
        if active_devices >= MAX_ACTIVE_DEVICES {
            return Err(DeviceAuthError::Conflict("maximum paired devices reached"));
        }

        let device_id = mint_prefixed_id("dev_")?;
        let access_token = mint_b64url::<OPAQUE_TOKEN_BYTES>()?;
        let refresh_token = mint_b64url::<OPAQUE_TOKEN_BYTES>()?;
        let access_hash = hash_domain(DOMAIN_ACCESS, access_token.as_bytes());
        let refresh_hash = hash_domain(DOMAIN_REFRESH, refresh_token.as_bytes());
        let access_expires_at_ms =
            now_ms.saturating_add((ACCESS_TOKEN_TTL_SECS as i64).saturating_mul(1000));
        let refresh_expires_at_ms =
            now_ms.saturating_add((REFRESH_TOKEN_TTL_SECS as i64).saturating_mul(1000));

        let (principal, scopes, fallback_label) = {
            let rec = &mut inner.db.pairings[idx];
            rec.consumed_at_ms = Some(now_ms);
            (rec.principal.clone(), rec.scopes.clone(), rec.label.clone())
        };
        let label = req_label
            .or(fallback_label)
            .unwrap_or_else(|| "Device".to_string());

        inner.db.devices.push(DeviceRecord {
            device_id: device_id.clone(),
            label,
            platform,
            app_version,
            principal: principal.clone(),
            scopes: scopes.clone(),
            created_at_ms: now_ms,
            last_seen_ms: now_ms,
            refresh_token_hash: refresh_hash,
            refresh_expires_at_ms,
            retired_refresh_tokens: Vec::new(),
            revocation_gen: 1,
            revoked_at_ms: None,
            revoke_reason: None,
        });
        inner.db.access_tokens.push(TokenRecord {
            token_hash: access_hash,
            device_id: device_id.clone(),
            created_at_ms: now_ms,
            expires_at_ms: access_expires_at_ms,
        });
        self.persist_locked(&mut inner, now_ms)?;
        inner.pair_limits.record_success(client_ip, now_ms);

        Ok(TokenPairOutput {
            device_id,
            instance_id: instance_id.to_string(),
            principal,
            scopes,
            access_token,
            access_expires_in: ACCESS_TOKEN_TTL_SECS,
            refresh_token,
            refresh_expires_in: REFRESH_TOKEN_TTL_SECS,
        })
    }

    /// Atomically rotates a device's refresh and access tokens, honoring a 10s in-memory-only
    /// idempotent grace window for the immediately preceding refresh token and immediately revoking
    /// the entire `device_id` on any replay outside that window.
    pub fn refresh_token(
        &self,
        raw_refresh_token: &str,
        client_ip: IpAddr,
        instance_id: &str,
    ) -> Result<TokenPairOutput, DeviceAuthError> {
        self.refresh_token_at(raw_refresh_token, client_ip, instance_id, epoch_now_ms())
    }

    pub(crate) fn refresh_token_at(
        &self,
        raw_refresh_token: &str,
        client_ip: IpAddr,
        instance_id: &str,
        now_ms: i64,
    ) -> Result<TokenPairOutput, DeviceAuthError> {
        let mut inner = self.lock_inner();
        if let Err(retry_after_secs) = inner.token_limits.check(client_ip, now_ms) {
            return Err(DeviceAuthError::RateLimited {
                retry_after_secs,
                message: "too many token refresh attempts; retry later",
            });
        }
        let trimmed = raw_refresh_token.trim();
        if !is_valid_opaque_token(trimmed) {
            inner.token_limits.record_failure(client_ip, now_ms);
            return Err(DeviceAuthError::Unauthorized("invalid refresh token"));
        }
        let supplied_hash = hash_domain(DOMAIN_REFRESH, trimmed.as_bytes());
        let sh_bytes = supplied_hash.as_bytes();

        let _flock = self.reload_under_exclusive_lock(&mut inner, now_ms)?;

        let mut active_idx: Option<usize> = None;
        let mut retired_idx: Option<usize> = None;
        for (idx, dev) in inner.db.devices.iter().enumerate() {
            if !dev.refresh_token_hash.is_empty()
                && ct_eq(dev.refresh_token_hash.as_bytes(), sh_bytes)
            {
                active_idx = Some(idx);
            }
            for ret in &dev.retired_refresh_tokens {
                if ct_eq(ret.hash.as_bytes(), sh_bytes) {
                    retired_idx = Some(idx);
                }
            }
        }

        if let Some(idx) = active_idx {
            let (is_revoked, is_expired, device_id, principal, scopes, old_hash, old_exp) = {
                let dev = &inner.db.devices[idx];
                (
                    dev.revoked_at_ms.is_some(),
                    now_ms >= dev.refresh_expires_at_ms,
                    dev.device_id.clone(),
                    dev.principal.clone(),
                    dev.scopes.clone(),
                    dev.refresh_token_hash.clone(),
                    dev.refresh_expires_at_ms,
                )
            };
            if is_revoked || is_expired {
                inner.token_limits.record_failure(client_ip, now_ms);
                return Err(DeviceAuthError::Unauthorized(if is_expired && !is_revoked {
                    "refresh token expired"
                } else {
                    "invalid refresh token"
                }));
            }

            let new_access = mint_b64url::<OPAQUE_TOKEN_BYTES>()?;
            let new_refresh = mint_b64url::<OPAQUE_TOKEN_BYTES>()?;
            let new_access_hash = hash_domain(DOMAIN_ACCESS, new_access.as_bytes());
            let new_refresh_hash = hash_domain(DOMAIN_REFRESH, new_refresh.as_bytes());
            let access_expires_at_ms =
                now_ms.saturating_add((ACCESS_TOKEN_TTL_SECS as i64).saturating_mul(1000));
            let refresh_expires_at_ms =
                now_ms.saturating_add((REFRESH_TOKEN_TTL_SECS as i64).saturating_mul(1000));

            {
                let dev = &mut inner.db.devices[idx];
                dev.retired_refresh_tokens.push(RetiredRefresh {
                    hash: old_hash.clone(),
                    rotated_at_ms: now_ms,
                    expires_at_ms: old_exp,
                });
                dev.refresh_token_hash = new_refresh_hash.clone();
                dev.refresh_expires_at_ms = refresh_expires_at_ms;
                dev.last_seen_ms = now_ms;
            }
            inner.db.access_tokens.retain(|t| t.device_id != device_id);
            inner.db.access_tokens.push(TokenRecord {
                token_hash: new_access_hash,
                device_id: device_id.clone(),
                created_at_ms: now_ms,
                expires_at_ms: access_expires_at_ms,
            });
            self.persist_locked(&mut inner, now_ms)?;

            // Retain a grace entry solely for the immediately preceding refresh token (RAM only).
            inner.grace_cache.retain(|_, g| g.device_id != device_id);
            inner.grace_cache.insert(
                old_hash,
                GraceEntry {
                    device_id: device_id.clone(),
                    grace_until_ms: now_ms.saturating_add(REFRESH_GRACE_WINDOW_MS),
                    access_token: new_access.clone(),
                    access_expires_at_ms,
                    refresh_token: new_refresh.clone(),
                    refresh_token_hash: new_refresh_hash,
                    refresh_expires_at_ms,
                },
            );
            inner.token_limits.record_success(client_ip, now_ms);

            return Ok(TokenPairOutput {
                device_id,
                instance_id: instance_id.to_string(),
                principal,
                scopes,
                access_token: new_access,
                access_expires_in: ACCESS_TOKEN_TTL_SECS,
                refresh_token: new_refresh,
                refresh_expires_in: REFRESH_TOKEN_TTL_SECS,
            });
        }

        if let Some(idx) = retired_idx {
            let (device_id, principal, scopes, is_revoked, cur_refresh_hash) = {
                let dev = &inner.db.devices[idx];
                (
                    dev.device_id.clone(),
                    dev.principal.clone(),
                    dev.scopes.clone(),
                    dev.revoked_at_ms.is_some(),
                    dev.refresh_token_hash.clone(),
                )
            };
            if is_revoked {
                inner.token_limits.record_failure(client_ip, now_ms);
                return Err(DeviceAuthError::Unauthorized("invalid refresh token"));
            }
            if let Some(grace) = inner.grace_cache.get(&supplied_hash) {
                if grace.device_id == device_id
                    && now_ms < grace.grace_until_ms
                    && now_ms < grace.access_expires_at_ms
                    && ct_eq(
                        cur_refresh_hash.as_bytes(),
                        grace.refresh_token_hash.as_bytes(),
                    )
                {
                    let out = TokenPairOutput {
                        device_id,
                        instance_id: instance_id.to_string(),
                        principal,
                        scopes,
                        access_token: grace.access_token.clone(),
                        access_expires_in: remaining_secs(grace.access_expires_at_ms, now_ms),
                        refresh_token: grace.refresh_token.clone(),
                        refresh_expires_in: remaining_secs(grace.refresh_expires_at_ms, now_ms),
                    };
                    inner.token_limits.record_success(client_ip, now_ms);
                    return Ok(out);
                }
            }
            // Refresh-token reuse outside the 10s grace window: revoke the entire device family.
            revoke_device_in_db(&mut inner.db, &device_id, now_ms, "refresh_token_reuse");
            cancel_device_handles(&mut inner, &device_id);
            let db_gen = inner.db.revocation_gen;
            self.bump_revocation_gen(db_gen, true);
            self.persist_locked(&mut inner, now_ms)?;
            inner.token_limits.record_failure(client_ip, now_ms);
            eprintln!(
                "[ui] WARNING: revoked paired device {device_id} after refresh token replay"
            );
            return Err(DeviceAuthError::Unauthorized("invalid refresh token"));
        }

        inner.token_limits.record_failure(client_ip, now_ms);
        Err(DeviceAuthError::Unauthorized("invalid refresh token"))
    }

    /// Mints a 15-minute opaque `imp_ui_session` cookie token for an active paired device.
    pub fn create_session(&self, device_id: &str) -> Result<SessionOutput, DeviceAuthError> {
        self.create_session_at(device_id, epoch_now_ms())
    }

    pub(crate) fn create_session_at(
        &self,
        device_id: &str,
        now_ms: i64,
    ) -> Result<SessionOutput, DeviceAuthError> {
        let mut inner = self.lock_inner();
        let _flock = self.reload_under_exclusive_lock(&mut inner, now_ms)?;
        let (principal, scopes, refresh_exp) = {
            let Some(dev) = inner.db.devices.iter_mut().find(|d| d.device_id == device_id) else {
                return Err(DeviceAuthError::Unauthorized("device revoked or unknown"));
            };
            if dev.revoked_at_ms.is_some() || now_ms >= dev.refresh_expires_at_ms {
                return Err(DeviceAuthError::Unauthorized("device revoked or expired"));
            }
            dev.last_seen_ms = now_ms;
            (
                dev.principal.clone(),
                dev.scopes.clone(),
                dev.refresh_expires_at_ms,
            )
        };
        let session_token = mint_b64url::<OPAQUE_TOKEN_BYTES>()?;
        let session_hash = hash_domain(DOMAIN_SESSION, session_token.as_bytes());
        let max_exp = now_ms.saturating_add((SESSION_TTL_SECS as i64).saturating_mul(1000));
        let expires_at_ms = max_exp.min(refresh_exp);
        let expires_in = remaining_secs(expires_at_ms, now_ms).max(1);

        inner
            .db
            .sessions
            .retain(|s| now_ms < s.expires_at_ms || s.device_id != device_id);
        let mut dev_sessions: Vec<(usize, i64, String)> = inner
            .db
            .sessions
            .iter()
            .enumerate()
            .filter(|(_, s)| s.device_id == device_id)
            .map(|(i, s)| (i, s.created_at_ms, s.token_hash.clone()))
            .collect();
        if dev_sessions.len() >= MAX_SESSIONS_PER_DEVICE {
            dev_sessions.sort_by_key(|(_, ts, _)| *ts);
            let excess = dev_sessions.len() + 1 - MAX_SESSIONS_PER_DEVICE;
            let drop_hashes: HashSet<String> = dev_sessions
                .into_iter()
                .take(excess)
                .map(|(_, _, h)| h)
                .collect();
            inner.db.sessions.retain(|s| !drop_hashes.contains(&s.token_hash));
            for h in drop_hashes {
                if let Some((_, tok)) = inner.session_cancels.remove(&h) {
                    tok.cancel();
                }
            }
        }
        inner.db.sessions.push(TokenRecord {
            token_hash: session_hash,
            device_id: device_id.to_string(),
            created_at_ms: now_ms,
            expires_at_ms,
        });
        self.persist_locked(&mut inner, now_ms)?;
        Ok(SessionOutput {
            session_token,
            device_id: device_id.to_string(),
            principal,
            scopes,
            expires_in,
            expires_at_ms,
        })
    }

    /// Revokes a single `imp_ui_session` cookie (used by `POST /api/auth/logout`) without revoking
    /// the owning device.
    pub(crate) fn revoke_session_token(&self, raw_session: &str) -> Result<bool, DeviceAuthError> {
        self.revoke_session_token_at(raw_session, epoch_now_ms())
    }

    pub(crate) fn revoke_session_token_at(
        &self,
        raw_session: &str,
        now_ms: i64,
    ) -> Result<bool, DeviceAuthError> {
        let trimmed = raw_session.trim();
        if !is_valid_opaque_token(trimmed) {
            return Ok(false);
        }
        let target_hash = hash_domain(DOMAIN_SESSION, trimmed.as_bytes());
        let mut inner = self.lock_inner();
        let _flock = self.reload_under_exclusive_lock(&mut inner, now_ms)?;
        let before = inner.db.sessions.len();
        inner
            .db
            .sessions
            .retain(|s| !ct_eq(s.token_hash.as_bytes(), target_hash.as_bytes()));
        let removed = inner.db.sessions.len() != before;
        if let Some((_, tok)) = inner.session_cancels.remove(&target_hash) {
            tok.cancel();
        }
        if removed {
            inner.db.revocation_gen = inner.db.revocation_gen.saturating_add(1);
            let db_gen = inner.db.revocation_gen;
            self.bump_revocation_gen(db_gen, true);
            self.persist_locked(&mut inner, now_ms)?;
        }
        Ok(removed)
    }

    /// Lists scrubbed metadata for paired devices (zero tokens, hashes, or pairing codes).
    pub fn list_devices(
        &self,
        current_device_id: Option<&str>,
    ) -> Result<Vec<DeviceSummary>, DeviceAuthError> {
        let now_ms = epoch_now_ms();
        let mut inner = self.lock_inner();
        self.sync_from_disk_locked(&mut inner, now_ms)
            .map_err(DeviceAuthError::Storage)?;
        let mut out: Vec<DeviceSummary> = inner
            .db
            .devices
            .iter()
            .map(|d| {
                let last_seen_ms = inner
                    .last_seen_mem
                    .get(&d.device_id)
                    .copied()
                    .unwrap_or(d.last_seen_ms)
                    .max(d.last_seen_ms);
                DeviceSummary {
                    device_id: d.device_id.clone(),
                    label: d.label.clone(),
                    platform: d.platform.clone(),
                    app_version: d.app_version.clone(),
                    principal: d.principal.clone(),
                    scopes: d.scopes.clone(),
                    created_at_ms: d.created_at_ms,
                    last_seen_ms,
                    refresh_expires_at_ms: d.refresh_expires_at_ms,
                    revoked_at_ms: d.revoked_at_ms,
                    revoke_reason: d.revoke_reason.clone(),
                    current: current_device_id == Some(d.device_id.as_str()),
                }
            })
            .collect();
        out.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| a.device_id.cmp(&b.device_id))
        });
        Ok(out)
    }

    /// Immediately revokes `device_id`, invalidating its refresh token, access tokens, grace
    /// cache, and `imp_ui_session` cookies and cancelling any open SSE streams for that device.
    pub fn revoke_device(&self, device_id: &str) -> Result<RevokeOutcome, DeviceAuthError> {
        self.revoke_device_at(device_id, epoch_now_ms())
    }

    pub(crate) fn revoke_device_at(
        &self,
        device_id: &str,
        now_ms: i64,
    ) -> Result<RevokeOutcome, DeviceAuthError> {
        let trimmed = device_id.trim();
        if !is_valid_device_id_param(trimmed) {
            return Err(DeviceAuthError::BadRequest("invalid device_id"));
        }
        if !is_valid_canonical_device_id(trimmed) {
            return Err(DeviceAuthError::NotFound("device not found"));
        }
        let mut inner = self.lock_inner();
        let _flock = self.reload_under_exclusive_lock(&mut inner, now_ms)?;
        let Some(already_revoked) = revoke_device_in_db(&mut inner.db, trimmed, now_ms, "revoked")
        else {
            return Err(DeviceAuthError::NotFound("device not found"));
        };
        cancel_device_handles(&mut inner, trimmed);
        if !already_revoked {
            let db_gen = inner.db.revocation_gen;
            self.bump_revocation_gen(db_gen, true);
            self.persist_locked(&mut inner, now_ms)?;
        }
        Ok(RevokeOutcome { already_revoked })
    }

    pub(crate) fn authenticate_access_token(&self, raw_token: &str) -> Option<DeviceAuthContext> {
        self.authenticate_access_token_at(raw_token, epoch_now_ms())
    }

    pub(crate) fn authenticate_access_token_at(
        &self,
        raw_token: &str,
        now_ms: i64,
    ) -> Option<DeviceAuthContext> {
        if !is_valid_opaque_token(raw_token) {
            return None;
        }
        let target_hash = hash_domain(DOMAIN_ACCESS, raw_token.as_bytes());
        let mut inner = self.lock_inner();
        if let Err(err) = self.sync_from_disk_locked(&mut inner, now_ms) {
            eprintln!("[ui] device auth reload failed (failing closed): {err}");
            return None;
        }
        let (device_id, expires_at_ms) = {
            let tok = find_token_ct(&inner.db.access_tokens, &target_hash)?;
            if now_ms >= tok.expires_at_ms {
                return None;
            }
            (tok.device_id.clone(), tok.expires_at_ms)
        };
        let (principal, scopes, dev_gen) = {
            let dev = inner.db.devices.iter().find(|d| d.device_id == device_id)?;
            if dev.revoked_at_ms.is_some() || now_ms >= dev.refresh_expires_at_ms {
                return None;
            }
            (dev.principal.clone(), dev.scopes.clone(), dev.revocation_gen)
        };
        inner.last_seen_mem.insert(device_id.clone(), now_ms);
        let cancel = inner
            .device_cancels
            .entry(device_id.clone())
            .or_insert_with(|| (dev_gen, CancellationToken::new()))
            .1
            .clone();
        Some(DeviceAuthContext {
            device_id,
            principal,
            scopes,
            via: AuthTransport::Bearer,
            expires_at_ms,
            store_revocation_gen: self.revocation_gen.load(Ordering::Acquire),
            device_revocation_gen: dev_gen,
            session_hash: None,
            cancel,
            session_cancel: None,
        })
    }

    pub(crate) fn authenticate_session_token(&self, raw_session: &str) -> Option<DeviceAuthContext> {
        self.authenticate_session_token_at(raw_session, epoch_now_ms())
    }

    pub(crate) fn authenticate_session_token_at(
        &self,
        raw_session: &str,
        now_ms: i64,
    ) -> Option<DeviceAuthContext> {
        if !is_valid_opaque_token(raw_session) {
            return None;
        }
        let target_hash = hash_domain(DOMAIN_SESSION, raw_session.as_bytes());
        let mut inner = self.lock_inner();
        if let Err(err) = self.sync_from_disk_locked(&mut inner, now_ms) {
            eprintln!("[ui] device auth reload failed (failing closed): {err}");
            return None;
        }
        let (device_id, expires_at_ms) = {
            let sess = find_token_ct(&inner.db.sessions, &target_hash)?;
            if now_ms >= sess.expires_at_ms {
                return None;
            }
            (sess.device_id.clone(), sess.expires_at_ms)
        };
        let (principal, scopes, dev_gen) = {
            let dev = inner.db.devices.iter().find(|d| d.device_id == device_id)?;
            if dev.revoked_at_ms.is_some() || now_ms >= dev.refresh_expires_at_ms {
                return None;
            }
            (dev.principal.clone(), dev.scopes.clone(), dev.revocation_gen)
        };
        inner.last_seen_mem.insert(device_id.clone(), now_ms);
        let cancel = inner
            .device_cancels
            .entry(device_id.clone())
            .or_insert_with(|| (dev_gen, CancellationToken::new()))
            .1
            .clone();
        let session_cancel = inner
            .session_cancels
            .entry(target_hash.clone())
            .or_insert_with(|| (device_id.clone(), CancellationToken::new()))
            .1
            .clone();
        Some(DeviceAuthContext {
            device_id,
            principal,
            scopes,
            via: AuthTransport::Cookie,
            expires_at_ms,
            store_revocation_gen: self.revocation_gen.load(Ordering::Acquire),
            device_revocation_gen: dev_gen,
            session_hash: Some(target_hash),
            cancel,
            session_cancel: Some(session_cancel),
        })
    }

    /// Non-blocking, in-memory-only check for live SSE streams (safe on async worker threads).
    /// Only inspects the cached `DeviceDb` when the store-wide revocation generation has advanced
    /// (so revoking device B never drops device A's stream); cross-process disk reloads run via
    /// [`Self::is_auth_still_valid`] inside `spawn_blocking`.
    pub(crate) fn is_auth_still_valid_fast(&self, auth: &DeviceAuthContext) -> bool {
        let now_ms = epoch_now_ms();
        if auth.is_cancelled() || now_ms >= auth.expires_at_ms {
            return false;
        }
        if self.revocation_gen.load(Ordering::Acquire) == auth.store_revocation_gen {
            return true;
        }
        let inner = self.lock_inner();
        Self::is_auth_valid_in_db(&inner.db, auth, now_ms)
    }

    /// Full check (including `devices.db` stamp reload for cross-process revocations).
    pub(crate) fn is_auth_still_valid(&self, auth: &DeviceAuthContext) -> bool {
        self.is_auth_still_valid_at(auth, epoch_now_ms())
    }

    fn is_auth_valid_in_db(db: &DeviceDb, auth: &DeviceAuthContext, now_ms: i64) -> bool {
        let Some(dev) = db.devices.iter().find(|d| d.device_id == auth.device_id) else {
            return false;
        };
        if dev.revoked_at_ms.is_some()
            || dev.revocation_gen != auth.device_revocation_gen
            || now_ms >= dev.refresh_expires_at_ms
        {
            return false;
        }
        if let Some(ref sh) = auth.session_hash {
            return find_token_ct(&db.sessions, sh).is_some_and(|s| now_ms < s.expires_at_ms);
        }
        true
    }

    fn is_auth_still_valid_at(&self, auth: &DeviceAuthContext, now_ms: i64) -> bool {
        if auth.is_cancelled() || now_ms >= auth.expires_at_ms {
            return false;
        }
        let mut inner = self.lock_inner();
        if self.sync_from_disk_locked(&mut inner, now_ms).is_err() {
            return false;
        }
        Self::is_auth_valid_in_db(&inner.db, auth, now_ms)
    }
}

// ── Axum HTTP routes & handlers ─────────────────────────────────────────────

pub(crate) fn routes(state: AppState) -> Router {
    Router::new()
        .route("/api/auth/pair/start", post(handle_post_pair_start))
        .route("/api/auth/pair/exchange", post(handle_post_pair_exchange))
        .route("/api/auth/token", post(handle_post_token))
        .route("/api/auth/session", post(handle_post_session))
        .route("/api/auth/devices", get(handle_get_devices))
        .route(
            "/api/auth/devices/{device_id}",
            delete(handle_delete_device),
        )
        .with_state(state)
        .layer(DefaultBodyLimit::max(MAX_AUTH_BODY_BYTES))
}

fn require_device_store(state: &AppState) -> Result<Arc<DeviceAuthStore>, ApiErr> {
    state
        .device_auth
        .as_ref()
        .map(Arc::clone)
        .ok_or_else(|| ApiErr::not_found("device auth is disabled"))
}

fn require_trusted_human_caller(headers: &HeaderMap) -> Result<Caller, ApiErr> {
    if is_http_untrusted(headers) {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted request cannot manage paired devices".into(),
        ));
    }
    let caller = resolve_http_caller(headers)?;
    if !caller.is_human() {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: only human callers may manage paired devices".into(),
        ));
    }
    Ok(caller)
}

#[derive(Deserialize)]
struct PairStartReq {
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default)]
    scope: Option<DeviceScope>,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Deserialize)]
struct PairExchangeReq {
    code: String,
    #[serde(default)]
    device_label: Option<String>,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    app_version: Option<String>,
}

#[derive(Deserialize)]
struct TokenRefreshReq {
    grant_type: String,
    #[serde(default)]
    refresh_token: String,
}

async fn handle_post_pair_start(
    State(state): State<AppState>,
    auth_ctx: Option<Extension<AuthContext>>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let store = match require_device_store(&state) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let Some(Extension(ctx)) = auth_ctx else {
        return ApiErr(StatusCode::UNAUTHORIZED, "unauthorized".into()).into_response();
    };
    if let AuthContext::Device(ref dev) = ctx {
        if !dev.has_scope(DeviceScope::Owner) {
            return ApiErr(
                StatusCode::FORBIDDEN,
                "permission denied: owner scope required to start pairing".into(),
            )
            .into_response();
        }
    }
    let caller = match require_trusted_human_caller(&headers) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    let slice = if body.is_empty() { b"{}".as_slice() } else { &body };
    let Ok(req) = serde_json::from_slice::<PairStartReq>(slice) else {
        return ApiErr::bad("invalid pairing start request JSON").into_response();
    };
    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let base_url = req
        .url
        .or_else(|| state.cfg.public_url.clone())
        .or_else(|| {
            resolve_request_origin_with(&headers, is_trusted)
                .ok()
                .map(|origin| format!("{origin}{}", state.cfg.base_path))
        });
    let input = PairStartInput {
        principal: caller.principal,
        scope: req.scope.unwrap_or(DeviceScope::Owner),
        label: req.label,
        ttl_secs: req.ttl_secs.unwrap_or(DEFAULT_PAIR_TTL_SECS),
        base_url,
        instance_id: state.instance_id.clone(),
    };
    match blocking(move || Ok(store.start_pairing(input))).await {
        Ok(Ok(out)) => json_ok(StatusCode::OK, out),
        Ok(Err(e)) => e.into_http_response(),
        Err(e) => e.into_response(),
    }
}

async fn handle_post_pair_exchange(
    State(state): State<AppState>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let store = match require_device_store(&state) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let Ok(req) = serde_json::from_slice::<PairExchangeReq>(&body) else {
        return ApiErr::bad("invalid pairing exchange request JSON").into_response();
    };
    let client_ip = client_ip_from_request(
        connect_info.map(|Extension(ci)| ci.0.ip()),
        &headers,
        trusted_proxy.is_some_and(|Extension(tp)| tp.0),
        &state.cfg.trusted_proxies,
    )
    .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let instance_id = state.instance_id.clone();
    let input = PairExchangeInput {
        code: req.code,
        device_label: req.device_label,
        platform: req.platform,
        app_version: req.app_version,
    };
    match blocking(move || Ok(store.exchange_pairing(input, client_ip, &instance_id))).await {
        Ok(Ok(out)) => json_ok(StatusCode::OK, out),
        Ok(Err(e)) => e.into_http_response(),
        Err(e) => e.into_response(),
    }
}

async fn handle_post_token(
    State(state): State<AppState>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let store = match require_device_store(&state) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let Ok(req) = serde_json::from_slice::<TokenRefreshReq>(&body) else {
        return ApiErr::bad("invalid token request JSON").into_response();
    };
    if req.grant_type != "refresh_token" {
        return ApiErr::bad("unsupported grant_type").into_response();
    }
    let client_ip = client_ip_from_request(
        connect_info.map(|Extension(ci)| ci.0.ip()),
        &headers,
        trusted_proxy.is_some_and(|Extension(tp)| tp.0),
        &state.cfg.trusted_proxies,
    )
    .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let instance_id = state.instance_id.clone();
    let refresh_tok = req.refresh_token;
    match blocking(move || Ok(store.refresh_token(&refresh_tok, client_ip, &instance_id))).await {
        Ok(Ok(out)) => json_ok(StatusCode::OK, out),
        Ok(Err(e)) => e.into_http_response(),
        Err(e) => e.into_response(),
    }
}

async fn handle_post_session(
    State(state): State<AppState>,
    auth_ctx: Option<Extension<AuthContext>>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
) -> Response {
    let store = match require_device_store(&state) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let dev = match auth_ctx {
        Some(Extension(AuthContext::Device(d))) if d.via == AuthTransport::Bearer => d,
        Some(_) => {
            return ApiErr(
                StatusCode::FORBIDDEN,
                "permission denied: POST /api/auth/session requires a device Bearer access token"
                    .into(),
            )
            .into_response();
        }
        None => return ApiErr(StatusCode::UNAUTHORIZED, "unauthorized".into()).into_response(),
    };
    let device_id = dev.device_id.clone();
    let out = match blocking(move || Ok(store.create_session(&device_id))).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return e.into_http_response(),
        Err(e) => return e.into_response(),
    };
    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let secure = should_set_session_cookie_secure(&headers, is_trusted);
    let cookie = session_cookie_header(
        &out.session_token,
        out.expires_in,
        secure,
        false,
        &state.cfg.base_path,
    );
    let mut resp = json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "device_id": out.device_id,
            "principal": out.principal,
            "scopes": out.scopes,
            "expires_in": out.expires_in,
            "expires_at_ms": out.expires_at_ms,
        }),
    );
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}

async fn handle_get_devices(
    State(state): State<AppState>,
    auth_ctx: Option<Extension<AuthContext>>,
    headers: HeaderMap,
) -> Response {
    let store = match require_device_store(&state) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let Some(Extension(ctx)) = auth_ctx else {
        return ApiErr(StatusCode::UNAUTHORIZED, "unauthorized".into()).into_response();
    };
    if let Err(e) = require_trusted_human_caller(&headers) {
        return e.into_response();
    }
    let (current_id, self_only) = match &ctx {
        AuthContext::Static { .. } => (None, false),
        AuthContext::Device(d) => (Some(d.device_id.clone()), !d.has_scope(DeviceScope::Owner)),
    };
    let cur_for_task = current_id.clone();
    let mut devices = match blocking(move || Ok(store.list_devices(cur_for_task.as_deref()))).await
    {
        Ok(Ok(list)) => list,
        Ok(Err(e)) => return e.into_http_response(),
        Err(e) => return e.into_response(),
    };
    if self_only {
        devices.retain(|d| current_id.as_deref() == Some(d.device_id.as_str()));
    }
    json_ok(StatusCode::OK, json!({ "ok": true, "devices": devices }))
}

async fn handle_delete_device(
    State(state): State<AppState>,
    auth_ctx: Option<Extension<AuthContext>>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    AxumPath(device_id): AxumPath<String>,
) -> Response {
    let store = match require_device_store(&state) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let Some(Extension(ctx)) = auth_ctx else {
        return ApiErr(StatusCode::UNAUTHORIZED, "unauthorized".into()).into_response();
    };
    if let Err(e) = require_trusted_human_caller(&headers) {
        return e.into_response();
    }
    let (is_self_cookie, allowed) = match &ctx {
        AuthContext::Static { .. } => (false, true),
        AuthContext::Device(d) => {
            let is_self = d.device_id == device_id;
            (
                is_self && d.via == AuthTransport::Cookie,
                d.has_scope(DeviceScope::Owner) || is_self,
            )
        }
    };
    if !allowed {
        return ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: read_only device may only revoke itself".into(),
        )
        .into_response();
    }
    let target = device_id.clone();
    let outcome = match blocking(move || Ok(store.revoke_device(&target))).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return e.into_http_response(),
        Err(e) => return e.into_response(),
    };
    let mut resp = json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "device_id": device_id,
            "revoked": true,
            "already_revoked": outcome.already_revoked,
        }),
    );
    if is_self_cookie {
        let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
        let secure = should_set_session_cookie_secure(&headers, is_trusted);
        let clear = session_cookie_header("", 0, secure, true, &state.cfg.base_path);
        if let Ok(hv) = HeaderValue::from_str(&clear) {
            resp.headers_mut().append(header::SET_COOKIE, hv);
        }
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_store() -> (tempfile::TempDir, DeviceAuthStore) {
        let tmp = tempfile::tempdir().unwrap();
        let auth_dir = tmp.path().join("auth");
        std::fs::create_dir(&auth_dir).unwrap();
        let store = DeviceAuthStore::open(&auth_dir).unwrap();
        (tmp, store)
    }

    fn pair_input(scope: DeviceScope, ttl_secs: u64) -> PairStartInput {
        PairStartInput {
            principal: "human:owner".into(),
            scope,
            label: Some("Phone".into()),
            ttl_secs,
            base_url: Some("https://lab.example.com/imp".into()),
            instance_id: "inst_0123456789abcdef0123456789abcdef".into(),
        }
    }

    fn ip(octet: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, octet))
    }

    #[test]
    fn crockford_normalization_and_permissions_and_no_plaintext_on_disk() {
        assert_eq!(
            normalize_crockford_short_code(" k7m4-p9q2 ").as_deref(),
            Some("K7M4P9Q2")
        );
        assert_eq!(
            normalize_crockford_short_code("oil0-1234").as_deref(),
            Some("01101234")
        );
        assert!(normalize_crockford_short_code("K7M4-P9QU").is_none());
        assert!(normalize_crockford_short_code("K7M4-P9Q").is_none());
        assert!(normalize_crockford_short_code("K7M4-P9Q22").is_none());

        let (tmp, store) = mk_store();
        let t0 = 1_700_000_000_000i64;
        let offer = store
            .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0)
            .unwrap();
        assert_eq!(offer.code.len(), 9);
        assert_eq!(offer.code.as_bytes()[4], b'-');
        let uri = offer.qr_uri.as_deref().unwrap();
        assert!(uri.starts_with(
            "impromptu://pair?v=1&url=https%3A%2F%2Flab.example.com%2Fimp&code="
        ));
        assert!(uri.ends_with("&iid=inst_0123456789abcdef0123456789abcdef"));

        // Debug representations never leak secrets.
        assert!(!format!("{offer:?}").contains(&offer.code));
        assert!(!format!("{offer:?}").contains(&offer.qr_code));

        // On-disk devices.db contains zero plaintext pairing codes.
        let disk_before = std::fs::read_to_string(store.db_path()).unwrap();
        assert!(!disk_before.contains(&offer.code));
        assert!(!disk_before.contains(&offer.code.replace('-', "")));
        assert!(!disk_before.contains(&offer.qr_code));

        // Redeem using lowercase hyphenless Crockford short code.
        let tokens = store
            .exchange_pairing_at(
                PairExchangeInput {
                    code: offer.code.replace('-', "").to_ascii_lowercase(),
                    device_label: Some("My iPhone".into()),
                    platform: Some("ios".into()),
                    app_version: Some("1.0.0".into()),
                },
                ip(1),
                "inst_0123456789abcdef0123456789abcdef",
                t0 + 100,
            )
            .unwrap();
        let sess = store.create_session_at(&tokens.device_id, t0 + 200).unwrap();
        assert!(!format!("{tokens:?}").contains(&tokens.access_token));
        assert!(!format!("{tokens:?}").contains(&tokens.refresh_token));
        assert!(!format!("{sess:?}").contains(&sess.session_token));

        // Neither the short code nor the QR code can be redeemed a second time.
        let err = store
            .exchange_pairing_at(
                PairExchangeInput {
                    code: offer.qr_code.clone(),
                    ..Default::default()
                },
                ip(2),
                "inst_0123456789abcdef0123456789abcdef",
                t0 + 300,
            )
            .unwrap_err();
        assert_eq!(err, DeviceAuthError::Unauthorized("pairing code already used"));

        // Disk holds zero plaintext tokens/sessions and enforces 0700/0600 modes.
        let disk_after = std::fs::read_to_string(store.db_path()).unwrap();
        for secret in [&tokens.access_token, &tokens.refresh_token, &sess.session_token] {
            assert!(!disk_after.contains(secret));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt};
            let auth_dir = tmp.path().join("auth");
            assert_eq!(
                std::fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(store.db_path()).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(auth_dir.join(DEVICES_LOCK_FILENAME))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            // Symlinked and corrupt devices.db fail closed.
            let sym_dir = tmp.path().join("sym_auth");
            std::fs::create_dir(&sym_dir).unwrap();
            symlink(store.db_path(), sym_dir.join(DEVICES_DB_FILENAME)).unwrap();
            assert!(DeviceAuthStore::open(&sym_dir).is_err());

            let bad_dir = tmp.path().join("bad_auth");
            std::fs::create_dir(&bad_dir).unwrap();
            std::fs::write(bad_dir.join(DEVICES_DB_FILENAME), "{not-json").unwrap();
            assert!(DeviceAuthStore::open(&bad_dir).is_err());

            let ver_dir = tmp.path().join("ver_auth");
            std::fs::create_dir(&ver_dir).unwrap();
            std::fs::write(ver_dir.join(DEVICES_DB_FILENAME), r#"{"version":99}"#).unwrap();
            assert!(DeviceAuthStore::open(&ver_dir).is_err());
        }
    }

    #[test]
    fn pairing_ttl_five_attempt_burn_and_exponential_backoff() {
        let (_tmp, store) = mk_store();
        let iid = "inst_0123456789abcdef0123456789abcdef";
        let t0 = 1_700_000_000_000i64;

        // Invalid TTLs rejected.
        assert!(matches!(
            store.start_pairing_at(pair_input(DeviceScope::Owner, 0), t0),
            Err(DeviceAuthError::BadRequest(_))
        ));
        assert!(matches!(
            store.start_pairing_at(pair_input(DeviceScope::Owner, 3601), t0),
            Err(DeviceAuthError::BadRequest(_))
        ));

        // Expiry at exact TTL boundary.
        let exp_offer = store
            .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0)
            .unwrap();
        let exp_err = store
            .exchange_pairing_at(
                PairExchangeInput {
                    code: exp_offer.code.clone(),
                    ..Default::default()
                },
                ip(10),
                iid,
                t0 + 300_000,
            )
            .unwrap_err();
        assert_eq!(exp_err, DeviceAuthError::Unauthorized("pairing code expired"));

        // 5 failed attempts burn the active pairing code (both short code and QR secret).
        let t1 = t0 + 400_000;
        let burn_offer = store
            .start_pairing_at(pair_input(DeviceScope::Owner, 300), t1)
            .unwrap();
        let wrong = if burn_offer.code == "0000-0000" {
            "1111-1111"
        } else {
            "0000-0000"
        };
        for i in 0..5u8 {
            let err = store
                .exchange_pairing_at(
                    PairExchangeInput {
                        code: wrong.into(),
                        ..Default::default()
                    },
                    ip(20 + i),
                    iid,
                    t1 + i as i64,
                )
                .unwrap_err();
            assert!(matches!(err, DeviceAuthError::Unauthorized(_)));
        }
        let burned = store
            .exchange_pairing_at(
                PairExchangeInput {
                    code: burn_offer.code.clone(),
                    ..Default::default()
                },
                ip(30),
                iid,
                t1 + 10,
            )
            .unwrap_err();
        assert_eq!(
            burned,
            DeviceAuthError::Unauthorized("pairing code burned after too many failed attempts")
        );
        let burned_qr = store
            .exchange_pairing_at(
                PairExchangeInput {
                    code: burn_offer.qr_code,
                    ..Default::default()
                },
                ip(31),
                iid,
                t1 + 11,
            )
            .unwrap_err();
        assert_eq!(
            burned_qr,
            DeviceAuthError::Unauthorized("pairing code burned after too many failed attempts")
        );

        // Per-IP exponential backoff: 1s -> 2s -> 4s -> 8s.
        let attacker = ip(99);
        let mut now = t1 + 1_000;
        for expected_secs in [1u64, 2, 4, 8] {
            let r = store.exchange_pairing_at(
                PairExchangeInput {
                    code: "ZZZZ-ZZZZ".into(),
                    ..Default::default()
                },
                attacker,
                iid,
                now,
            );
            assert!(matches!(r, Err(DeviceAuthError::Unauthorized(_))));
            let blocked = store
                .exchange_pairing_at(
                    PairExchangeInput {
                        code: "ZZZZ-ZZZZ".into(),
                        ..Default::default()
                    },
                    attacker,
                    iid,
                    now + 100,
                )
                .unwrap_err();
            assert_eq!(
                blocked,
                DeviceAuthError::RateLimited {
                    retry_after_secs: expected_secs,
                    message: "too many pairing attempts; retry later",
                }
            );
            now += (expected_secs as i64) * 1000;
        }
    }

    #[test]
    fn refresh_rotation_grace_window_replay_revocation_and_expiry() {
        let (tmp, store) = mk_store();
        let iid = "inst_0123456789abcdef0123456789abcdef";
        let t0 = 1_700_000_000_000i64;
        let offer = store
            .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0)
            .unwrap();
        let p0 = store
            .exchange_pairing_at(
                PairExchangeInput {
                    code: offer.qr_code,
                    ..Default::default()
                },
                ip(1),
                iid,
                t0,
            )
            .unwrap();
        let s0 = store.create_session_at(&p0.device_id, t0).unwrap();

        // Access & session tokens expire at exact 900s boundary.
        assert!(store
            .authenticate_access_token_at(&p0.access_token, t0 + 899_999)
            .is_some());
        assert!(store
            .authenticate_access_token_at(&p0.access_token, t0 + 900_000)
            .is_none());
        assert!(store
            .authenticate_session_token_at(&s0.session_token, t0 + 899_999)
            .is_some());
        assert!(store
            .authenticate_session_token_at(&s0.session_token, t0 + 900_000)
            .is_none());

        // Cross-kind tokens never authenticate.
        assert!(store
            .authenticate_access_token_at(&p0.refresh_token, t0 + 1)
            .is_none());
        assert!(store
            .authenticate_access_token_at(&s0.session_token, t0 + 1)
            .is_none());
        assert!(store
            .authenticate_session_token_at(&p0.access_token, t0 + 1)
            .is_none());

        // Rotate R0 -> R1 at t0 + 1000.
        let t_rot = t0 + 1_000;
        let p1 = store
            .refresh_token_at(&p0.refresh_token, ip(1), iid, t_rot)
            .unwrap();
        assert_ne!(p1.access_token, p0.access_token);
        assert_ne!(p1.refresh_token, p0.refresh_token);
        assert!(store
            .authenticate_access_token_at(&p0.access_token, t_rot + 1)
            .is_none());
        let auth1 = store
            .authenticate_access_token_at(&p1.access_token, t_rot + 1)
            .unwrap();
        let sess_auth = store
            .authenticate_session_token_at(&s0.session_token, t_rot + 1)
            .unwrap();

        // Grace window is in-memory only (not persisted in devices.db).
        let disk = std::fs::read_to_string(store.db_path()).unwrap();
        assert!(!disk.contains(&p1.access_token));
        assert!(!disk.contains(&p1.refresh_token));

        // Replaying R0 at +9_999ms returns the exact same (A1, R1) idempotently.
        let p1_retry = store
            .refresh_token_at(&p0.refresh_token, ip(1), iid, t_rot + 9_999)
            .unwrap();
        assert_eq!(p1_retry.access_token, p1.access_token);
        assert_eq!(p1_retry.refresh_token, p1.refresh_token);

        // Replaying R0 at +10_000ms (outside grace window) revokes the entire device immediately.
        let gen_before = store.revocation_gen();
        let replay_err = store
            .refresh_token_at(&p0.refresh_token, ip(1), iid, t_rot + 10_000)
            .unwrap_err();
        assert!(matches!(replay_err, DeviceAuthError::Unauthorized(_)));
        assert!(store.revocation_gen() > gen_before);
        assert!(auth1.is_cancelled());
        assert!(sess_auth.is_cancelled());
        assert!(store
            .authenticate_access_token_at(&p1.access_token, t_rot + 10_001)
            .is_none());
        assert!(store
            .authenticate_session_token_at(&s0.session_token, t_rot + 10_001)
            .is_none());
        assert!(matches!(
            store.refresh_token_at(&p1.refresh_token, ip(1), iid, t_rot + 10_001),
            Err(DeviceAuthError::Unauthorized(_))
        ));

        // Refresh token expiry (30d) and cross-instance reload.
        let offer2 = store
            .start_pairing_at(pair_input(DeviceScope::ReadOnly, 300), t0)
            .unwrap();
        let p2 = store
            .exchange_pairing_at(
                PairExchangeInput {
                    code: offer2.code,
                    ..Default::default()
                },
                ip(2),
                iid,
                t0,
            )
            .unwrap();
        let expired_rt = store
            .refresh_token_at(
                &p2.refresh_token,
                ip(2),
                iid,
                t0 + (REFRESH_TOKEN_TTL_SECS as i64) * 1000,
            )
            .unwrap_err();
        assert_eq!(
            expired_rt,
            DeviceAuthError::Unauthorized("refresh token expired")
        );

        // External handle revoking device 2 is observed immediately by the first store.
        let auth2 = store
            .authenticate_access_token_at(&p2.access_token, t0 + 500)
            .unwrap();
        let external = DeviceAuthStore::open(&tmp.path().join("auth")).unwrap();
        assert!(!external
            .revoke_device_at(&p2.device_id, t0 + 600)
            .unwrap()
            .already_revoked);
        assert!(store
            .authenticate_access_token_at(&p2.access_token, t0 + 700)
            .is_none());
        assert!(auth2.is_cancelled());
    }

    #[test]
    fn replaying_older_than_previous_refresh_token_within_grace_revokes_device() {
        let (_tmp, store) = mk_store();
        let iid = "inst_0123456789abcdef0123456789abcdef";
        let t0 = 1_700_000_000_000i64;
        let offer = store
            .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0)
            .unwrap();
        let p0 = store
            .exchange_pairing_at(
                PairExchangeInput {
                    code: offer.code,
                    ..Default::default()
                },
                ip(1),
                iid,
                t0,
            )
            .unwrap();
        let p1 = store
            .refresh_token_at(&p0.refresh_token, ip(1), iid, t0 + 1_000)
            .unwrap();
        let p2 = store
            .refresh_token_at(&p1.refresh_token, ip(1), iid, t0 + 2_000)
            .unwrap();
        // R0 is no longer the immediately preceding token, even though only 3s elapsed.
        assert!(matches!(
            store.refresh_token_at(&p0.refresh_token, ip(1), iid, t0 + 3_000),
            Err(DeviceAuthError::Unauthorized(_))
        ));
        assert!(store
            .authenticate_access_token_at(&p2.access_token, t0 + 3_001)
            .is_none());
    }
}
