//! Domain-free Runner `ScopeToken` handoff, signing-secret resolution, and strict
//! child/sub-agent attenuation strictly above `core/`.
//!
//! Signing secrets are held inside zeroized private wrappers with no raw-byte
//! getter and redacted `Debug` output so they are never placed in agent
//! environments, `Context::trusted()`, prompts, or logs.

use impromptu_core::state::{
    canonical_caller_principal, is_actor_principal,
    is_human_principal, is_store_principal, redact_uri_passwords_in_text,
    validate_caller_principal, Node, StoreBackend, StoreRead, StoreReadResult,
};
use impromptu_core::Context;
use impromptu_store::policy::owned_agent_namespace_owner;
use impromptu_store::{
    generate_store_secret, is_memory_target, is_remote_store_target, is_strict_child_scope,
    parse_scope_descriptor, read_admin_token_file, resolve_shared_store_socket_path,
    scope_descriptor_node_id, socket_admin_token_path, validate_scope_id, verify_scope_token_live,
    AttachedStore, ScopeDescriptor, ScopeToken, Store, SCOPE_TOKEN_PREFIX, STORE_ADMIN_TOKEN_ENV,
};
use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use zeroize::Zeroizing;

#[cfg(feature = "pkg-store-http")]
use impromptu_store_http::{
    validate_http_base_url, AttenuateScopeTokenRequest, BearerToken, HttpStoreClientConfig,
    ScopeTokenResponse, SCOPE_TOKEN_HEADER,
};

/// Trusted-context key carrying only the non-secret active canonical `scope_id`.
pub const TRUSTED_SCOPE_ID: &str = "scope_id";

/// Environment variable name reserved for explicit OOP/HTTP `ScopeToken` handoff.
/// Unconditionally scrubbed from inherited child environments in
/// `crate::runtime::child_spawner` (even under wildcard passthrough).
pub const STORE_SCOPE_TOKEN_ENV: &str = "IMP_STORE_SCOPE_TOKEN";

/// Marks a plugin launched for a scope-bound turn. Carries no secret: it only tells the built-in
/// plugin table to withhold direct Store access.
pub(crate) const SCOPE_BOUND_TURN_ENV: &str = "IMP_SCOPE_BOUND_TURN";

/// Default short-lived lifetime (1 hour) for Runner-minted and CLI-minted `ScopeToken`s.
pub const DEFAULT_TURN_SCOPE_TTL_SECS: u64 = 3_600;

/// Maximum `ScopeToken` lifetime (24 hours), matching `store_http::MAX_SCOPE_TOKEN_TTL_MS`.
pub const MAX_TURN_SCOPE_TTL_SECS: u64 = 24 * 60 * 60;

/// Maximum combined `read_scopes.len() + write_scopes.len()` for minted `ScopeToken`s.
pub const MAX_TURN_SCOPE_COUNT: usize = 64;

const REDACTED: &str = "<redacted>";
#[cfg(not(feature = "pkg-store-http"))]
const REDACTED_SCOPE_TOKEN: &str = "st1.[REDACTED]";

/// Redacts exact secret strings first, then URI passwords, then any `st1.*` token
/// payloads so secrets and signed tokens never leak into error messages or logs.
pub fn redact_scope_error(raw: &str, secrets: &[&str]) -> String {
    let mut scrubbed = raw.to_string();
    for secret in secrets {
        if !secret.is_empty() {
            scrubbed = scrubbed.replace(secret, REDACTED);
        }
    }
    let scrubbed = redact_uri_passwords_in_text(&scrubbed);
    redact_st1_tokens(&scrubbed)
}

#[cfg(feature = "pkg-store-http")]
fn redact_st1_tokens(raw: &str) -> String {
    impromptu_store_http::redact_scope_tokens_in_text(raw)
}

#[cfg(not(feature = "pkg-store-http"))]
fn redact_st1_tokens(raw: &str) -> String {
    if !raw.contains(SCOPE_TOKEN_PREFIX) {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let pfx_len = SCOPE_TOKEN_PREFIX.len();
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find(SCOPE_TOKEN_PREFIX) {
        let start = cursor + rel;
        let preceded = start > 0
            && (bytes[start - 1].is_ascii_alphanumeric()
                || matches!(bytes[start - 1], b'_' | b'-'));
        let body_start = start + pfx_len;
        let mut body_end = body_start;
        while body_end < bytes.len()
            && (bytes[body_end].is_ascii_alphanumeric()
                || matches!(bytes[body_end], b'.' | b'_' | b'-' | b'=' | b'%'))
        {
            body_end += 1;
        }
        if !preceded && body_end > body_start {
            out.push_str(&raw[cursor..start]);
            out.push_str(REDACTED_SCOPE_TOKEN);
            cursor = body_end;
        } else {
            out.push_str(&raw[cursor..body_start]);
            cursor = body_start;
        }
    }
    out.push_str(&raw[cursor..]);
    out
}

/// Validates an environment variable name matching `[A-Za-z_][A-Za-z0-9_]*` so
/// callers cannot accidentally pass a raw secret value in `argv`.
pub(crate) fn validate_scope_env_var_name<'a>(
    field: &str,
    raw: &'a str,
) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    let mut bytes = trimmed.bytes();
    let valid = bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid {
        return Err(format!(
            "{field} must be an environment variable name matching [A-Za-z_][A-Za-z0-9_]* (never pass a raw secret value)"
        ));
    }
    Ok(trimmed)
}

