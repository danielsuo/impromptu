//! Per-principal HMAC-SHA256 OOP Store capability tokens and `0600` admin-secret
//! sidecar helpers.

use super::{
    host_protected_writes_rules, ProtectedWritesRules, DEFAULT_AUTH_SCOPE,
    MAX_SCOPE_INHERITANCE_HOPS, OPAQUE_PERMISSION_DENIED, PERMISSION_DENIED_PREFIX,
    STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV, STORE_DELEGATED_TAG_SCOPE_PREFIX,
};
use crate::backend::{
    is_actor_principal, is_agent_principal, is_human_principal, is_store_principal,
    is_valid_store_uid, normalize_tag, CommitError,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

const HMAC_BLOCK_LEN: usize = 64;

/// Computes standard RFC 2104 HMAC-SHA256 over concatenated `parts` using `sha2::Sha256`.
/// Constant-time MAC verification uses `subtle::ConstantTimeEq` and hex encoding uses `hex`.
pub fn hmac_sha256(secret: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut key_block = [0u8; HMAC_BLOCK_LEN];
    if secret.len() > HMAC_BLOCK_LEN {
        let digest = Sha256::digest(secret);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }
    let mut ipad = [0x36u8; HMAC_BLOCK_LEN];
    let mut opad = [0x5cu8; HMAC_BLOCK_LEN];
    for i in 0..HMAC_BLOCK_LEN {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    for p in parts {
        inner.update(p);
    }
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut mac = [0u8; 32];
    mac.copy_from_slice(&out);
    mac
}

pub(crate) fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    use subtle::ConstantTimeEq;
    bool::from(a.ct_eq(b))
}

pub(crate) fn decode_hex_32(raw: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    hex::decode_to_slice(raw.trim(), &mut out).ok()?;
    Some(out)
}

/// Reads 32 cryptographically random bytes from OS `/dev/urandom`.
pub fn generate_store_secret() -> Result<[u8; 32], String> {
    use std::io::Read;
    let mut buf = [0u8; 32];
    let mut f = std::fs::File::open("/dev/urandom")
        .map_err(|e| format!("failed to open /dev/urandom for store secret: {e}"))?;
    f.read_exact(&mut buf)
        .map_err(|e| format!("failed to read 32 random bytes for store secret: {e}"))?;
    Ok(buf)
}

pub fn normalize_auth_scope(scope: Option<&str>) -> &str {
    scope
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_AUTH_SCOPE)
}

/// Mints a per-principal OOP Store capability token:
/// `"<principal>.<hex_hmac_sha256(secret, scope || 0x00 || principal)>"`.
///
/// Unconditionally refuses to mint tokens for `"store"` or non-canonical principals.
pub fn mint_store_auth_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    principal: &str,
) -> Result<String, String> {
    let p = principal.trim();
    if is_store_principal(p) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}principal 'store' is reserved for in-daemon commits"
        ));
    }
    if !is_actor_principal(p) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}cannot mint store token for non-canonical principal '{p}'"
        ));
    }
    let sc = normalize_auth_scope(scope);
    let mac = hmac_sha256(secret, &[sc.as_bytes(), &[0u8], p.as_bytes()]);
    Ok(format!("{p}.{}", hex::encode(mac)))
}

/// Verifies a capability token in constant time and returns its authenticated canonical principal.
/// Rejects `"store"`, bare `"human"`, tampered/wrong-scope MACs, and malformed tokens.
pub fn verify_store_auth_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    token: &str,
) -> Result<String, String> {
    let t = token.trim();
    let Some((principal, hex_mac)) = t.rsplit_once('.') else {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}malformed store auth token"
        ));
    };
    if is_store_principal(principal) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}principal 'store' is forbidden on external RPC sessions"
        ));
    }
    if !is_actor_principal(principal) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}invalid principal '{principal}' in store auth token"
        ));
    }
    let Some(got_mac) = decode_hex_32(hex_mac) else {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}malformed store auth token MAC"
        ));
    };
    let sc = normalize_auth_scope(scope);
    let expected = hmac_sha256(secret, &[sc.as_bytes(), &[0u8], principal.as_bytes()]);
    if !ct_eq_32(&got_mac, &expected) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}invalid store auth token signature"
        ));
    }
    Ok(principal.to_string())
}

