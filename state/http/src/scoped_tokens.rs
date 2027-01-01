//! Store-isolated scoped tokens (`15 m` `store_uid`-pinned access tokens,
//! `store_members`-checked refresh rotation, attenuated `agent:<me>--*` child
//! tokens, single-wake single-use owner `Directive` tokens, and `<= 2 s`
//! member/family revocation), plus `auth_dir` boundary verification.

mod revocation;

pub(crate) use revocation::{
    full_store_members_table_spec, handle_revoke_member, node_has_revocation_tag,
    parse_member_status, read_live_node, require_active_owner_or_admin,
    sync_revoked_members_after_commit, visit_store_members_pages, STORE_MEMBERS_PAGE_SIZE,
};

use crate::auth::{
    ct_eq, is_hex128, is_multi_user_store_meta, lookup_store_member_row,
    principal_node_revoked_reason, require_principal_or_rostered_default, AuthBackend, AuthContext,
    AuthCredential, AuthError, AuthScope,
    AuthTransport, AuthenticatedIdentity, Principal, NOT_ACTIVE_MEMBER_REASON,
};
use crate::config::ApiError;
use crate::device_auth::{
    enforce_mode_0600, hash_domain, is_valid_b64url_fixed, mint_b64url, mint_prefixed_id,
    open_lock_file, remaining_secs, verify_auth_dir, DeviceScope, MAX_DB_BYTES,
    OPAQUE_TOKEN_B64_LEN, OPAQUE_TOKEN_BYTES,
};
use crate::handlers::{extract_json, json_no_store};
use crate::server::{run_blocking, AppState};
use crate::tailscale::role_to_device_scope;
use async_trait::async_trait;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Extension, Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    epoch_now_ms, is_human_principal, validate_multi_user_principal, StoreBackend, StoreRead,
    StoreReadResult,
};
use impromptu_store::backend::store_members_is_populated;
use impromptu_store::policy::{
    owned_agent_namespace_owner, parse_owned_agent_id, validate_member_id, OWNER_HANDLE_DELIM,
};
use impromptu_store::{ClockFn, Store};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

pub const STORE_UID_HEADER: &str = "x-imp-store-uid";
pub const DIRECTIVE_TOKEN_HEADER: &str = "x-imp-directive-token";
pub const EFFECTIVE_PROVENANCE_HEADER: &str = "x-imp-effective-provenance";

pub const SCOPED_TOKENS_DB_FILENAME: &str = "scoped_tokens.db";
const SCOPED_TOKENS_LOCK_FILENAME: &str = ".scoped_tokens.db.lock";
const SCOPED_DB_SCHEMA_VERSION: u32 = 1;

pub const DEFAULT_SCOPED_ACCESS_TTL_SECS: u64 = 900;
pub const MAX_SCOPED_ACCESS_TTL_SECS: u64 = 900;
pub const DEFAULT_SCOPED_REFRESH_TTL_SECS: u64 = 2_592_000;
pub const DEFAULT_DIRECTIVE_TOKEN_TTL_SECS: u64 = 300;
pub const MAX_DIRECTIVE_TOKEN_TTL_SECS: u64 = 900;

const MAX_FAMILIES: usize = 1_024;
const MAX_ACCESS_TOKENS: usize = 4_096;
const MAX_DIRECTIVE_TOKENS: usize = 2_048;
const MAX_WT1_REPLAY_ENTRIES: usize = 2_048;
const MAX_CHILD_AGENT_PRINCIPAL_LEN: usize = 50;

pub(crate) const SCOPED_ACCESS_PREFIX: &str = "imps1.";
pub(crate) const SCOPED_CHILD_PREFIX: &str = "impc1.";
pub(crate) const SCOPED_REFRESH_PREFIX: &str = "impr1.";
pub(crate) const SCOPED_DIRECTIVE_PREFIX: &str = "impd1.";
pub(crate) const INVITE_TOKEN_PREFIX: &str = "impi1.";

const DOMAIN_SCOPED_ACCESS: &[u8] = b"imp-scoped-access-v1:";
const DOMAIN_SCOPED_CHILD: &[u8] = b"imp-scoped-child-v1:";
const DOMAIN_SCOPED_REFRESH: &[u8] = b"imp-scoped-refresh-v1:";
const DOMAIN_SCOPED_DIRECTIVE: &[u8] = b"imp-scoped-directive-v1:";
const DOMAIN_WT1_REPLAY: &[u8] = b"imp-scoped-wt1-replay-v1:";

/// Extracts an optional single-valued ASCII header, failing closed on duplicates.
pub(crate) fn single_header_str(headers: &HeaderMap, name: &str) -> Result<Option<String>, ApiError> {
    let mut vals = headers.get_all(name).iter();
    let Some(first) = vals.next() else {
        return Ok(None);
    };
    if vals.next().is_some() {
        return Err(ApiError::forbidden_reason("multiple header values"));
    }
    let raw = first
        .to_str()
        .map_err(|_| ApiError::forbidden_reason("invalid header value"))?
        .trim();
    if raw.is_empty() {
        return Ok(None);
    }
    Ok(Some(raw.to_string()))
}

/// Validates an optional `X-Imp-Store-Uid` header against `expected_uid`, failing
/// closed with `403 Forbidden` on malformed, duplicate, or mismatched values.
pub(crate) fn check_store_uid_header(
    headers: &HeaderMap,
    expected_uid: &str,
) -> Result<(), ApiError> {
    let mut vals = headers.get_all(STORE_UID_HEADER).iter();
    let Some(first) = vals.next() else {
        return Ok(());
    };
    if vals.next().is_some() {
        return Err(ApiError::forbidden_reason("multiple x-imp-store-uid headers"));
    }
    let raw = first
        .to_str()
        .map_err(|_| ApiError::forbidden_reason("invalid x-imp-store-uid header"))?
        .trim();
    if raw.is_empty() || !ct_eq(raw.as_bytes(), expected_uid.as_bytes()) {
        return Err(ApiError::forbidden_reason("store_uid mismatch"));
    }
    Ok(())
}

/// Reads the live `store_uid` from `store.sync_meta()` and validates the optional
/// `X-Imp-Store-Uid` header (and optional request-body `store_uid`) against it.
pub(crate) fn resolve_checked_store_uid(
    store: &Store,
    headers: &HeaderMap,
    expected_uid: Option<&str>,
) -> Result<String, ApiError> {
    let live_uid = store
        .sync_meta()
        .map_err(|_| ApiError::internal())?
        .store_uid;
    check_store_uid_header(headers, &live_uid)?;
    if let Some(uid) = expected_uid {
        if uid.trim() != live_uid {
            return Err(ApiError::forbidden_reason("store_uid mismatch"));
        }
    }
    Ok(live_uid)
}

/// Validates a canonical multi-user `human:<id>` principal and enforces
/// `validate_member_id` grammar on its bare `<id>` (rejecting reserved tokens,
/// `--`, uppercase, and IDs over 24 bytes).
pub(crate) fn validate_human_member_principal(
    field: &str,
    raw: &str,
    non_human_err: impl FnOnce() -> ApiError,
) -> Result<String, ApiError> {
    let canon = validate_multi_user_principal(field, raw)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    if !is_human_principal(&canon) {
        return Err(non_human_err());
    }
    let bare = canon.strip_prefix("human:").ok_or_else(ApiError::internal)?;
    validate_member_id(bare).map_err(ApiError::bad_request)?;
    Ok(canon)
}

/// Parses `<prefix><store_uid>.<opaque>` and validates `<store_uid>` (32 lowercase
/// hex) + `<opaque>` (32-byte URL-safe base64).
pub(crate) fn parse_uid_bound_token<'a>(raw: &'a str, prefix: &str) -> Option<(&'a str, &'a str)> {
    let rest = raw.trim().strip_prefix(prefix)?;
    let (uid, secret) = rest.split_once('.')?;
    if !is_hex128(uid) || !is_valid_b64url_fixed(secret, OPAQUE_TOKEN_B64_LEN, OPAQUE_TOKEN_BYTES) {
        return None;
    }
    Some((uid, secret))
}

/// Access mode bound to a scoped human or attenuated `agent:<owner>--*` token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenAccessMode {
    Rw,
    Ro,
}

impl TokenAccessMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rw => "rw",
            Self::Ro => "ro",
        }
    }

    pub fn min(self, other: Self) -> Self {
        match (self, other) {
            (Self::Ro, _) | (_, Self::Ro) => Self::Ro,
            (Self::Rw, Self::Rw) => Self::Rw,
        }
    }
}

/// Configuration for [`ScopedTokenStore`] TTL bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedTokenConfig {
    pub default_access_ttl_secs: u64,
    pub max_access_ttl_secs: u64,
    pub refresh_ttl_secs: u64,
    pub directive_ttl_secs: u64,
}

impl Default for ScopedTokenConfig {
    fn default() -> Self {
        Self {
            default_access_ttl_secs: DEFAULT_SCOPED_ACCESS_TTL_SECS,
            max_access_ttl_secs: MAX_SCOPED_ACCESS_TTL_SECS,
            refresh_ttl_secs: DEFAULT_SCOPED_REFRESH_TTL_SECS,
            directive_ttl_secs: DEFAULT_DIRECTIVE_TOKEN_TTL_SECS,
        }
    }
}

impl ScopedTokenConfig {
    pub fn validated(&self) -> Result<Self, String> {
        if self.max_access_ttl_secs == 0 || self.max_access_ttl_secs > MAX_SCOPED_ACCESS_TTL_SECS {
            return Err(format!(
                "max_access_ttl_secs must be in 1..={MAX_SCOPED_ACCESS_TTL_SECS}"
            ));
        }
        if self.default_access_ttl_secs == 0
            || self.default_access_ttl_secs > self.max_access_ttl_secs
        {
            return Err(format!(
                "default_access_ttl_secs must be in 1..={}",
                self.max_access_ttl_secs
            ));
        }
        if self.refresh_ttl_secs == 0 {
            return Err("refresh_ttl_secs must be >= 1".into());
        }
        if self.directive_ttl_secs == 0 || self.directive_ttl_secs > MAX_DIRECTIVE_TOKEN_TTL_SECS {
            return Err(format!(
                "directive_ttl_secs must be in 1..={MAX_DIRECTIVE_TOKEN_TTL_SECS}"
            ));
        }
        Ok(self.clone())
    }

    pub(crate) fn effective_access_ttl(&self, requested: Option<u64>) -> Result<u64, ApiError> {
        let ttl = requested.unwrap_or(self.default_access_ttl_secs);
        if ttl == 0 {
            return Err(ApiError::bad_request("ttl_secs must be >= 1"));
        }
        Ok(ttl.min(self.max_access_ttl_secs))
    }