/// Reads a non-empty, trimmed `st1.*` token from `raw_var` without echoing the value.
pub fn read_scope_token_from_env(field: &str, raw_var: &str) -> Result<Zeroizing<String>, String> {
    let var = validate_scope_env_var_name(field, raw_var)?;
    let raw = Zeroizing::new(
        std::env::var(var).map_err(|_| format!("{field} variable '{var}' is unset or empty"))?,
    );
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} variable '{var}' is unset or empty"));
    }
    if !trimmed.starts_with(SCOPE_TOKEN_PREFIX)
        || !trimmed.is_ascii()
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!(
            "{field} variable '{var}' must contain a valid '{SCOPE_TOKEN_PREFIX}' scope token"
        ));
    }
    Ok(Zeroizing::new(trimmed.to_string()))
}

fn decode_hex_secret_32(raw: &str, source_label: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    let mut out = Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(raw.trim(), out.as_mut()).map_err(|_| {
        format!("{source_label} must contain a 64-character hex-encoded 32-byte signing secret")
    })?;
    Ok(out)
}

/// Zeroized 32-byte HMAC-SHA256 `ScopeToken` signing secret with no public raw-byte getter.
#[derive(Clone)]
pub struct ScopeSigningSecret(Arc<Zeroizing<[u8; 32]>>);

impl fmt::Debug for ScopeSigningSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ScopeSigningSecret(<redacted>)")
    }
}

impl ScopeSigningSecret {
    /// Wraps a 32-byte signing secret in a zeroized handle.
    pub fn from_bytes(secret: [u8; 32]) -> Self {
        Self(Arc::new(Zeroizing::new(secret)))
    }

    /// Generates a fresh ephemeral 32-byte signing secret (never persisted to disk).
    pub fn generate_ephemeral() -> Result<Self, String> {
        generate_store_secret().map(Self::from_bytes)
    }

    /// Reads and validates a 64-hex-char signing secret from an environment variable.
    pub fn from_env_var(field: &str, raw_var: &str) -> Result<Self, String> {
        let var = validate_scope_env_var_name(field, raw_var)?;
        let raw = Zeroizing::new(
            std::env::var(var)
                .map_err(|_| format!("{field} variable '{var}' is unset or empty"))?,
        );
        if raw.trim().is_empty() {
            return Err(format!("{field} variable '{var}' is unset or empty"));
        }
        let decoded = decode_hex_secret_32(raw.as_str(), &format!("environment variable '{var}'"))?;
        Ok(Self(Arc::new(decoded)))
    }

    /// Reads and validates a 64-hex-char signing secret from a file.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let secret = read_admin_token_file(path).ok_or_else(|| {
            format!(
                "signing secret file '{}' is missing, unreadable, or not a 64-character hex 32-byte secret",
                path.display()
            )
        })?;
        Ok(Self::from_bytes(secret))
    }

    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        self.0.as_ref()
    }

    pub(crate) fn hex_zeroized(&self) -> Zeroizing<String> {
        Zeroizing::new(hex::encode(self.0.as_ref()))
    }
}

/// Sources consulted when resolving a Store's `ScopeToken` signing secret.
#[derive(Clone, Copy, Default)]
pub struct ScopeSecretLookup<'a> {
    pub store_path: Option<&'a Path>,
    pub store_socket: Option<&'a Path>,
    pub secret_env: Option<&'a str>,
    pub secret_file: Option<&'a Path>,
}

impl fmt::Debug for ScopeSecretLookup<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env_dbg = self
            .secret_env
            .map(|v| validate_scope_env_var_name("--secret-env", v).unwrap_or(REDACTED));
        f.debug_struct("ScopeSecretLookup")
            .field(
                "store_path",
                &self.store_path.map(impromptu_core::state::redact_store_path),
            )
            .field("store_socket", &self.store_socket)
            .field("secret_env", &env_dbg)
            .field("secret_file", &self.secret_file)
            .finish()
    }
}

