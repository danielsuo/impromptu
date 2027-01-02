//! Persistent, `Store`-isolated device pairing, rotating Bearer tokens, and
//! session-cookie bridge (`imp_ui_session` / `imp_ui_device`).
//!
//! State lives strictly inside a verified `0700` `auth_dir` at
//! `<auth_dir>/devices.db` (mode `0600`), outside every mounted Store parent
//! directory tree, and is never exposed over `Store` tables or `store/export`.
//! Only domain-separated SHA-256 digests of pairing codes, access tokens,
//! refresh tokens, and session cookies are ever persisted to disk.

use crate::auth::{
    ct_eq, ensure_auth_dir_and_instance_id, is_hex128, AuthBackend, AuthCredential, AuthError,
    AuthScope, AuthTransport, AuthenticatedIdentity, Principal,
};
use crate::config::{validate_http_base_url, ApiError, ErrorCode};
use async_trait::async_trait;
use axum::http::header::{self, HeaderValue};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use impromptu_core::lock_or_recover;
use impromptu_core::state::{canonical_caller_principal, epoch_now_ms, is_store_principal};
use impromptu_store::{generate_store_secret, human_caller, ClockFn};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs::{File, Metadata, OpenOptions};
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use subtle::Choice;
use tokio_util::sync::CancellationToken;
use zeroize::{Zeroize, Zeroizing};

pub const DEVICES_DB_FILENAME: &str = "devices.db";
const DEVICES_LOCK_FILENAME: &str = ".devices.db.lock";
const DB_SCHEMA_VERSION: u32 = 1;
pub(crate) const MAX_DB_BYTES: u64 = 16 * 1024 * 1024;

pub const DEFAULT_PAIR_TTL_SECS: u64 = 300;
pub const MIN_PAIR_TTL_SECS: u64 = 1;
pub const MAX_PAIR_TTL_SECS: u64 = 3_600;
/// Default and hard ceiling TTL (15 minutes) for Mode B cloud bootstrap tokens.
pub const CLOUD_BOOTSTRAP_PAIR_TTL_SECS: u64 = 900;
/// Minimum clamped TTL (60 seconds) for Mode B cloud bootstrap tokens.
pub const MIN_CLOUD_BOOTSTRAP_PAIR_TTL_SECS: u64 = 60;
/// Maximum failed Mode B cloud bootstrap attempts per source IP per 60 seconds.
pub const CLOUD_BOOTSTRAP_IP_RATE_LIMIT_PER_MIN: u32 = 3;
/// Exact raw entropy (32 bytes = 256 bits) of a Mode B cloud bootstrap token.
pub const CLOUD_BOOTSTRAP_TOKEN_BYTES: usize = OPAQUE_TOKEN_BYTES;
/// Exact unpadded `base64url` character length of a 256-bit cloud bootstrap token.
pub const CLOUD_BOOTSTRAP_TOKEN_B64_LEN: usize = OPAQUE_TOKEN_B64_LEN;
/// Domain-separation prefix for persisted Mode B cloud bootstrap SHA-256 digests
/// (`SHA-256("imp-cloud-pair-v1:" || raw_32_bytes)`).
pub const DOMAIN_CLOUD_PAIR: &[u8] = b"imp-cloud-pair-v1:";
pub const MAX_PAIR_FAILED_ATTEMPTS: u32 = 5;
pub const ACCESS_TOKEN_TTL_SECS: u64 = 900;
pub const REFRESH_TOKEN_TTL_SECS: u64 = 2_592_000;
pub const SESSION_TTL_SECS: u64 = 900;
pub const WEB_DEVICE_TTL_SECS: u64 = REFRESH_TOKEN_TTL_SECS;
pub const REFRESH_GRACE_WINDOW_MS: i64 = 10_000;

const DEAD_PAIRING_RETAIN_MS: i64 = 300_000;
const MAX_ACTIVE_PAIRINGS: usize = 64;
const MAX_DEAD_PAIRINGS: usize = 128;
const MAX_ACTIVE_DEVICES: usize = 256;
const MAX_REVOKED_DEVICES: usize = 256;
const MAX_SESSIONS_PER_DEVICE: usize = 16;
const MAX_RETIRED_REFRESH_PER_DEVICE: usize = 512;
const MAX_RATE_LIMIT_IPS: usize = 4_096;
const MAX_CLOUD_BOOTSTRAP_AUDIT_RECORDS: usize = 32;
const RATE_LIMIT_IDLE_RESET_MS: i64 = 900_000;
const RATE_LIMIT_WINDOW_MS: i64 = 60_000;

pub(crate) const MAX_LABEL_CHARS: usize = 128;
const MAX_PLATFORM_CHARS: usize = 32;
const MAX_APP_VERSION_CHARS: usize = 64;
const MAX_PAIR_CODE_INPUT_BYTES: usize = 64;

const QR_SECRET_BYTES: usize = 16;
const QR_SECRET_B64_LEN: usize = 22;
pub(crate) const OPAQUE_TOKEN_BYTES: usize = 32;
pub(crate) const OPAQUE_TOKEN_B64_LEN: usize = 43;
const SHORT_CODE_LEN: usize = 8;

const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

const DOMAIN_PAIR_QR: &[u8] = b"imp-pair-qr-v1:";
const DOMAIN_PAIR_SHORT: &[u8] = b"imp-pair-short-v1:";
const DOMAIN_ACCESS: &[u8] = b"imp-device-access-v1:";
const DOMAIN_REFRESH: &[u8] = b"imp-device-refresh-v1:";
const DOMAIN_SESSION: &[u8] = b"imp-device-session-v1:";
const DOMAIN_WEB_DEVICE: &[u8] = b"imp-device-web-v1:";

/// Authorization scope granted to a paired device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceScope {
    /// Full device authority clamped on every request to the member's live Store
    /// role (aliases legacy `Owner` in single-user mode).
    Full,
    Owner,
    Peer,
    ReadOnly,
}

impl DeviceScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Owner => "owner",
            Self::Peer => "peer",
            Self::ReadOnly => "read_only",
        }
    }

    pub fn into_auth_scope(self, principal: &Principal) -> AuthScope {
        match self {
            Self::Full | Self::Owner if principal.is_human() => AuthScope::Owner,
            Self::Full | Self::Owner | Self::Peer => AuthScope::Peer,
            Self::ReadOnly => AuthScope::ReadOnly,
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
            "full" => Ok(Self::Full),
            "owner" => Ok(Self::Owner),
            "peer" => Ok(Self::Peer),
            "read_only" => Ok(Self::ReadOnly),
            _ => Err("scope must be 'full', 'owner', 'peer', or 'read_only'".into()),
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
#[derive(Clone, Serialize, Deserialize)]
pub struct PairStartOutput {
    pub pairing_id: String,
    pub code: String,
    pub qr_code: String,
    pub qr_uri: Option<String>,
    pub web_pair_url: Option<String>,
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

/// Token pair issued on pairing exchange or refresh rotation.
#[derive(Clone, Serialize, Deserialize)]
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

/// Newly minted opaque `imp_ui_session` / `imp_ui_device` cookie credential
/// (raw `session_token` is never serialized in JSON bodies or `Debug` output).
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

/// Scrubbed device metadata returned by `GET /api/auth/devices` and [`DeviceAuthStore::list_devices`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSummary {
    pub device_id: String,
    pub label: String,
    pub platform: Option<String>,
    pub app_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailscale_login: Option<String>,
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

/// Verified device authentication context.
#[derive(Clone)]
pub(crate) struct DeviceAuthContext {
    pub(crate) device_id: String,
    pub(crate) principal: String,
    pub(crate) scopes: Vec<DeviceScope>,
    pub(crate) via: AuthTransport,
    pub(crate) expires_at_ms: i64,
    pub(crate) session_hash: Option<String>,
    pub(crate) is_external_sso: bool,
}

impl fmt::Debug for DeviceAuthContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuthContext")
            .field("device_id", &self.device_id)
            .field("principal", &self.principal)
            .field("scopes", &self.scopes)
            .field("via", &self.via)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("is_external_sso", &self.is_external_sso)
            .finish_non_exhaustive()
    }
}

/// Lifecycle state of the single-use Mode B cloud bootstrap pairing offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudBootstrapState {
    Active,
    Redeemed,
    LockedOut,
    Expired,
}

/// Parameters for minting or regenerating a Mode B cloud bootstrap pairing offer.
#[derive(Debug, Clone)]
pub struct CloudBootstrapInput {
    pub principal: String,
    pub ttl_secs: u64,
    pub label: Option<String>,
    pub base_url: Option<String>,
    pub instance_id: String,
    /// When `false` (default), refuses with [`DeviceAuthError::OwnerAlreadyPaired`]
    /// if an active `Owner` device already exists in `devices.db`.
    pub allow_add_device: bool,
}

/// Output from [`DeviceAuthStore::start_cloud_bootstrap`] /
/// [`DeviceAuthStore::regenerate_cloud_bootstrap`]. `Debug` redacts `token` and
/// `pair_url` so raw bootstrap secrets never leak into logs.
#[derive(Clone, Serialize, Deserialize)]
pub struct CloudBootstrapOutput {
    pub pairing_id: String,
    pub token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pair_url: Option<String>,
    pub instance_id: String,
    pub principal: String,
    pub scopes: Vec<DeviceScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub expires_in: u64,
    pub expires_at_ms: i64,
}

impl fmt::Debug for CloudBootstrapOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudBootstrapOutput")
            .field("pairing_id", &self.pairing_id)
            .field("token", &"<redacted>")
            .field("pair_url", &self.pair_url.as_ref().map(|_| "<redacted>"))
            .field("instance_id", &self.instance_id)
            .field("principal", &self.principal)
            .field("scopes", &self.scopes)
            .field("label", &self.label)
            .field("expires_in", &self.expires_in)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

/// Secret-free snapshot of the current Mode B cloud bootstrap offer slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudBootstrapStatus {
    pub pairing_id: String,
    pub state: CloudBootstrapState,
    pub principal: String,
    pub scope: DeviceScope,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub failed_attempts: u32,
    pub max_failed_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redeemed_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_at_ms: Option<i64>,
}

/// Redacted lockout audit record persisted in `devices.db` (zero token bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudBootstrapAuditRecord {
    pub pairing_id: String,
    pub source_ip_prefix: String,
    pub failed_attempts: u32,
    pub locked_at_ms: i64,
}

/// Paired browser device + session cookie bundle minted on Mode A first-owner
/// claim and Mode B cloud bootstrap web redemption (zeroized on drop).
pub(crate) struct WebCookieBundle {
    pub(crate) device_id: String,
    pub(crate) principal: String,
    pub(crate) scopes: Vec<DeviceScope>,
    pub(crate) device_token: Zeroizing<String>,
    pub(crate) device_expires_in: u64,
    pub(crate) session_token: Zeroizing<String>,
    pub(crate) session_expires_in: u64,
    pub(crate) session_expires_at_ms: i64,
}