    fn effective_directive_ttl(&self, requested: Option<u64>) -> Result<u64, ApiError> {
        let ttl = requested.unwrap_or(self.directive_ttl_secs);
        if ttl == 0 {
            return Err(ApiError::bad_request("ttl_secs must be >= 1"));
        }
        Ok(ttl.min(MAX_DIRECTIVE_TOKEN_TTL_SECS))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ScopedTokenKind {
    HumanAccess,
    ChildAgentAccess,
}

#[derive(Clone, Serialize, Deserialize)]
struct TokenFamilyRecord {
    family_id: String,
    store_uid: String,
    member_principal: String,
    role: String,
    mode: TokenAccessMode,
    token_epoch: u64,
    refresh_token_hash: String,
    #[serde(default)]
    retired_refresh_hashes: Vec<String>,
    refresh_expires_at_ms: i64,
    created_at_ms: i64,
    revoked_at_ms: Option<i64>,
    revoke_reason: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct AccessTokenRecord {
    token_id: String,
    family_id: String,
    parent_token_id: Option<String>,
    store_uid: String,
    kind: ScopedTokenKind,
    principal: String,
    controller: Option<String>,
    mode: TokenAccessMode,
    token_epoch: u64,
    token_hash: String,
    created_at_ms: i64,
    expires_at_ms: i64,
    revoked_at_ms: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize)]
struct DirectiveTokenRecord {
    directive_id: String,
    store_uid: String,
    agent_principal: String,
    initiating_principal: String,
    event_seq: Option<u64>,
    token_epoch: u64,
    token_hash: String,
    created_at_ms: i64,
    expires_at_ms: i64,
    consumed_at_ms: Option<i64>,
    revoked_at_ms: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Wt1ReplayEntry {
    hash: String,
    expires_at_ms: i64,
}

#[derive(Clone, Serialize, Deserialize)]
struct ScopedTokenDb {
    version: u32,
    store_uid: String,
    #[serde(default)]
    member_epochs: BTreeMap<String, u64>,
    #[serde(default)]
    families: Vec<TokenFamilyRecord>,
    #[serde(default)]
    access_tokens: Vec<AccessTokenRecord>,
    #[serde(default)]
    directive_tokens: Vec<DirectiveTokenRecord>,
    #[serde(default)]
    consumed_wt1: Vec<Wt1ReplayEntry>,
}

impl ScopedTokenDb {
    fn new(store_uid: String) -> Self {
        Self {
            version: SCOPED_DB_SCHEMA_VERSION,
            store_uid,
            member_epochs: BTreeMap::new(),
            families: Vec::new(),
            access_tokens: Vec::new(),
            directive_tokens: Vec::new(),
            consumed_wt1: Vec::new(),
        }
    }
}

/// Output returned when minting or refreshing a `store_uid`-pinned member token pair.
#[derive(Clone, Serialize, Deserialize)]
pub struct ScopedTokenPairOutput {
    pub ok: bool,
    pub token_type: String,
    pub store_uid: String,
    pub principal: String,
    pub role: String,
    pub mode: TokenAccessMode,
    pub token_id: String,
    pub family_id: String,
    pub token_epoch: u64,
    pub access_token: String,
    pub access_expires_in: u64,
    pub access_expires_at_ms: i64,
    pub refresh_token: String,
    pub refresh_expires_in: u64,
    pub refresh_expires_at_ms: i64,
}

impl fmt::Debug for ScopedTokenPairOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopedTokenPairOutput")
            .field("store_uid", &self.store_uid)
            .field("principal", &self.principal)
            .field("role", &self.role)
            .field("mode", &self.mode)
            .field("token_id", &self.token_id)
            .field("family_id", &self.family_id)
            .field("token_epoch", &self.token_epoch)
            .finish_non_exhaustive()
    }
}

/// Output returned when minting an attenuated `agent:<me>--*` child token.
#[derive(Clone, Serialize, Deserialize)]
pub struct ChildTokenOutput {
    pub ok: bool,
    pub token_type: String,
    pub store_uid: String,
    pub principal: String,
    pub controller: String,
    pub mode: TokenAccessMode,
    pub token_id: String,
    pub family_id: String,
    pub parent_token_id: Option<String>,
    pub token_epoch: u64,
    pub access_token: String,
    pub expires_in: u64,
    pub expires_at_ms: i64,
}

impl fmt::Debug for ChildTokenOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildTokenOutput")
            .field("store_uid", &self.store_uid)
            .field("principal", &self.principal)
            .field("controller", &self.controller)
            .field("mode", &self.mode)
            .field("token_id", &self.token_id)
            .field("token_epoch", &self.token_epoch)
            .finish_non_exhaustive()
    }
}

/// Output returned when minting a single-wake, single-use owner `Directive` token.
#[derive(Clone, Serialize, Deserialize)]
pub struct DirectiveTokenOutput {
    pub ok: bool,
    pub directive_id: String,
    pub store_uid: String,
    pub agent_principal: String,
    pub initiating_principal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_seq: Option<u64>,
    pub token_epoch: u64,
    pub directive_token: String,
    pub expires_in: u64,
    pub expires_at_ms: i64,
}

impl fmt::Debug for DirectiveTokenOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectiveTokenOutput")
            .field("directive_id", &self.directive_id)
            .field("store_uid", &self.store_uid)
            .field("agent_principal", &self.agent_principal)
            .field("initiating_principal", &self.initiating_principal)
            .field("event_seq", &self.event_seq)
            .finish_non_exhaustive()
    }
}

/// Output returned by `POST /api/v1/members/{principal}/revoke`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevokeMemberOutput {
    pub ok: bool,
    pub store_uid: String,
    pub principal: String,
    pub revoked: bool,
    pub token_epoch: u64,
    pub revoked_families: usize,
    pub revoked_tokens: usize,
    pub revoked_devices: usize,
}

struct ScopedDiskBackend {
    auth_dir: PathBuf,
    db_path: PathBuf,
    lock_path: PathBuf,
}

struct ScopedInner {
    db: ScopedTokenDb,
    member_cancels: HashMap<String, CancellationToken>,
    family_cancels: HashMap<String, CancellationToken>,
    token_cancels: HashMap<String, CancellationToken>,
}

struct ScopedTokenStoreInner {
    instance_id: String,
    store_uid: String,
    config: ScopedTokenConfig,
    clock: ClockFn,
    disk: Option<ScopedDiskBackend>,
    state: Mutex<ScopedInner>,
}

/// Store-isolated, digest-only scoped token registry managing `15 m` `store_uid`-pinned
/// access tokens, rotating refresh tokens, attenuated `agent:<me>--*` child tokens,
/// single-wake single-use owner `Directive` tokens, and `<= 2 s` revocation.
#[derive(Clone)]
pub struct ScopedTokenStore {
    inner: Arc<ScopedTokenStoreInner>,
}

impl fmt::Debug for ScopedTokenStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopedTokenStore")
            .field("instance_id", &self.inner.instance_id)
            .field("store_uid", &self.inner.store_uid)
            .finish_non_exhaustive()
    }
}

fn read_scoped_db_file(db_path: &Path) -> Result<ScopedTokenDb, String> {
    let meta = match std::fs::symlink_metadata(db_path) {
        Ok(m) => m,
        Err(e) => return Err(format!("failed to inspect scoped_tokens.db: {e}")),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err("refusing non-regular or symlinked scoped_tokens.db".into());
    }
    if meta.len() > MAX_DB_BYTES {
        return Err("scoped_tokens.db exceeds maximum size".into());
    }
    enforce_mode_0600(db_path, &meta)?;
    let raw = std::fs::read(db_path)
        .map_err(|e| format!("failed to read scoped_tokens.db '{}': {e}", db_path.display()))?;
    if raw.len() as u64 > MAX_DB_BYTES {
        return Err("scoped_tokens.db exceeds maximum size".into());
    }
    let db: ScopedTokenDb =
        serde_json::from_slice(&raw).map_err(|_| "corrupt scoped_tokens.db".to_string())?;
    if db.version != SCOPED_DB_SCHEMA_VERSION {
        return Err(format!(
            "unsupported scoped_tokens.db version {} (expected {SCOPED_DB_SCHEMA_VERSION})",
            db.version
        ));
    }
    if !is_hex128(&db.store_uid) {
        return Err("corrupt scoped_tokens.db store_uid".into());
    }
    Ok(db)
}

fn write_scoped_db_atomic(
    auth_dir: &Path,
    db_path: &Path,
    db: &ScopedTokenDb,
) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(db_path) {
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err("refusing non-regular or symlinked scoped_tokens.db".into());
        }
        enforce_mode_0600(db_path, &meta)?;
    }
    let encoded = serde_json::to_vec(db).map_err(|e| format!("serialize scoped_tokens.db: {e}"))?;
    if encoded.len() as u64 > MAX_DB_BYTES {
        return Err("scoped_tokens.db payload exceeds maximum size".into());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(auth_dir)
        .map_err(|e| format!("failed to create temp scoped_tokens.db: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("failed to set 0600 on scoped_tokens.db: {e}"))?;
    }
    tmp.write_all(&encoded)
        .and_then(|()| tmp.write_all(b"\n"))
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| format!("failed to write temp scoped_tokens.db: {e}"))?;
    let persisted = tmp
        .persist(db_path)
        .map_err(|pe| format!("failed to persist scoped_tokens.db: {}", pe.error))?;
    let meta = persisted
        .metadata()
        .map_err(|e| format!("failed to stat scoped_tokens.db: {e}"))?;
    enforce_mode_0600(db_path, &meta)?;
    if let Ok(dir_file) = File::open(auth_dir) {
        let _ = dir_file.sync_all();
    }
    Ok(())
}

fn prune_scoped_db(db: &mut ScopedTokenDb, now_ms: i64) {
    db.consumed_wt1.retain(|e| now_ms < e.expires_at_ms);
    if db.consumed_wt1.len() > MAX_WT1_REPLAY_ENTRIES {
        let excess = db.consumed_wt1.len() - MAX_WT1_REPLAY_ENTRIES;
        db.consumed_wt1.drain(0..excess);
    }
    db.directive_tokens.retain(|d| {
        (d.revoked_at_ms.is_none() && d.consumed_at_ms.is_none() && now_ms < d.expires_at_ms)
            || now_ms.saturating_sub(d.expires_at_ms) < 300_000
    });
    if db.directive_tokens.len() > MAX_DIRECTIVE_TOKENS {
        let excess = db.directive_tokens.len() - MAX_DIRECTIVE_TOKENS;
        db.directive_tokens.drain(0..excess);
    }
    let active_families: HashSet<(&str, &str)> = db
        .families
        .iter()
        .filter(|f| f.revoked_at_ms.is_none() && now_ms < f.refresh_expires_at_ms)
        .map(|f| (f.store_uid.as_str(), f.family_id.as_str()))
        .collect();
    db.access_tokens.retain(|t| {
        (t.revoked_at_ms.is_none()
            && now_ms < t.expires_at_ms
            && active_families.contains(&(t.store_uid.as_str(), t.family_id.as_str())))
            || now_ms.saturating_sub(t.expires_at_ms) < 300_000
    });
    if db.access_tokens.len() > MAX_ACCESS_TOKENS {
        let excess = db.access_tokens.len() - MAX_ACCESS_TOKENS;
        db.access_tokens.drain(0..excess);
    }
    if db.families.len() > MAX_FAMILIES {
        let excess = db.families.len() - MAX_FAMILIES;
        db.families.drain(0..excess);
    }
}

fn epoch_key(store_uid: &str, member: &str) -> String {
    format!("{store_uid}|{member}")
}

fn current_epoch(db: &ScopedTokenDb, store_uid: &str, member: &str) -> u64 {
    db.member_epochs
        .get(&epoch_key(store_uid, member))
        .copied()
        .unwrap_or(1)
}