/// Resolves an existing Store signing secret (failing closed on malformed values),
/// returning `Ok(None)` when no secret is configured in env or `0600` `.token` sidecars.
pub fn resolve_store_scope_secret(
    lookup: ScopeSecretLookup<'_>,
) -> Result<Option<ScopeSigningSecret>, String> {
    if lookup.secret_env.is_some() && lookup.secret_file.is_some() {
        return Err("--secret-env and --secret-file cannot be combined".into());
    }
    if let Some(var) = lookup.secret_env {
        return ScopeSigningSecret::from_env_var("--secret-env", var).map(Some);
    }
    if let Some(path) = lookup.secret_file {
        return ScopeSigningSecret::from_file(path).map(Some);
    }
    if let Ok(raw) = std::env::var(STORE_ADMIN_TOKEN_ENV) {
        let raw = Zeroizing::new(raw);
        if !raw.trim().is_empty() {
            let decoded = decode_hex_secret_32(
                raw.as_str(),
                &format!("environment variable '{STORE_ADMIN_TOKEN_ENV}'"),
            )?;
            return Ok(Some(ScopeSigningSecret(Arc::new(decoded))));
        }
    }
    if let Some(sock) = lookup.store_socket {
        let sidecar = socket_admin_token_path(sock);
        if sidecar.exists() {
            return ScopeSigningSecret::from_file(&sidecar).map(Some);
        }
    }
    if let Some(db_path) = lookup.store_path {
        let raw = db_path.to_string_lossy();
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !is_memory_target(trimmed) && !is_remote_store_target(trimmed) {
            let sock_sidecar = socket_admin_token_path(&resolve_shared_store_socket_path(db_path));
            if sock_sidecar.exists() {
                return ScopeSigningSecret::from_file(&sock_sidecar).map(Some);
            }
            let db_sidecar = socket_admin_token_path(db_path);
            if db_sidecar.exists() {
                return ScopeSigningSecret::from_file(&db_sidecar).map(Some);
            }
        }
    }
    Ok(None)
}

/// Validates and converts `ttl_secs` (`1..=MAX_TURN_SCOPE_TTL_SECS`) to milliseconds.
pub fn validate_scope_ttl_ms(ttl_secs: u64) -> Result<i64, String> {
    if ttl_secs == 0 || ttl_secs > MAX_TURN_SCOPE_TTL_SECS {
        return Err(format!(
            "scope token TTL must be between 1 and {MAX_TURN_SCOPE_TTL_SECS} seconds (got {ttl_secs})"
        ));
    }
    i64::try_from(ttl_secs)
        .ok()
        .and_then(|s| s.checked_mul(1_000))
        .ok_or_else(|| "scope token TTL overflow".to_string())
}

/// Validates a canonical actor principal (`agent:<id>` or `human:<id>`), rejecting `store`.
pub fn normalize_scope_actor(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("scope token actor must not be empty".into());
    }
    let canon = canonical_caller_principal(trimmed)
        .map_err(|e| format!("invalid scope token actor '{trimmed}': {e}"))?;
    if is_store_principal(&canon) || !is_actor_principal(&canon) {
        return Err(format!(
            "scope token actor must be canonical 'human:<id>' or 'agent:<id>' (got '{canon}')"
        ));
    }
    Ok(canon)
}