/// Mints a host-authorized delegated tag token for `agent:<id>` validated against
/// [`host_protected_writes_rules`] (`delegable_tag_prefixes` minus `non_delegable_tags`).
/// Use [`mint_delegated_tag_token_with_rules`] when a store uses custom [`ProtectedWritesRules`].
pub fn mint_delegated_tag_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    tag: &str,
) -> Result<String, String> {
    mint_delegated_tag_token_with_rules(
        secret,
        scope,
        agent_principal,
        tag,
        &host_protected_writes_rules(),
    )
}

/// Mints a host-authorized delegated tag token for `agent:<id>` validated against `rules`
/// (`rules.delegable_tag_prefixes` minus `rules.non_delegable_tags`).
pub fn mint_delegated_tag_token_with_rules(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    tag: &str,
    rules: &ProtectedWritesRules,
) -> Result<String, String> {
    let ap = agent_principal.trim();
    if !is_agent_principal(ap) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}delegated tag token requires canonical 'agent:<id>', got '{ap}'"
        ));
    }
    let rt = normalize_tag(tag)?;
    if !rules
        .delegable_tag_prefixes
        .iter()
        .any(|p| !p.is_empty() && rt.starts_with(&p.to_ascii_lowercase()))
    {
        return Err(format!(
            "delegated tag token requires delegable tag, got '{rt}'"
        ));
    }
    if rules
        .non_delegable_tags
        .iter()
        .any(|nd| nd.eq_ignore_ascii_case(&rt))
    {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}delegated tag token cannot grant non-delegable tag '{rt}'"
        ));
    }
    let sc = normalize_auth_scope(scope);
    let mac = hmac_sha256(
        secret,
        &[
            STORE_DELEGATED_TAG_SCOPE_PREFIX.as_bytes(),
            sc.as_bytes(),
            &[0u8],
            ap.as_bytes(),
            &[0u8],
            rt.as_bytes(),
        ],
    );
    Ok(format!("{rt}.{}", hex::encode(mac)))
}

/// Verifies a host-authorized delegated tag token for `agent_principal` against
/// [`host_protected_writes_rules`], returning the canonical delegable tag.
/// Use [`verify_delegated_tag_token_with_rules`] when a store uses custom [`ProtectedWritesRules`].
pub fn verify_delegated_tag_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    token: &str,
) -> Result<String, String> {
    verify_delegated_tag_token_with_rules(
        secret,
        scope,
        agent_principal,
        token,
        &host_protected_writes_rules(),
    )
}

/// Verifies a host-authorized delegated tag token for `agent_principal` against `rules`
/// (`rules.delegable_tag_prefixes` minus `rules.non_delegable_tags`), returning the canonical tag.
pub fn verify_delegated_tag_token_with_rules(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    token: &str,
    rules: &ProtectedWritesRules,
) -> Result<String, String> {
    let ap = agent_principal.trim();
    if !is_agent_principal(ap) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}invalid agent principal '{ap}'"
        ));
    }
    let Some((rt, hex_mac)) = token.trim().rsplit_once('.') else {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}malformed delegated tag token"
        ));
    };
    let rt = normalize_tag(rt).map_err(|e| format!("{PERMISSION_DENIED_PREFIX}{e}"))?;
    if !rules
        .delegable_tag_prefixes
        .iter()
        .any(|p| !p.is_empty() && rt.starts_with(&p.to_ascii_lowercase()))
        || rules
            .non_delegable_tags
            .iter()
            .any(|nd| nd.eq_ignore_ascii_case(&rt))
    {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}forbidden delegated tag '{rt}'"
        ));
    }
    let Some(got) = decode_hex_32(hex_mac) else {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}malformed delegated tag token MAC"
        ));
    };
    let sc = normalize_auth_scope(scope);
    let expected = hmac_sha256(
        secret,
        &[
            STORE_DELEGATED_TAG_SCOPE_PREFIX.as_bytes(),
            sc.as_bytes(),
            &[0u8],
            ap.as_bytes(),
            &[0u8],
            rt.as_bytes(),
        ],
    );
    if !ct_eq_32(&got, &expected) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}invalid delegated tag token signature"
        ));
    }
    Ok(rt)
}