/// Typed, secret-free error returned by [`DeviceAuthStore`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceAuthError {
    BadRequest(&'static str),
    TlsRequired(&'static str),
    Unauthorized(&'static str),
    PairCodeUsed,
    PairCodeExpired,
    PairLockedOut,
    OwnerAlreadyPaired,
    NotFound(&'static str),
    Conflict(&'static str),
    RateLimited {
        retry_after_secs: u64,
        message: &'static str,
    },
    Storage(String),
}

impl fmt::Display for DeviceAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRequest(m)
            | Self::TlsRequired(m)
            | Self::Unauthorized(m)
            | Self::NotFound(m)
            | Self::Conflict(m) => f.write_str(m),
            Self::PairCodeUsed => f.write_str("pairing code already used"),
            Self::PairCodeExpired => f.write_str("pairing code expired"),
            Self::PairLockedOut => f.write_str(
                "cloud bootstrap pairing is locked out after too many failed attempts; run 'imp pair --cloud-bootstrap --regenerate'",
            ),
            Self::OwnerAlreadyPaired => f.write_str(
                "an active owner device is already paired; pass --add-device to authorize another device",
            ),
            Self::RateLimited { message, .. } => f.write_str(message),
            Self::Storage(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for DeviceAuthError {}

impl DeviceAuthError {
    pub(crate) fn into_http_response(self) -> Response {
        match self {
            Self::BadRequest(m) => ApiError::bad_request(m).into_response(),
            Self::TlsRequired(m) => ApiError::tls_required(m).into_response(),
            Self::Unauthorized(m) => ApiError::unauthorized(m).into_response(),
            Self::PairCodeUsed => ApiError::pair_code_used().into_response(),
            Self::PairCodeExpired => ApiError::pair_code_expired().into_response(),
            Self::PairLockedOut => ApiError::pair_locked_out().into_response(),
            Self::OwnerAlreadyPaired => ApiError::owner_already_paired().into_response(),
            Self::NotFound(m) => ApiError::not_found(m).into_response(),
            Self::Conflict(m) => ApiError::conflict(m).into_response(),
            Self::RateLimited {
                retry_after_secs,
                message,
            } => {
                let mut resp = ApiError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    ErrorCode::Unavailable,
                    message,
                )
                .into_response();
                if let Ok(hv) = HeaderValue::from_str(&retry_after_secs.max(1).to_string()) {
                    resp.headers_mut().insert(header::RETRY_AFTER, hv);
                }
                resp
            }
            Self::Storage(_) => ApiError::internal().into_response(),
        }
    }
}

enum CloudMintedSecrets {
    Web {
        dev_tok: Zeroizing<String>,
        sess_tok: Zeroizing<String>,
    },
    Bearer {
        access_tok: String,
        refresh_tok: String,
    },
}

enum CloudExchangeResult {
    Web(WebCookieBundle),
    Bearer(TokenPairOutput),
}

#[derive(Clone, Serialize, Deserialize)]
struct CloudBootstrapRecord {
    pairing_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    token_hash: String,
    principal: String,
    scope: DeviceScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    created_at_ms: i64,
    expires_at_ms: i64,
    failed_attempts: u32,
    max_failed_attempts: u32,
    state: CloudBootstrapState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    redeemed_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    locked_at_ms: Option<i64>,
}

impl CloudBootstrapRecord {
    fn clear_secret_slot(&mut self) {
        self.token_hash.zeroize();
        self.token_hash.clear();
    }

    fn to_status(&self, now_ms: i64) -> CloudBootstrapStatus {
        let effective_state =
            if self.state == CloudBootstrapState::Active && now_ms >= self.expires_at_ms {
                CloudBootstrapState::Expired
            } else {
                self.state
            };
        CloudBootstrapStatus {
            pairing_id: self.pairing_id.clone(),
            state: effective_state,
            principal: self.principal.clone(),
            scope: self.scope,
            created_at_ms: self.created_at_ms,
            expires_at_ms: self.expires_at_ms,
            failed_attempts: self.failed_attempts,
            max_failed_attempts: self.max_failed_attempts,
            redeemed_at_ms: self.redeemed_at_ms,
            locked_at_ms: self.locked_at_ms,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_bootstrap: Option<CloudBootstrapRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cloud_bootstrap_audit: Vec<CloudBootstrapAuditRecord>,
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
            cloud_bootstrap: None,
            cloud_bootstrap_audit: Vec::new(),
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tailscale_login: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    is_external_sso: bool,
    principal: String,
    scopes: Vec<DeviceScope>,
    created_at_ms: i64,
    last_seen_ms: i64,
    refresh_token_hash: String,
    refresh_expires_at_ms: i64,
    #[serde(default)]
    retired_refresh_tokens: Vec<RetiredRefresh>,
    /// Hash of the refresh token that was exchanged for the current pair, kept
    /// only until the client proves it received that pair by using it. While
    /// set, this one retired token may be exchanged again (lost response).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unconfirmed_predecessor_hash: Option<String>,
    #[serde(default)]
    revocation_gen: u64,
    revoked_at_ms: Option<i64>,
    revoke_reason: Option<String>,
}

impl DeviceRecord {
    fn is_active_at(&self, now_ms: i64) -> bool {
        self.revoked_at_ms.is_none() && now_ms < self.refresh_expires_at_ms
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct TokenRecord {
    token_hash: String,
    device_id: String,
    created_at_ms: i64,
    expires_at_ms: i64,
}

struct GraceEntry {
    device_id: String,
    grace_until_ms: i64,
    access_token: String,
    access_expires_at_ms: i64,
    refresh_token: String,
    refresh_token_hash: String,
    refresh_expires_at_ms: i64,
}

const MAX_PRINCIPAL_CHECKS: usize = 4;

#[derive(PartialEq, Eq)]
struct RefreshSubject {
    device_id: String,
    principal: String,
    is_external_sso: bool,
}

enum RefreshGate<'a> {
    Skip,
    Verified(Option<&'a RefreshSubject>),
}

enum RefreshStep {
    Issued(TokenPairOutput),
    NeedsCheck(RefreshSubject),
}

enum PairingGate<'a> {
    Skip,
    Verified(Option<(&'a str, &'a str, &'a [DeviceScope])>),
}

enum PairingStep<T> {
    Issued(T),
    NeedsCheck {
        pairing_id: String,
        principal: String,
        scopes: Vec<DeviceScope>,
    },
}

struct PreparedPairMeta {
    req_label: Option<String>,
    platform: Option<String>,
    app_version: Option<String>,
    tailscale_login: Option<String>,
}

struct PreparedPairExchange {
    qr_hash: Option<String>,
    short_hash: Option<String>,
    meta: PreparedPairMeta,
    client_ip: IpAddr,
    web_cookie: bool,
}

struct PreparedCloudExchange<'a> {
    candidate_digest: Zeroizing<[u8; 32]>,
    candidate_valid: bool,
    meta: PreparedPairMeta,
    client_ip: IpAddr,
    instance_id: &'a str,
    web_cookie: bool,
}

struct DirectDeviceTokenParams<'a> {
    principal: &'a str,
    scope: DeviceScope,
    device_label: Option<&'a str>,
    platform: Option<&'a str>,
    app_version: Option<&'a str>,
    instance_id: &'a str,
    is_external_sso: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    pub(crate) fn from_meta(meta: &Metadata) -> Self {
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

/// Sliding 60-second per-IP failed-attempt limiter for Mode B cloud bootstrap
/// pairing (`<= 3` failed attempts per `60 s` per source IP -> `429` + `Retry-After`).
struct CloudPairIpLimiter {
    max_failures_per_window: usize,
    buckets: HashMap<IpAddr, VecDeque<i64>>,
}

impl CloudPairIpLimiter {
    fn new(max_failures_per_window: u32) -> Self {
        Self {
            max_failures_per_window: max_failures_per_window.max(1) as usize,
            buckets: HashMap::new(),
        }
    }

    fn prune_window(entries: &mut VecDeque<i64>, now_ms: i64) {
        while entries
            .front()
            .is_some_and(|&ts| now_ms.saturating_sub(ts) >= RATE_LIMIT_WINDOW_MS)
        {
            entries.pop_front();
        }
    }

    fn check(&mut self, ip: IpAddr, now_ms: i64) -> Result<(), u64> {
        let ip = normalize_ip(ip);
        let Some(entries) = self.buckets.get_mut(&ip) else {
            return Ok(());
        };
        Self::prune_window(entries, now_ms);
        if entries.is_empty() {
            self.buckets.remove(&ip);
            return Ok(());
        }
        if entries.len() >= self.max_failures_per_window {
            let oldest = entries.front().copied().unwrap_or(now_ms);
            let elapsed = now_ms.saturating_sub(oldest).max(0);
            let remaining_ms = RATE_LIMIT_WINDOW_MS.saturating_sub(elapsed);
            return Err(ceil_secs(remaining_ms).clamp(1, 60));
        }
        Ok(())
    }

    fn record_failure(&mut self, ip: IpAddr, now_ms: i64) {
        let ip = normalize_ip(ip);
        if !self.buckets.contains_key(&ip) && self.buckets.len() >= MAX_RATE_LIMIT_IPS {
            self.buckets.retain(|_, q| {
                Self::prune_window(q, now_ms);
                !q.is_empty()
            });
            if self.buckets.len() >= MAX_RATE_LIMIT_IPS {
                if let Some(oldest_ip) = self
                    .buckets
                    .iter()
                    .min_by_key(|(_, q)| q.back().copied().unwrap_or(i64::MIN))
                    .map(|(k, _)| *k)
                {
                    self.buckets.remove(&oldest_ip);
                }
            }
        }
        let entries = self.buckets.entry(ip).or_default();
        Self::prune_window(entries, now_ms);
        entries.push_back(now_ms);
    }

    fn record_success(&mut self, ip: IpAddr) {
        self.buckets.remove(&normalize_ip(ip));
    }

    fn clear(&mut self) {
        self.buckets.clear();
    }
}

struct StoreInner {
    db: DeviceDb,
    stamp: FileStamp,
    grace_cache: HashMap<String, GraceEntry>,
    device_cancels: HashMap<String, (u64, CancellationToken)>,
    session_cancels: HashMap<String, (String, CancellationToken)>,
    last_seen_mem: HashMap<String, i64>,
    tailscale_login_mem: HashMap<String, String>,
    pair_limits: RateLimiter,
    cloud_pair_limits: CloudPairIpLimiter,
    cloud_pair_offer_id: Option<String>,
    token_limits: RateLimiter,
}

struct DeviceAuthInner {
    auth_dir: PathBuf,
    db_path: PathBuf,
    lock_path: PathBuf,
    instance_id: String,
    clock: ClockFn,
    revocation_gen: AtomicU64,
    inner: Mutex<StoreInner>,
}

/// Persistent, cross-process-safe device auth database rooted at
/// `<auth_dir>/devices.db` (`0600`).
#[derive(Clone)]
pub struct DeviceAuthStore {
    state: Arc<DeviceAuthInner>,
}

impl fmt::Debug for DeviceAuthStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuthStore")
            .field("db_path", &self.state.db_path)
            .field("instance_id", &self.state.instance_id)
            .field(
                "revocation_gen",
                &self.state.revocation_gen.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

fn ceil_secs(ms: i64) -> u64 {
    ((ms.max(1) + 999) / 1000) as u64
}

pub(crate) fn remaining_secs(expires_at_ms: i64, now_ms: i64) -> u64 {
    (expires_at_ms.saturating_sub(now_ms).max(0) / 1000) as u64
}

fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}

pub(crate) fn hash_domain(domain: &[u8], value: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(domain);
    h.update(value);
    hex::encode(h.finalize())
}

fn sha256_domain_bytes(domain: &[u8], value: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut h = Sha256::new();
    h.update(domain);
    h.update(value);
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&h.finalize());
    out
}

/// Clamps a non-zero cloud bootstrap TTL into `60..=900` seconds (`15 min` max).
pub fn clamp_cloud_bootstrap_ttl_secs(ttl_secs: u64) -> Result<u64, DeviceAuthError> {
    if ttl_secs == 0 {
        return Err(DeviceAuthError::BadRequest(
            "cloud bootstrap ttl_secs must be between 60 and 900",
        ));
    }
    Ok(ttl_secs.clamp(
        MIN_CLOUD_BOOTSTRAP_PAIR_TTL_SECS,
        CLOUD_BOOTSTRAP_PAIR_TTL_SECS,
    ))
}

fn decode_cloud_bootstrap_token(raw: &str) -> Option<Zeroizing<[u8; CLOUD_BOOTSTRAP_TOKEN_BYTES]>> {
    if raw.len() != CLOUD_BOOTSTRAP_TOKEN_B64_LEN
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let decoded = Zeroizing::new(URL_SAFE_NO_PAD.decode(raw).ok()?);
    if decoded.len() != CLOUD_BOOTSTRAP_TOKEN_BYTES {
        return None;
    }
    let mut arr = Zeroizing::new([0u8; CLOUD_BOOTSTRAP_TOKEN_BYTES]);
    arr.copy_from_slice(&decoded);
    Some(arr)
}

/// Computes the canonical lowercase-hex `SHA-256("imp-cloud-pair-v1:" || raw_32_bytes)`
/// digest persisted in `devices.db` for a 43-char 256-bit cloud bootstrap token.
pub fn digest_cloud_bootstrap_token(raw_token: &str) -> Result<String, DeviceAuthError> {
    let raw = decode_cloud_bootstrap_token(raw_token)
        .ok_or(DeviceAuthError::BadRequest("invalid cloud bootstrap token format"))?;
    let digest = sha256_domain_bytes(DOMAIN_CLOUD_PAIR, &*raw);
    Ok(hex::encode(*digest))
}

/// Formats `https://<host>[<base_path>]/?pair=<43-char-token>`, rejecting any
/// non-HTTPS base URL with [`DeviceAuthError::TlsRequired`].
pub fn build_cloud_bootstrap_pair_url(
    base_url: &str,
    token: &str,
) -> Result<String, DeviceAuthError> {
    if decode_cloud_bootstrap_token(token).is_none() {
        return Err(DeviceAuthError::BadRequest(
            "invalid cloud bootstrap token format",
        ));
    }
    let norm = validate_http_base_url(base_url)
        .map_err(|_| DeviceAuthError::BadRequest("invalid cloud bootstrap base_url"))?;
    if !norm.starts_with("https://") {
        return Err(DeviceAuthError::TlsRequired(
            "cloud bootstrap pairing requires an https:// URL",
        ));
    }
    let clean = norm.trim_end_matches('/');
    Ok(format!("{clean}/?pair={token}"))
}

fn redact_ip_prefix(ip: IpAddr) -> String {
    match normalize_ip(ip) {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            format!("{a}.{b}.{c}.0/24")
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}::/48", s[0], s[1], s[2])
        }
    }
}

fn db_has_active_owner(db: &DeviceDb, now_ms: i64) -> bool {
    let default_owner = human_caller().principal;
    db.devices.iter().any(|d| {
        d.is_active_at(now_ms)
            && (d.scopes.contains(&DeviceScope::Owner)
                || (d.scopes.contains(&DeviceScope::Full) && d.principal == default_owner))
    })
}

fn push_session_bounded(
    db: &mut DeviceDb,
    session_cancels: &mut HashMap<String, (String, CancellationToken)>,
    device_id: &str,
    token_hash: String,
    created_at_ms: i64,
    expires_at_ms: i64,
    now_ms: i64,
) {
    db.sessions
        .retain(|s| now_ms < s.expires_at_ms || s.device_id != device_id);
    let mut dev_sessions: Vec<(i64, String)> = db
        .sessions
        .iter()
        .filter(|s| s.device_id == device_id)
        .map(|s| (s.created_at_ms, s.token_hash.clone()))
        .collect();
    if dev_sessions.len() >= MAX_SESSIONS_PER_DEVICE {
        dev_sessions.sort_by_key(|(ts, _)| *ts);
        let excess = dev_sessions.len() + 1 - MAX_SESSIONS_PER_DEVICE;
        let drop_hashes: HashSet<String> = dev_sessions
            .into_iter()
            .take(excess)
            .map(|(_, h)| h)
            .collect();
        db.sessions.retain(|s| !drop_hashes.contains(&s.token_hash));
        for h in drop_hashes {
            if let Some((_, tok)) = session_cancels.remove(&h) {
                tok.cancel();
            }
        }
    }
    db.sessions.push(TokenRecord {
        token_hash,
        device_id: device_id.to_string(),
        created_at_ms,
        expires_at_ms,
    });
}

fn fill_random(buf: &mut [u8]) -> Result<(), DeviceAuthError> {
    let mut offset = 0usize;
    while offset < buf.len() {
        let secret = generate_store_secret().map_err(DeviceAuthError::Storage)?;
        let n = (buf.len() - offset).min(secret.len());
        buf[offset..offset + n].copy_from_slice(&secret[..n]);
        offset += n;
    }
    Ok(())
}

pub(crate) fn mint_prefixed_id(prefix: &str) -> Result<String, DeviceAuthError> {
    let mut buf = [0u8; 16];
    fill_random(&mut buf)?;
    Ok(format!("{prefix}{}", hex::encode(buf)))
}

pub(crate) fn mint_b64url<const N: usize>() -> Result<String, DeviceAuthError> {
    let mut buf = [0u8; N];
    fill_random(&mut buf)?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

fn mint_crockford_short_code() -> Result<(String, String), DeviceAuthError> {
    let mut buf = [0u8; 5];
    fill_random(&mut buf)?;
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

/// Normalizes an 8-character Crockford Base32 device code (case-insensitive,
/// optional hyphens/spaces, mapping `O -> 0` and `I`/`L -> 1`).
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

pub(crate) fn is_valid_b64url_fixed(raw: &str, expected_len: usize, expected_bytes: usize) -> bool {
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
            out.push(
                char::from_digit((b >> 4) as u32, 16)
                    .unwrap_or('0')
                    .to_ascii_uppercase(),
            );
            out.push(
                char::from_digit((b & 0x0f) as u32, 16)
                    .unwrap_or('0')
                    .to_ascii_uppercase(),
            );
        }
    }
    out
}

/// Formats a native `impromptu://pair?v=1&url=<base_url>&code=<qr_code>[&iid=<instance_id>]` URI.
pub fn build_pair_qr_uri(base_url: &str, qr_code: &str, instance_id: &str) -> String {
    let enc_url = percent_encode_component(base_url);
    if instance_id.is_empty() {
        format!("impromptu://pair?v=1&url={enc_url}&code={qr_code}")
    } else {
        let enc_iid = percent_encode_component(instance_id);
        format!("impromptu://pair?v=1&url={enc_url}&code={qr_code}&iid={enc_iid}")
    }
}

pub(crate) fn clean_opt_meta(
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

fn validate_pairing_principal(raw: &str, scope: DeviceScope) -> Result<String, DeviceAuthError> {
    let t = raw.trim();
    if t.is_empty() || is_store_principal(t) {
        return Err(DeviceAuthError::BadRequest("invalid pairing principal"));
    }
    let canon = if t == "human" {
        human_caller().principal
    } else {
        canonical_caller_principal(t)
            .map_err(|_| DeviceAuthError::BadRequest("invalid pairing principal"))?
    };
    if is_store_principal(&canon) {
        return Err(DeviceAuthError::BadRequest("invalid pairing principal"));
    }
    let parsed = Principal::parse(&canon)
        .map_err(|_| DeviceAuthError::BadRequest("invalid pairing principal"))?;
    if matches!(scope, DeviceScope::Full | DeviceScope::Owner) && !parsed.is_human() {
        return Err(DeviceAuthError::BadRequest(
            "owner or full scope requires a human principal",
        ));
    }
    Ok(canon)
}

pub(crate) fn enforce_mode_0600(path: &Path, meta: &Metadata) -> Result<(), String> {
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

pub(crate) fn verify_auth_dir(auth_dir: &Path) -> Result<(), String> {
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

pub(crate) fn open_lock_file(lock_path: &Path, exclusive: bool) -> Result<File, String> {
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
    let db: DeviceDb =
        serde_json::from_slice(&raw).map_err(|_| format!("corrupt devices.db '{}'", db_path.display()))?;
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
        .filter(|d| d.is_active_at(now_ms))
        .map(|d| d.device_id.clone())
        .collect();
    db.access_tokens
        .retain(|t| now_ms < t.expires_at_ms && active_devices.contains(&t.device_id));
    db.sessions
        .retain(|s| now_ms < s.expires_at_ms && active_devices.contains(&s.device_id));
    for dev in &mut db.devices {
        dev.retired_refresh_tokens
            .retain(|r| now_ms < r.expires_at_ms);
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
        dev.unconfirmed_predecessor_hash = None;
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

fn prepare_pair_meta(
    input: &PairExchangeInput,
    tailscale_login: Option<String>,
) -> Result<PreparedPairMeta, DeviceAuthError> {
    Ok(PreparedPairMeta {
        req_label: clean_opt_meta(
            input.device_label.as_deref(),
            MAX_LABEL_CHARS,
            "invalid device_label",
        )?,
        platform: clean_opt_meta(
            input.platform.as_deref(),
            MAX_PLATFORM_CHARS,
            "invalid platform",
        )?,
        app_version: clean_opt_meta(
            input.app_version.as_deref(),
            MAX_APP_VERSION_CHARS,
            "invalid app_version",
        )?,
        tailscale_login,
    })
}

fn prepare_cloud_exchange<'a>(
    input: &PairExchangeInput,
    client_ip: IpAddr,
    tailscale_login: Option<String>,
    instance_id: &'a str,
    web_cookie: bool,
) -> Result<PreparedCloudExchange<'a>, DeviceAuthError> {
    let meta = prepare_pair_meta(input, tailscale_login)?;
    let raw_code = input.code.trim();
    let (candidate_raw, candidate_valid) =
        if raw_code.len() <= MAX_PAIR_CODE_INPUT_BYTES && !raw_code.chars().any(char::is_control) {
            match decode_cloud_bootstrap_token(raw_code) {
                Some(bytes) => (bytes, true),
                None => (Zeroizing::new([0u8; CLOUD_BOOTSTRAP_TOKEN_BYTES]), false),
            }
        } else {
            (Zeroizing::new([0u8; CLOUD_BOOTSTRAP_TOKEN_BYTES]), false)
        };
    let candidate_digest = sha256_domain_bytes(DOMAIN_CLOUD_PAIR, &*candidate_raw);
    Ok(PreparedCloudExchange {
        candidate_digest,
        candidate_valid,
        meta,
        client_ip,
        instance_id,
        web_cookie,
    })
}

fn session_to_token_pair(
    out: SessionOutput,
    refresh_token: String,
    instance_id: &str,
) -> TokenPairOutput {
    TokenPairOutput {
        device_id: out.device_id,
        instance_id: instance_id.to_string(),
        principal: out.principal,
        scopes: out.scopes,
        access_token: out.session_token,
        access_expires_in: out.expires_in,
        refresh_token,
        refresh_expires_in: REFRESH_TOKEN_TTL_SECS,
    }
}

fn ensure_device_capacity(db: &DeviceDb) -> Result<(), DeviceAuthError> {
    let active_devices = db.devices.iter().filter(|d| d.revoked_at_ms.is_none()).count();
    if active_devices >= MAX_ACTIVE_DEVICES {
        return Err(DeviceAuthError::Conflict("maximum paired devices reached"));
    }
    Ok(())
}

impl DeviceAuthStore {
    /// Opens or initializes `<auth_dir>/devices.db` (`0600`) and `<auth_dir>/instance_id` (`0600`)
    /// inside `auth_dir`, verifying `auth_dir` is outside every `store_paths` parent tree.
    pub fn open_outside_stores(auth_dir: &Path, store_paths: &[&Path]) -> Result<Self, String> {
        let (verified_dir, instance_id) = ensure_auth_dir_and_instance_id(auth_dir, store_paths)?;
        Self::open_verified(verified_dir, instance_id, Arc::new(epoch_now_ms))
    }

    /// Opens or initializes `<auth_dir>/devices.db` (`0600`) with a custom clock
    /// (for deterministic TTL and rate-limit testing).
    pub fn open_with_clock(
        auth_dir: &Path,
        store_paths: &[&Path],
        clock: ClockFn,
    ) -> Result<Self, String> {
        let (verified_dir, instance_id) = ensure_auth_dir_and_instance_id(auth_dir, store_paths)?;
        Self::open_verified(verified_dir, instance_id, clock)
    }

    /// Opens or initializes `<auth_dir>/devices.db` (`0600`) inside an existing or new `auth_dir`.
    pub fn open(auth_dir: &Path) -> Result<Self, String> {
        Self::open_outside_stores(auth_dir, &[])
    }

    fn open_verified(
        auth_dir: PathBuf,
        instance_id: String,
        clock: ClockFn,
    ) -> Result<Self, String> {
        verify_auth_dir(&auth_dir)?;
        let db_path = auth_dir.join(DEVICES_DB_FILENAME);
        let lock_path = auth_dir.join(DEVICES_LOCK_FILENAME);
        let _lock = open_lock_file(&lock_path, true)?;
        let (db, stamp) = match inspect_db_meta(&db_path)? {
            Some(_) => read_db_file(&db_path)?,
            None => {
                let fresh = DeviceDb::default();
                let stamp = write_db_atomic(&auth_dir, &db_path, &fresh)?;
                (fresh, stamp)
            }
        };
        let rev_gen = db.revocation_gen.max(1);
        let cloud_pair_offer_id = db.cloud_bootstrap.as_ref().map(|o| o.pairing_id.clone());
        Ok(Self {
            state: Arc::new(DeviceAuthInner {
                auth_dir,
                db_path,
                lock_path,
                instance_id,
                clock,
                revocation_gen: AtomicU64::new(rev_gen),
                inner: Mutex::new(StoreInner {
                    db,
                    stamp,
                    grace_cache: HashMap::new(),
                    device_cancels: HashMap::new(),
                    session_cancels: HashMap::new(),
                    last_seen_mem: HashMap::new(),
                    tailscale_login_mem: HashMap::new(),
                    pair_limits: RateLimiter::new(1, 1_000, 300_000, 60),
                    cloud_pair_limits: CloudPairIpLimiter::new(
                        CLOUD_BOOTSTRAP_IP_RATE_LIMIT_PER_MIN,
                    ),
                    cloud_pair_offer_id,
                    token_limits: RateLimiter::new(4, 1_000, 300_000, 60),
                }),
            }),
        })
    }

    pub(crate) fn now_ms(&self) -> i64 {
        (self.state.clock)()
    }

    pub fn db_path(&self) -> &Path {
        &self.state.db_path
    }

    pub(crate) fn auth_dir(&self) -> &Path {
        &self.state.auth_dir
    }

    pub(crate) fn is_device_active(&self, device_id: &str) -> Result<bool, String> {
        let now_ms = epoch_now_ms();
        let mut inner = self.lock_inner();
        self.sync_from_disk_locked(&mut inner, now_ms)?;
        Ok(inner
            .db
            .devices
            .iter()
            .any(|d| d.device_id == device_id && d.is_active_at(now_ms)))
    }

    pub(crate) fn active_device_ids(&self) -> Result<HashSet<String>, String> {
        let now_ms = epoch_now_ms();
        let mut inner = self.lock_inner();
        self.sync_from_disk_locked(&mut inner, now_ms)?;
        Ok(inner
            .db
            .devices
            .iter()
            .filter(|d| d.is_active_at(now_ms))
            .map(|d| d.device_id.clone())
            .collect())
    }

    pub fn instance_id(&self) -> &str {
        &self.state.instance_id
    }

    pub fn revocation_gen(&self) -> u64 {
        self.state.revocation_gen.load(Ordering::Acquire)
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, StoreInner> {
        lock_or_recover(&self.state.inner)
    }

    fn bump_revocation_gen(&self, db_gen: u64, force_advance: bool) -> u64 {
        let prev = self.state.revocation_gen.load(Ordering::Acquire);
        let mut next = prev.max(db_gen);
        if force_advance && next == prev {
            next = next.saturating_add(1);
        }
        self.state.revocation_gen.store(next, Ordering::Release);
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
        let meta = inspect_db_meta(&self.state.db_path)?
            .ok_or_else(|| format!("devices.db '{}' is missing", self.state.db_path.display()))?;
        let cur_stamp = FileStamp::from_meta(&meta);
        if cur_stamp == inner.stamp {
            inner.grace_cache.retain(|_, g| now_ms < g.grace_until_ms);
            return Ok(());
        }
        let _flock = open_lock_file(&self.state.lock_path, false)?;
        let (db, stamp) = read_db_file(&self.state.db_path)?;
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
        let flock =
            open_lock_file(&self.state.lock_path, true).map_err(DeviceAuthError::Storage)?;
        let (db, stamp) = read_db_file(&self.state.db_path).map_err(DeviceAuthError::Storage)?;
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
            if let Some(login) = inner.tailscale_login_mem.remove(&dev.device_id) {
                dev.tailscale_login = Some(login);
            }
        }
        inner.last_seen_mem.clear();
        inner.tailscale_login_mem.clear();
    }

    fn persist_locked(&self, inner: &mut StoreInner, now_ms: i64) -> Result<(), DeviceAuthError> {
        Self::flush_last_seen_into_db(inner);
        prune_db(&mut inner.db, now_ms);
        let stamp = write_db_atomic(&self.state.auth_dir, &self.state.db_path, &inner.db)
            .map_err(DeviceAuthError::Storage)?;
        inner.stamp = stamp;
        self.reconcile_locked(inner, now_ms);
        Ok(())
    }

    /// Mints a new single-use pairing QR secret (128-bit) and 8-char Crockford Base32 short code.
    pub fn start_pairing(&self, input: PairStartInput) -> Result<PairStartOutput, DeviceAuthError> {
        self.start_pairing_at(input, epoch_now_ms())
    }

    pub fn start_pairing_at(
        &self,
        input: PairStartInput,
        now_ms: i64,
    ) -> Result<PairStartOutput, DeviceAuthError> {
        if !(MIN_PAIR_TTL_SECS..=MAX_PAIR_TTL_SECS).contains(&input.ttl_secs) {
            return Err(DeviceAuthError::BadRequest(
                "ttl_secs must be between 1 and 3600",
            ));
        }
        let principal = validate_pairing_principal(&input.principal, input.scope)?;
        let label = clean_opt_meta(
            input.label.as_deref(),
            MAX_LABEL_CHARS,
            "invalid pairing label",
        )?;
        let base_url = match input.base_url.as_deref() {
            Some(raw) => Some(
                validate_http_base_url(raw)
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

        let instance_id = if input.instance_id.is_empty() {
            self.state.instance_id.clone()
        } else {
            input.instance_id
        };
        let qr_uri = base_url
            .as_deref()
            .map(|u| build_pair_qr_uri(u, &qr_code, &instance_id));
        let web_pair_url = base_url
            .as_deref()
            .and_then(|u| crate::tailscale::build_web_pair_url(u, &qr_code));
        Ok(PairStartOutput {
            pairing_id,
            code: short_display,
            qr_code,
            qr_uri,
            web_pair_url,
            instance_id,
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

    pub fn exchange_pairing_at(
        &self,
        input: PairExchangeInput,
        client_ip: IpAddr,
        instance_id: &str,
        now_ms: i64,
    ) -> Result<TokenPairOutput, DeviceAuthError> {
        let mut inner = self.lock_inner();
        let req = Self::begin_pair_exchange(&mut inner, input, client_ip, None, false, now_ms)?;
        match self.exchange_pairing_step(&mut inner, &req, now_ms, PairingGate::Skip)? {
            PairingStep::Issued((out, refresh_token)) => {
                Ok(session_to_token_pair(out, refresh_token, instance_id))
            }
            PairingStep::NeedsCheck { .. } => Err(DeviceAuthError::Conflict(
                "unexpected pairing principal check",
            )),
        }
    }

    /// Like [`Self::exchange_pairing`], but uses the store clock and runs
    /// `check_principal` after dropping the mutex and `devices.db` file lock,
    /// before consuming the pairing or persisting a device.
    pub(crate) fn exchange_pairing_checked<E, F>(
        &self,
        input: PairExchangeInput,
        client_ip: IpAddr,
        instance_id: &str,
        tailscale_login: Option<String>,
        check_principal: F,
    ) -> Result<Result<TokenPairOutput, DeviceAuthError>, E>
    where
        F: FnMut(&str, &[DeviceScope]) -> Result<(), E>,
    {
        Ok(self
            .exchange_pairing_checked_inner(
                input,
                client_ip,
                tailscale_login,
                false,
                check_principal,
            )?
            .map(|(out, refresh_token)| session_to_token_pair(out, refresh_token, instance_id)))
    }

    /// Exchanges a standard pairing code for a persistent web-device cookie,
    /// running `check_principal` outside the mutex and `devices.db` file lock
    /// before consuming the pairing or persisting a device.
    pub(crate) fn exchange_web_pairing_checked<E, F>(
        &self,
        input: PairExchangeInput,
        client_ip: IpAddr,
        tailscale_login: Option<String>,
        check_principal: F,
    ) -> Result<Result<SessionOutput, DeviceAuthError>, E>
    where
        F: FnMut(&str, &[DeviceScope]) -> Result<(), E>,
    {
        Ok(self
            .exchange_pairing_checked_inner(
                input,
                client_ip,
                tailscale_login,
                true,
                check_principal,
            )?
            .map(|(out, _)| out))
    }

    fn run_checked_pairing<'a, T, E, S, F>(
        &'a self,
        mut inner: std::sync::MutexGuard<'a, StoreInner>,
        mut step_fn: S,
        mut check_principal: F,
    ) -> Result<Result<T, DeviceAuthError>, E>
    where
        S: FnMut(
            &mut StoreInner,
            Option<(&str, &str, &[DeviceScope])>,
        ) -> Result<PairingStep<T>, DeviceAuthError>,
        F: FnMut(&str, &[DeviceScope]) -> Result<(), E>,
    {
        let mut verified: Option<(String, String, Vec<DeviceScope>)> = None;
        for attempt in 0..=MAX_PRINCIPAL_CHECKS {
            let verified_ref = verified
                .as_ref()
                .map(|(id, p, s)| (id.as_str(), p.as_str(), s.as_slice()));
            let step = step_fn(&mut inner, verified_ref);
            drop(inner);
            match step {
                Ok(PairingStep::Issued(out)) => return Ok(Ok(out)),
                Err(e) => return Ok(Err(e)),
                Ok(PairingStep::NeedsCheck {
                    pairing_id,
                    principal,
                    scopes,
                }) => {
                    if attempt == MAX_PRINCIPAL_CHECKS {
                        break;
                    }
                    check_principal(&principal, &scopes)?;
                    verified = Some((pairing_id, principal, scopes));
                    inner = self.lock_inner();
                }
            }
        }
        Ok(Err(DeviceAuthError::Conflict(
            "pairing offer changed concurrently during exchange",
        )))
    }

    fn exchange_pairing_checked_inner<E, F>(
        &self,
        input: PairExchangeInput,
        client_ip: IpAddr,
        tailscale_login: Option<String>,
        web_cookie: bool,
        check_principal: F,
    ) -> Result<Result<(SessionOutput, String), DeviceAuthError>, E>
    where
        F: FnMut(&str, &[DeviceScope]) -> Result<(), E>,
    {
        let now_ms = self.now_ms();
        let mut inner = self.lock_inner();
        let req = match Self::begin_pair_exchange(
            &mut inner,
            input,
            client_ip,
            tailscale_login,
            web_cookie,
            now_ms,
        ) {
            Ok(r) => r,
            Err(e) => return Ok(Err(e)),
        };
        self.run_checked_pairing(
            inner,
            |inner, verified| {
                self.exchange_pairing_step(
                    inner,
                    &req,
                    self.now_ms(),
                    PairingGate::Verified(verified),
                )
            },
            check_principal,
        )
    }

    fn begin_pair_exchange(
        inner: &mut StoreInner,
        input: PairExchangeInput,
        client_ip: IpAddr,
        tailscale_login: Option<String>,
        web_cookie: bool,
        now_ms: i64,
    ) -> Result<PreparedPairExchange, DeviceAuthError> {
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
        let meta = prepare_pair_meta(&input, tailscale_login)?;
        let qr_hash = is_valid_b64url_fixed(raw_code, QR_SECRET_B64_LEN, QR_SECRET_BYTES)
            .then(|| hash_domain(DOMAIN_PAIR_QR, raw_code.as_bytes()));
        let short_hash = normalize_crockford_short_code(raw_code)
            .map(|canon| hash_domain(DOMAIN_PAIR_SHORT, canon.as_bytes()));
        Ok(PreparedPairExchange {
            qr_hash,
            short_hash,
            meta,
            client_ip,
            web_cookie,
        })
    }

    fn exchange_pairing_step(
        &self,
        inner: &mut StoreInner,
        req: &PreparedPairExchange,
        now_ms: i64,
        gate: PairingGate<'_>,
    ) -> Result<PairingStep<(SessionOutput, String)>, DeviceAuthError> {
        let _flock = self.reload_under_exclusive_lock(inner, now_ms)?;

        // Constant-time scan over every pairing record (no early return on match).
        let mut matched_active: Option<usize> = None;
        let mut matched_dead_msg: Option<&'static str> = None;
        for (idx, rec) in inner.db.pairings.iter().enumerate() {
            let qr_ok = req
                .qr_hash
                .as_deref()
                .is_some_and(|h| ct_eq(rec.qr_secret_hash.as_bytes(), h.as_bytes()));
            let short_ok = req
                .short_hash
                .as_deref()
                .is_some_and(|h| ct_eq(rec.short_code_hash.as_bytes(), h.as_bytes()));
            if qr_ok || short_ok {
                if rec.is_active(now_ms) {
                    matched_active = Some(idx);
                } else if rec.consumed_at_ms.is_some() {
                    matched_dead_msg = Some("pairing code already used");
                } else if rec.failed_attempts >= MAX_PAIR_FAILED_ATTEMPTS {
                    matched_dead_msg = Some("pairing code burned after too many failed attempts");
                } else if rec.burned_at_ms.is_some() {
                    matched_dead_msg = Some("pairing code revoked");
                } else {
                    matched_dead_msg = Some("pairing code expired");
                }
            }
        }

        let Some(idx) = matched_active else {
            let rechecking = matches!(gate, PairingGate::Verified(Some(_)));
            let mut mutated = false;
            if matched_dead_msg.is_none() && !rechecking {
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
                self.persist_locked(inner, now_ms)?;
            }
            inner.pair_limits.record_failure(req.client_ip, now_ms);
            return Err(DeviceAuthError::Unauthorized(
                matched_dead_msg.unwrap_or("invalid or expired pairing code"),
            ));
        };

        ensure_device_capacity(&inner.db)?;

        if let PairingGate::Verified(verified) = gate {
            let rec = &inner.db.pairings[idx];
            if verified
                != Some((
                    rec.pairing_id.as_str(),
                    rec.principal.as_str(),
                    rec.scopes.as_slice(),
                ))
            {
                return Ok(PairingStep::NeedsCheck {
                    pairing_id: rec.pairing_id.clone(),
                    principal: rec.principal.clone(),
                    scopes: rec.scopes.clone(),
                });
            }
        }

        let device_id = mint_prefixed_id("dev_")?;
        let primary_token = mint_b64url::<OPAQUE_TOKEN_BYTES>()?;
        let refresh_expires_at_ms =
            now_ms.saturating_add((REFRESH_TOKEN_TTL_SECS as i64).saturating_mul(1000));
        let (refresh_token, refresh_hash, expires_in, expires_at_ms) = if req.web_cookie {
            (
                String::new(),
                String::new(),
                WEB_DEVICE_TTL_SECS,
                refresh_expires_at_ms,
            )
        } else {
            let rt = mint_b64url::<OPAQUE_TOKEN_BYTES>()?;
            let rh = hash_domain(DOMAIN_REFRESH, rt.as_bytes());
            let exp = now_ms.saturating_add((ACCESS_TOKEN_TTL_SECS as i64).saturating_mul(1000));
            (rt, rh, ACCESS_TOKEN_TTL_SECS, exp)
        };

        let (principal, scopes, fallback_label) = {
            let rec = &mut inner.db.pairings[idx];
            rec.consumed_at_ms = Some(now_ms);
            (rec.principal.clone(), rec.scopes.clone(), rec.label.clone())
        };
        let label = req
            .meta
            .req_label
            .clone()
            .or(fallback_label)
            .unwrap_or_else(|| "Device".to_string());

        inner.db.devices.push(DeviceRecord {
            device_id: device_id.clone(),
            label,
            platform: req.meta.platform.clone(),
            app_version: req.meta.app_version.clone(),
            tailscale_login: req.meta.tailscale_login.clone(),
            is_external_sso: false,
            principal: principal.clone(),
            scopes: scopes.clone(),
            created_at_ms: now_ms,
            last_seen_ms: now_ms,
            refresh_token_hash: refresh_hash,
            refresh_expires_at_ms,
            retired_refresh_tokens: Vec::new(),
            unconfirmed_predecessor_hash: None,
            revocation_gen: 1,
            revoked_at_ms: None,
            revoke_reason: None,
        });
        let domain = if req.web_cookie {
            DOMAIN_WEB_DEVICE
        } else {
            DOMAIN_ACCESS
        };
        let tok_rec = TokenRecord {
            token_hash: hash_domain(domain, primary_token.as_bytes()),
            device_id: device_id.clone(),
            created_at_ms: now_ms,
            expires_at_ms,
        };
        if req.web_cookie {
            inner.db.sessions.push(tok_rec);
        } else {
            inner.db.access_tokens.push(tok_rec);
        }
        self.persist_locked(inner, now_ms)?;
        inner.pair_limits.record_success(req.client_ip, now_ms);

        Ok(PairingStep::Issued((
            SessionOutput {
                session_token: primary_token,
                device_id,
                principal,
                scopes,
                expires_in,
                expires_at_ms,
            },
            refresh_token,
        )))
    }

    /// Directly provisions a non-SSO paired device token pair (e.g. local
    /// operator bootstrap or CLI tooling) under the exclusive lock, keeping
    /// `is_external_sso = false`. External SSO exchanges must use
    /// `issue_direct_sso_device_tokens` instead.
    pub fn issue_direct_device_tokens(
        &self,
        principal: &str,
        scope: DeviceScope,
        device_label: Option<&str>,
        platform: Option<&str>,
        app_version: Option<&str>,
        instance_id: &str,
    ) -> Result<TokenPairOutput, DeviceAuthError> {
        self.issue_direct_device_tokens_inner(DirectDeviceTokenParams {
            principal,
            scope,
            device_label,
            platform,
            app_version,
            instance_id,
            is_external_sso: false,
        })
    }

    /// Directly provisions a paired device token pair for an externally
    /// authenticated SSO principal (e.g. OIDC PKCE exchange) under the
    /// exclusive lock, persisting `is_external_sso = true`.
    pub(crate) fn issue_direct_sso_device_tokens(
        &self,
        principal: &str,
        scope: DeviceScope,
        device_label: Option<&str>,
        platform: Option<&str>,
        app_version: Option<&str>,
        instance_id: &str,
    ) -> Result<TokenPairOutput, DeviceAuthError> {
        self.issue_direct_device_tokens_inner(DirectDeviceTokenParams {
            principal,
            scope,
            device_label,
            platform,
            app_version,
            instance_id,
            is_external_sso: true,
        })
    }

    fn issue_direct_device_tokens_inner(
        &self,
        params: DirectDeviceTokenParams<'_>,
    ) -> Result<TokenPairOutput, DeviceAuthError> {
        let now_ms = epoch_now_ms();
        let canon_principal = validate_pairing_principal(params.principal, params.scope)?;
        let req_label =
            clean_opt_meta(params.device_label, MAX_LABEL_CHARS, "invalid device_label")?;
        let plat = clean_opt_meta(params.platform, MAX_PLATFORM_CHARS, "invalid platform")?;
        let app_ver =
            clean_opt_meta(params.app_version, MAX_APP_VERSION_CHARS, "invalid app_version")?;

        let mut inner = self.lock_inner();
        let _flock = self.reload_under_exclusive_lock(&mut inner, now_ms)?;
        let active_devices = inner
            .db
            .devices
            .iter()
            .filter(|d| d.revoked_at_ms.is_none())
            .count();
        if active_devices >= MAX_ACTIVE_DEVICES {
            return Err(DeviceAuthError::Conflict("active device limit reached"));
        }

        let device_id = mint_prefixed_id("dev_")?;
        let access_token = mint_b64url::<OPAQUE_TOKEN_BYTES>()?;
        let refresh_token = mint_b64url::<OPAQUE_TOKEN_BYTES>()?;
        let refresh_hash = hash_domain(DOMAIN_REFRESH, refresh_token.as_bytes());
        let refresh_expires_at_ms =
            now_ms.saturating_add((REFRESH_TOKEN_TTL_SECS as i64).saturating_mul(1000));
        let expires_at_ms =
            now_ms.saturating_add((ACCESS_TOKEN_TTL_SECS as i64).saturating_mul(1000));
        let scopes = vec![params.scope];

        inner.db.devices.push(DeviceRecord {
            device_id: device_id.clone(),
            label: req_label.unwrap_or_else(|| "OIDC Device".to_string()),
            platform: plat,
            app_version: app_ver,
            tailscale_login: None,
            is_external_sso: params.is_external_sso,
            principal: canon_principal.clone(),
            scopes: scopes.clone(),
            created_at_ms: now_ms,
            last_seen_ms: now_ms,
            refresh_token_hash: refresh_hash,
            refresh_expires_at_ms,
            retired_refresh_tokens: Vec::new(),
            unconfirmed_predecessor_hash: None,
            revocation_gen: 1,
            revoked_at_ms: None,
            revoke_reason: None,
        });
        inner.db.access_tokens.push(TokenRecord {
            token_hash: hash_domain(DOMAIN_ACCESS, access_token.as_bytes()),
            device_id: device_id.clone(),
            created_at_ms: now_ms,
            expires_at_ms,
        });
        self.persist_locked(&mut inner, now_ms)?;

        Ok(TokenPairOutput {
            device_id,
            instance_id: params.instance_id.to_string(),
            principal: canon_principal,
            scopes,
            access_token,
            access_expires_in: ACCESS_TOKEN_TTL_SECS,
            refresh_token,
            refresh_expires_in: REFRESH_TOKEN_TTL_SECS,
        })
    }

    // ── Mode B Cloud Bootstrap Pairing (`INV-CLOUD-05`) & Mode A Web Cookies ─

    /// Mints a single-use `256-bit` (`43`-char `base64url`) Mode B cloud bootstrap
    /// pairing offer persisted strictly as `SHA-256("imp-cloud-pair-v1:" || raw_bytes)`
    /// in `0600` `devices.db` (`ttl_secs` clamped to `60..=900`, `15 min` max).
    pub fn start_cloud_bootstrap(
        &self,
        input: CloudBootstrapInput,
    ) -> Result<CloudBootstrapOutput, DeviceAuthError> {
        self.start_cloud_bootstrap_at(input, self.now_ms())
    }

    pub fn start_cloud_bootstrap_at(
        &self,
        input: CloudBootstrapInput,
        now_ms: i64,
    ) -> Result<CloudBootstrapOutput, DeviceAuthError> {
        let ttl_secs = clamp_cloud_bootstrap_ttl_secs(input.ttl_secs)?;
        let principal = validate_pairing_principal(&input.principal, DeviceScope::Owner)?;
        let label = clean_opt_meta(
            input.label.as_deref(),
            MAX_LABEL_CHARS,
            "invalid pairing label",
        )?;
        let base_url = match input.base_url.as_deref() {
            Some(raw) => {
                let norm = validate_http_base_url(raw)
                    .map_err(|_| DeviceAuthError::BadRequest("invalid cloud bootstrap url"))?;
                if !norm.starts_with("https://") {
                    return Err(DeviceAuthError::TlsRequired(
                        "cloud bootstrap pairing requires an https:// URL",
                    ));
                }
                Some(norm)
            }
            None => None,
        };

        let mut raw_bytes = Zeroizing::new([0u8; CLOUD_BOOTSTRAP_TOKEN_BYTES]);
        fill_random(&mut *raw_bytes)?;
        let token = Zeroizing::new(URL_SAFE_NO_PAD.encode(*raw_bytes));
        let token_digest = sha256_domain_bytes(DOMAIN_CLOUD_PAIR, &*raw_bytes);
        let token_hash = hex::encode(*token_digest);
        let pairing_id = mint_prefixed_id("pair_")?;
        let expires_at_ms = now_ms.saturating_add((ttl_secs as i64).saturating_mul(1000));

        let mut inner = self.lock_inner();
        let _flock = self.reload_under_exclusive_lock(&mut inner, now_ms)?;
        prune_db(&mut inner.db, now_ms);
        if !input.allow_add_device && db_has_active_owner(&inner.db, now_ms) {
            return Err(DeviceAuthError::OwnerAlreadyPaired);
        }
        if let Some(prev) = inner.db.cloud_bootstrap.as_mut() {
            prev.clear_secret_slot();
        }
        inner.db.cloud_bootstrap = Some(CloudBootstrapRecord {
            pairing_id: pairing_id.clone(),
            token_hash,
            principal: principal.clone(),
            scope: DeviceScope::Owner,
            label: label.clone(),
            created_at_ms: now_ms,
            expires_at_ms,
            failed_attempts: 0,
            max_failed_attempts: MAX_PAIR_FAILED_ATTEMPTS,
            state: CloudBootstrapState::Active,
            redeemed_at_ms: None,
            locked_at_ms: None,
        });
        self.persist_locked(&mut inner, now_ms)?;
        inner.cloud_pair_limits.clear();
        inner.cloud_pair_offer_id = Some(pairing_id.clone());

        let instance_id = if input.instance_id.is_empty() {
            self.state.instance_id.clone()
        } else {
            input.instance_id
        };
        let pair_url = match base_url.as_deref() {
            Some(u) => Some(build_cloud_bootstrap_pair_url(u, &token)?),
            None => None,
        };
        Ok(CloudBootstrapOutput {
            pairing_id,
            token: (*token).clone(),
            pair_url,
            instance_id,
            principal,
            scopes: vec![DeviceScope::Owner],
            label,
            expires_in: ttl_secs,
            expires_at_ms,
        })
    }

    /// Atomically burns any prior `active`/`expired`/`locked_out`/`redeemed`
    /// cloud bootstrap offer and mints a fresh `256-bit`, `<= 15-min` offer
    /// (refusing with [`DeviceAuthError::OwnerAlreadyPaired`] when an active
    /// owner device already exists unless `allow_add_device` is `true`).
    pub fn regenerate_cloud_bootstrap(
        &self,
        input: CloudBootstrapInput,
    ) -> Result<CloudBootstrapOutput, DeviceAuthError> {
        self.regenerate_cloud_bootstrap_at(input, self.now_ms())
    }

    pub fn regenerate_cloud_bootstrap_at(
        &self,
        input: CloudBootstrapInput,
        now_ms: i64,
    ) -> Result<CloudBootstrapOutput, DeviceAuthError> {
        self.start_cloud_bootstrap_at(input, now_ms)
    }

    /// Returns a secret-free status snapshot of the current Mode B cloud bootstrap
    /// offer without burning or mutating it.
    pub fn cloud_bootstrap_status(&self) -> Result<Option<CloudBootstrapStatus>, DeviceAuthError> {
        let now_ms = self.now_ms();
        let mut inner = self.lock_inner();
        self.sync_from_disk_locked(&mut inner, now_ms)
            .map_err(DeviceAuthError::Storage)?;
        Ok(inner.db.cloud_bootstrap.as_ref().map(|r| r.to_status(now_ms)))
    }

    /// Returns redacted lockout audit records (`source_ip_prefix`, `failed_attempts`,
    /// `locked_at_ms`, zero token bytes).
    pub fn cloud_bootstrap_audit(&self) -> Result<Vec<CloudBootstrapAuditRecord>, DeviceAuthError> {
        let now_ms = self.now_ms();
        let mut inner = self.lock_inner();
        self.sync_from_disk_locked(&mut inner, now_ms)
            .map_err(DeviceAuthError::Storage)?;
        Ok(inner.db.cloud_bootstrap_audit.clone())
    }

    /// Returns `true` when at least one non-revoked, non-expired `Owner` device
    /// is paired in `devices.db`.
    pub fn has_active_owner_device(&self) -> Result<bool, DeviceAuthError> {
        let now_ms = self.now_ms();
        let mut inner = self.lock_inner();
        self.sync_from_disk_locked(&mut inner, now_ms)
            .map_err(DeviceAuthError::Storage)?;
        Ok(db_has_active_owner(&inner.db, now_ms))
    }

    /// Non-mutating check determining whether an incoming pairing code without an
    /// explicit `mode` field targets the Mode B cloud bootstrap slot.
    pub(crate) fn should_route_cloud_bootstrap(&self, raw_code: &str) -> bool {
        let now_ms = self.now_ms();
        let mut inner = self.lock_inner();
        if self.sync_from_disk_locked(&mut inner, now_ms).is_err() {
            return false;
        }
        if inner.db.cloud_bootstrap.is_none() {
            return false;
        }
        let trimmed = raw_code.trim();
        if trimmed.len() == CLOUD_BOOTSTRAP_TOKEN_B64_LEN {
            return true;
        }
        let has_standard_active = inner.db.pairings.iter().any(|p| p.is_active(now_ms));
        !has_standard_active
    }

    pub(crate) fn exchange_cloud_bootstrap_web<E, F>(
        &self,
        input: PairExchangeInput,
        client_ip: IpAddr,
        tailscale_login: Option<String>,
        check_principal: F,
    ) -> Result<Result<WebCookieBundle, DeviceAuthError>, E>
    where
        F: FnMut(&str) -> Result<(), E>,
    {
        let req = match prepare_cloud_exchange(&input, client_ip, tailscale_login, "", true) {
            Ok(r) => r,
            Err(e) => return Ok(Err(e)),
        };
        Ok(match self.exchange_cloud_bootstrap_inner(&req, check_principal)? {
            Ok(CloudExchangeResult::Web(bundle)) => Ok(bundle),
            Ok(CloudExchangeResult::Bearer(_)) => Err(DeviceAuthError::Storage(
                "unexpected cloud bootstrap exchange result".into(),
            )),
            Err(e) => Err(e),
        })
    }

    pub(crate) fn exchange_cloud_bootstrap_bearer<E, F>(
        &self,
        input: PairExchangeInput,
        client_ip: IpAddr,
        instance_id: &str,
        tailscale_login: Option<String>,
        check_principal: F,
    ) -> Result<Result<TokenPairOutput, DeviceAuthError>, E>
    where
        F: FnMut(&str) -> Result<(), E>,
    {
        let req =
            match prepare_cloud_exchange(&input, client_ip, tailscale_login, instance_id, false) {
                Ok(r) => r,
                Err(e) => return Ok(Err(e)),
            };
        Ok(match self.exchange_cloud_bootstrap_inner(&req, check_principal)? {
            Ok(CloudExchangeResult::Bearer(tokens)) => Ok(tokens),
            Ok(CloudExchangeResult::Web(_)) => Err(DeviceAuthError::Storage(
                "unexpected cloud bootstrap exchange result".into(),
            )),
            Err(e) => Err(e),
        })
    }

    fn exchange_cloud_bootstrap_inner<E, F>(
        &self,
        req: &PreparedCloudExchange<'_>,
        mut check_principal: F,
    ) -> Result<Result<CloudExchangeResult, DeviceAuthError>, E>
    where
        F: FnMut(&str) -> Result<(), E>,
    {
        let inner = self.lock_inner();
        self.run_checked_pairing(
            inner,
            |inner, verified| {
                self.exchange_cloud_bootstrap_step(
                    inner,
                    req,
                    verified.map(|(id, p, _)| (id, p)),
                )
            },
            |principal, _| check_principal(principal),
        )
    }

    fn exchange_cloud_bootstrap_step(
        &self,
        inner: &mut StoreInner,
        req: &PreparedCloudExchange<'_>,
        verified: Option<(&str, &str)>,
    ) -> Result<PairingStep<CloudExchangeResult>, DeviceAuthError> {
        let now_ms = self.now_ms();
        let _flock = self.reload_under_exclusive_lock(inner, now_ms)?;

        // If `imp pair --cloud-bootstrap --regenerate` rotated the offer slot in a
        // separate process, clear the stale per-IP failure bucket for the burned offer.
        let disk_offer_id = inner.db.cloud_bootstrap.as_ref().map(|o| o.pairing_id.clone());
        if disk_offer_id != inner.cloud_pair_offer_id {
            inner.cloud_pair_offer_id = disk_offer_id;
            inner.cloud_pair_limits.clear();
        }

        if verified.is_none() {
            if let Err(retry_after_secs) = inner.cloud_pair_limits.check(req.client_ip, now_ms) {
                return Err(DeviceAuthError::RateLimited {
                    retry_after_secs,
                    message: "too many pairing attempts; retry later",
                });
            }
        }

        let Some(current_state) = inner.db.cloud_bootstrap.as_ref().map(|o| o.state) else {
            // Execute dummy constant-time comparison even when no offer is present.
            let _ = ct_eq(&[0u8; 32], &*req.candidate_digest);
            inner.cloud_pair_limits.record_failure(req.client_ip, now_ms);
            return Err(DeviceAuthError::Unauthorized(
                "invalid or expired pairing code",
            ));
        };

        match current_state {
            CloudBootstrapState::LockedOut => {
                let _ = ct_eq(&[0u8; 32], &*req.candidate_digest);
                inner.cloud_pair_limits.record_failure(req.client_ip, now_ms);
                return Err(DeviceAuthError::PairLockedOut);
            }
            CloudBootstrapState::Redeemed => {
                let _ = ct_eq(&[0u8; 32], &*req.candidate_digest);
                inner.cloud_pair_limits.record_failure(req.client_ip, now_ms);
                return Err(DeviceAuthError::PairCodeUsed);
            }
            CloudBootstrapState::Expired => {
                let _ = ct_eq(&[0u8; 32], &*req.candidate_digest);
                inner.cloud_pair_limits.record_failure(req.client_ip, now_ms);
                return Err(DeviceAuthError::PairCodeExpired);
            }
            CloudBootstrapState::Active => {}
        }

        let is_expired = inner
            .db
            .cloud_bootstrap
            .as_ref()
            .is_some_and(|o| now_ms >= o.expires_at_ms);
        if is_expired {
            if let Some(offer) = inner.db.cloud_bootstrap.as_mut() {
                offer.state = CloudBootstrapState::Expired;
                offer.clear_secret_slot();
            }
            self.persist_locked(inner, now_ms)?;
            inner.cloud_pair_limits.record_failure(req.client_ip, now_ms);
            return Err(DeviceAuthError::PairCodeExpired);
        }

        let mut stored_digest = Zeroizing::new([0u8; 32]);
        let stored_valid = inner
            .db
            .cloud_bootstrap
            .as_ref()
            .is_some_and(|o| hex::decode_to_slice(&o.token_hash, &mut *stored_digest).is_ok());
        let digest_eq = ct_eq(&*stored_digest, &*req.candidate_digest);
        let matched = bool::from(
            Choice::from(u8::from(digest_eq))
                & Choice::from(u8::from(req.candidate_valid))
                & Choice::from(u8::from(stored_valid)),
        );

        if !matched {
            if verified.is_some() {
                // Offer token rotated after this caller already matched; do not
                // penalize the replacement offer's lockout or rate-limit budget.
                return Err(DeviceAuthError::Unauthorized("invalid pairing code"));
            }
            let mut locked_audit: Option<CloudBootstrapAuditRecord> = None;
            if let Some(offer) = inner.db.cloud_bootstrap.as_mut() {
                offer.failed_attempts = offer.failed_attempts.saturating_add(1);
                let ceiling = offer.max_failed_attempts.clamp(1, MAX_PAIR_FAILED_ATTEMPTS);
                if offer.failed_attempts >= ceiling {
                    offer.state = CloudBootstrapState::LockedOut;
                    offer.locked_at_ms = Some(now_ms);
                    offer.clear_secret_slot();
                    locked_audit = Some(CloudBootstrapAuditRecord {
                        pairing_id: offer.pairing_id.clone(),
                        source_ip_prefix: redact_ip_prefix(req.client_ip),
                        failed_attempts: offer.failed_attempts,
                        locked_at_ms: now_ms,
                    });
                }
            }
            let is_locked = locked_audit.is_some();
            if let Some(audit) = locked_audit {
                if inner.db.cloud_bootstrap_audit.len() >= MAX_CLOUD_BOOTSTRAP_AUDIT_RECORDS {
                    let drop_n = inner.db.cloud_bootstrap_audit.len() + 1
                        - MAX_CLOUD_BOOTSTRAP_AUDIT_RECORDS;
                    inner.db.cloud_bootstrap_audit.drain(0..drop_n);
                }
                inner.db.cloud_bootstrap_audit.push(audit);
            }
            self.persist_locked(inner, now_ms)?;
            inner.cloud_pair_limits.record_failure(req.client_ip, now_ms);
            return if is_locked {
                Err(DeviceAuthError::PairLockedOut)
            } else {
                Err(DeviceAuthError::Unauthorized("invalid pairing code"))
            };
        }

        ensure_device_capacity(&inner.db)?;

        {
            let Some(offer) = inner.db.cloud_bootstrap.as_ref() else {
                return Err(DeviceAuthError::Storage(
                    "cloud bootstrap offer missing under lock".into(),
                ));
            };
            if verified != Some((offer.pairing_id.as_str(), offer.principal.as_str())) {
                return Ok(PairingStep::NeedsCheck {
                    pairing_id: offer.pairing_id.clone(),
                    principal: offer.principal.clone(),
                    scopes: vec![DeviceScope::Owner],
                });
            }
        }

        let device_id = mint_prefixed_id("dev_")?;
        let refresh_expires_at_ms =
            now_ms.saturating_add((REFRESH_TOKEN_TTL_SECS as i64).saturating_mul(1000));
        let session_expires_at_ms = now_ms
            .saturating_add((SESSION_TTL_SECS as i64).saturating_mul(1000))
            .min(refresh_expires_at_ms);

        let minted = if req.web_cookie {
            let dev_tok = Zeroizing::new(mint_b64url::<OPAQUE_TOKEN_BYTES>()?);
            let sess_tok = Zeroizing::new(mint_b64url::<OPAQUE_TOKEN_BYTES>()?);
            CloudMintedSecrets::Web {
                dev_tok,
                sess_tok,
            }
        } else {
            let access_tok = mint_b64url::<OPAQUE_TOKEN_BYTES>()?;
            let refresh_tok = mint_b64url::<OPAQUE_TOKEN_BYTES>()?;
            CloudMintedSecrets::Bearer {
                access_tok,
                refresh_tok,
            }
        };

        let (principal, scopes, fallback_label) = {
            let Some(offer) = inner.db.cloud_bootstrap.as_mut() else {
                return Err(DeviceAuthError::Storage(
                    "cloud bootstrap offer missing under lock".into(),
                ));
            };
            offer.state = CloudBootstrapState::Redeemed;
            offer.redeemed_at_ms = Some(now_ms);
            offer.clear_secret_slot();
            (
                offer.principal.clone(),
                vec![offer.scope],
                offer.label.clone(),
            )
        };
        let label = req
            .meta
            .req_label
            .clone()
            .or(fallback_label)
            .unwrap_or_else(|| "Cloud Owner".to_string());

        let refresh_hash = match &minted {
            CloudMintedSecrets::Web { .. } => String::new(),
            CloudMintedSecrets::Bearer { refresh_tok, .. } => {
                hash_domain(DOMAIN_REFRESH, refresh_tok.as_bytes())
            }
        };
        inner.db.devices.push(DeviceRecord {
            device_id: device_id.clone(),
            label,
            platform: req.meta.platform.clone(),
            app_version: req.meta.app_version.clone(),
            tailscale_login: req.meta.tailscale_login.clone(),
            is_external_sso: false,
            principal: principal.clone(),
            scopes: scopes.clone(),
            created_at_ms: now_ms,
            last_seen_ms: now_ms,
            refresh_token_hash: refresh_hash,
            refresh_expires_at_ms,
            retired_refresh_tokens: Vec::new(),
            unconfirmed_predecessor_hash: None,
            revocation_gen: 1,
            revoked_at_ms: None,
            revoke_reason: None,
        });

        let result = match minted {
            CloudMintedSecrets::Web { dev_tok, sess_tok } => {
                let dev_hash = hash_domain(DOMAIN_WEB_DEVICE, dev_tok.as_bytes());
                let sess_hash = hash_domain(DOMAIN_SESSION, sess_tok.as_bytes());
                inner.db.sessions.push(TokenRecord {
                    token_hash: dev_hash,
                    device_id: device_id.clone(),
                    created_at_ms: now_ms,
                    expires_at_ms: refresh_expires_at_ms,
                });
                inner.db.sessions.push(TokenRecord {
                    token_hash: sess_hash,
                    device_id: device_id.clone(),
                    created_at_ms: now_ms,
                    expires_at_ms: session_expires_at_ms,
                });
                CloudExchangeResult::Web(WebCookieBundle {
                    device_id,
                    principal,
                    scopes,
                    device_token: dev_tok,
                    device_expires_in: WEB_DEVICE_TTL_SECS,
                    session_token: sess_tok,
                    session_expires_in: SESSION_TTL_SECS,
                    session_expires_at_ms,
                })
            }
            CloudMintedSecrets::Bearer {
                access_tok,
                refresh_tok,
            } => {
                let access_exp =
                    now_ms.saturating_add((ACCESS_TOKEN_TTL_SECS as i64).saturating_mul(1000));
                inner.db.access_tokens.push(TokenRecord {
                    token_hash: hash_domain(DOMAIN_ACCESS, access_tok.as_bytes()),
                    device_id: device_id.clone(),
                    created_at_ms: now_ms,
                    expires_at_ms: access_exp,
                });
                let eff_iid = if req.instance_id.is_empty() {
                    self.state.instance_id.clone()
                } else {
                    req.instance_id.to_string()
                };
                CloudExchangeResult::Bearer(TokenPairOutput {
                    device_id,
                    instance_id: eff_iid,
                    principal,
                    scopes,
                    access_token: access_tok,
                    access_expires_in: ACCESS_TOKEN_TTL_SECS,
                    refresh_token: refresh_tok,
                    refresh_expires_in: REFRESH_TOKEN_TTL_SECS,
                })
            }
        };

        self.persist_locked(inner, now_ms)?;
        inner.cloud_pair_limits.record_success(req.client_ip);
        Ok(PairingStep::Issued(result))
    }

    /// Provisions a paired browser device + short-lived session cookie pair for a
    /// freshly claimed Mode A Tailscale owner (`INV-CLOUD-04`). Only domain-separated
    /// SHA-256 digests are written to `0600` `devices.db`.
    pub(crate) fn issue_direct_web_cookies(
        &self,
        principal: &str,
        scope: DeviceScope,
        device_label: Option<&str>,
        platform: Option<&str>,
        tailscale_login: Option<String>,
    ) -> Result<WebCookieBundle, DeviceAuthError> {
        self.issue_direct_web_cookies_inner(
            principal,
            scope,
            device_label,
            platform,
            tailscale_login,
            true,
        )
    }

    /// Provisions a paired browser device + short-lived session cookie pair for
    /// a solo loopback `auto_bearer` owner creating an invite so their browser
    /// stays signed in across `S = 1 -> 2` (ADR 0001 §4.1).
    pub(crate) fn issue_loopback_web_cookies(
        &self,
        principal: &str,
        scope: DeviceScope,
    ) -> Result<WebCookieBundle, DeviceAuthError> {
        self.issue_direct_web_cookies_inner(
            principal,
            scope,
            Some("Loopback Owner"),
            Some("web"),
            None,
            false,
        )
    }

    fn issue_direct_web_cookies_inner(
        &self,
        principal: &str,
        scope: DeviceScope,
        device_label: Option<&str>,
        platform: Option<&str>,
        tailscale_login: Option<String>,
        is_external_sso: bool,
    ) -> Result<WebCookieBundle, DeviceAuthError> {
        let now_ms = self.now_ms();
        let canon_principal = validate_pairing_principal(principal, scope)?;
        let req_label = clean_opt_meta(device_label, MAX_LABEL_CHARS, "invalid device_label")?;
        let plat = clean_opt_meta(platform, MAX_PLATFORM_CHARS, "invalid platform")?;

        let mut inner = self.lock_inner();
        let _flock = self.reload_under_exclusive_lock(&mut inner, now_ms)?;
        let active_devices = inner
            .db
            .devices
            .iter()
            .filter(|d| d.revoked_at_ms.is_none())
            .count();
        if active_devices >= MAX_ACTIVE_DEVICES {
            return Err(DeviceAuthError::Conflict("active device limit reached"));
        }

        let device_id = mint_prefixed_id("dev_")?;
        let device_token = Zeroizing::new(mint_b64url::<OPAQUE_TOKEN_BYTES>()?);
        let session_token = Zeroizing::new(mint_b64url::<OPAQUE_TOKEN_BYTES>()?);
        let device_hash = hash_domain(DOMAIN_WEB_DEVICE, device_token.as_bytes());
        let session_hash = hash_domain(DOMAIN_SESSION, session_token.as_bytes());
        let refresh_expires_at_ms =
            now_ms.saturating_add((WEB_DEVICE_TTL_SECS as i64).saturating_mul(1000));
        let session_expires_at_ms = now_ms
            .saturating_add((SESSION_TTL_SECS as i64).saturating_mul(1000))
            .min(refresh_expires_at_ms);
        let scopes = vec![scope];

        inner.db.devices.push(DeviceRecord {
            device_id: device_id.clone(),
            label: req_label.unwrap_or_else(|| "Tailscale Owner".to_string()),
            platform: plat,
            app_version: None,
            tailscale_login,
            is_external_sso,
            principal: canon_principal.clone(),
            scopes: scopes.clone(),
            created_at_ms: now_ms,
            last_seen_ms: now_ms,
            refresh_token_hash: String::new(),
            refresh_expires_at_ms,
            retired_refresh_tokens: Vec::new(),
            unconfirmed_predecessor_hash: None,
            revocation_gen: 1,
            revoked_at_ms: None,
            revoke_reason: None,
        });
        let StoreInner {
            ref mut db,
            ref mut session_cancels,
            ..
        } = *inner;
        push_session_bounded(
            db,
            session_cancels,
            &device_id,
            device_hash,
            now_ms,
            refresh_expires_at_ms,
            now_ms,
        );
        push_session_bounded(
            db,
            session_cancels,
            &device_id,
            session_hash,
            now_ms,
            session_expires_at_ms,
            now_ms,
        );
        self.persist_locked(&mut inner, now_ms)?;

        Ok(WebCookieBundle {
            device_id,
            principal: canon_principal,
            scopes,
            device_token,
            device_expires_in: WEB_DEVICE_TTL_SECS,
            session_token,
            session_expires_in: SESSION_TTL_SECS,
            session_expires_at_ms,
        })
    }

    /// Atomically rotates a device's refresh and access tokens, honoring a 10s
    /// in-memory-only idempotent grace window. Outside that window the
    /// immediately preceding token may be exchanged again only while its
    /// replacement pair has never been used (the response was lost); that
    /// replacement is then retired. Any other replay immediately revokes the
    /// entire `device_id`.
    pub fn refresh_token(
        &self,
        raw_refresh_token: &str,
        client_ip: IpAddr,
        instance_id: &str,
    ) -> Result<TokenPairOutput, DeviceAuthError> {
        self.refresh_token_at(raw_refresh_token, client_ip, instance_id, epoch_now_ms())
    }

    /// Like [`Self::refresh_token`], but runs
    /// `check_principal(device_id, principal, is_external_sso)` after dropping
    /// the in-memory mutex and `devices.db` file lock, re-verifying all three
    /// fields before rotating an active token or returning a grace-window
    /// replay.
    pub(crate) fn refresh_token_checked<E, F>(
        &self,
        raw_refresh_token: &str,
        client_ip: IpAddr,
        instance_id: &str,
        mut check_principal: F,
    ) -> Result<Result<TokenPairOutput, DeviceAuthError>, E>
    where
        F: FnMut(&str, &str, bool) -> Result<(), E>,
    {
        let now_ms = epoch_now_ms();
        let mut inner = self.lock_inner();
        let supplied_hash =
            match Self::begin_refresh(&mut inner, raw_refresh_token, client_ip, now_ms) {
                Ok(h) => h,
                Err(e) => return Ok(Err(e)),
            };
        let mut verified: Option<RefreshSubject> = None;
        for attempt in 0..=MAX_PRINCIPAL_CHECKS {
            let step = self.refresh_token_step(
                &mut inner,
                &supplied_hash,
                client_ip,
                instance_id,
                now_ms,
                RefreshGate::Verified(verified.as_ref()),
            );
            drop(inner);
            match step {
                Ok(RefreshStep::Issued(out)) => return Ok(Ok(out)),
                Err(e) => return Ok(Err(e)),
                Ok(RefreshStep::NeedsCheck(subject)) => {
                    if attempt == MAX_PRINCIPAL_CHECKS {
                        break;
                    }
                    check_principal(
                        &subject.device_id,
                        &subject.principal,
                        subject.is_external_sso,
                    )?;
                    verified = Some(subject);
                    inner = self.lock_inner();
                }
            }
        }
        Ok(Err(DeviceAuthError::Conflict(
            "device changed concurrently during refresh",
        )))
    }

    pub fn refresh_token_at(
        &self,
        raw_refresh_token: &str,
        client_ip: IpAddr,
        instance_id: &str,
        now_ms: i64,
    ) -> Result<TokenPairOutput, DeviceAuthError> {
        let mut inner = self.lock_inner();
        let supplied_hash = Self::begin_refresh(&mut inner, raw_refresh_token, client_ip, now_ms)?;
        match self.refresh_token_step(
            &mut inner,
            &supplied_hash,
            client_ip,
            instance_id,
            now_ms,
            RefreshGate::Skip,
        )? {
            RefreshStep::Issued(out) => Ok(out),
            RefreshStep::NeedsCheck(_) => Err(DeviceAuthError::Conflict(
                "unexpected refresh principal check",
            )),
        }
    }

    fn begin_refresh(
        inner: &mut StoreInner,
        raw_refresh_token: &str,
        client_ip: IpAddr,
        now_ms: i64,
    ) -> Result<String, DeviceAuthError> {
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
        Ok(hash_domain(DOMAIN_REFRESH, trimmed.as_bytes()))
    }

    fn refresh_token_step(
        &self,
        inner: &mut StoreInner,
        supplied_hash: &str,
        client_ip: IpAddr,
        instance_id: &str,
        now_ms: i64,
        gate: RefreshGate<'_>,
    ) -> Result<RefreshStep, DeviceAuthError> {
        let sh_bytes = supplied_hash.as_bytes();

        let _flock = self.reload_under_exclusive_lock(inner, now_ms)?;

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

        let in_grace = inner.grace_cache.get(supplied_hash).is_some_and(|g| {
            now_ms < g.grace_until_ms && now_ms < g.access_expires_at_ms
        });
        let lost_response_idx = retired_idx.filter(|&idx| {
            let dev = &inner.db.devices[idx];
            !in_grace
                && dev.revoked_at_ms.is_none()
                && dev
                    .unconfirmed_predecessor_hash
                    .as_deref()
                    .is_some_and(|h| ct_eq(h.as_bytes(), sh_bytes))
                && dev
                    .retired_refresh_tokens
                    .iter()
                    .any(|r| now_ms < r.expires_at_ms && ct_eq(r.hash.as_bytes(), sh_bytes))
        });

        if let Some(idx) = active_idx.or(lost_response_idx) {
            let (is_revoked, is_expired, subject, scopes, old_hash, old_exp) = {
                let dev = &inner.db.devices[idx];
                (
                    dev.revoked_at_ms.is_some(),
                    now_ms >= dev.refresh_expires_at_ms,
                    RefreshSubject {
                        device_id: dev.device_id.clone(),
                        principal: dev.principal.clone(),
                        is_external_sso: dev.is_external_sso,
                    },
                    dev.scopes.clone(),
                    dev.refresh_token_hash.clone(),
                    dev.refresh_expires_at_ms,
                )
            };
            if is_revoked || is_expired {
                inner.token_limits.record_failure(client_ip, now_ms);
                return Err(DeviceAuthError::Unauthorized(
                    if is_expired && !is_revoked {
                        "refresh token expired"
                    } else {
                        "invalid refresh token"
                    },
                ));
            }
            if matches!(gate, RefreshGate::Verified(v) if v != Some(&subject)) {
                return Ok(RefreshStep::NeedsCheck(subject));
            }
            let RefreshSubject {
                device_id,
                principal,
                ..
            } = subject;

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
                    hash: old_hash,
                    rotated_at_ms: now_ms,
                    expires_at_ms: old_exp,
                });
                dev.refresh_token_hash = new_refresh_hash.clone();
                dev.unconfirmed_predecessor_hash = Some(supplied_hash.to_string());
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
            self.persist_locked(inner, now_ms)?;

            inner.grace_cache.retain(|_, g| g.device_id != device_id);
            inner.grace_cache.insert(
                supplied_hash.to_string(),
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

            return Ok(RefreshStep::Issued(TokenPairOutput {
                device_id,
                instance_id: instance_id.to_string(),
                principal,
                scopes,
                access_token: new_access,
                access_expires_in: ACCESS_TOKEN_TTL_SECS,
                refresh_token: new_refresh,
                refresh_expires_in: REFRESH_TOKEN_TTL_SECS,
            }));
        }

        if let Some(idx) = retired_idx {
            let (subject, scopes, is_revoked, cur_refresh_hash) = {
                let dev = &inner.db.devices[idx];
                (
                    RefreshSubject {
                        device_id: dev.device_id.clone(),
                        principal: dev.principal.clone(),
                        is_external_sso: dev.is_external_sso,
                    },
                    dev.scopes.clone(),
                    dev.revoked_at_ms.is_some(),
                    dev.refresh_token_hash.clone(),
                )
            };
            if is_revoked {
                inner.token_limits.record_failure(client_ip, now_ms);
                return Err(DeviceAuthError::Unauthorized("invalid refresh token"));
            }
            if let Some(grace) = inner.grace_cache.get(supplied_hash) {
                if grace.device_id == subject.device_id
                    && now_ms < grace.grace_until_ms
                    && now_ms < grace.access_expires_at_ms
                    && ct_eq(
                        cur_refresh_hash.as_bytes(),
                        grace.refresh_token_hash.as_bytes(),
                    )
                {
                    if matches!(gate, RefreshGate::Verified(v) if v != Some(&subject)) {
                        return Ok(RefreshStep::NeedsCheck(subject));
                    }
                    let out = TokenPairOutput {
                        device_id: subject.device_id,
                        instance_id: instance_id.to_string(),
                        principal: subject.principal,
                        scopes,
                        access_token: grace.access_token.clone(),
                        access_expires_in: remaining_secs(grace.access_expires_at_ms, now_ms),
                        refresh_token: grace.refresh_token.clone(),
                        refresh_expires_in: remaining_secs(grace.refresh_expires_at_ms, now_ms),
                    };
                    inner.token_limits.record_success(client_ip, now_ms);
                    return Ok(RefreshStep::Issued(out));
                }
            }
            let device_id = subject.device_id;
            revoke_device_in_db(&mut inner.db, &device_id, now_ms, "refresh_token_reuse");
            cancel_device_handles(inner, &device_id);
            let db_gen = inner.db.revocation_gen;
            self.bump_revocation_gen(db_gen, true);
            self.persist_locked(inner, now_ms)?;
            inner.token_limits.record_failure(client_ip, now_ms);
            return Err(DeviceAuthError::Unauthorized("invalid refresh token"));
        }

        inner.token_limits.record_failure(client_ip, now_ms);
        Err(DeviceAuthError::Unauthorized("invalid refresh token"))
    }

    /// Mints a 15-minute opaque `imp_ui_session` cookie token for an active paired device.
    pub fn create_session(&self, device_id: &str) -> Result<SessionOutput, DeviceAuthError> {
        self.create_session_at(device_id, epoch_now_ms())
    }

    pub fn create_session_at(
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
            inner
                .db
                .sessions
                .retain(|s| !drop_hashes.contains(&s.token_hash));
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

    /// Revokes a single `imp_ui_session` cookie without revoking the owning device.
    pub fn revoke_session_token(&self, raw_session: &str) -> Result<bool, DeviceAuthError> {
        self.revoke_cookie_token_at(raw_session, DOMAIN_SESSION, false, epoch_now_ms())
    }

    /// Revokes an `imp_ui_device` browser cookie and its owning web device record on logout.
    pub fn revoke_web_device_token(&self, raw_token: &str) -> Result<bool, DeviceAuthError> {
        self.revoke_cookie_token_at(raw_token, DOMAIN_WEB_DEVICE, true, epoch_now_ms())
    }

    fn revoke_cookie_token_at(
        &self,
        raw_session: &str,
        domain: &[u8],
        revoke_owner: bool,
        now_ms: i64,
    ) -> Result<bool, DeviceAuthError> {
        let trimmed = raw_session.trim();
        if !is_valid_opaque_token(trimmed) {
            return Ok(false);
        }
        let target_hash = hash_domain(domain, trimmed.as_bytes());
        let mut inner = self.lock_inner();
        let _flock = self.reload_under_exclusive_lock(&mut inner, now_ms)?;
        let owner_id = if revoke_owner {
            find_token_ct(&inner.db.sessions, &target_hash).map(|s| s.device_id.clone())
        } else {
            None
        };
        let before = inner.db.sessions.len();
        inner
            .db
            .sessions
            .retain(|s| !ct_eq(s.token_hash.as_bytes(), target_hash.as_bytes()));
        let removed = inner.db.sessions.len() != before;
        if let Some(ref dev_id) = owner_id {
            revoke_device_in_db(&mut inner.db, dev_id, now_ms, "logout");
            cancel_device_handles(&mut inner, dev_id);
        }
        if let Some((_, tok)) = inner.session_cancels.remove(&target_hash) {
            tok.cancel();
        }
        if removed || owner_id.is_some() {
            inner.db.revocation_gen = inner.db.revocation_gen.saturating_add(1);
            let db_gen = inner.db.revocation_gen;
            self.bump_revocation_gen(db_gen, true);
            self.persist_locked(&mut inner, now_ms)?;
        }
        Ok(removed)
    }

    pub(crate) fn record_tailscale_login(&self, device_id: &str, login: String) {
        self.lock_inner()
            .tailscale_login_mem
            .insert(device_id.to_string(), login);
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
                    tailscale_login: inner
                        .tailscale_login_mem
                        .get(&d.device_id)
                        .cloned()
                        .or_else(|| d.tailscale_login.clone()),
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

    /// Immediately revokes `device_id`, invalidating its refresh token, access tokens,
    /// grace cache, and session/device cookies, and cancelling any open SSE streams.
    pub fn revoke_device(&self, device_id: &str) -> Result<RevokeOutcome, DeviceAuthError> {
        self.revoke_device_at(device_id, epoch_now_ms())
    }

    pub fn revoke_device_at(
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

    /// Immediately revokes every active paired device, returning the count newly revoked.
    pub fn revoke_all_devices(&self) -> Result<usize, DeviceAuthError> {
        let now_ms = epoch_now_ms();
        let mut inner = self.lock_inner();
        let _flock = self.reload_under_exclusive_lock(&mut inner, now_ms)?;
        let ids: Vec<String> = inner
            .db
            .devices
            .iter()
            .filter(|d| d.revoked_at_ms.is_none())
            .map(|d| d.device_id.clone())
            .collect();
        let mut count = 0usize;
        for id in &ids {
            if revoke_device_in_db(&mut inner.db, id, now_ms, "revoked") == Some(false) {
                count += 1;
            }
            cancel_device_handles(&mut inner, id);
        }
        if count > 0 {
            let db_gen = inner.db.revocation_gen;
            self.bump_revocation_gen(db_gen, true);
            self.persist_locked(&mut inner, now_ms)?;
        }
        Ok(count)
    }

    /// Immediately revokes every active paired device belonging to `principal`
    /// (and any `agent:<id>--*` owned by `human:<id>`), burns matching active
    /// pairing codes, and expires/clears any matching active cloud bootstrap
    /// offer, returning the count of newly revoked devices.
    pub fn revoke_devices_for_principal(&self, principal: &str) -> Result<usize, DeviceAuthError> {
        let target = principal.trim();
        if target.is_empty() {
            return Ok(0);
        }
        let agent_prefix = target
            .strip_prefix("human:")
            .map(|bare| format!("agent:{bare}--"));
        let matches_target = |candidate: &str| {
            candidate == target
                || agent_prefix
                    .as_deref()
                    .is_some_and(|pfx| candidate.starts_with(pfx))
        };
        let now_ms = self.now_ms();
        let mut inner = self.lock_inner();
        let _flock = self.reload_under_exclusive_lock(&mut inner, now_ms)?;
        let ids: Vec<String> = inner
            .db
            .devices
            .iter()
            .filter(|d| d.revoked_at_ms.is_none() && matches_target(&d.principal))
            .map(|d| d.device_id.clone())
            .collect();
        let mut count = 0usize;
        for id in &ids {
            if revoke_device_in_db(&mut inner.db, id, now_ms, "member_revoked") == Some(false) {
                count += 1;
            }
            cancel_device_handles(&mut inner, id);
        }
        let mut offers_burned = false;
        for rec in &mut inner.db.pairings {
            if rec.is_active(now_ms) && matches_target(&rec.principal) {
                rec.burned_at_ms = Some(now_ms);
                offers_burned = true;
            }
        }
        if let Some(offer) = inner.db.cloud_bootstrap.as_mut() {
            if offer.state == CloudBootstrapState::Active && matches_target(&offer.principal) {
                offer.state = CloudBootstrapState::Expired;
                offer.clear_secret_slot();
                offers_burned = true;
            }
        }
        if count > 0 {
            let db_gen = inner.db.revocation_gen;
            self.bump_revocation_gen(db_gen, true);
        }
        if count > 0 || offers_burned {
            self.persist_locked(&mut inner, now_ms)?;
        }
        Ok(count)
    }

    pub(crate) fn authenticate_access_token(&self, raw_token: &str) -> Option<DeviceAuthContext> {
        self.authenticate_token_at(raw_token, DOMAIN_ACCESS, false, self.now_ms())
    }

    pub(crate) fn authenticate_session_token(&self, raw_session: &str) -> Option<DeviceAuthContext> {
        self.authenticate_token_at(raw_session, DOMAIN_SESSION, true, self.now_ms())
    }

    pub(crate) fn authenticate_web_device_token(&self, raw_token: &str) -> Option<DeviceAuthContext> {
        self.authenticate_token_at(raw_token, DOMAIN_WEB_DEVICE, true, self.now_ms())
    }

    /// Durably ends the lost-response retry allowance once the client uses the
    /// rotated access token, so any later replay of the old token revokes the
    /// device. Writes at most once per rotation and fails closed.
    fn confirm_rotation(
        &self,
        inner: &mut StoreInner,
        device_id: &str,
        access_hash: &str,
        now_ms: i64,
    ) -> Result<(), DeviceAuthError> {
        let pending = |db: &DeviceDb| {
            db.devices
                .iter()
                .any(|d| d.device_id == device_id && d.unconfirmed_predecessor_hash.is_some())
        };
        if !pending(&inner.db) {
            return Ok(());
        }
        let _flock = self.reload_under_exclusive_lock(inner, now_ms)?;
        if !find_token_ct(&inner.db.access_tokens, access_hash)
            .is_some_and(|t| t.device_id == device_id && now_ms < t.expires_at_ms)
        {
            return Err(DeviceAuthError::Unauthorized("access token superseded"));
        }
        if !pending(&inner.db) {
            return Ok(());
        }
        for dev in &mut inner.db.devices {
            if dev.device_id == device_id {
                dev.unconfirmed_predecessor_hash = None;
            }
        }
        self.persist_locked(inner, now_ms)
    }

    fn authenticate_token_at(
        &self,
        raw_token: &str,
        domain: &[u8],
        is_session: bool,
        now_ms: i64,
    ) -> Option<DeviceAuthContext> {
        if !is_valid_opaque_token(raw_token) {
            return None;
        }
        let target_hash = hash_domain(domain, raw_token.as_bytes());
        let mut inner = self.lock_inner();
        if self.sync_from_disk_locked(&mut inner, now_ms).is_err() {
            return None;
        }
        let (device_id, expires_at_ms) = {
            let records = if is_session {
                &inner.db.sessions
            } else {
                &inner.db.access_tokens
            };
            let tok = find_token_ct(records, &target_hash)?;
            if now_ms >= tok.expires_at_ms {
                return None;
            }
            (tok.device_id.clone(), tok.expires_at_ms)
        };
        // Only a bearer token proves the rotated pair arrived: session cookies
        // can predate the rotation.
        if !is_session
            && self
                .confirm_rotation(&mut inner, &device_id, &target_hash, now_ms)
                .is_err()
        {
            return None;
        }
        let (principal, scopes, dev_gen, is_external_sso) = {
            let dev = inner.db.devices.iter().find(|d| d.device_id == device_id)?;
            if dev.revoked_at_ms.is_some() || now_ms >= dev.refresh_expires_at_ms {
                return None;
            }
            (
                dev.principal.clone(),
                dev.scopes.clone(),
                dev.revocation_gen,
                dev.is_external_sso,
            )
        };
        inner.last_seen_mem.insert(device_id.clone(), now_ms);
        inner
            .device_cancels
            .entry(device_id.clone())
            .or_insert_with(|| (dev_gen, CancellationToken::new()));
        let (via, session_hash) = if is_session {
            inner
                .session_cancels
                .entry(target_hash.clone())
                .or_insert_with(|| (device_id.clone(), CancellationToken::new()));
            (AuthTransport::Cookie, Some(target_hash))
        } else {
            (AuthTransport::Bearer, None)
        };
        Some(DeviceAuthContext {
            device_id,
            principal,
            scopes,
            via,
            expires_at_ms,
            session_hash,
            is_external_sso,
        })
    }

    fn is_auth_valid_in_db(db: &DeviceDb, device_id: &str, session_hash: Option<&str>, now_ms: i64) -> bool {
        let Some(dev) = db.devices.iter().find(|d| d.device_id == device_id) else {
            return false;
        };
        if dev.revoked_at_ms.is_some() || now_ms >= dev.refresh_expires_at_ms {
            return false;
        }
        if let Some(sh) = session_hash {
            return find_token_ct(&db.sessions, sh).is_some_and(|s| now_ms < s.expires_at_ms);
        }
        true
    }

    fn is_identity_active(&self, identity: &AuthenticatedIdentity) -> bool {
        let now_ms = self.now_ms();
        if identity.is_expired_at(now_ms) {
            return false;
        }
        let Some(device_id) = identity.device_id.as_deref() else {
            return false;
        };
        let mut inner = self.lock_inner();
        if self.sync_from_disk_locked(&mut inner, now_ms).is_err() {
            return false;
        }
        Self::is_auth_valid_in_db(
            &inner.db,
            device_id,
            identity.session_id.as_deref(),
            now_ms,
        )
    }

    fn to_authenticated_identity(ctx: DeviceAuthContext) -> Result<AuthenticatedIdentity, AuthError> {
        let principal = Principal::parse(&ctx.principal).map_err(|_| AuthError::Forbidden)?;
        let device_scope = ctx
            .scopes
            .first()
            .copied()
            .unwrap_or(DeviceScope::ReadOnly);
        let scope = device_scope.into_auth_scope(&principal);
        let mut id = AuthenticatedIdentity::new(principal, scope, ctx.via);
        id.device_id = Some(ctx.device_id);
        id.session_id = ctx.session_hash;
        id.expires_at_ms = Some(ctx.expires_at_ms);
        id.device_scope = Some(device_scope);
        id.is_external_sso = ctx.is_external_sso;
        id.from_device_auth = true;
        Ok(id)
    }
}

#[async_trait]
impl AuthBackend for DeviceAuthStore {
    fn instance_id(&self) -> &str {
        &self.state.instance_id
    }

    fn auth_modes(&self) -> Vec<&'static str> {
        vec!["device_pair", "bearer_token", "cookie"]
    }

    fn capabilities(&self) -> Vec<&'static str> {
        vec!["auth.device_tokens", "auth.session_bridge"]
    }

    async fn authenticate(
        &self,
        credential: &AuthCredential,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        let store = self.clone();
        let cred = credential.clone();
        let ctx_opt = tokio::task::spawn_blocking(move || match &cred {
            AuthCredential::Bearer(tok) => store.authenticate_access_token(tok),
            AuthCredential::SessionCookie(tok) => store.authenticate_session_token(tok),
            AuthCredential::DeviceCookie(tok) => store.authenticate_web_device_token(tok),
        })
        .await
        .map_err(|e| AuthError::Internal(e.to_string()))?;
        let Some(ctx) = ctx_opt else {
            return Err(AuthError::InvalidCredential);
        };
        Self::to_authenticated_identity(ctx)
    }

    async fn is_active(&self, identity: &AuthenticatedIdentity) -> Result<bool, AuthError> {
        let store = self.clone();
        let id = identity.clone();
        tokio::task::spawn_blocking(move || store.is_identity_active(&id))
            .await
            .map_err(|e| AuthError::Internal(e.to_string()))
    }

    fn revocation_token(&self, identity: &AuthenticatedIdentity) -> Option<CancellationToken> {
        let inner = self.lock_inner();
        if let Some(sh) = identity.session_id.as_deref() {
            if let Some((_, tok)) = inner.session_cancels.get(sh) {
                return Some(tok.clone());
            }
        }
        identity
            .device_id
            .as_deref()
            .and_then(|did| inner.device_cancels.get(did))
            .map(|(_, tok)| tok.clone())
    }
}