fn validate_scope_sets(
    read_scopes: &BTreeSet<String>,
    write_scopes: &BTreeSet<String>,
) -> Result<(), String> {
    if read_scopes.len().saturating_add(write_scopes.len()) > MAX_TURN_SCOPE_COUNT {
        return Err(format!(
            "combined read_scopes and write_scopes exceed maximum {MAX_TURN_SCOPE_COUNT}"
        ));
    }
    for s in read_scopes.iter().chain(write_scopes.iter()) {
        validate_scope_id(s).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Domain-free scope specification for launching a Runner/agent turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnScopeSpec {
    pub scope_id: String,
    pub read_scopes: BTreeSet<String>,
    pub write_scopes: BTreeSet<String>,
    pub ttl_secs: u64,
}

impl TurnScopeSpec {
    /// Builds a read/write turn scope bound strictly to a single canonical `scope_id`.
    pub fn for_scope(scope_id: &str) -> Result<Self, String> {
        let clean = validate_scope_id(scope_id.trim()).map_err(|e| e.to_string())?;
        let set = BTreeSet::from([clean.to_string()]);
        Ok(Self {
            scope_id: clean.to_string(),
            read_scopes: set.clone(),
            write_scopes: set,
            ttl_secs: DEFAULT_TURN_SCOPE_TTL_SECS,
        })
    }

    /// Builds a validated turn scope with explicit `read_scopes`, `write_scopes`, and `ttl_secs`.
    pub fn new(
        scope_id: &str,
        read_scopes: BTreeSet<String>,
        write_scopes: BTreeSet<String>,
        ttl_secs: u64,
    ) -> Result<Self, String> {
        let clean = validate_scope_id(scope_id.trim()).map_err(|e| e.to_string())?;
        validate_scope_sets(&read_scopes, &write_scopes)?;
        let _ = validate_scope_ttl_ms(ttl_secs)?;
        if !read_scopes.contains(clean) && !write_scopes.contains(clean) {
            return Err(format!(
                "active scope_id '{clean}' must be included in read_scopes or write_scopes"
            ));
        }
        Ok(Self {
            scope_id: clean.to_string(),
            read_scopes,
            write_scopes,
            ttl_secs,
        })
    }

    /// Returns a copy with `write_scopes` cleared (for read-only Store mounts).
    pub fn as_read_only(&self) -> Self {
        let mut out = self.clone();
        out.write_scopes.clear();
        out
    }
}

/// Request to mint a strictly attenuated child `ScopeToken` for a sub-agent or disposable turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChildScopeRequest {
    /// Child actor principal (canonicalized to `agent:<id>` or `human:<id>`).
    pub actor: String,
    /// Optional subset of `parent.read_scopes` (`None` inherits `parent.read_scopes`).
    pub read_scopes: Option<BTreeSet<String>>,
    /// Optional narrowed write scopes (`None` inherits `parent.write_scopes`, or empty when `read_only`).
    pub write_scopes: Option<BTreeSet<String>>,
    /// When `true`, forces `write_scopes` to be empty.
    pub read_only: bool,
    /// Optional explicit expiry ceiling in epoch ms; rejected if `> parent.expires_at_ms` or `<= now_ms`.
    pub expires_at_ms: Option<i64>,
    /// Optional relative TTL in seconds; clamped to `parent.expires_at_ms` when `expires_at_ms` is `None`.
    pub ttl_secs: Option<u64>,
    /// Optional strict `/`-child write sub-scope (e.g. `proj-a/turn-1`) for a disposable turn.
    pub disposable_write_scope: Option<String>,
}

/// Non-secret metadata projected onto `Context::extensions` for a scope-bound turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnScopeInfo {
    pub active_scope_id: String,
    pub token_id: String,
    pub actor: String,
    pub read_scopes: BTreeSet<String>,
    pub write_scopes: BTreeSet<String>,
    pub expires_at_ms: i64,
}

impl TurnScopeInfo {
    pub fn from_token(active_scope_id: String, token: &ScopeToken) -> Self {
        Self {
            active_scope_id,
            token_id: token.token_id().to_string(),
            actor: token.actor().to_string(),
            read_scopes: token.read_scopes().clone(),
            write_scopes: token.write_scopes().clone(),
            expires_at_ms: token.expires_at_ms(),
        }
    }
}

fn read_raw_scope_descriptor(
    backend: &dyn StoreBackend,
    scope_id: &str,
) -> Result<Option<ScopeDescriptor>, String> {
    let nid = scope_descriptor_node_id(scope_id).map_err(|e| e.to_string())?;
    match backend.read(StoreRead::Node { id: nid })? {
        StoreReadResult::Node(Some(n)) if !n.deleted => parse_scope_descriptor(scope_id, &n.body)
            .map(Some)
            .map_err(|e| e.to_string()),
        StoreReadResult::Node(_) => Ok(None),
        other => Err(format!(
            "unexpected Node read result for scope '{scope_id}': {other:?}"
        )),
    }
}

/// Reads the nearest existing `ScopeDescriptor` for `scope_id` or its `/`-ancestors.
pub(crate) fn nearest_scope_descriptor(
    backend: &dyn StoreBackend,
    scope_id: &str,
) -> Result<Option<ScopeDescriptor>, String> {
    let mut cur = scope_id;
    loop {
        if let Some(desc) = read_raw_scope_descriptor(backend, cur)? {
            return Ok(Some(desc));
        }
        let Some((parent, _)) = cur.rsplit_once('/') else {
            return Ok(None);
        };
        cur = parent;
    }
}

/// Rejects narrowing into a new strict `/`-child write scope whose nearest existing
/// descriptor is owned by a different human than the covering parent write scope's
/// nearest descriptor (matching `store_http` attenuation ownership rules).
fn check_attenuated_write_scope_owners(
    backend: &dyn StoreBackend,
    parent: &ScopeToken,
    child_write_scopes: &BTreeSet<String>,
) -> Result<(), String> {
    for w in child_write_scopes {
        if parent.write_scopes().contains(w) {
            continue;
        }
        let covering = parent
            .write_scopes()
            .iter()
            .filter(|p| is_strict_child_scope(p, w))
            .max_by_key(|p| p.len())
            .ok_or_else(|| {
                format!(
                    "permission denied: scope token attenuation violation: child write_scope '{w}' is neither in parent write_scopes nor a strict '/' child"
                )
            })?;
        let Some(child_desc) = nearest_scope_descriptor(backend, w)? else {
            continue;
        };
        let parent_desc = nearest_scope_descriptor(backend, covering)?;
        if parent_desc
            .as_ref()
            .is_none_or(|pd| pd.owner != child_desc.owner)
        {
            return Err(format!(
                "permission denied: cannot attenuate write scope '{w}' across a different scope owner"
            ));
        }
    }
    Ok(())
}