/// Derives the `0600` sidecar admin-secret file path adjacent to a Unix store socket.
pub fn socket_admin_token_path(socket_path: &Path) -> PathBuf {
    let mut os = socket_path.as_os_str().to_os_string();
    os.push(".token");
    PathBuf::from(os)
}

/// Writes the 32-byte admin secret hex string atomically with strict `0600` permissions via a
/// random-suffixed `O_CREAT | O_EXCL` (`create_new(true)`) sibling tempfile so pre-existing files
/// or symlinks are never followed and permissive modes cannot be preserved.
pub fn write_admin_token_file(path: &Path, secret: &[u8; 32]) -> Result<(), String> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create token dir {}: {e}", parent.display()))?;
    }
    let hex_secret = hex::encode(secret);
    let nonce = generate_store_secret()?;
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(format!(
        ".tmp.{}.{}",
        std::process::id(),
        hex::encode(&nonce[..16])
    ));
    let tmp = PathBuf::from(tmp_os);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&tmp)
        .map_err(|e| format!("create admin token file {}: {e}", tmp.display()))?;
    if let Err(e) = f.write_all(hex_secret.as_bytes()) {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write admin token file {}: {e}", tmp.display()));
    }
    f.sync_all().ok();
    drop(f);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename admin token file {}: {e}", path.display()));
    }
    Ok(())
}

/// Reads and decodes a 32-byte admin secret from `path` (returns `None` when absent/unreadable).
pub fn read_admin_token_file(path: &Path) -> Option<[u8; 32]> {
    let raw = std::fs::read_to_string(path).ok()?;
    decode_hex_32(&raw)
}

/// Reads `IMP_STORE_ADMIN_TOKEN` from environment if set and valid.
pub fn read_admin_token_env() -> Option<[u8; 32]> {
    let raw = std::env::var(STORE_ADMIN_TOKEN_ENV).ok()?;
    decode_hex_32(&raw)
}

const STORE_SCOPE_TOKEN_ENV: &str = "IMP_STORE_SCOPE_TOKEN";

/// Returns `true` if an env var name is a store auth secret that must never be inherited by
/// untrusted child processes or `Shell` commands unless explicitly minted for that child.
pub fn is_store_secret_env(key: &str) -> bool {
    matches!(
        key,
        STORE_ADMIN_TOKEN_ENV | STORE_AUTH_TOKEN_ENV | STORE_SCOPE_TOKEN_ENV
    )
}

// ---------------------------------------------------------------------------
// Domain-free Scoped State capability tokens (`ScopeToken`, `st1.<b64>.<mac>`)
// ---------------------------------------------------------------------------

/// Default `scope_id` assigned to unscoped callers, nodes, edges, and events.
pub const DEFAULT_SCOPE_ID: &str = "default";
/// Envelope field name used for `scope_id` in event payloads and optional node body hints.
pub const SCOPE_ID_FIELD: &str = "scope_id";
/// Canonical normalized tag prefix carrying a node's `scope_id` envelope (`scope_id:<id>`).
pub const SCOPE_ID_TAG_PREFIX: &str = "scope_id:";
/// Wire prefix for HMAC-SHA256-signed [`ScopeToken`] strings (`st1.<b64url>.<hex_mac>`).
pub const SCOPE_TOKEN_PREFIX: &str = "st1.";
/// Initial monotonic epoch for a newly created scope or a scope without a descriptor node yet.
pub const INITIAL_SCOPE_EPOCH: u64 = 1;
/// Maximum byte length of a canonical `scope_id` (fits `scope_id:<id>` inside `MAX_TAG_LEN` and
/// leaves room for `policy:scope:<id>:<pkg>` inside the 256-byte node ID limit).
pub const MAX_SCOPE_ID_LEN: usize = 112;
/// Maximum byte length of a `ScopeToken` `token_id` nonce.
pub const MAX_SCOPE_TOKEN_ID_LEN: usize = 128;

const SCOPE_TOKEN_DOMAIN: &[u8] = b"scope-token-v1:";