pub(crate) fn parse_member_role(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "owner" => Some("owner"),
        "admin" => Some("admin"),
        "member" => Some("member"),
        "guest" => Some("guest"),
        _ => None,
    }
}

fn min_member_role(a: &str, b: &str) -> Result<&'static str, ApiError> {
    let rank = |raw: &str| {
        let norm = parse_member_role(raw)?;
        let ord = match norm {
            "guest" => 0u8,
            "member" => 1u8,
            "admin" => 2u8,
            "owner" => 3u8,
            _ => return None,
        };
        Some((ord, norm))
    };
    let (Some((ra, na)), Some((rb, nb))) = (rank(a), rank(b)) else {
        return Err(ApiError::forbidden_reason("invalid store_members role"));
    };
    Ok(if ra <= rb { na } else { nb })
}

fn is_unrestricted_owner(auth: &AuthContext) -> bool {
    auth.require_owner().is_ok() && !auth.identity.has_peer_or_ro_ceiling()
}

fn role_permits_child_agent(role: &str) -> bool {
    matches!(parse_member_role(role), Some("owner" | "admin" | "member"))
}

fn role_mode_ceiling(role: &str) -> Result<TokenAccessMode, ApiError> {
    match parse_member_role(role) {
        Some("owner" | "admin" | "member") => Ok(TokenAccessMode::Rw),
        Some("guest") => Ok(TokenAccessMode::Ro),
        _ => Err(ApiError::forbidden_reason("invalid store_members role")),
    }
}

fn auth_scope_for_token(
    kind: ScopedTokenKind,
    role: &str,
    mode: TokenAccessMode,
) -> Result<AuthScope, AuthError> {
    let norm_role = parse_member_role(role).ok_or(AuthError::Forbidden)?;
    if kind == ScopedTokenKind::ChildAgentAccess && !role_permits_child_agent(norm_role) {
        return Err(AuthError::Forbidden);
    }
    let ceiling = role_mode_ceiling(norm_role).map_err(|_| AuthError::Forbidden)?;
    if mode.min(ceiling) == TokenAccessMode::Ro {
        return Ok(AuthScope::ReadOnly);
    }
    match (kind, norm_role) {
        (ScopedTokenKind::HumanAccess, "owner") => Ok(AuthScope::Owner),
        (ScopedTokenKind::HumanAccess, "admin" | "member") => Ok(AuthScope::Peer),
        (ScopedTokenKind::ChildAgentAccess, "owner" | "admin" | "member") => Ok(AuthScope::Peer),
        _ => Err(AuthError::Forbidden),
    }
}

const MULTI_USER_PRINCIPAL_DENIED: &str = "principal is not permitted in MultiUser mode";

fn require_multi_user_principal(field: &str, raw: &str) -> Result<String, ApiError> {
    validate_multi_user_principal(field, raw)
        .map_err(|_| ApiError::forbidden_reason(MULTI_USER_PRINCIPAL_DENIED))
}

fn require_unrevoked_principal(
    backend: &dyn StoreBackend,
    principal: &Principal,
) -> Result<(), ApiError> {
    if let Some(reason) = principal_node_revoked_reason(backend, principal)? {
        return Err(ApiError::forbidden_reason(reason));
    }
    Ok(())
}

fn require_active_owned_agent_controller(
    backend: &dyn StoreBackend,
    agent_principal: &str,
) -> Result<(), ApiError> {
    let Some(ctrl) = owned_agent_namespace_owner(agent_principal) else {
        return Ok(());
    };
    require_principal_or_rostered_default(backend, true, "agent controller", &ctrl)?;
    let active_ctrl = lookup_store_member_row(backend, &ctrl)
        .map_err(|_| ApiError::internal())?
        .is_some_and(|(role, status)| status == "active" && role_permits_child_agent(&role));
    if !active_ctrl {
        return Err(ApiError::forbidden_reason(
            "target agent's owner is not an active store member",
        ));
    }
    Ok(())
}

/// Live Store backend, verified `store_uid`, and server-level `MultiUser` flag
/// shared by scoped token mint and directive consumption checks.
#[derive(Clone, Copy)]
pub(crate) struct TokenStoreCtx<'a> {
    pub(crate) backend: &'a dyn StoreBackend,
    pub(crate) live_store_uid: &'a str,
    pub(crate) server_multi_user: bool,
}

impl TokenStoreCtx<'_> {
    fn resolve_tenancy(self) -> Result<(bool, bool), ApiError> {
        let has_members =
            store_members_is_populated(self.backend).map_err(|_| ApiError::internal())?;
        let effective_mu =
            self.server_multi_user || has_members || is_multi_user_store_meta(self.backend)?;
        Ok((has_members, effective_mu))
    }
}

impl ScopedTokenStore {
    pub fn in_memory(
        instance_id: impl Into<String>,
        store_uid: impl Into<String>,
        config: ScopedTokenConfig,
    ) -> Result<Self, String> {
        Self::in_memory_with_clock(instance_id, store_uid, config, Arc::new(epoch_now_ms))
    }

    pub fn in_memory_with_clock(
        instance_id: impl Into<String>,
        store_uid: impl Into<String>,
        config: ScopedTokenConfig,
        clock: ClockFn,
    ) -> Result<Self, String> {
        let uid = store_uid.into().trim().to_string();
        if !is_hex128(&uid) {
            return Err("store_uid must be 32 lowercase hex chars".into());
        }
        let cfg = config.validated()?;
        Ok(Self {
            inner: Arc::new(ScopedTokenStoreInner {
                instance_id: instance_id.into(),
                store_uid: uid.clone(),
                config: cfg,
                clock,
                disk: None,
                state: Mutex::new(ScopedInner {
                    db: ScopedTokenDb::new(uid),
                    member_cancels: HashMap::new(),
                    family_cancels: HashMap::new(),
                    token_cancels: HashMap::new(),
                }),
            }),
        })
    }

    pub fn open(
        auth_dir: &Path,
        instance_id: impl Into<String>,
        store_uid: impl Into<String>,
        config: ScopedTokenConfig,
    ) -> Result<Self, String> {
        Self::open_with_clock(
            auth_dir,
            instance_id,
            store_uid,
            config,
            Arc::new(epoch_now_ms),
        )
    }

    pub fn open_with_clock(
        auth_dir: &Path,
        instance_id: impl Into<String>,
        store_uid: impl Into<String>,
        config: ScopedTokenConfig,
        clock: ClockFn,
    ) -> Result<Self, String> {
        let uid = store_uid.into().trim().to_string();
        if !is_hex128(&uid) {
            return Err("store_uid must be 32 lowercase hex chars".into());
        }
        let cfg = config.validated()?;
        verify_auth_dir(auth_dir)?;
        let db_path = auth_dir.join(SCOPED_TOKENS_DB_FILENAME);
        let lock_path = auth_dir.join(SCOPED_TOKENS_LOCK_FILENAME);
        let _lock = open_lock_file(&lock_path, true)?;
        let db = if db_path.exists() {
            read_scoped_db_file(&db_path)?
        } else {
            let fresh = ScopedTokenDb::new(uid.clone());
            write_scoped_db_atomic(auth_dir, &db_path, &fresh)?;
            fresh
        };
        Ok(Self {
            inner: Arc::new(ScopedTokenStoreInner {
                instance_id: instance_id.into(),
                store_uid: uid,
                config: cfg,
                clock,
                disk: Some(ScopedDiskBackend {
                    auth_dir: auth_dir.to_path_buf(),
                    db_path,
                    lock_path,
                }),
                state: Mutex::new(ScopedInner {
                    db,
                    member_cancels: HashMap::new(),
                    family_cancels: HashMap::new(),
                    token_cancels: HashMap::new(),
                }),
            }),
        })
    }

    pub fn store_uid(&self) -> &str {
        &self.inner.store_uid
    }

    pub fn config(&self) -> &ScopedTokenConfig {
        &self.inner.config
    }

    fn reload_locked(&self, guard: &mut ScopedInner) -> Result<Option<File>, String> {
        let Some(ref disk) = self.inner.disk else {
            return Ok(None);
        };
        let lock = open_lock_file(&disk.lock_path, true)?;
        if disk.db_path.exists() {
            guard.db = read_scoped_db_file(&disk.db_path)?;
        }
        Ok(Some(lock))
    }

    fn persist_locked(&self, guard: &mut ScopedInner, now_ms: i64) -> Result<(), String> {
        prune_scoped_db(&mut guard.db, now_ms);
        if let Some(ref disk) = self.inner.disk {
            write_scoped_db_atomic(&disk.auth_dir, &disk.db_path, &guard.db)?;
        }
        Ok(())
    }

    fn ensure_cancel_token(
        guard: &mut ScopedInner,
        member: &str,
        family_id: &str,
        token_id: &str,
        parent_token_id: Option<&str>,
    ) -> CancellationToken {
        let member_tok = guard
            .member_cancels
            .entry(member.to_string())
            .or_default()
            .clone();
        let fam_tok = guard
            .family_cancels
            .entry(family_id.to_string())
            .or_insert_with(|| member_tok.child_token())
            .clone();
        if let Some(ct) = guard.token_cancels.get(token_id) {
            return ct.clone();
        }
        let parent_tok = parent_token_id
            .and_then(|pid| guard.token_cancels.get(pid).cloned())
            .unwrap_or(fam_tok);
        let child = parent_tok.child_token();
        guard.token_cancels.insert(token_id.to_string(), child.clone());
        child
    }