/// Returns `true` when a live principal node carries any baseline revocation tag
/// (trimmed, ASCII case-insensitive). Mirrors `impromptu_core` approval and
/// `impromptu_store` baseline revocation tags without widening `store`'s API.
pub(crate) fn principal_node_is_revoked(node: &Node) -> bool {
    const REVOKED_TAGS: [&str; 7] = [
        "disabled",
        "status:disabled",
        "status:suspended",
        "status:revoked",
        "role:revoked",
        "rbac:denied",
        "revoked",
    ];
    !node.deleted
        && node.tags.iter().any(|t| {
            let trimmed = t.trim();
            REVOKED_TAGS.iter().any(|r| trimmed.eq_ignore_ascii_case(r))
        })
}

/// Mints a strictly attenuated child `ScopeToken` against `parent_store`'s live
/// epochs, re-verifying parent liveness, matching parent epochs, and child
/// strict-subscope ownership after minting to close concurrent-bump races.
pub fn mint_attenuated_child_token(
    parent_store: &Store,
    secret: &ScopeSigningSecret,
    req: &ChildScopeRequest,
) -> Result<ScopeToken, String> {
    let parent = parent_store.scope_token().ok_or_else(|| {
        "cannot attenuate child scope token from an unscoped Store handle".to_string()
    })?;
    let actor = normalize_scope_actor(&req.actor)?;
    if is_human_principal(&actor) && actor != parent.actor() {
        return Err(format!(
            "permission denied: parent '{}' cannot mint child scope token for human principal '{actor}'",
            parent.actor()
        ));
    }
    if actor != parent.actor() && !is_human_principal(&actor) {
        validate_caller_principal("actor", &actor)?;
        let parent_is_human = is_human_principal(parent.actor());
        let parent_owner = if parent_is_human {
            Some(parent.actor().to_string())
        } else {
            owned_agent_namespace_owner(parent.actor())
        };
        let child_owner = owned_agent_namespace_owner(&actor);
        if let Some(ref co) = child_owner {
            if parent_owner.as_deref() != Some(co.as_str()) {
                return Err(
                    "permission denied: cannot attenuate scope token for another owner's agent namespace"
                        .into(),
                );
            }
        } else if !parent_is_human && parent_owner.is_some() {
            return Err(
                "permission denied: owned agent cannot attenuate scope token to an unowned agent principal"
                    .into(),
            );
        }
    }
    let read_scopes = req
        .read_scopes
        .clone()
        .unwrap_or_else(|| parent.read_scopes().clone());
    let write_scopes = if req.read_only {
        if req.disposable_write_scope.is_some()
            || req.write_scopes.as_ref().is_some_and(|ws| !ws.is_empty())
        {
            return Err(
                "permission denied: read-only child scope request cannot grant write_scopes".into(),
            );
        }
        BTreeSet::new()
    } else if let Some(ref sub) = req.disposable_write_scope {
        let clean = validate_scope_id(sub.trim()).map_err(|e| e.to_string())?;
        if !parent
            .write_scopes()
            .iter()
            .any(|p| is_strict_child_scope(p, clean))
        {
            return Err(format!(
                "permission denied: disposable write scope '{clean}' must be a strict '/' child of a parent write scope"
            ));
        }
        if req.write_scopes.is_some() {
            return Err(
                "child scope request cannot set both write_scopes and disposable_write_scope"
                    .into(),
            );
        }
        BTreeSet::from([clean.to_string()])
    } else {
        req.write_scopes
            .clone()
            .unwrap_or_else(|| parent.write_scopes().clone())
    };
    validate_scope_sets(&read_scopes, &write_scopes)?;

    let now_ms = parent_store.now_ms();
    let expires_at_ms = match (req.expires_at_ms, req.ttl_secs) {
        (Some(_), Some(_)) => {
            return Err("child scope request cannot set both expires_at_ms and ttl_secs".into());
        }
        (Some(exp), None) => {
            if exp <= now_ms {
                return Err(
                    "permission denied: child scope token expires_at_ms must be in the future"
                        .into(),
                );
            }
            if exp > parent.expires_at_ms() {
                return Err(format!(
                    "permission denied: scope token attenuation violation: child expires_at_ms ({exp}) exceeds parent ({})",
                    parent.expires_at_ms()
                ));
            }
            exp
        }
        (None, Some(ttl)) => {
            let ttl_ms = validate_scope_ttl_ms(ttl)?;
            let candidate = now_ms
                .checked_add(ttl_ms)
                .ok_or_else(|| "scope token expiry overflow".to_string())?;
            candidate.min(parent.expires_at_ms())
        }
        (None, None) => parent.expires_at_ms(),
    };
    if expires_at_ms <= now_ms {
        return Err("permission denied: parent scope token has expired".into());
    }

    let raw_backend = parent_store.backend().as_ref();
    verify_scope_token_live(raw_backend, parent).map_err(|e| e.to_string())?;
    check_attenuated_write_scope_owners(raw_backend, parent, &write_scopes)?;

    let child = parent_store
        .mint_scope_token(
            secret.as_bytes(),
            &actor,
            read_scopes,
            write_scopes.clone(),
            expires_at_ms,
        )
        .map_err(|e| {
            let sec_hex = secret.hex_zeroized();
            redact_scope_error(&e.to_string(), &[sec_hex.as_str(), parent.as_str()])
        })?;

    // Re-verify parent liveness, matching parent epochs, and child ownership/liveness
    // after minting to close concurrent epoch-bump or descriptor-creation races.
    verify_scope_token_live(raw_backend, parent).map_err(|e| e.to_string())?;
    for (scope, &parent_ep) in parent.epochs() {
        if let Some(child_ep) = child.epoch_for(scope) {
            if child_ep != parent_ep {
                return Err(format!(
                    "permission denied: scope '{scope}' epoch changed concurrently during attenuation"
                ));
            }
        }
    }
    check_attenuated_write_scope_owners(raw_backend, parent, &write_scopes)?;
    verify_scope_token_live(raw_backend, &child).map_err(|e| e.to_string())?;
    Ok(child)
}