/// Typed error returned by Scoped State token, epoch, envelope, and policy-node operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeError {
    InvalidScopeId(String),
    InvalidClaims(String),
    MalformedToken(String),
    InvalidSignature,
    StoreUidMismatch {
        expected: String,
        got: String,
    },
    Expired {
        expires_at_ms: i64,
        now_ms: i64,
    },
    EpochRevoked {
        scope_id: String,
        token_epoch: u64,
        current_epoch: u64,
    },
    EpochRegression {
        scope_id: String,
        current_epoch: u64,
        attempted_epoch: u64,
    },
    AttenuationViolation(String),
    ActorMismatch {
        token_actor: String,
        caller: String,
    },
    WriteDenied {
        scope_id: String,
    },
    AmbiguousWriteScope,
    ScopeEscape(String),
    OwnerRequired(String),
    InvalidDescriptor(String),
    /// Uniform opaque denial used when a target is absent or outside `read_scopes`.
    Unavailable,
    Backend(String),
}

impl fmt::Display for ScopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pfx = PERMISSION_DENIED_PREFIX;
        match self {
            Self::InvalidScopeId(msg) => write!(f, "invalid scope_id: {msg}"),
            Self::InvalidClaims(msg) => write!(f, "invalid scope token claims: {msg}"),
            Self::MalformedToken(msg) => write!(f, "{pfx}malformed scope token: {msg}"),
            Self::InvalidSignature => write!(f, "{pfx}invalid scope token signature"),
            Self::StoreUidMismatch { expected, got } => {
                write!(
                    f,
                    "{pfx}scope token store_uid mismatch (expected '{expected}', got '{got}')"
                )
            }
            Self::Expired {
                expires_at_ms,
                now_ms,
            } => write!(
                f,
                "{pfx}scope token expired (expires_at_ms={expires_at_ms}, now_ms={now_ms})"
            ),
            Self::EpochRevoked {
                scope_id,
                token_epoch,
                current_epoch,
            } => write!(
                f,
                "{pfx}scope token epoch mismatch for scope '{scope_id}' (token={token_epoch}, current={current_epoch})"
            ),
            Self::EpochRegression {
                scope_id,
                current_epoch,
                attempted_epoch,
            } => write!(
                f,
                "{pfx}scope '{scope_id}' epoch is monotonic (current={current_epoch}, attempted={attempted_epoch})"
            ),
            Self::AttenuationViolation(msg) => {
                write!(f, "{pfx}scope token attenuation violation: {msg}")
            }
            Self::ActorMismatch {
                token_actor,
                caller,
            } => write!(
                f,
                "{pfx}scope token actor '{token_actor}' does not match caller '{caller}'"
            ),
            Self::WriteDenied { scope_id } => {
                write!(f, "{pfx}scope token does not grant write on scope '{scope_id}'")
            }
            Self::AmbiguousWriteScope => write!(
                f,
                "ambiguous target scope_id: token grants multiple write_scopes; specify scope_id explicitly"
            ),
            Self::ScopeEscape(msg) => write!(f, "{pfx}scope escape denied: {msg}"),
            Self::OwnerRequired(msg) => write!(f, "{pfx}{msg}"),
            Self::InvalidDescriptor(msg) => write!(f, "invalid scope descriptor: {msg}"),
            Self::Unavailable => f.write_str(OPAQUE_PERMISSION_DENIED),
            Self::Backend(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ScopeError {}

impl From<ScopeError> for CommitError {
    fn from(err: ScopeError) -> Self {
        let msg = err.to_string();
        match err {
            ScopeError::InvalidScopeId(_)
            | ScopeError::InvalidClaims(_)
            | ScopeError::AmbiguousWriteScope
            | ScopeError::InvalidDescriptor(_) => CommitError::Validation(msg),
            ScopeError::Backend(_) => CommitError::Backend(msg),
            ScopeError::MalformedToken(_)
            | ScopeError::InvalidSignature
            | ScopeError::StoreUidMismatch { .. }
            | ScopeError::Expired { .. }
            | ScopeError::EpochRevoked { .. }
            | ScopeError::EpochRegression { .. }
            | ScopeError::AttenuationViolation(_)
            | ScopeError::ActorMismatch { .. }
            | ScopeError::WriteDenied { .. }
            | ScopeError::ScopeEscape(_)
            | ScopeError::OwnerRequired(_)
            | ScopeError::Unavailable => CommitError::PermissionDenied(msg),
        }
    }
}

/// Validates a canonical `scope_id`.
///
/// Canonical scope IDs are 1..=[`MAX_SCOPE_ID_LEN`] bytes of lowercase ASCII segments separated by
/// `/` (at most [`MAX_SCOPE_INHERITANCE_HOPS`] segments). Each segment is non-empty, neither `.`
/// nor `..`, uses only `[a-z0-9._-]`, and does not start or end with `-` (so `scope_id:<id>`
/// round-trips unchanged through [`normalize_tag`]). Colons (`:`) are disallowed so
/// `policy:scope:<scope_id>` and `policy:scope:<scope_id>:<pkg>` remain unambiguous.
pub fn validate_scope_id(raw: &str) -> Result<&str, ScopeError> {
    if raw.is_empty() {
        return Err(ScopeError::InvalidScopeId("must not be empty".into()));
    }
    if raw.len() > MAX_SCOPE_ID_LEN {
        return Err(ScopeError::InvalidScopeId(format!(
            "exceeds {MAX_SCOPE_ID_LEN} bytes"
        )));
    }
    if raw != raw.trim() {
        return Err(ScopeError::InvalidScopeId(
            "must not have leading or trailing whitespace".into(),
        ));
    }
    let mut count = 0usize;
    for seg in raw.split('/') {
        count += 1;
        if count > MAX_SCOPE_INHERITANCE_HOPS {
            return Err(ScopeError::InvalidScopeId(format!(
                "exceeds {MAX_SCOPE_INHERITANCE_HOPS} '/' segments"
            )));
        }
        if seg.is_empty() {
            return Err(ScopeError::InvalidScopeId(format!(
                "empty '/' segment in '{raw}'"
            )));
        }
        if seg == "." || seg == ".." {
            return Err(ScopeError::InvalidScopeId(format!(
                "relative segment '{seg}' is forbidden in '{raw}'"
            )));
        }
        if seg.starts_with('-') || seg.ends_with('-') {
            return Err(ScopeError::InvalidScopeId(format!(
                "segment '{seg}' in '{raw}' must not start or end with '-'"
            )));
        }
        if !seg
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(ScopeError::InvalidScopeId(format!(
                "segment '{seg}' in '{raw}' must match [a-z0-9._-] (no ':' or uppercase)"
            )));
        }
    }
    Ok(raw)
}

/// Formats the canonical `scope_id:<id>` envelope tag for a validated `scope_id`.
pub fn scope_id_tag(scope_id: &str) -> Result<String, ScopeError> {
    let clean = validate_scope_id(scope_id)?;
    Ok(format!("{SCOPE_ID_TAG_PREFIX}{clean}"))
}

/// Returns `true` when `candidate` is a strict `/`-delimited descendant of `parent`.
pub fn is_strict_child_scope(parent: &str, candidate: &str) -> bool {
    validate_scope_id(parent).is_ok()
        && validate_scope_id(candidate).is_ok()
        && candidate
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
}

/// Signed payload of a [`ScopeToken`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeTokenClaims {
    pub store_uid: String,
    pub token_id: String,
    pub actor: String,
    pub read_scopes: BTreeSet<String>,
    pub write_scopes: BTreeSet<String>,
    pub epochs: BTreeMap<String, u64>,
    pub expires_at_ms: i64,
}