    /// Issues a `store_uid`-pinned `(access_token, refresh_token)` pair for `principal`.
    pub(crate) fn issue_member_tokens(
        &self,
        principal: &str,
        role: &str,
        requested_mode: TokenAccessMode,
        requested_ttl_secs: Option<u64>,
    ) -> Result<ScopedTokenPairOutput, ApiError> {
        let canon = validate_human_member_principal("member principal", principal, || {
            ApiError::forbidden_reason("member tokens require a canonical human principal")
        })?;
        let norm_role = parse_member_role(role)
            .ok_or_else(|| ApiError::bad_request("invalid store_members role"))?
            .to_string();
        let eff_mode = requested_mode.min(role_mode_ceiling(&norm_role)?);
        let access_ttl = self.inner.config.effective_access_ttl(requested_ttl_secs)?;
        let refresh_ttl = self.inner.config.refresh_ttl_secs;
        let now_ms = (self.inner.clock)();
        let access_exp_ms = now_ms.saturating_add((access_ttl as i64).saturating_mul(1000));
        let refresh_exp_ms = now_ms.saturating_add((refresh_ttl as i64).saturating_mul(1000));

        let family_id = mint_prefixed_id("fam_").map_err(|_| ApiError::internal())?;
        let token_id = mint_prefixed_id("stk_").map_err(|_| ApiError::internal())?;
        let access_secret =
            mint_b64url::<OPAQUE_TOKEN_BYTES>().map_err(|_| ApiError::internal())?;
        let refresh_secret =
            mint_b64url::<OPAQUE_TOKEN_BYTES>().map_err(|_| ApiError::internal())?;
        let access_token = format!("{SCOPED_ACCESS_PREFIX}{}.{access_secret}", self.inner.store_uid);
        let refresh_token =
            format!("{SCOPED_REFRESH_PREFIX}{}.{refresh_secret}", self.inner.store_uid);
        let access_hash = hash_domain(DOMAIN_SCOPED_ACCESS, access_token.as_bytes());
        let refresh_hash = hash_domain(DOMAIN_SCOPED_REFRESH, refresh_token.as_bytes());

        let mut guard = lock_or_recover(&self.inner.state);
        let _flock = self
            .reload_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;
        let epoch = current_epoch(&guard.db, &self.inner.store_uid, &canon);
        guard
            .db
            .member_epochs
            .entry(epoch_key(&self.inner.store_uid, &canon))
            .or_insert(epoch);
        guard.db.families.push(TokenFamilyRecord {
            family_id: family_id.clone(),
            store_uid: self.inner.store_uid.clone(),
            member_principal: canon.clone(),
            role: norm_role.clone(),
            mode: eff_mode,
            token_epoch: epoch,
            refresh_token_hash: refresh_hash,
            retired_refresh_hashes: Vec::new(),
            refresh_expires_at_ms: refresh_exp_ms,
            created_at_ms: now_ms,
            revoked_at_ms: None,
            revoke_reason: None,
        });
        guard.db.access_tokens.push(AccessTokenRecord {
            token_id: token_id.clone(),
            family_id: family_id.clone(),
            parent_token_id: None,
            store_uid: self.inner.store_uid.clone(),
            kind: ScopedTokenKind::HumanAccess,
            principal: canon.clone(),
            controller: None,
            mode: eff_mode,
            token_epoch: epoch,
            token_hash: access_hash,
            created_at_ms: now_ms,
            expires_at_ms: access_exp_ms,
            revoked_at_ms: None,
        });
        Self::ensure_cancel_token(&mut guard, &canon, &family_id, &token_id, None);
        self.persist_locked(&mut guard, now_ms)
            .map_err(|_| ApiError::internal())?;

        Ok(ScopedTokenPairOutput {
            ok: true,
            token_type: "Bearer".to_string(),
            store_uid: self.inner.store_uid.clone(),
            principal: canon,
            role: norm_role,
            mode: eff_mode,
            token_id,
            family_id,
            token_epoch: epoch,
            access_token,
            access_expires_in: access_ttl,
            access_expires_at_ms: access_exp_ms,
            refresh_token,
            refresh_expires_in: refresh_ttl,
            refresh_expires_at_ms: refresh_exp_ms,
        })
    }

    /// Rotates a `store_uid`-pinned refresh token after verifying active `store_members`
    /// status, principal-node revocation, exact `store_uid`, and unrevoked family/`token_epoch`.
    pub(crate) fn refresh_member_tokens(
        &self,
        backend: &dyn StoreBackend,
        live_store_uid: &str,
        raw_refresh_token: &str,
        expected_store_uid: Option<&str>,
        requested_ttl_secs: Option<u64>,
    ) -> Result<ScopedTokenPairOutput, ApiError> {
        if live_store_uid != self.inner.store_uid
            || expected_store_uid.is_some_and(|u| u.trim() != live_store_uid)
        {
            return Err(ApiError::forbidden_reason("store_uid mismatch"));
        }
        let Some((tok_uid, _)) = parse_uid_bound_token(raw_refresh_token, SCOPED_REFRESH_PREFIX)
        else {
            return Err(ApiError::unauthorized("invalid refresh token"));
        };
        if tok_uid != live_store_uid {
            return Err(ApiError::forbidden_reason("store_uid mismatch"));
        }

        let access_ttl = self.inner.config.effective_access_ttl(requested_ttl_secs)?;
        let refresh_ttl = self.inner.config.refresh_ttl_secs;
        let now_ms = (self.inner.clock)();
        let supplied_hash = hash_domain(DOMAIN_SCOPED_REFRESH, raw_refresh_token.trim().as_bytes());

        let mut guard = lock_or_recover(&self.inner.state);
        let _flock = self
            .reload_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;

        let mut active_idx = None;
        let mut retired_idx = None;
        for (idx, fam) in guard.db.families.iter().enumerate() {
            if ct_eq(fam.refresh_token_hash.as_bytes(), supplied_hash.as_bytes()) {
                active_idx = Some(idx);
            }
            if fam
                .retired_refresh_hashes
                .iter()
                .any(|h| ct_eq(h.as_bytes(), supplied_hash.as_bytes()))
            {
                retired_idx = Some(idx);
            }
        }

        if let Some(idx) = retired_idx {
            if guard.db.families[idx].store_uid != live_store_uid {
                return Err(ApiError::forbidden_reason("store_uid mismatch"));
            }
            let fam_id = guard.db.families[idx].family_id.clone();
            self.revoke_family_locked(&mut guard, &fam_id, now_ms, "refresh_token_reuse");
            let _ = self.persist_locked(&mut guard, now_ms);
            return Err(ApiError::forbidden_reason("refresh token revoked"));
        }

        let Some(idx) = active_idx else {
            return Err(ApiError::unauthorized("invalid refresh token"));
        };

        let (fam_id, member, fam_uid, fam_role, fam_mode, fam_epoch, fam_revoked, fam_exp, old_rh) =
            {
                let fam = &guard.db.families[idx];
                (
                    fam.family_id.clone(),
                    fam.member_principal.clone(),
                    fam.store_uid.clone(),
                    fam.role.clone(),
                    fam.mode,
                    fam.token_epoch,
                    fam.revoked_at_ms.is_some(),
                    fam.refresh_expires_at_ms,
                    fam.refresh_token_hash.clone(),
                )
            };
        if fam_uid != live_store_uid {
            return Err(ApiError::forbidden_reason("store_uid mismatch"));
        }
        if fam_revoked || fam_epoch != current_epoch(&guard.db, live_store_uid, &member) {
            return Err(ApiError::forbidden_reason("member_revoked"));
        }
        if now_ms >= fam_exp {
            return Err(ApiError::unauthorized("refresh token expired"));
        }

        // Verify live `store_members` status and principal-node revocation before rotating,
        // completing all Store reads before revoking so transient read errors return 500 cleanly.
        let member_principal = Principal::parse(&member)
            .map_err(|_| ApiError::forbidden_reason("invalid member principal"))?;
        let has_members =
            store_members_is_populated(backend).map_err(|_| ApiError::internal())?;
        let member_row = if has_members {
            Some(lookup_store_member_row(backend, &member).map_err(|_| ApiError::internal())?)
        } else {
            None
        };
        let node_revoked = principal_node_revoked_reason(backend, &member_principal)?.is_some();
        let raw_role = match member_row {
            Some(None) => {
                self.revoke_family_locked(&mut guard, &fam_id, now_ms, "member_removed");
                let _ = self.persist_locked(&mut guard, now_ms);
                return Err(ApiError::forbidden_reason("member_revoked"));
            }
            Some(Some((role, status))) => {
                if status != "active" {
                    self.revoke_family_locked(&mut guard, &fam_id, now_ms, "member_revoked");
                    let _ = self.persist_locked(&mut guard, now_ms);
                    return Err(ApiError::forbidden_reason("member_revoked"));
                }
                role
            }
            None => fam_role.clone(),
        };
        if node_revoked {
            self.revoke_family_locked(&mut guard, &fam_id, now_ms, "member_revoked");
            self.persist_locked(&mut guard, now_ms)
                .map_err(|_| ApiError::internal())?;
            return Err(ApiError::forbidden_reason("member_revoked"));
        }
        let eff_role = match min_member_role(&fam_role, &raw_role) {
            Ok(r) => r.to_string(),
            Err(err) => {
                self.revoke_family_locked(&mut guard, &fam_id, now_ms, "invalid_member_role");
                let _ = self.persist_locked(&mut guard, now_ms);
                return Err(err);
            }
        };
        let eff_mode = fam_mode.min(role_mode_ceiling(&eff_role)?);

        let token_id = mint_prefixed_id("stk_").map_err(|_| ApiError::internal())?;
        let new_access_secret =
            mint_b64url::<OPAQUE_TOKEN_BYTES>().map_err(|_| ApiError::internal())?;
        let new_refresh_secret =
            mint_b64url::<OPAQUE_TOKEN_BYTES>().map_err(|_| ApiError::internal())?;
        let new_access = format!("{SCOPED_ACCESS_PREFIX}{live_store_uid}.{new_access_secret}");
        let new_refresh = format!("{SCOPED_REFRESH_PREFIX}{live_store_uid}.{new_refresh_secret}");
        let new_access_hash = hash_domain(DOMAIN_SCOPED_ACCESS, new_access.as_bytes());
        let new_refresh_hash = hash_domain(DOMAIN_SCOPED_REFRESH, new_refresh.as_bytes());
        let access_exp_ms = now_ms.saturating_add((access_ttl as i64).saturating_mul(1000));
        let refresh_exp_ms = now_ms.saturating_add((refresh_ttl as i64).saturating_mul(1000));

        {
            let fam = &mut guard.db.families[idx];
            fam.retired_refresh_hashes.push(old_rh);
            if fam.retired_refresh_hashes.len() > 64 {
                let excess = fam.retired_refresh_hashes.len() - 64;
                fam.retired_refresh_hashes.drain(0..excess);
            }
            fam.refresh_token_hash = new_refresh_hash;
            fam.refresh_expires_at_ms = refresh_exp_ms;
            fam.role = eff_role.clone();
            fam.mode = eff_mode;
        }
        guard.db.access_tokens.push(AccessTokenRecord {
            token_id: token_id.clone(),
            family_id: fam_id.clone(),
            parent_token_id: None,
            store_uid: live_store_uid.to_string(),
            kind: ScopedTokenKind::HumanAccess,
            principal: member.clone(),
            controller: None,
            mode: eff_mode,
            token_epoch: fam_epoch,
            token_hash: new_access_hash,
            created_at_ms: now_ms,
            expires_at_ms: access_exp_ms,
            revoked_at_ms: None,
        });
        Self::ensure_cancel_token(&mut guard, &member, &fam_id, &token_id, None);
        self.persist_locked(&mut guard, now_ms)
            .map_err(|_| ApiError::internal())?;

        Ok(ScopedTokenPairOutput {
            ok: true,
            token_type: "Bearer".to_string(),
            store_uid: live_store_uid.to_string(),
            principal: member,
            role: eff_role,
            mode: eff_mode,
            token_id,
            family_id: fam_id,
            token_epoch: fam_epoch,
            access_token: new_access,
            access_expires_in: access_ttl,
            access_expires_at_ms: access_exp_ms,
            refresh_token: new_refresh,
            refresh_expires_in: refresh_ttl,
            refresh_expires_at_ms: refresh_exp_ms,
        })
    }