/// Live Runner-owned `ScopeToken` session wrapping a scope-bound in-process [`Store`].
#[derive(Clone)]
pub struct TurnScopeSession {
    active_scope_id: String,
    token: ScopeToken,
    secret: ScopeSigningSecret,
    store: Store,
}

impl fmt::Debug for TurnScopeSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnScopeSession")
            .field("active_scope_id", &self.active_scope_id)
            .field("token", &self.token)
            .field("secret", &self.secret)
            .finish_non_exhaustive()
    }
}

impl TurnScopeSession {
    /// Mints a short-lived signed `ScopeToken` for `(actor, spec)` and binds `store`
    /// via [`Store::with_signed_scope_token`].
    pub fn bind_store(
        store: Store,
        actor: &str,
        spec: &TurnScopeSpec,
        secret: ScopeSigningSecret,
    ) -> Result<Self, String> {
        let canon_actor = normalize_scope_actor(actor)?;
        let clean_scope = validate_scope_id(&spec.scope_id).map_err(|e| e.to_string())?;
        validate_scope_sets(&spec.read_scopes, &spec.write_scopes)?;
        let ttl_ms = validate_scope_ttl_ms(spec.ttl_secs)?;
        let now_ms = store.now_ms();
        let expires_at_ms = now_ms
            .checked_add(ttl_ms)
            .ok_or_else(|| "scope token expiry overflow".to_string())?;
        let token = store
            .mint_scope_token(
                secret.as_bytes(),
                &canon_actor,
                spec.read_scopes.clone(),
                spec.write_scopes.clone(),
                expires_at_ms,
            )
            .map_err(|e| redact_scope_error(&e.to_string(), &[]))?;
        let scoped = store
            .with_signed_scope_token(secret.as_bytes(), token.as_str())
            .map_err(|e| redact_scope_error(&e.to_string(), &[token.as_str()]))?;
        Ok(Self {
            active_scope_id: clean_scope.to_string(),
            token,
            secret,
            store: scoped,
        })
    }