fn validate_scope_token_claims(claims: &ScopeTokenClaims) -> Result<(), ScopeError> {
    if !is_valid_store_uid(&claims.store_uid) {
        return Err(ScopeError::InvalidClaims(format!(
            "invalid store_uid '{}'",
            claims.store_uid
        )));
    }
    if claims.token_id.is_empty()
        || claims.token_id.len() > MAX_SCOPE_TOKEN_ID_LEN
        || claims
            .token_id
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(ScopeError::InvalidClaims(format!(
            "token_id must be 1..={MAX_SCOPE_TOKEN_ID_LEN} non-whitespace bytes"
        )));
    }
    if claims.actor != claims.actor.trim()
        || is_store_principal(&claims.actor)
        || !is_actor_principal(&claims.actor)
    {
        return Err(ScopeError::InvalidClaims(format!(
            "actor must be canonical 'human:<id>' or 'agent:<id>' (got '{}')",
            claims.actor
        )));
    }
    if claims.expires_at_ms <= 0 {
        return Err(ScopeError::InvalidClaims(
            "expires_at_ms must be positive".into(),
        ));
    }
    for s in claims.read_scopes.iter().chain(claims.write_scopes.iter()) {
        validate_scope_id(s)?;
        match claims.epochs.get(s) {
            Some(&ep) if ep >= INITIAL_SCOPE_EPOCH => {}
            Some(&ep) => {
                return Err(ScopeError::InvalidClaims(format!(
                    "epoch for scope '{s}' must be >= {INITIAL_SCOPE_EPOCH} (got {ep})"
                )));
            }
            None => {
                return Err(ScopeError::InvalidClaims(format!(
                    "missing epoch entry for granted scope '{s}'"
                )));
            }
        }
    }
    for (s, &ep) in &claims.epochs {
        validate_scope_id(s)?;
        if ep < INITIAL_SCOPE_EPOCH {
            return Err(ScopeError::InvalidClaims(format!(
                "epoch for scope '{s}' must be >= {INITIAL_SCOPE_EPOCH} (got {ep})"
            )));
        }
    }
    Ok(())
}