    /// Mints an attenuated `agent:<me>--<name>` child token strictly bound to the
    /// authenticated human caller's namespace, role ceiling, and parent token/family.
    pub(crate) fn mint_child_agent_token(
        &self,
        ctx: TokenStoreCtx<'_>,
        parent: &AuthenticatedIdentity,
        raw_agent_principal: &str,
        requested_mode: Option<TokenAccessMode>,
        requested_ttl_secs: Option<u64>,
    ) -> Result<ChildTokenOutput, ApiError> {
        let TokenStoreCtx {
            backend,
            live_store_uid,
            server_multi_user: _,
        } = ctx;
        if live_store_uid != self.inner.store_uid {
            return Err(ApiError::forbidden_reason("store_uid mismatch"));
        }
        let Principal::Human(ref human_id) = parent.principal else {
            return Err(ApiError::forbidden_reason(
                "only an authenticated human member can mint agent child tokens",
            ));
        };
        let (has_members, effective_mu) = ctx.resolve_tenancy()?;
        if effective_mu {
            require_principal_or_rostered_default(backend, has_members, "parent principal", human_id)?;
        }
        let member_role = if has_members {
            let Some((role, status)) =
                lookup_store_member_row(backend, human_id).map_err(|_| ApiError::internal())?
            else {
                return Err(ApiError::forbidden_reason(NOT_ACTIVE_MEMBER_REASON));
            };
            if status != "active" || !role_permits_child_agent(&role) {
                return Err(ApiError::forbidden_reason(
                    "member role cannot attach user-owned agent tokens",
                ));
            }
            role
        } else if effective_mu && parent.is_external_sso {
            return Err(ApiError::forbidden_reason(NOT_ACTIVE_MEMBER_REASON));
        } else if parent.scope == AuthScope::Owner {
            "owner".to_string()
        } else if parent.scope == AuthScope::Peer {
            "member".to_string()
        } else {
            return Err(ApiError::forbidden_reason(
                "read-only caller cannot mint write-capable agent child token",
            ));
        };
        require_unrevoked_principal(backend, &parent.principal)?;

        let trimmed_agent = raw_agent_principal.trim();
        let candidate_agent = if trimmed_agent.starts_with("agent:") {
            trimmed_agent.to_string()
        } else if !trimmed_agent.contains(':') && !trimmed_agent.contains("--") {
            let bare_human = human_id.strip_prefix("human:").unwrap_or(human_id);
            format!("agent:{bare_human}--{trimmed_agent}")
        } else {
            return Err(ApiError::forbidden_reason(
                "invalid child agent principal format",
            ));
        };
        let canon_agent = validate_multi_user_principal("child agent", &candidate_agent)
            .map_err(|_| ApiError::forbidden_reason("invalid child agent principal"))?;
        let Some(bare_agent) = canon_agent.strip_prefix("agent:") else {
            return Err(ApiError::forbidden_reason("invalid child agent principal"));
        };
        if !bare_agent.contains(OWNER_HANDLE_DELIM) {
            return Err(ApiError::forbidden_reason(
                "child agent principal must belong to caller's 'agent:<me>--<name>' namespace",
            ));
        }
        if bare_agent.len() > MAX_CHILD_AGENT_PRINCIPAL_LEN {
            return Err(ApiError::bad_request(
                "child agent principal exceeds 50-byte fork-safe ceiling",
            ));
        }
        let (owner, _) = parse_owned_agent_id(bare_agent, false).map_err(ApiError::bad_request)?;
        if human_id.strip_prefix("human:") != Some(owner) {
            return Err(ApiError::forbidden_reason(
                "cannot mint child token outside caller's namespace",
            ));
        }
        let parsed_agent = Principal::parse(&canon_agent)
            .map_err(|_| ApiError::forbidden_reason("invalid child agent principal"))?;
        if !parsed_agent.is_agent() {
            return Err(ApiError::forbidden_reason("invalid child agent principal"));
        }
        require_unrevoked_principal(backend, &parsed_agent)?;

        let parent_mode = if parent.scope.can_write()
            && parent.token_mode != Some(TokenAccessMode::Ro)
            && parent.device_scope != Some(DeviceScope::ReadOnly)
        {
            TokenAccessMode::Rw
        } else {
            TokenAccessMode::Ro
        };
        let max_allowed_mode = parent_mode.min(role_mode_ceiling(&member_role)?);
        let eff_mode = match requested_mode {
            Some(TokenAccessMode::Rw) if max_allowed_mode == TokenAccessMode::Ro => {
                return Err(ApiError::forbidden_reason(
                    "cannot escalate child token above parent or role mode",
                ));
            }
            Some(m) => m.min(max_allowed_mode),
            None => max_allowed_mode,
        };

        let now_ms = (self.inner.clock)();
        let ttl = self.inner.config.effective_access_ttl(requested_ttl_secs)?;
        let mut expires_at_ms = now_ms.saturating_add((ttl as i64).saturating_mul(1000));
        if let Some(parent_exp) = parent.expires_at_ms {
            if parent_exp <= now_ms {
                return Err(ApiError::unauthorized("parent credential expired"));
            }
            expires_at_ms = expires_at_ms.min(parent_exp);
        }

        let token_id = mint_prefixed_id("stk_").map_err(|_| ApiError::internal())?;
        let child_secret =
            mint_b64url::<OPAQUE_TOKEN_BYTES>().map_err(|_| ApiError::internal())?;
        let access_token = format!("{SCOPED_CHILD_PREFIX}{live_store_uid}.{child_secret}");
        let token_hash = hash_domain(DOMAIN_SCOPED_CHILD, access_token.as_bytes());

        let mut guard = lock_or_recover(&self.inner.state);
        let _flock = self
            .reload_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;

        // Resolve parent token / family linkage when authenticated via ScopedTokenStore.
        let mut parent_token_id: Option<String> = None;
        let mut family_id: Option<String> = None;
        if parent.is_scoped_token {
            let Some(sid) = parent.session_id.as_deref() else {
                return Err(ApiError::forbidden_reason("parent token unknown or revoked"));
            };
            let Some(p_rec) = guard
                .db
                .access_tokens
                .iter()
                .find(|t| t.store_uid == live_store_uid && t.token_id == sid)
            else {
                return Err(ApiError::forbidden_reason("parent token unknown or revoked"));
            };
            if p_rec.kind != ScopedTokenKind::HumanAccess || &p_rec.principal != human_id {
                return Err(ApiError::forbidden_reason("parent token mismatch"));
            }
            match Self::is_access_token_active_locked(&guard.db, p_rec, live_store_uid, now_ms) {
                Ok(()) => {}
                Err(AuthError::Expired) => {
                    return Err(ApiError::unauthorized("parent credential expired"));
                }
                Err(_) => return Err(ApiError::forbidden_reason("parent token revoked")),
            }
            let Some(fam) = guard
                .db
                .families
                .iter()
                .find(|f| f.store_uid == live_store_uid && f.family_id == p_rec.family_id)
            else {
                return Err(ApiError::forbidden_reason("parent token family revoked"));
            };
            if !role_permits_child_agent(&fam.role) {
                return Err(ApiError::forbidden_reason(
                    "member role cannot attach user-owned agent tokens",
                ));
            }
            if p_rec.mode == TokenAccessMode::Ro && eff_mode == TokenAccessMode::Rw {
                return Err(ApiError::forbidden_reason(
                    "cannot escalate child token above parent or role mode",
                ));
            }
            expires_at_ms = expires_at_ms.min(p_rec.expires_at_ms);
            parent_token_id = Some(p_rec.token_id.clone());
            family_id = Some(p_rec.family_id.clone());
        }
        let eff_ttl = remaining_secs(expires_at_ms, now_ms).max(1);
        let fam_id = match family_id {
            Some(fid) => fid,
            None => {
                // Attach to an active synthetic family for this human so member revocation
                // cascades uniformly even when minted from an external OIDC/proxy/device parent.
                let fid = mint_prefixed_id("fam_").map_err(|_| ApiError::internal())?;
                let epoch = current_epoch(&guard.db, live_store_uid, human_id);
                guard
                    .db
                    .member_epochs
                    .entry(epoch_key(live_store_uid, human_id))
                    .or_insert(epoch);
                let refresh_exp_ms = now_ms
                    .saturating_add((self.inner.config.refresh_ttl_secs as i64).saturating_mul(1000));
                guard.db.families.push(TokenFamilyRecord {
                    family_id: fid.clone(),
                    store_uid: live_store_uid.to_string(),
                    member_principal: human_id.clone(),
                    role: member_role,
                    mode: eff_mode,
                    token_epoch: epoch,
                    refresh_token_hash: String::new(),
                    retired_refresh_hashes: Vec::new(),
                    refresh_expires_at_ms: refresh_exp_ms,
                    created_at_ms: now_ms,
                    revoked_at_ms: None,
                    revoke_reason: None,
                });
                fid
            }
        };

        let epoch = current_epoch(&guard.db, live_store_uid, human_id);
        guard
            .db
            .member_epochs
            .entry(epoch_key(live_store_uid, human_id))
            .or_insert(epoch);
        guard.db.access_tokens.push(AccessTokenRecord {
            token_id: token_id.clone(),
            family_id: fam_id.clone(),
            parent_token_id: parent_token_id.clone(),
            store_uid: live_store_uid.to_string(),
            kind: ScopedTokenKind::ChildAgentAccess,
            principal: canon_agent.clone(),
            controller: Some(human_id.clone()),
            mode: eff_mode,
            token_epoch: epoch,
            token_hash,
            created_at_ms: now_ms,
            expires_at_ms,
            revoked_at_ms: None,
        });
        Self::ensure_cancel_token(
            &mut guard,
            human_id,
            &fam_id,
            &token_id,
            parent_token_id.as_deref(),
        );
        self.persist_locked(&mut guard, now_ms)
            .map_err(|_| ApiError::internal())?;

        Ok(ChildTokenOutput {
            ok: true,
            token_type: "Bearer".to_string(),
            store_uid: live_store_uid.to_string(),
            principal: canon_agent,
            controller: human_id.clone(),
            mode: eff_mode,
            token_id,
            family_id: fam_id,
            parent_token_id,
            token_epoch: epoch,
            access_token,
            expires_in: eff_ttl,
            expires_at_ms,
        })
    }