    /// Verifies a pre-minted signed `st1.*` token and binds `store` via
    /// [`Store::with_signed_scope_token`].
    pub fn bind_signed_token(
        store: Store,
        raw_token: &str,
        secret: ScopeSigningSecret,
        active_scope_id: Option<&str>,
    ) -> Result<Self, String> {
        let scoped = store
            .with_signed_scope_token(secret.as_bytes(), raw_token)
            .map_err(|e| redact_scope_error(&e.to_string(), &[raw_token.trim()]))?;
        let token = scoped
            .scope_token()
            .cloned()
            .ok_or_else(|| "store failed to retain verified scope token".to_string())?;
        let active = match active_scope_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                let clean = validate_scope_id(raw).map_err(|e| e.to_string())?;
                if !token.can_read(clean) && !token.can_write(clean) {
                    return Err(format!(
                        "permission denied: active scope_id '{clean}' is not granted by the bound scope token"
                    ));
                }
                clean.to_string()
            }
            None => {
                if token.write_scopes().len() == 1 {
                    token
                        .write_scopes()
                        .iter()
                        .next()
                        .cloned()
                        .ok_or_else(|| "missing write scope".to_string())?
                } else if token.read_scopes().len() == 1 && token.write_scopes().is_empty() {
                    token
                        .read_scopes()
                        .iter()
                        .next()
                        .cloned()
                        .ok_or_else(|| "missing read scope".to_string())?
                } else {
                    return Err(
                        "bound scope token grants multiple (or zero) scopes; pass --scope-id explicitly"
                            .into(),
                    );
                }
            }
        };
        Ok(Self {
            active_scope_id: active,
            token,
            secret,
            store: scoped,
        })
    }

    pub fn active_scope_id(&self) -> &str {
        &self.active_scope_id
    }

    pub fn token(&self) -> &ScopeToken {
        &self.token
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn info(&self) -> TurnScopeInfo {
        TurnScopeInfo::from_token(self.active_scope_id.clone(), &self.token)
    }

    /// Mints a strictly attenuated child `ScopeToken` and returns a new bound
    /// [`TurnScopeSession`] for a sub-agent or disposable turn.
    pub fn attenuate_child(&self, req: &ChildScopeRequest) -> Result<Self, String> {
        let child_token = mint_attenuated_child_token(&self.store, &self.secret, req)?;
        let child_store = self
            .store
            .clone()
            .with_signed_scope_token(self.secret.as_bytes(), child_token.as_str())
            .map_err(|e| redact_scope_error(&e.to_string(), &[child_token.as_str()]))?;
        let active = if child_token.can_read(&self.active_scope_id)
            || child_token.can_write(&self.active_scope_id)
        {
            self.active_scope_id.clone()
        } else {
            child_token
                .write_scopes()
                .iter()
                .chain(child_token.read_scopes().iter())
                .next()
                .cloned()
                .unwrap_or_else(|| self.active_scope_id.clone())
        };
        Ok(Self {
            active_scope_id: active,
            token: child_token,
            secret: self.secret.clone(),
            store: child_store,
        })
    }

    /// Attaches this session's signed `ScopeToken` to an outbound `HttpStoreClientConfig`.
    #[cfg(feature = "pkg-store-http")]
    pub fn apply_to_http_config(
        &self,
        cfg: HttpStoreClientConfig,
    ) -> Result<HttpStoreClientConfig, String> {
        attach_scope_token_to_http_config(cfg, self.token.as_str())
    }
}

/// Projects non-secret active scope metadata (`trusted["scope_id"]` and [`TurnScopeInfo`])
/// and refreshes `AttachedBackend` from the primary scoped [`AttachedStore`] (never
/// placing the signing secret or raw token string into `ctx.trusted()` or prompts).
pub fn project_context_scope(ctx: &mut Context, active_scope_id: &str, token: &ScopeToken) {
    use impromptu_core::tool::ContextToolExt as _;
    ctx.set_trusted(TRUSTED_SCOPE_ID, active_scope_id);
    ctx.extensions.insert(TurnScopeInfo::from_token(
        active_scope_id.to_string(),
        token,
    ));
    if let Some(att) = ctx.extensions.get::<AttachedStore>() {
        ctx.extensions.insert(att.to_attached_backend());
    }
}

/// Attaches a signed `st1.*` `ScopeToken` to an outbound [`HttpStoreClientConfig`]
/// via [`HttpStoreClientConfig::with_scope_token`], validating upfront and redacting
/// any token material from errors.
#[cfg(feature = "pkg-store-http")]
pub fn attach_scope_token_to_http_config(
    cfg: HttpStoreClientConfig,
    raw_token: &str,
) -> Result<HttpStoreClientConfig, String> {
    let trimmed = raw_token.trim();
    if !trimmed.starts_with(SCOPE_TOKEN_PREFIX) {
        return Err(format!(
            "scope token must carry the '{SCOPE_TOKEN_PREFIX}' prefix"
        ));
    }
    let bearer =
        BearerToken::new(trimmed).map_err(|e| redact_scope_error(&e.to_string(), &[trimmed]))?;
    let updated = cfg.with_scope_token(bearer);
    updated
        .validated()
        .map_err(|e| redact_scope_error(&e.to_string(), &[trimmed]))?;
    Ok(updated)
}

/// Validates and normalizes a `store_http` base URL via [`validate_http_base_url`],
/// rejecting embedded credentials (username or password) and, unless
/// `allow_insecure_http` is set, plaintext `http://` to non-loopback hosts.
#[cfg(feature = "pkg-store-http")]
pub(crate) fn validate_scope_http_url(
    raw_url: &str,
    allow_insecure_http: bool,
    secrets: &[&str],
) -> Result<String, String> {
    let normalized = validate_http_base_url(raw_url)
        .map_err(|e| redact_scope_error(&format!("invalid store URL: {e}"), secrets))?;
    let parsed = reqwest::Url::parse(&normalized)
        .map_err(|e| redact_scope_error(&format!("invalid store URL: {e}"), secrets))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("store URL must use http:// or https://".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("store URL must not embed credentials (use --auth-token-env)".into());
    }
    if parsed.scheme() == "http" && !allow_insecure_http {
        let host = parsed.host_str().unwrap_or("");
        if !impromptu_core::pkg::runtime::is_loopback_host(host) {
            return Err(format!(
                "store URL uses plaintext http:// to non-loopback host '{host}'; use https:// or pass --allow-insecure-http"
            ));
        }
    }
    Ok(normalized)
}