/// Unforgeable, HMAC-SHA256-signed Scoped State capability token with private fields.
///
/// Constructed exclusively by [`mint_scope_token`], [`verify_scope_token`], and
/// [`mint_child_scope_token`]. Re-verified against the Store's signing secret, `store_uid`, clock,
/// and live per-scope epochs when bound to a [`crate::Store`].
#[derive(Clone, PartialEq, Eq)]
pub struct ScopeToken {
    claims: ScopeTokenClaims,
    encoded: String,
}

impl fmt::Debug for ScopeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeToken")
            .field("claims", &self.claims)
            .field("encoded", &"<redacted>")
            .finish()
    }
}

impl ScopeToken {
    pub fn store_uid(&self) -> &str {
        &self.claims.store_uid
    }
    pub fn token_id(&self) -> &str {
        &self.claims.token_id
    }
    pub fn actor(&self) -> &str {
        &self.claims.actor
    }
    pub fn read_scopes(&self) -> &BTreeSet<String> {
        &self.claims.read_scopes
    }
    pub fn write_scopes(&self) -> &BTreeSet<String> {
        &self.claims.write_scopes
    }
    pub fn epochs(&self) -> &BTreeMap<String, u64> {
        &self.claims.epochs
    }
    pub fn epoch_for(&self, scope_id: &str) -> Option<u64> {
        self.claims.epochs.get(scope_id).copied()
    }
    pub fn expires_at_ms(&self) -> i64 {
        self.claims.expires_at_ms
    }
    pub fn claims(&self) -> &ScopeTokenClaims {
        &self.claims
    }
    /// Returns the signed wire representation (`st1.<b64url>.<hex_mac>`).
    pub fn as_str(&self) -> &str {
        &self.encoded
    }
    pub fn can_read(&self, scope_id: &str) -> bool {
        self.claims.read_scopes.contains(scope_id)
    }
    pub fn can_write(&self, scope_id: &str) -> bool {
        self.claims.write_scopes.contains(scope_id)
    }
    pub fn is_expired(&self, now_ms: i64) -> bool {
        self.claims.expires_at_ms <= now_ms
    }
    /// Returns `Ok(())` when `self` has not expired at `now_ms`.
    pub fn check_not_expired(&self, now_ms: i64) -> Result<(), ScopeError> {
        if self.is_expired(now_ms) {
            return Err(ScopeError::Expired {
                expires_at_ms: self.claims.expires_at_ms,
                now_ms,
            });
        }
        Ok(())
    }
}

fn scope_token_mac(secret: &[u8; 32], store_uid: &str, body: &str) -> [u8; 32] {
    hmac_sha256(
        secret,
        &[
            SCOPE_TOKEN_DOMAIN,
            store_uid.as_bytes(),
            &[0u8],
            body.as_bytes(),
        ],
    )
}