    /// Mints a single-wake, single-use owner `Directive` token (`impd1.<store_uid>.<opaque>`)
    /// authorizing exactly one `agent:<id>` commit at `CommitProvenance::Directive`.
    pub(crate) fn mint_directive_token(
        &self,
        ctx: TokenStoreCtx<'_>,
        issuer: &AuthenticatedIdentity,
        raw_agent_principal: &str,
        event_seq: Option<u64>,
        requested_ttl_secs: Option<u64>,
    ) -> Result<DirectiveTokenOutput, ApiError> {
        let TokenStoreCtx {
            backend,
            live_store_uid,
            server_multi_user: _,
        } = ctx;
        if live_store_uid != self.inner.store_uid {
            return Err(ApiError::forbidden_reason("store_uid mismatch"));
        }
        let Principal::Human(ref owner_id) = issuer.principal else {
            return Err(ApiError::forbidden_reason(
                "only a Store Owner can mint a Directive token",
            ));
        };
        if !issuer.scope.is_owner() || issuer.has_peer_or_ro_ceiling() {
            return Err(ApiError::forbidden_reason(
                "only a Store Owner can mint a Directive token",
            ));
        }
        let (has_members, effective_mu) = ctx.resolve_tenancy()?;
        if effective_mu {
            require_principal_or_rostered_default(backend, has_members, "issuer principal", owner_id)?;
        }
        if has_members {
            let Some((role, status)) =
                lookup_store_member_row(backend, owner_id).map_err(|_| ApiError::internal())?
            else {
                return Err(ApiError::forbidden_reason(
                    "issuer is not an active Store Owner",
                ));
            };
            if role != "owner" || status != "active" {
                return Err(ApiError::forbidden_reason(
                    "only an active Store Owner can mint a Directive token",
                ));
            }
        } else if effective_mu && issuer.is_external_sso {
            return Err(ApiError::forbidden_reason(NOT_ACTIVE_MEMBER_REASON));
        }
        require_unrevoked_principal(backend, &issuer.principal)?;

        let canon_agent = validate_multi_user_principal("agent principal", raw_agent_principal)
            .map_err(|_| ApiError::bad_request("invalid agent principal"))?;
        let parsed_agent = Principal::parse(&canon_agent)
            .map_err(|_| ApiError::bad_request("invalid agent principal"))?;
        if !parsed_agent.is_agent() {
            return Err(ApiError::bad_request(
                "directive token target must be an agent principal",
            ));
        }
        if has_members {
            require_active_owned_agent_controller(backend, &canon_agent)?;
        }
        require_unrevoked_principal(backend, &parsed_agent)?;

        if let Some(seq) = event_seq {
            if seq == 0 {
                return Err(ApiError::bad_request("event_seq must be >= 1"));
            }
            let ev = match backend.read(StoreRead::EventsSince {
                since_seq: seq.saturating_sub(1),
                limit: Some(1),
            }) {
                Ok(StoreReadResult::Events(evs)) => evs
                    .into_iter()
                    .find(|e| e.seq == seq)
                    .ok_or_else(|| ApiError::not_found("trigger event_seq not found"))?,
                Ok(_) | Err(_) => {
                    return Err(ApiError::internal());
                }
            };
            let ev_actor = ev.actor.trim();
            if has_members {
                let canon_actor = require_principal_or_rostered_default(
                    backend,
                    true,
                    "trigger event actor",
                    ev_actor,
                )?;
                let parsed_actor = Principal::parse(&canon_actor).map_err(|_| {
                    ApiError::forbidden_reason(
                        "cannot mint Directive token for non-owner trigger event",
                    )
                })?;
                if !parsed_actor.is_human() {
                    return Err(ApiError::forbidden_reason(
                        "cannot mint Directive token for non-owner trigger event",
                    ));
                }
                let ev_owner_ok = lookup_store_member_row(backend, ev_actor)
                    .map_err(|_| ApiError::internal())?
                    .is_some_and(|(r, s)| r == "owner" && s == "active");
                if !ev_owner_ok {
                    return Err(ApiError::forbidden_reason(
                        "cannot mint Directive token for non-owner trigger event",
                    ));
                }
                require_unrevoked_principal(backend, &parsed_actor)?;
            } else if ev_actor != owner_id {
                return Err(ApiError::forbidden_reason(
                    "trigger event actor does not match owner",
                ));
            }
        }

        let now_ms = (self.inner.clock)();
        let ttl = self.inner.config.effective_directive_ttl(requested_ttl_secs)?;
        let expires_at_ms = now_ms.saturating_add((ttl as i64).saturating_mul(1000));
        let directive_id = mint_prefixed_id("dir_").map_err(|_| ApiError::internal())?;
        let secret = mint_b64url::<OPAQUE_TOKEN_BYTES>().map_err(|_| ApiError::internal())?;
        let directive_token = format!("{SCOPED_DIRECTIVE_PREFIX}{live_store_uid}.{secret}");
        let token_hash = hash_domain(DOMAIN_SCOPED_DIRECTIVE, directive_token.as_bytes());

        let mut guard = lock_or_recover(&self.inner.state);
        let _flock = self
            .reload_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;
        let epoch = current_epoch(&guard.db, live_store_uid, owner_id);
        guard
            .db
            .member_epochs
            .entry(epoch_key(live_store_uid, owner_id))
            .or_insert(epoch);
        guard.db.directive_tokens.push(DirectiveTokenRecord {
            directive_id: directive_id.clone(),
            store_uid: live_store_uid.to_string(),
            agent_principal: canon_agent.clone(),
            initiating_principal: owner_id.clone(),
            event_seq,
            token_epoch: epoch,
            token_hash,
            created_at_ms: now_ms,
            expires_at_ms,
            consumed_at_ms: None,
            revoked_at_ms: None,
        });
        self.persist_locked(&mut guard, now_ms)
            .map_err(|_| ApiError::internal())?;

        Ok(DirectiveTokenOutput {
            ok: true,
            directive_id,
            store_uid: live_store_uid.to_string(),
            agent_principal: canon_agent,
            initiating_principal: owner_id.clone(),
            event_seq,
            token_epoch: epoch,
            directive_token,
            expires_in: ttl,
            expires_at_ms,
        })
    }

    /// Validates and atomically consumes a single-use `impd1.*` `Directive` token,
    /// returning `(initiating_principal, event_seq)` and failing closed (`403`) on
    /// replay, expiry, revocation, agent mismatch, or `store_uid` mismatch.
    pub(crate) fn verify_and_consume_directive_token(
        &self,
        ctx: TokenStoreCtx<'_>,
        caller_agent: &str,
        raw_token: &str,
    ) -> Result<(String, Option<u64>), ApiError> {
        let TokenStoreCtx {
            backend,
            live_store_uid,
            server_multi_user: _,
        } = ctx;
        if live_store_uid != self.inner.store_uid {
            return Err(ApiError::forbidden_reason("store_uid mismatch"));
        }
        let Some((tok_uid, _)) = parse_uid_bound_token(raw_token, SCOPED_DIRECTIVE_PREFIX) else {
            return Err(ApiError::forbidden_reason("invalid directive token"));
        };
        if tok_uid != live_store_uid {
            return Err(ApiError::forbidden_reason("store_uid mismatch"));
        }
        let supplied_hash = hash_domain(DOMAIN_SCOPED_DIRECTIVE, raw_token.trim().as_bytes());
        let now_ms = (self.inner.clock)();

        let mut guard = lock_or_recover(&self.inner.state);
        let _flock = self
            .reload_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;
        let mut matched_idx = None;
        for (idx, rec) in guard.db.directive_tokens.iter().enumerate() {
            if ct_eq(rec.token_hash.as_bytes(), supplied_hash.as_bytes()) {
                matched_idx = Some(idx);
            }
        }
        let Some(idx) = matched_idx else {
            return Err(ApiError::forbidden_reason("unknown directive token"));
        };

        let (rec_uid, rec_agent, rec_init, rec_seq, rec_epoch, rec_exp, rec_consumed, rec_revoked) = {
            let r = &guard.db.directive_tokens[idx];
            (
                r.store_uid.clone(),
                r.agent_principal.clone(),
                r.initiating_principal.clone(),
                r.event_seq,
                r.token_epoch,
                r.expires_at_ms,
                r.consumed_at_ms,
                r.revoked_at_ms,
            )
        };
        if rec_uid != live_store_uid {
            return Err(ApiError::forbidden_reason("store_uid mismatch"));
        }
        if rec_agent != caller_agent.trim() {
            return Err(ApiError::forbidden_reason(
                "directive token principal mismatch",
            ));
        }
        if rec_revoked.is_some()
            || rec_epoch != current_epoch(&guard.db, live_store_uid, &rec_init)
        {
            return Err(ApiError::forbidden_reason("directive token revoked"));
        }
        if rec_consumed.is_some() {
            return Err(ApiError::forbidden_reason(
                "directive token already consumed",
            ));
        }
        if now_ms >= rec_exp {
            return Err(ApiError::forbidden_reason("directive token expired"));
        }
        let parsed_init = Principal::parse(&rec_init)
            .map_err(|_| ApiError::forbidden_reason("invalid directive token principal"))?;
        if !parsed_init.is_human() || parsed_init.as_str() != rec_init {
            return Err(ApiError::forbidden_reason(
                "invalid directive token principal",
            ));
        }
        let parsed_agent = Principal::parse(&rec_agent)
            .map_err(|_| ApiError::forbidden_reason("invalid directive token principal"))?;
        if !parsed_agent.is_agent() || parsed_agent.as_str() != rec_agent {
            return Err(ApiError::forbidden_reason(
                "invalid directive token principal",
            ));
        }
        let (has_members, effective_mu) = ctx.resolve_tenancy()?;
        if effective_mu {
            require_principal_or_rostered_default(
                backend,
                has_members,
                "initiating principal",
                &rec_init,
            )?;
            require_multi_user_principal("agent principal", &rec_agent)?;
        }
        if has_members {
            let ok = lookup_store_member_row(backend, &rec_init)
                .map_err(|_| ApiError::internal())?
                .is_some_and(|(role, status)| role == "owner" && status == "active");
            if !ok {
                return Err(ApiError::forbidden_reason(
                    "directive token owner is no longer active",
                ));
            }
            require_active_owned_agent_controller(backend, &rec_agent)?;
        }
        require_unrevoked_principal(backend, &parsed_init)?;
        require_unrevoked_principal(backend, &parsed_agent)?;
        guard.db.directive_tokens[idx].consumed_at_ms = Some(now_ms);
        self.persist_locked(&mut guard, now_ms)
            .map_err(|_| ApiError::internal())?;
        Ok((rec_init, rec_seq))
    }

    /// Records and rejects replay of legacy `wt1.*` wake tokens on this Store.
    pub(crate) fn consume_wt1_replay_guard(
        &self,
        raw_token: &str,
        expires_at_ms: i64,
    ) -> Result<(), ApiError> {
        let now_ms = (self.inner.clock)();
        let digest = hash_domain(DOMAIN_WT1_REPLAY, raw_token.trim().as_bytes());
        let mut guard = lock_or_recover(&self.inner.state);
        let _flock = self
            .reload_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;
        if guard
            .db
            .consumed_wt1
            .iter()
            .any(|e| ct_eq(e.hash.as_bytes(), digest.as_bytes()))
        {
            return Err(ApiError::forbidden_reason("wake token already consumed"));
        }
        guard.db.consumed_wt1.push(Wt1ReplayEntry {
            hash: digest,
            expires_at_ms,
        });
        self.persist_locked(&mut guard, now_ms)
            .map_err(|_| ApiError::internal())
    }

    fn revoke_family_locked(
        &self,
        guard: &mut ScopedInner,
        family_id: &str,
        now_ms: i64,
        reason: &str,
    ) -> (usize, usize) {
        let store_uid = self.inner.store_uid.as_str();
        let mut rev_fams = 0usize;
        let mut matched_family = false;
        for fam in &mut guard.db.families {
            if fam.store_uid == store_uid && fam.family_id == family_id {
                matched_family = true;
                if fam.revoked_at_ms.is_none() {
                    fam.revoked_at_ms = Some(now_ms);
                    fam.revoke_reason = Some(reason.to_string());
                    rev_fams += 1;
                }
            }
        }
        let mut rev_toks = 0usize;
        let mut cancelled_ids = Vec::new();
        for tok in &mut guard.db.access_tokens {
            if tok.store_uid == store_uid
                && tok.family_id == family_id
                && tok.revoked_at_ms.is_none()
            {
                tok.revoked_at_ms = Some(now_ms);
                rev_toks += 1;
                cancelled_ids.push(tok.token_id.clone());
            }
        }
        if matched_family || !cancelled_ids.is_empty() {
            if let Some(ftok) = guard.family_cancels.remove(family_id) {
                ftok.cancel();
            }
        }
        for tid in cancelled_ids {
            if let Some(ct) = guard.token_cancels.remove(&tid) {
                ct.cancel();
            }
        }
        (rev_fams, rev_toks)
    }