/// Bounded, redirect-free JSON request helper for `store_http` Scope control-plane routes.
/// Callers must enforce their own `allow_insecure_http` policy via [`validate_scope_http_url`].
#[cfg(feature = "pkg-store-http")]
pub(crate) async fn send_scope_http_json<T: serde::de::DeserializeOwned>(
    base_url: &str,
    method: reqwest::Method,
    segments: &[&str],
    auth_token: &str,
    bound_scope_token: Option<&str>,
    body: Option<&serde_json::Value>,
    extra_secrets: &[&str],
) -> Result<T, String> {
    const MAX_RESP_BYTES: usize = 1024 * 1024;
    let mut secrets: Vec<&str> = Vec::with_capacity(2 + extra_secrets.len());
    secrets.push(auth_token.trim());
    if let Some(st) = bound_scope_token {
        secrets.push(st.trim());
    }
    secrets.extend_from_slice(extra_secrets);
    let normalized = validate_scope_http_url(base_url, true, &secrets)?;
    let mut url = reqwest::Url::parse(normalized.trim_end_matches('/'))
        .map_err(|e| redact_scope_error(&format!("invalid store URL: {e}"), &secrets))?;
    url.path_segments_mut()
        .map_err(|()| "invalid store base URL".to_string())?
        .pop_if_empty()
        .extend(segments.iter().copied());
    let mut client_builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(15));
    if url
        .host_str()
        .is_some_and(impromptu_core::pkg::runtime::is_loopback_host)
    {
        client_builder = client_builder.no_proxy();
    }
    let client = client_builder
        .build()
        .map_err(|e| redact_scope_error(&format!("failed to build HTTP client: {e}"), &secrets))?;
    let mut auth_hdr =
        reqwest::header::HeaderValue::from_str(&format!("Bearer {}", auth_token.trim()))
            .map_err(|_| "invalid Authorization header characters".to_string())?;
    auth_hdr.set_sensitive(true);
    let mut builder = client
        .request(method, url)
        .header(reqwest::header::AUTHORIZATION, auth_hdr);
    if let Some(st) = bound_scope_token {
        let mut st_hdr = reqwest::header::HeaderValue::from_str(st.trim())
            .map_err(|_| "invalid scope token header characters".to_string())?;
        st_hdr.set_sensitive(true);
        builder = builder.header(SCOPE_TOKEN_HEADER, st_hdr);
    }
    if let Some(payload) = body {
        builder = builder.json(payload);
    }
    let mut resp = builder
        .send()
        .await
        .map_err(|e| redact_scope_error(&format!("scope HTTP request failed: {e}"), &secrets))?;
    let status = resp.status();
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| redact_scope_error(&format!("scope HTTP read failed: {e}"), &secrets))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_RESP_BYTES {
            return Err("scope HTTP response exceeded 1 MiB limit".into());
        }
        buf.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        let text = String::from_utf8_lossy(&buf);
        return Err(redact_scope_error(
            &format!(
                "scope request failed (HTTP {}): {}",
                status.as_u16(),
                text.trim()
            ),
            &secrets,
        ));
    }
    serde_json::from_slice::<T>(&buf)
        .map_err(|e| redact_scope_error(&format!("invalid scope response JSON: {e}"), &secrets))
}

/// Calls `POST /api/v1/scope-tokens/attenuate` on a remote `store_http` server to
/// mint a strictly attenuated child `ScopeToken` against live server epochs.
///
/// Unscoped active human owners supply `req.parent_token` (and may attenuate to
/// another permitted `agent:*` actor); scope-bound callers pass `bound_scope_token`
/// (or an `st1.*` `auth_token`) and are restricted by the server to self-attenuation
/// (`req.actor == parent.actor`).
#[cfg(feature = "pkg-store-http")]
pub async fn attenuate_scope_token_http(
    base_url: &str,
    auth_token: &str,
    bound_scope_token: Option<&str>,
    req: &AttenuateScopeTokenRequest,
) -> Result<ScopeTokenResponse, String> {
    let extra: Vec<&str> = req.parent_token.as_deref().into_iter().collect();
    let normalized = validate_scope_http_url(base_url, false, &extra)?;
    let payload = serde_json::to_value(req)
        .map_err(|e| redact_scope_error(&format!("encode attenuate request: {e}"), &extra))?;
    send_scope_http_json(
        &normalized,
        reqwest::Method::POST,
        &["api", "v1", "scope-tokens", "attenuate"],
        auth_token,
        bound_scope_token,
        Some(&payload),
        &extra,
    )
    .await
}