/// Mints an HMAC-SHA256-signed [`ScopeToken`] bound to `claims.store_uid`.
pub fn mint_scope_token(
    secret: &[u8; 32],
    claims: &ScopeTokenClaims,
) -> Result<ScopeToken, ScopeError> {
    use base64::Engine;
    validate_scope_token_claims(claims)?;
    let raw = serde_json::to_vec(claims)
        .map_err(|e| ScopeError::InvalidClaims(format!("encode scope token: {e}")))?;
    let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
    let mac = scope_token_mac(secret, &claims.store_uid, &body);
    let encoded = format!("{SCOPE_TOKEN_PREFIX}{body}.{}", hex::encode(mac));
    Ok(ScopeToken {
        claims: claims.clone(),
        encoded,
    })
}

/// Verifies a signed `st1.<b64url>.<hex_mac>` [`ScopeToken`] in constant time against `secret`,
/// `expected_store_uid`, and `now_ms` (without parsing the payload before the MAC passes).
pub fn verify_scope_token(
    secret: &[u8; 32],
    expected_store_uid: &str,
    raw_token: &str,
    now_ms: i64,
) -> Result<ScopeToken, ScopeError> {
    use base64::Engine;
    if !is_valid_store_uid(expected_store_uid) {
        return Err(ScopeError::InvalidClaims(format!(
            "invalid expected store_uid '{expected_store_uid}'"
        )));
    }
    let trimmed = raw_token.trim();
    let Some(rest) = trimmed.strip_prefix(SCOPE_TOKEN_PREFIX) else {
        return Err(ScopeError::MalformedToken(format!(
            "expected '{SCOPE_TOKEN_PREFIX}' prefix"
        )));
    };
    let Some((body, hex_mac)) = rest.split_once('.') else {
        return Err(ScopeError::MalformedToken("missing MAC separator".into()));
    };
    if body.is_empty() || hex_mac.len() != 64 {
        return Err(ScopeError::MalformedToken("invalid payload or MAC length".into()));
    }
    let Some(got_mac) = decode_hex_32(hex_mac) else {
        return Err(ScopeError::MalformedToken("invalid hex MAC".into()));
    };
    let expected_mac = scope_token_mac(secret, expected_store_uid, body);
    if !ct_eq_32(&got_mac, &expected_mac) {
        return Err(ScopeError::InvalidSignature);
    }
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body)
        .map_err(|_| ScopeError::MalformedToken("invalid base64url payload".into()))?;
    let claims: ScopeTokenClaims = serde_json::from_slice(&raw)
        .map_err(|e| ScopeError::MalformedToken(format!("invalid JSON claims: {e}")))?;
    if claims.store_uid != expected_store_uid {
        return Err(ScopeError::StoreUidMismatch {
            expected: expected_store_uid.to_string(),
            got: claims.store_uid,
        });
    }
    validate_scope_token_claims(&claims)?;
    let token = ScopeToken {
        claims,
        encoded: trimmed.to_string(),
    };
    token.check_not_expired(now_ms)?;
    Ok(token)
}