    /// Immediately revokes all tokens, families, `agent:<me>--*` child tokens, and
    /// unconsumed `Directive` tokens belonging to `human:<id>`, bumping `token_epoch`
    /// and cancelling active SSE streams synchronously.
    pub(crate) fn revoke_member(&self, principal: &str) -> Result<(u64, usize, usize), ApiError> {
        let canon = principal.trim();
        if !is_human_principal(canon) {
            return Err(ApiError::bad_request(
                "member revocation requires canonical 'human:<id>' principal",
            ));
        }
        let now_ms = (self.inner.clock)();
        let mut guard = lock_or_recover(&self.inner.state);
        let _flock = self
            .reload_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;

        let store_uid = self.inner.store_uid.as_str();
        let new_epoch = current_epoch(&guard.db, store_uid, canon).saturating_add(1);
        guard
            .db
            .member_epochs
            .insert(epoch_key(store_uid, canon), new_epoch);

        let mut rev_fams = 0usize;
        let mut fam_ids = Vec::new();
        for fam in &mut guard.db.families {
            if fam.store_uid == store_uid
                && fam.member_principal == canon
                && fam.revoked_at_ms.is_none()
            {
                fam.revoked_at_ms = Some(now_ms);
                fam.revoke_reason = Some("member_revoked".to_string());
                rev_fams += 1;
                fam_ids.push(fam.family_id.clone());
            }
        }
        let mut rev_toks = 0usize;
        let mut tok_ids = Vec::new();
        for tok in &mut guard.db.access_tokens {
            let owned = tok.principal == canon
                || tok.controller.as_deref() == Some(canon)
                || fam_ids.contains(&tok.family_id);
            if tok.store_uid == store_uid && owned && tok.revoked_at_ms.is_none() {
                tok.revoked_at_ms = Some(now_ms);
                rev_toks += 1;
                tok_ids.push(tok.token_id.clone());
            }
        }
        for dt in &mut guard.db.directive_tokens {
            let owned_agent =
                owned_agent_namespace_owner(&dt.agent_principal).as_deref() == Some(canon);
            if dt.store_uid == store_uid
                && (dt.initiating_principal.trim() == canon || owned_agent)
                && dt.revoked_at_ms.is_none()
            {
                dt.revoked_at_ms = Some(now_ms);
            }
        }

        if let Some(mc) = guard.member_cancels.remove(canon) {
            mc.cancel();
        }
        for fid in fam_ids {
            if let Some(fc) = guard.family_cancels.remove(&fid) {
                fc.cancel();
            }
        }
        for tid in tok_ids {
            if let Some(tc) = guard.token_cancels.remove(&tid) {
                tc.cancel();
            }
        }
        self.persist_locked(&mut guard, now_ms)
            .map_err(|_| ApiError::internal())?;
        Ok((new_epoch, rev_fams, rev_toks))
    }

    /// Revokes a specific `token_id` and all `agent:<me>--*` child tokens derived from it.
    pub(crate) fn revoke_token_and_children(
        &self,
        token_id: &str,
        actor: &AuthContext,
    ) -> Result<usize, ApiError> {
        let tid = token_id.trim();
        if tid.is_empty() {
            return Err(ApiError::bad_request("token_id must not be empty"));
        }
        let now_ms = (self.inner.clock)();
        let mut guard = lock_or_recover(&self.inner.state);
        let _flock = self
            .reload_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;

        let store_uid = self.inner.store_uid.as_str();
        let Some(target) = guard
            .db
            .access_tokens
            .iter()
            .find(|t| t.store_uid == store_uid && t.token_id == tid)
            .cloned()
        else {
            return Err(ApiError::not_found("token not found"));
        };
        let is_self = actor.identity.principal.as_str() == target.principal
            || target.controller.as_deref() == Some(actor.identity.principal.as_str());
        if !is_unrestricted_owner(actor) && !is_self {
            return Err(ApiError::forbidden());
        }

        let mut to_revoke = vec![tid.to_string()];
        let mut idx = 0usize;
        while idx < to_revoke.len() {
            let cur = to_revoke[idx].clone();
            for rec in &guard.db.access_tokens {
                if rec.store_uid == store_uid
                    && rec.parent_token_id.as_deref() == Some(cur.as_str())
                    && !to_revoke.contains(&rec.token_id)
                {
                    to_revoke.push(rec.token_id.clone());
                }
            }
            idx += 1;
        }
        let mut count = 0usize;
        for rec in &mut guard.db.access_tokens {
            if rec.store_uid == store_uid
                && to_revoke.contains(&rec.token_id)
                && rec.revoked_at_ms.is_none()
            {
                rec.revoked_at_ms = Some(now_ms);
                count += 1;
            }
        }
        for id in to_revoke {
            if let Some(ct) = guard.token_cancels.remove(&id) {
                ct.cancel();
            }
        }
        self.persist_locked(&mut guard, now_ms)
            .map_err(|_| ApiError::internal())?;
        Ok(count)
    }

    /// Synchronizes any pre-existing revoked/suspended rows in `store_members`
    /// into the in-memory/on-disk revocation state.
    pub fn sync_revoked_members_from_backend(&self, backend: &dyn StoreBackend) {
        let Ok(Some(roster)) =
            revocation::classify_store_members(backend, revocation::STORE_MEMBERS_PAGE_SIZE)
        else {
            return;
        };
        for principal in roster.inactive {
            let _ = self.revoke_member(&principal);
        }
    }

    fn is_access_token_active_locked(
        db: &ScopedTokenDb,
        rec: &AccessTokenRecord,
        store_uid: &str,
        now_ms: i64,
    ) -> Result<(), AuthError> {
        if rec.store_uid != store_uid {
            return Err(AuthError::Forbidden);
        }
        if rec.revoked_at_ms.is_some() {
            return Err(AuthError::Forbidden);
        }
        let owner = rec.controller.as_deref().unwrap_or(&rec.principal);
        if rec.token_epoch != current_epoch(db, store_uid, owner) {
            return Err(AuthError::Forbidden);
        }
        let fam_active = db.families.iter().any(|f| {
            f.store_uid == store_uid
                && f.family_id == rec.family_id
                && f.revoked_at_ms.is_none()
                && f.token_epoch == rec.token_epoch
                && now_ms < f.refresh_expires_at_ms
                && auth_scope_for_token(rec.kind, &f.role, rec.mode).is_ok()
        });
        if !fam_active {
            return Err(AuthError::Forbidden);
        }
        if let Some(ref pid) = rec.parent_token_id {
            let parent_revoked = db
                .access_tokens
                .iter()
                .find(|t| t.store_uid == store_uid && &t.token_id == pid)
                .is_none_or(|p| p.revoked_at_ms.is_some());
            if parent_revoked {
                return Err(AuthError::Forbidden);
            }
        }
        if now_ms >= rec.expires_at_ms {
            return Err(AuthError::Expired);
        }
        Ok(())
    }

    pub(crate) fn list_token_summaries(
        &self,
        filter_principal: Option<&str>,
    ) -> Result<Vec<ScopedTokenSummary>, ApiError> {
        let mut guard = lock_or_recover(&self.inner.state);
        self.reload_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;
        let mut out: Vec<ScopedTokenSummary> = guard
            .db
            .access_tokens
            .iter()
            .filter(|t| {
                t.store_uid == self.inner.store_uid
                    && filter_principal.is_none_or(|p| {
                        t.principal == p || t.controller.as_deref() == Some(p)
                    })
            })
            .map(|t| ScopedTokenSummary {
                token_id: t.token_id.clone(),
                family_id: t.family_id.clone(),
                store_uid: t.store_uid.clone(),
                principal: t.principal.clone(),
                controller: t.controller.clone(),
                mode: t.mode,
                token_epoch: t.token_epoch,
                created_at_ms: t.created_at_ms,
                expires_at_ms: t.expires_at_ms,
                revoked_at_ms: t.revoked_at_ms,
            })
            .collect();
        out.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| a.token_id.cmp(&b.token_id))
        });
        Ok(out)
    }
}

#[async_trait]
impl AuthBackend for ScopedTokenStore {
    fn instance_id(&self) -> &str {
        &self.inner.instance_id
    }

    fn auth_modes(&self) -> Vec<&'static str> {
        vec!["scoped_token", "bearer_token"]
    }

    fn capabilities(&self) -> Vec<&'static str> {
        vec!["auth.scoped_tokens_v1", "auth.invites_v1"]
    }

    async fn authenticate(
        &self,
        credential: &AuthCredential,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        let AuthCredential::Bearer(raw) = credential else {
            return Err(AuthError::InvalidCredential);
        };
        let tok_str = raw.trim();
        let (kind, domain, tok_uid) =
            if let Some((uid, _)) = parse_uid_bound_token(tok_str, SCOPED_ACCESS_PREFIX) {
                (ScopedTokenKind::HumanAccess, DOMAIN_SCOPED_ACCESS, uid)
            } else if let Some((uid, _)) = parse_uid_bound_token(tok_str, SCOPED_CHILD_PREFIX) {
                (ScopedTokenKind::ChildAgentAccess, DOMAIN_SCOPED_CHILD, uid)
            } else if tok_str.starts_with(SCOPED_REFRESH_PREFIX)
                || tok_str.starts_with(SCOPED_DIRECTIVE_PREFIX)
                || tok_str.starts_with(INVITE_TOKEN_PREFIX)
            {
                return Err(AuthError::Forbidden);
            } else {
                return Err(AuthError::InvalidCredential);
            };

        if tok_uid != self.inner.store_uid {
            return Err(AuthError::Forbidden);
        }
        let target_hash = hash_domain(domain, tok_str.as_bytes());
        let now_ms = (self.inner.clock)();

        let mut guard = lock_or_recover(&self.inner.state);
        self.reload_locked(&mut guard)
            .map_err(AuthError::Internal)?;

        let mut matched: Option<AccessTokenRecord> = None;
        for rec in &guard.db.access_tokens {
            if rec.kind == kind && ct_eq(rec.token_hash.as_bytes(), target_hash.as_bytes()) {
                matched = Some(rec.clone());
            }
        }
        let Some(rec) = matched else {
            return Err(AuthError::InvalidCredential);
        };
        Self::is_access_token_active_locked(&guard.db, &rec, &self.inner.store_uid, now_ms)?;

        let norm_role = guard
            .db
            .families
            .iter()
            .find(|f| f.store_uid == self.inner.store_uid && f.family_id == rec.family_id)
            .and_then(|f| parse_member_role(&f.role))
            .ok_or(AuthError::Forbidden)?;
        let scope = auth_scope_for_token(rec.kind, norm_role, rec.mode)?;
        let device_scope = match rec.kind {
            ScopedTokenKind::HumanAccess => {
                role_to_device_scope(norm_role, rec.mode == TokenAccessMode::Ro)
                    .ok_or(AuthError::Forbidden)?
            }
            ScopedTokenKind::ChildAgentAccess if scope == AuthScope::ReadOnly => {
                DeviceScope::ReadOnly
            }
            ScopedTokenKind::ChildAgentAccess => DeviceScope::Peer,
        };
        let principal = Principal::parse(&rec.principal).map_err(|_| AuthError::Forbidden)?;

        let owner_key = rec
            .controller
            .as_deref()
            .unwrap_or(&rec.principal)
            .to_string();
        Self::ensure_cancel_token(
            &mut guard,
            &owner_key,
            &rec.family_id,
            &rec.token_id,
            rec.parent_token_id.as_deref(),
        );

        let mut id = AuthenticatedIdentity::new(principal, scope, AuthTransport::Bearer);
        id.session_id = Some(rec.token_id);
        id.expires_at_ms = Some(rec.expires_at_ms);
        id.device_scope = Some(device_scope);
        id.pinned_store_uid = Some(self.inner.store_uid.clone());
        id.is_scoped_token = true;
        id.token_mode = Some(rec.mode);
        id.viewer_acl_tag = Some(format!(
            "stk:{}:{}:{}",
            rec.family_id,
            rec.token_epoch,
            rec.mode.as_str()
        ));
        Ok(id)
    }

    async fn is_active(&self, identity: &AuthenticatedIdentity) -> Result<bool, AuthError> {
        if !identity.is_scoped_token {
            return Ok(!identity.is_expired_at((self.inner.clock)()));
        }
        let Some(ref sid) = identity.session_id else {
            return Ok(false);
        };
        let now_ms = (self.inner.clock)();
        let mut guard = lock_or_recover(&self.inner.state);
        self.reload_locked(&mut guard)
            .map_err(AuthError::Internal)?;
        let Some(rec) = guard
            .db
            .access_tokens
            .iter()
            .find(|t| t.store_uid == self.inner.store_uid && &t.token_id == sid)
            .cloned()
        else {
            return Ok(false);
        };
        Ok(Self::is_access_token_active_locked(
            &guard.db,
            &rec,
            &self.inner.store_uid,
            now_ms,
        )
        .is_ok())
    }

    fn revocation_token(&self, identity: &AuthenticatedIdentity) -> Option<CancellationToken> {
        if !identity.is_scoped_token {
            return None;
        }
        let sid = identity.session_id.as_deref()?;
        let guard = lock_or_recover(&self.inner.state);
        guard.token_cancels.get(sid).cloned()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MintTokenReq {
    principal: String,
    #[serde(default)]
    mode: Option<TokenAccessMode>,
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default)]
    store_uid: Option<String>,
}

enum MintTokenOutput {
    Child(ChildTokenOutput),
    Member(ScopedTokenPairOutput),
}

/// `POST /api/v1/tokens` — mints either an attenuated `agent:<me>--*` child
/// token (`impc1.`) for the caller, or (Owner/Admin only) a `store_uid`-pinned
/// human `(access_token, refresh_token)` pair (`imps1.`/`impr1.`).
pub(crate) async fn handle_mint_token(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    payload: Result<Json<MintTokenReq>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_unscoped()?;
    let req = extract_json(payload)?;
    let store = state.store.clone();
    let scoped = state.scoped_tokens.clone();
    let read_only = state.config.read_only;
    let server_multi_user = state.server_auth.is_multi_user();
    let mode = req.mode.unwrap_or(TokenAccessMode::Rw);

    let out = run_blocking(move || {
        let live_uid = resolve_checked_store_uid(&store, &headers, req.store_uid.as_deref())?;
        let canon = validate_multi_user_principal("principal", &req.principal)
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        let backend = store.backend().as_ref();

        if canon.starts_with("agent:") {
            return scoped
                .mint_child_agent_token(
                    TokenStoreCtx {
                        backend,
                        live_store_uid: &live_uid,
                        server_multi_user,
                    },
                    &auth.identity,
                    &canon,
                    Some(mode),
                    req.ttl_secs,
                )
                .map(MintTokenOutput::Child);
        }

        auth.require_write(read_only)?;
        let Principal::Human(ref caller_id) = auth.identity.principal else {
            return Err(ApiError::forbidden_reason(
                "only human Owner/Admin can mint member tokens",
            ));
        };
        let (caller_role, has_members) = require_active_owner_or_admin(
            backend,
            server_multi_user,
            &auth.identity,
            "minting human member tokens requires active Owner or Admin role",
            None,
        )?;
        let canon = validate_human_member_principal("principal", &canon, || {
            ApiError::forbidden_reason("member tokens require a canonical human principal")
        })?;
        let target_role = if has_members {
            let Some((tr, ts)) =
                lookup_store_member_row(backend, &canon).map_err(|_| ApiError::internal())?
            else {
                return Err(ApiError::not_found("target member not found in store_members"));
            };
            if ts != "active" {
                return Err(ApiError::forbidden_reason("member_revoked"));
            }
            role_mode_ceiling(&tr)?;
            tr
        } else if &canon == caller_id {
            caller_role.clone()
        } else {
            "member".to_string()
        };
        if caller_role == "admin"
            && (target_role == "owner" || (target_role == "admin" && &canon != caller_id))
        {
            return Err(ApiError::forbidden_reason(
                "admin cannot mint tokens for owner or another admin",
            ));
        }
        if target_role == "owner" && !is_unrestricted_owner(&auth) {
            return Err(ApiError::forbidden_reason(
                "owner-scoped credential required",
            ));
        }
        let target_principal = Principal::parse(&canon).map_err(|_| {
            ApiError::forbidden_reason("member tokens require a canonical human principal")
        })?;
        if principal_node_revoked_reason(backend, &target_principal)?.is_some() {
            return Err(ApiError::forbidden_reason("member_revoked"));
        }
        scoped
            .issue_member_tokens(&canon, &target_role, mode, req.ttl_secs)
            .map(MintTokenOutput::Member)
    })
    .await?;
    Ok(match out {
        MintTokenOutput::Child(child) => json_no_store(StatusCode::OK, child),
        MintTokenOutput::Member(pair) => json_no_store(StatusCode::OK, pair),
    })
}

/// Secret-free summary of an issued scoped token returned by `GET /api/v1/tokens`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopedTokenSummary {
    pub token_id: String,
    pub family_id: String,
    pub store_uid: String,
    pub principal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controller: Option<String>,
    pub mode: TokenAccessMode,
    pub token_epoch: u64,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_at_ms: Option<i64>,
}

/// `GET /api/v1/tokens` — lists non-secret token metadata visible to the caller.
pub(crate) async fn handle_list_tokens(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    auth.require_unscoped()?;
    let scoped = state.scoped_tokens.clone();
    let filter_principal =
        (!is_unrestricted_owner(&auth)).then(|| auth.identity.principal.as_str().to_string());
    let tokens =
        run_blocking(move || scoped.list_token_summaries(filter_principal.as_deref())).await?;
    Ok(json_no_store(
        StatusCode::OK,
        serde_json::json!({ "ok": true, "tokens": tokens }),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScopedRefreshReq {
    #[serde(default)]
    grant_type: Option<String>,
    refresh_token: String,
    #[serde(default)]
    store_uid: Option<String>,
    #[serde(default)]
    ttl_secs: Option<u64>,
}

/// `POST /api/v1/tokens/refresh` — rotates a `store_uid`-pinned refresh token,
/// enforcing active `store_members` membership and `<= 15 m` access TTL.
pub(crate) async fn handle_refresh_scoped_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<ScopedRefreshReq>, JsonRejection>,
) -> Result<Response, ApiError> {
    let req = extract_json(payload)?;
    if let Some(ref gt) = req.grant_type {
        if gt != "refresh_token" {
            return Err(ApiError::bad_request("unsupported grant_type"));
        }
    }
    let store = state.store.clone();
    let scoped = state.scoped_tokens.clone();
    let out = run_blocking(move || {
        let live_uid = resolve_checked_store_uid(&store, &headers, None)?;
        scoped.refresh_member_tokens(
            store.backend().as_ref(),
            &live_uid,
            &req.refresh_token,
            req.store_uid.as_deref(),
            req.ttl_secs,
        )
    })
    .await?;
    Ok(json_no_store(StatusCode::OK, out))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MintChildTokenReq {
    #[serde(alias = "principal", alias = "agent")]
    agent_principal: String,
    #[serde(default)]
    mode: Option<TokenAccessMode>,
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default)]
    store_uid: Option<String>,
}

/// `POST /api/v1/tokens/child` — allows an authenticated active non-Guest human
/// member to mint an attenuated `agent:<me>--<name>` child token.
pub(crate) async fn handle_mint_child_token(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    payload: Result<Json<MintChildTokenReq>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_unscoped()?;
    let req = extract_json(payload)?;
    let store = state.store.clone();
    let scoped = state.scoped_tokens.clone();
    let server_multi_user = state.server_auth.is_multi_user();
    let parent = auth.identity.clone();
    let out = run_blocking(move || {
        let live_uid = resolve_checked_store_uid(&store, &headers, req.store_uid.as_deref())?;
        scoped.mint_child_agent_token(
            TokenStoreCtx {
                backend: store.backend().as_ref(),
                live_store_uid: &live_uid,
                server_multi_user,
            },
            &parent,
            &req.agent_principal,
            req.mode,
            req.ttl_secs,
        )
    })
    .await?;
    Ok(json_no_store(StatusCode::OK, out))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MintDirectiveTokenReq {
    #[serde(alias = "principal", alias = "agent")]
    agent_principal: String,
    #[serde(default)]
    event_seq: Option<u64>,
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default)]
    store_uid: Option<String>,
}

/// `POST /api/v1/tokens/directives` — Store `Owner`-only endpoint minting a
/// single-wake, single-use `Directive` token for `agent:<id>`.
pub(crate) async fn handle_mint_directive_token(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    payload: Result<Json<MintDirectiveTokenReq>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_unscoped()?;
    auth.require_write(state.config.read_only)?;
    auth.require_owner()?;
    let req = extract_json(payload)?;
    let store = state.store.clone();
    let scoped = state.scoped_tokens.clone();
    let server_multi_user = state.server_auth.is_multi_user();
    let issuer = auth.identity.clone();
    let out = run_blocking(move || {
        let live_uid = resolve_checked_store_uid(&store, &headers, req.store_uid.as_deref())?;
        scoped.mint_directive_token(
            TokenStoreCtx {
                backend: store.backend().as_ref(),
                live_store_uid: &live_uid,
                server_multi_user,
            },
            &issuer,
            &req.agent_principal,
            req.event_seq,
            req.ttl_secs,
        )
    })
    .await?;
    Ok(json_no_store(StatusCode::OK, out))
}

/// `DELETE /api/v1/tokens/{token_id}` — revokes a scoped token and all child
/// `agent:<me>--*` tokens minted under it.
pub(crate) async fn handle_revoke_scoped_token(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    AxumPath(token_id): AxumPath<String>,
) -> Result<Response, ApiError> {
    auth.require_unscoped()?;
    auth.require_write(state.config.read_only)?;
    let scoped = state.scoped_tokens.clone();
    let revoked_count =
        run_blocking(move || scoped.revoke_token_and_children(&token_id, &auth)).await?;
    Ok(json_no_store(
        StatusCode::OK,
        serde_json::json!({ "ok": true, "revoked": true, "revoked_count": revoked_count }),
    ))
}