/// Validates strict attenuation from `parent` to `child`, returning `child.epochs` augmented with
/// any ancestor scope epochs from `parent` needed to keep strict `/`-child grants revocable when an
/// ancestor scope's epoch advances.
pub(crate) fn validate_scope_attenuation(
    parent: &ScopeTokenClaims,
    child: &ScopeTokenClaims,
) -> Result<BTreeMap<String, u64>, ScopeError> {
    if child.store_uid != parent.store_uid {
        return Err(ScopeError::StoreUidMismatch {
            expected: parent.store_uid.clone(),
            got: child.store_uid.clone(),
        });
    }
    if child.token_id == parent.token_id {
        return Err(ScopeError::AttenuationViolation(
            "child token_id must differ from parent token_id".into(),
        ));
    }
    if is_human_principal(&child.actor) && child.actor != parent.actor {
        return Err(ScopeError::AttenuationViolation(format!(
            "parent '{}' cannot mint child token for human principal '{}'",
            parent.actor, child.actor
        )));
    }
    if child.expires_at_ms > parent.expires_at_ms {
        return Err(ScopeError::AttenuationViolation(format!(
            "child expires_at_ms ({}) exceeds parent ({})",
            child.expires_at_ms, parent.expires_at_ms
        )));
    }
    for r in &child.read_scopes {
        if !parent.read_scopes.contains(r) {
            return Err(ScopeError::AttenuationViolation(format!(
                "child read_scope '{r}' is not in parent read_scopes"
            )));
        }
    }
    for w in &child.write_scopes {
        let allowed = parent.write_scopes.contains(w)
            || parent
                .write_scopes
                .iter()
                .any(|p| is_strict_child_scope(p, w));
        if !allowed {
            return Err(ScopeError::AttenuationViolation(format!(
                "child write_scope '{w}' is neither in parent write_scopes nor a strict '/' child"
            )));
        }
    }
    for (scope, &child_ep) in &child.epochs {
        if let Some(&parent_ep) = parent.epochs.get(scope) {
            if child_ep < parent_ep {
                return Err(ScopeError::AttenuationViolation(format!(
                    "child epoch for '{scope}' ({child_ep}) is lower than parent ({parent_ep})"
                )));
            }
        }
    }
    let mut epochs = child.epochs.clone();
    for s in child.read_scopes.iter().chain(child.write_scopes.iter()) {
        for (parent_scope, &parent_ep) in &parent.epochs {
            if is_strict_child_scope(parent_scope, s) {
                epochs.entry(parent_scope.clone()).or_insert(parent_ep);
            }
        }
    }
    Ok(epochs)
}

/// Mints a strictly attenuated child [`ScopeToken`] from a verified, unexpired `parent` token.
///
/// Enforces:
/// - `parent` passes constant-time HMAC verification against `secret` and is unexpired at `now_ms`,
/// - `child.store_uid == parent.store_uid` and `child.token_id != parent.token_id`,
/// - no escalation to (or impersonation of) another `human:*` principal,
/// - `child.read_scopes ⊆ parent.read_scopes`,
/// - every `w ∈ child.write_scopes` is in `parent.write_scopes` or a strict `/`-child thereof,
/// - `now_ms < child.expires_at_ms <= parent.expires_at_ms`,
/// - `child.epochs[s] >= parent.epochs[s]` for all shared scopes, inheriting any ancestor epoch
///   from `parent.epochs` for strict `/`-child scopes.
///
/// Note: because this function is pure and accepts `child.epochs[s] >= parent.epochs[s]` without
/// reading live Store state, child-minting endpoints must use [`crate::Store::mint_scope_token`]
/// (or cap `child.epochs` to each scope's current live epoch) so callers cannot pre-mint
/// future-epoch tokens that would become valid after a subsequent epoch bump.
pub fn mint_child_scope_token(
    secret: &[u8; 32],
    parent: &ScopeToken,
    child_claims: &ScopeTokenClaims,
    now_ms: i64,
) -> Result<ScopeToken, ScopeError> {
    let verified_parent = verify_scope_token(secret, parent.store_uid(), parent.as_str(), now_ms)?;
    validate_scope_token_claims(child_claims)?;
    let epochs = validate_scope_attenuation(verified_parent.claims(), child_claims)?;
    if child_claims.expires_at_ms <= now_ms {
        return Err(ScopeError::Expired {
            expires_at_ms: child_claims.expires_at_ms,
            now_ms,
        });
    }
    let mut normalized = child_claims.clone();
    normalized.epochs = epochs;
    mint_scope_token(secret, &normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_store_secret_env_covers_admin_auth_and_scope_tokens() {
        for key in [
            "IMP_STORE_ADMIN_TOKEN",
            "IMP_STORE_AUTH_TOKEN",
            "IMP_STORE_SCOPE_TOKEN",
        ] {
            assert!(is_store_secret_env(key), "expected store secret for {key}");
        }
        // Matches exact-case convention of STORE_ADMIN_TOKEN_ENV / STORE_AUTH_TOKEN_ENV.
        for key in [
            "",
            "PATH",
            "IMP_STORE_SOCKET",
            "imp_store_admin_token",
            "imp_store_auth_token",
            "imp_store_scope_token",
        ] {
            assert!(!is_store_secret_env(key), "unexpected store secret for {key}");
        }
    }
}
