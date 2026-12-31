//! Fail-closed identity validation, constant-time SHA-256 bearer-token lookup,
//! `0600` digest-only token registry persistence, strict `Origin` checks, and
//! client configuration rendering for [`super::ExternalMcpServer`].

use crate::config::normalize_agent_principal;
use crate::{generate_random_secret, generate_random_uid};
use crate::hook_bridge::{
    generate_session_token, scrub_and_remove_file, set_mode, write_ephemeral_file_0600,
};
use crate::mcp_bridge::{
    extract_bearer_token, is_loopback_origin, parse_http_host_port, validate_private_bridge_file,
    IMPROMPTU_MCP_MOUNT_NAME, MAX_MCP_BEARER_TOKEN_BYTES,
};
use axum::http::{header, HeaderMap};
use impromptu_core::redact::{ZeroizingSecret, REDACTED};
use impromptu_core::state::epoch_now_ms;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt;
use std::io::Read as _;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use subtle::ConstantTimeEq;

/// Default filename for the owner-only (`0600`) external MCP agent token registry.
pub const DEFAULT_MCP_TOKENS_FILENAME: &str = "mcp-agents.toml";
/// Prefix stamped on freshly minted external MCP bearer tokens.
pub const MCP_AGENT_TOKEN_PREFIX: &str = "imp_mcp_";
/// Current schema version of [`McpTokenRegistryFile`].
pub const MCP_TOKEN_REGISTRY_SCHEMA_VERSION: u32 = 1;
/// Minimum accepted bearer token length (bytes) when registering an external MCP agent.
pub const MIN_MCP_BEARER_TOKEN_BYTES: usize = 16;
/// Maximum display name length (bytes).
pub const MAX_DISPLAY_NAME_BYTES: usize = 128;
/// Maximum size of a `mcp-agents.toml` registry file (bytes).
pub const MAX_MCP_TOKEN_REGISTRY_BYTES: u64 = 256 * 1024;
/// Maximum number of agent entries accepted in a single registry file.
pub const MAX_MCP_REGISTERED_AGENTS: usize = 128;
const MAX_ENV_VAR_NAME_BYTES: usize = 128;
const SHA256_HEX_LEN: usize = 64;
const UUID_CANONICAL_LEN: usize = 36;
const MAX_AGENT_PRINCIPAL_BYTES: usize = 64;
const SESSION_SUFFIX_BYTES: usize = 6;
const SESSION_SUFFIX_HEX_LEN: usize = SESSION_SUFFIX_BYTES * 2;
const SESSION_DISPLAY_SHORT_LEN: usize = 8;
const TOKEN_FINGERPRINT_BYTES: usize = 16;
const SESSION_NAME_DOMAIN: &[u8] = b"imp-mcp-session-v1\0";
const TOKEN_FINGERPRINT_DOMAIN: &[u8] = b"imp-mcp-token-fp-v1\0";
const STDIO_OWNER_DOMAIN: &[u8] = b"imp-mcp-stdio-v1\0";

/// JSON Schema regex matching canonical RFC 9562 UUIDs (versions 1..=8, variant 1).
pub(crate) const SESSION_UUID_PATTERN: &str =
    "^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[1-8][0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}$";

/// Controls whether each MCP session UUID spawns a dedicated Store agent actor
/// or pins to the authenticated token's single `agent:<name>` principal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpSessionMode {
    /// Spawn and maintain a dedicated `agent:<prefix>-<12hex>` Store actor and
    /// `McpCursorState` per session UUID (default; requires a Store backend that
    /// accepts commits for derived `agent:*` principals, such as direct SQLite,
    /// PostgreSQL, or memory Stores).
    #[default]
    Dynamic,
    /// Pin all sessions of a bearer token to its single `agent:<name>` Store actor
    /// while still isolating each session UUID's inbox cursor under
    /// `state:agent:<name>:agents.mcp.cursor.<uuid>` (required for principal-bound
    /// upstream `http(s)://` Store peer tokens).
    Static,
}

impl McpSessionMode {
    /// Returns the canonical wire label (`"dynamic"` or `"static"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dynamic => "dynamic",
            Self::Static => "static",
        }
    }
}

/// Validated, canonical lowercase RFC 9562 UUID (versions 1..=8, variant 1;
/// rejects nil, max, and malformed identifiers) identifying an external MCP session.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionUuid(String);

impl SessionUuid {
    /// Generates a fresh CSPRNG RFC 9562 UUIDv4 in canonical lowercase `8-4-4-4-12` form.
    pub fn new_v4() -> Result<Self, String> {
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&generate_random_secret()?[..16]);
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let h = hex::encode(bytes);
        Ok(Self(format!(
            "{}-{}-{}-{}-{}",
            &h[0..8],
            &h[8..12],
            &h[12..16],
            &h[16..20],
            &h[20..32],
        )))
    }

    /// Parses and normalizes a canonical RFC 9562 UUID string (e.g. UUIDv4 or UUIDv7)
    /// to lowercase, rejecting nil/max UUIDs and malformed inputs.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let bytes = trimmed.as_bytes();
        let valid_layout = bytes.len() == UUID_CANONICAL_LEN
            && bytes.iter().enumerate().all(|(i, &ch)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    ch == b'-'
                } else {
                    ch.is_ascii_hexdigit()
                }
            });
        if !valid_layout
            || !matches!(bytes[14], b'1'..=b'8')
            || !matches!(bytes[19], b'8' | b'9' | b'a' | b'b' | b'A' | b'B')
        {
            return Err(
                "session_id must be a valid RFC 9562 UUID (e.g. UUIDv4 or UUIDv7, \
                 xxxxxxxx-xxxx-[1-8]xxx-[89ab]xxx-xxxxxxxxxxxx; nil/max UUIDs are rejected)"
                    .into(),
            );
        }
        Ok(Self(trimmed.to_ascii_lowercase()))
    }

    /// Returns the canonical 36-byte lowercase UUID string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SessionUuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SessionUuid").field(&self.0).finish()
    }
}

impl fmt::Display for SessionUuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for SessionUuid {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Constant-time equality check over two 32-byte SHA-256 owner digests.
pub(crate) fn digest_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    bool::from(a.as_slice().ct_eq(b.as_slice()))
}

/// Computes a domain-separated, double-hashed 32-hex-char fingerprint of a token's
/// SHA-256 digest so Store actor metadata can verify ownership across restarts
/// without storing the raw `token_sha256` digest.
pub(crate) fn token_fingerprint(token_sha256: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(TOKEN_FINGERPRINT_DOMAIN);
    hasher.update(token_sha256);
    hex::encode(&hasher.finalize()[..TOKEN_FINGERPRINT_BYTES])
}

/// Computes a domain-separated synthetic owner digest for a local stdio MCP `--name`.
pub(crate) fn stdio_owner_digest(name: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(STDIO_OWNER_DOMAIN);
    hasher.update(name.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&hasher.finalize());
    out
}

/// Deterministically derives a valid bare session agent slug (`<prefix>-<12hex>`)
/// scoped to `(token_label, token_sha256, session_id)`.
///
/// Hashing the full UUID + token digest avoids collisions on same-millisecond
/// UUIDv7 prefixes, caller-chosen shared-prefix UUIDs, and truncated 64-byte
/// token labels; stripping trailing `[-_]` before `-<12hex>` prevents fabricating
/// an owned-namespace `--` delimiter.
pub fn derive_session_agent_name(
    token_label: &str,
    token_sha256: &[u8; 32],
    session_id: &SessionUuid,
) -> Result<String, String> {
    let bare = validate_external_agent_name(token_label)?;
    let mut hasher = Sha256::new();
    hasher.update(SESSION_NAME_DOMAIN);
    hasher.update(bare.as_bytes());
    hasher.update([0u8]);
    hasher.update(token_sha256);
    hasher.update([0u8]);
    hasher.update(session_id.as_str().as_bytes());
    let suffix = hex::encode(&hasher.finalize()[..SESSION_SUFFIX_BYTES]);
    let max_prefix = MAX_AGENT_PRINCIPAL_BYTES - 1 - SESSION_SUFFIX_HEX_LEN;
    let prefix = bare[..bare.len().min(max_prefix)].trim_end_matches(['-', '_']);
    validate_external_agent_name(&format!("{prefix}-{suffix}"))
}

/// Formats a human-distinguishable display name (`"<base> (<8hex>)"`) clamped
/// cleanly on a UTF-8 boundary to [`MAX_DISPLAY_NAME_BYTES`].
pub(crate) fn derive_session_display_name(base_display_name: &str, session_name: &str) -> String {
    let suffix = session_name
        .rsplit('-')
        .next()
        .unwrap_or(session_name);
    let short = &suffix[..suffix.len().min(SESSION_DISPLAY_SHORT_LEN)];
    let tag = format!(" ({short})");
    let budget = MAX_DISPLAY_NAME_BYTES.saturating_sub(tag.len());
    let mut end = 0usize;
    for (idx, ch) in base_display_name.char_indices() {
        let next = idx + ch.len_utf8();
        if next > budget {
            break;
        }
        end = next;
    }
    let head = base_display_name[..end].trim_end();
    if head.is_empty() {
        short.to_string()
    } else {
        format!("{head}{tag}")
    }
}

/// Principals forbidden for external MCP clients in addition to `normalize_agent_principal`'s
/// reserved set (prevents external assistants from claiming the privileged swarm lead).
const FORBIDDEN_EXTERNAL_PRINCIPALS: &[&str] = &["lead"];

/// Validates and normalizes an external MCP agent name (bare `<id>` or `agent:<id>`)
/// to its canonical bare lowercase slug, rejecting reserved principals and `lead`.
pub fn validate_external_agent_name(raw: &str) -> Result<String, String> {
    let bare = normalize_agent_principal(raw)?;
    if FORBIDDEN_EXTERNAL_PRINCIPALS.contains(&bare.as_str()) {
        return Err(format!(
            "external MCP agent cannot claim reserved principal 'agent:{bare}'"
        ));
    }
    Ok(bare)
}

/// Validates an optional human-facing display name, defaulting to `fallback`.
pub fn validate_display_name(raw: Option<&str>, fallback: &str) -> Result<String, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(fallback.to_string());
    };
    if trimmed.len() > MAX_DISPLAY_NAME_BYTES {
        return Err(format!(
            "display_name exceeds {MAX_DISPLAY_NAME_BYTES} bytes"
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err("display_name must not contain control characters".into());
    }
    Ok(trimmed.to_string())
}

/// Returns `true` when `raw` consists strictly of RFC 6750 `b64token` ASCII characters.
fn is_rfc6750_token(raw: &str) -> bool {
    raw.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
    })
}

/// Validates a configured external MCP bearer token (never echoes the token value).
pub fn validate_bearer_token(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.len() < MIN_MCP_BEARER_TOKEN_BYTES {
        return Err(format!(
            "MCP bearer token must be at least {MIN_MCP_BEARER_TOKEN_BYTES} bytes"
        ));
    }
    if trimmed.len() > MAX_MCP_BEARER_TOKEN_BYTES {
        return Err(format!(
            "MCP bearer token exceeds {MAX_MCP_BEARER_TOKEN_BYTES} bytes"
        ));
    }
    if !is_rfc6750_token(trimmed) {
        return Err("MCP bearer token must contain only RFC 6750 ASCII token characters".into());
    }
    Ok(trimmed)
}

/// Computes the SHA-256 digest of a validated external MCP bearer token.
pub fn hash_bearer_token(raw: &str) -> Result<[u8; 32], String> {
    let valid = validate_bearer_token(raw)?;
    let mut out = [0u8; 32];
    out.copy_from_slice(&Sha256::digest(valid.as_bytes()));
    Ok(out)
}

/// Parses a 64-character hex-encoded SHA-256 token digest.
pub fn parse_token_sha256_hex(raw: &str) -> Result<[u8; 32], String> {
    let trimmed = raw.trim();
    if trimmed.len() != SHA256_HEX_LEN || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "token_sha256 must be exactly {SHA256_HEX_LEN} ASCII hex characters"
        ));
    }
    let bytes = hex::decode(trimmed).map_err(|_| "invalid token_sha256 hex".to_string())?;
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// Mints a fresh 256-bit CSPRNG external MCP bearer token (`imp_mcp_<64 hex>`).
pub fn mint_agent_token() -> Result<ZeroizingSecret, String> {
    let raw = generate_session_token()?;
    Ok(ZeroizingSecret::new(format!(
        "{MCP_AGENT_TOKEN_PREFIX}{raw}"
    )))
}

/// Extracts the single `Authorization: Bearer <token>` value from `headers`,
/// failing closed on missing, duplicate, non-UTF-8, oversized, or malformed headers.
pub(crate) fn extract_single_bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let tok = extract_bearer_token(first.to_str().ok()?)?;
    if tok.len() > MAX_MCP_BEARER_TOKEN_BYTES || !is_rfc6750_token(tok) {
        return None;
    }
    Some(tok)
}

/// Resolves `presented` against `digests` in constant time across every entry
/// (no early exit), returning the unique matching index or `None`.
pub(crate) fn match_bearer_digest(digests: &[[u8; 32]], presented: Option<&str>) -> Option<usize> {
    let has_token = u8::from(presented.is_some_and(|t| !t.is_empty()));
    let got = Sha256::digest(presented.unwrap_or("").as_bytes());
    let got_slice = got.as_slice();
    let mut matched_idx = 0usize;
    let mut match_count = 0u8;
    for (idx, expected) in digests.iter().enumerate() {
        let eq = expected.as_slice().ct_eq(got_slice) & has_token.ct_eq(&1u8);
        let mask = 0usize.wrapping_sub(usize::from(eq.unwrap_u8()));
        matched_idx = (matched_idx & !mask) | (idx & mask);
        match_count = match_count.saturating_add(eq.unwrap_u8());
    }
    bool::from(match_count.ct_eq(&1u8)).then_some(matched_idx)
}

/// Validates an environment variable name (`[A-Za-z_][A-Za-z0-9_]*`, never a raw secret).
fn validate_env_name(label: &str, raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let b = s.as_bytes();
    let ok = !b.is_empty()
        && b.len() <= MAX_ENV_VAR_NAME_BYTES
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_');
    if !ok {
        return Err(format!(
            "{label} must be an environment variable name matching [A-Za-z_][A-Za-z0-9_]* (never a raw secret)"
        ));
    }
    Ok(s.to_string())
}

/// Normalizes an `Origin` header or `--allow-origin` value to canonical lowercase
/// `http(s)://host[:port]` (stripping default ports `80`/`443`).
///
/// Rejects `null`, wildcards (`*`), userinfo, paths, queries, fragments, backslashes,
/// whitespace, control characters, empty hosts, and port `0`.
pub fn normalize_origin(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty()
        || s.eq_ignore_ascii_case("null")
        || s.contains('*')
        || s.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("invalid Origin: expected exact http(s)://host[:port]".into());
    }
    let lower = s.to_ascii_lowercase();
    let (scheme, default_port, rest) = if let Some(r) = lower.strip_prefix("http://") {
        ("http", 80u16, r)
    } else if let Some(r) = lower.strip_prefix("https://") {
        ("https", 443u16, r)
    } else {
        return Err("invalid Origin: scheme must be http:// or https://".into());
    };
    if rest.contains(['/', '?', '#', '\\', '@']) {
        return Err("invalid Origin: must not contain path, query, fragment, or userinfo".into());
    }
    let (host, port) =
        parse_http_host_port(rest).ok_or_else(|| "invalid Origin host or port".to_string())?;
    if host.is_empty() || port == Some(0) {
        return Err("invalid Origin host or port".into());
    }
    let formatted_host = if rest.starts_with('[') {
        let ip = host
            .parse::<std::net::Ipv6Addr>()
            .map_err(|_| "invalid IPv6 Origin host".to_string())?;
        format!("[{ip}]")
    } else {
        let valid_host = !host.starts_with('.')
            && !host.ends_with('.')
            && host
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'));
        if !valid_host {
            return Err("invalid Origin hostname".into());
        }
        host.to_string()
    };
    match port {
        Some(p) if p != default_port => Ok(format!("{scheme}://{formatted_host}:{p}")),
        _ => Ok(format!("{scheme}://{formatted_host}")),
    }
}

/// Validates the request's `Origin` header(s) against DNS rebinding.
///
/// - Absent `Origin`: allowed (non-browser MCP clients/connectors).
/// - Multiple, non-UTF-8, `null`, or malformed `Origin`: rejected.
/// - Present `Origin`: allowed iff it matches `allowed_origins`, or (on loopback binds)
///   is a loopback origin (`127.0.0.1`, `localhost`, `::1`), or (on a specific
///   non-loopback, non-unspecified IP bind) has a host equal to `listen_ip`.
pub fn is_origin_header_allowed(
    headers: &HeaderMap,
    listen_ip: IpAddr,
    allowed_origins: &BTreeSet<String>,
) -> bool {
    let mut values = headers.get_all(header::ORIGIN).iter();
    let Some(first) = values.next() else {
        return true;
    };
    if values.next().is_some() {
        return false;
    }
    let Ok(raw) = first.to_str() else {
        return false;
    };
    is_origin_allowed(raw, listen_ip, allowed_origins)
}

/// Validates a single raw `Origin` value against `listen_ip` and normalized `allowed_origins`.
pub fn is_origin_allowed(
    raw: &str,
    listen_ip: IpAddr,
    allowed_origins: &BTreeSet<String>,
) -> bool {
    let Ok(norm) = normalize_origin(raw) else {
        return false;
    };
    if allowed_origins.contains(&norm) {
        return true;
    }
    if listen_ip.is_loopback() {
        return is_loopback_origin(&norm);
    }
    if listen_ip.is_unspecified() {
        return false;
    }
    let Some(rest) = norm
        .strip_prefix("http://")
        .or_else(|| norm.strip_prefix("https://"))
    else {
        return false;
    };
    parse_http_host_port(rest)
        .and_then(|(host, _)| host.parse::<IpAddr>().ok())
        .is_some_and(|ip| ip == listen_ip)
}

/// Single digest-only entry in `mcp-agents.toml` (never stores plaintext bearer tokens).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpAgentTokenEntry {
    /// Canonical bare agent slug (maps to `agent:<name>`).
    pub name: String,
    /// Optional human-facing display name persisted to `spec.display_name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Lowercase 64-char hex SHA-256 digest of the agent's MCP bearer token.
    pub token_sha256: String,
    /// Optional env var holding this agent's upstream HTTP Store bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_token_env: Option<String>,
    /// Optional absolute path to a file holding this agent's upstream HTTP Store bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_token_file: Option<PathBuf>,
    /// Epoch milliseconds when this entry was minted or last rotated.
    #[serde(default)]
    pub created_at_ms: i64,
}

impl fmt::Debug for McpAgentTokenEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpAgentTokenEntry")
            .field("name", &self.name)
            .field("display_name", &self.display_name)
            .field("token_sha256", &REDACTED)
            .field(
                "store_token_env",
                &self
                    .store_token_env
                    .as_deref()
                    .map(|v| if validate_env_name("store_token_env", v).is_ok() { v } else { REDACTED }),
            )
            .field("store_token_file", &self.store_token_file)
            .field("created_at_ms", &self.created_at_ms)
            .finish()
    }
}

impl McpAgentTokenEntry {
    /// Validates and normalizes this entry, returning its decoded SHA-256 digest.
    pub fn validate_and_normalize(&mut self) -> Result<[u8; 32], String> {
        let name = validate_external_agent_name(&self.name)?;
        let display_name = match self.display_name.as_deref() {
            Some(raw) if !raw.trim().is_empty() => Some(validate_display_name(Some(raw), &name)?),
            _ => None,
        };
        let digest = parse_token_sha256_hex(&self.token_sha256)
            .map_err(|e| format!("agent '{name}': {e}"))?;
        let store_token_env = self
            .store_token_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|v| validate_env_name(&format!("agent '{name}' store_token_env"), v))
            .transpose()?;
        let store_token_file = match self.store_token_file.as_ref() {
            Some(p) if !p.as_os_str().is_empty() => {
                if !p.is_absolute() {
                    return Err(format!(
                        "agent '{name}' store_token_file must be an absolute path"
                    ));
                }
                if p.to_string_lossy().chars().any(char::is_control) {
                    return Err(format!(
                        "agent '{name}' store_token_file must not contain control characters"
                    ));
                }
                Some(p.clone())
            }
            _ => None,
        };
        if store_token_env.is_some() && store_token_file.is_some() {
            return Err(format!(
                "agent '{name}': store_token_env and store_token_file are mutually exclusive"
            ));
        }
        self.name = name;
        self.display_name = display_name;
        self.token_sha256 = hex::encode(digest);
        self.store_token_env = store_token_env;
        self.store_token_file = store_token_file;
        Ok(digest)
    }

    /// Returns the effective display name (`display_name` or `name`).
    pub fn effective_display_name(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.name)
    }
}

/// On-disk `0600` TOML registry mapping external MCP bearer-token digests to `agent:<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpTokenRegistryFile {
    pub schema_version: u32,
    #[serde(default)]
    pub agents: Vec<McpAgentTokenEntry>,
}

impl Default for McpTokenRegistryFile {
    fn default() -> Self {
        Self {
            schema_version: MCP_TOKEN_REGISTRY_SCHEMA_VERSION,
            agents: Vec::new(),
        }
    }
}

impl McpTokenRegistryFile {
    /// Validates schema version, bounds, and uniqueness of both agent names and token digests.
    pub fn validate_and_normalize(&mut self) -> Result<(), String> {
        if self.schema_version != MCP_TOKEN_REGISTRY_SCHEMA_VERSION {
            return Err(format!(
                "unsupported MCP token registry schema_version {} (expected {MCP_TOKEN_REGISTRY_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if self.agents.len() > MAX_MCP_REGISTERED_AGENTS {
            return Err(format!(
                "MCP token registry exceeds maximum of {MAX_MCP_REGISTERED_AGENTS} agents"
            ));
        }
        let mut seen_names = BTreeSet::new();
        let mut seen_digests = BTreeSet::new();
        for entry in &mut self.agents {
            let digest = entry.validate_and_normalize()?;
            if !seen_names.insert(entry.name.clone()) {
                return Err(format!(
                    "duplicate external MCP agent '{}' in token registry",
                    entry.name
                ));
            }
            if !seen_digests.insert(digest) {
                return Err(format!(
                    "duplicate token_sha256 in MCP token registry (agent '{}')",
                    entry.name
                ));
            }
        }
        Ok(())
    }
}

/// Loads and validates an owner-only (`0600`), non-symlink `mcp-agents.toml` registry file.
pub fn load_token_registry(path: &Path) -> Result<McpTokenRegistryFile, String> {
    let meta = validate_private_bridge_file(path, "MCP tokens file")?;
    if meta.len() > MAX_MCP_TOKEN_REGISTRY_BYTES {
        return Err(format!(
            "MCP tokens file '{}' exceeds {MAX_MCP_TOKEN_REGISTRY_BYTES} bytes",
            path.display()
        ));
    }
    let file = std::fs::File::open(path)
        .map_err(|e| format!("open MCP tokens file '{}': {e}", path.display()))?;
    let fmeta = file
        .metadata()
        .map_err(|e| format!("stat MCP tokens file '{}': {e}", path.display()))?;
    if !fmeta.file_type().is_file() {
        return Err(format!(
            "MCP tokens file '{}' is no longer a regular file",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if fmeta.dev() != meta.dev()
            || fmeta.ino() != meta.ino()
            || (fmeta.permissions().mode() & 0o077) != 0
        {
            return Err(format!(
                "MCP tokens file '{}' changed identity or permissions while opening",
                path.display()
            ));
        }
    }
    let mut buf = Vec::new();
    file.take(MAX_MCP_TOKEN_REGISTRY_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read MCP tokens file '{}': {e}", path.display()))?;
    if buf.len() as u64 > MAX_MCP_TOKEN_REGISTRY_BYTES {
        return Err(format!(
            "MCP tokens file '{}' exceeds {MAX_MCP_TOKEN_REGISTRY_BYTES} bytes",
            path.display()
        ));
    }
    let text = std::str::from_utf8(&buf)
        .map_err(|e| format!("MCP tokens file '{}' is not valid UTF-8: {e}", path.display()))?;
    let mut reg: McpTokenRegistryFile = toml::from_str(text)
        .map_err(|e| format!("parse MCP tokens file '{}': {e}", path.display()))?;
    reg.validate_and_normalize()?;
    Ok(reg)
}

/// Parameters for minting and persisting an external MCP agent entry in `mcp-agents.toml`.
#[derive(Debug, Clone, Default)]
pub struct MintAgentEntryRequest {
    pub name: String,
    pub display_name: Option<String>,
    pub store_token_env: Option<String>,
    pub store_token_file: Option<PathBuf>,
    pub rotate: bool,
}

/// Result of [`mint_and_save_agent_entry`], returning the plaintext token once.
pub struct MintedAgentEntry {
    pub entry: McpAgentTokenEntry,
    pub token: ZeroizingSecret,
    pub rotated: bool,
}

impl fmt::Debug for MintedAgentEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MintedAgentEntry")
            .field("entry", &self.entry)
            .field("token", &REDACTED)
            .field("rotated", &self.rotated)
            .finish()
    }
}

/// Mints a fresh 256-bit CSPRNG bearer token for `req.name` and atomically writes its
/// SHA-256 digest into the `0600` registry at `path` (must be absolute).
///
/// Fails closed if `req.name` already exists and `req.rotate` is `false`, or if `path`
/// is a symlink or group/world-accessible.
pub fn mint_and_save_agent_entry(
    path: &Path,
    req: MintAgentEntryRequest,
) -> Result<MintedAgentEntry, String> {
    if !path.is_absolute() {
        return Err("MCP tokens file must be an absolute path".into());
    }
    let name = validate_external_agent_name(&req.name)?;
    let mut reg = match std::fs::symlink_metadata(path) {
        Ok(_) => load_token_registry(path)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => McpTokenRegistryFile::default(),
        Err(e) => return Err(format!("stat MCP tokens file '{}': {e}", path.display())),
    };
    let existing_idx = reg.agents.iter().position(|a| a.name == name);
    if existing_idx.is_some() && !req.rotate {
        return Err(format!(
            "external MCP agent 'agent:{name}' already exists in '{}'; pass --rotate to mint a replacement token",
            path.display()
        ));
    }
    if req.store_token_env.is_some() && req.store_token_file.is_some() {
        return Err("store_token_env and store_token_file are mutually exclusive".into());
    }
    let token = mint_agent_token()?;
    let digest = hash_bearer_token(token.as_str())?;
    let prev = existing_idx.map(|i| &reg.agents[i]);
    let (store_token_env, store_token_file) =
        if req.store_token_env.is_some() || req.store_token_file.is_some() {
            (req.store_token_env, req.store_token_file)
        } else {
            (
                prev.and_then(|p| p.store_token_env.clone()),
                prev.and_then(|p| p.store_token_file.clone()),
            )
        };
    let mut entry = McpAgentTokenEntry {
        name,
        display_name: req
            .display_name
            .or_else(|| prev.and_then(|p| p.display_name.clone())),
        token_sha256: hex::encode(digest),
        store_token_env,
        store_token_file,
        created_at_ms: epoch_now_ms(),
    };
    entry.validate_and_normalize()?;
    let rotated = if let Some(idx) = existing_idx {
        reg.agents[idx] = entry.clone();
        true
    } else {
        reg.agents.push(entry.clone());
        false
    };
    reg.agents.sort_by(|a, b| a.name.cmp(&b.name));
    reg.validate_and_normalize()?;
    write_token_registry_atomic(path, &reg)?;
    Ok(MintedAgentEntry {
        entry,
        token,
        rotated,
    })
}

fn write_token_registry_atomic(path: &Path, reg: &McpTokenRegistryFile) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("MCP tokens file '{}' has no parent directory", path.display()))?;
    if !parent.exists() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create directory '{}': {e}", parent.display()))?;
        set_mode(parent, 0o700)?;
    }
    let body = toml::to_string_pretty(reg)
        .map_err(|e| format!("serialize MCP token registry: {e}"))?;
    let header = "# Impromptu external MCP agent token registry (SHA-256 digests only; mode 0600).\n\
                  # Managed by `imp agent mcp config --name <id>`.\n\n";
    let payload = format!("{header}{body}");
    let tmp_path = parent.join(format!(".mcp-agents.{}.tmp", generate_random_uid()?));
    write_ephemeral_file_0600(&tmp_path, payload.as_bytes())?;
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        scrub_and_remove_file(&tmp_path, false);
        return Err(format!(
            "replace MCP tokens file '{}': {e}",
            path.display()
        ));
    }
    Ok(())
}

/// Renders a ready-to-paste Streamable HTTP MCP client JSON config snippet.
pub fn render_http_client_config(url: &str, bearer_token: &str) -> Value {
    json!({
        "mcpServers": {
            IMPROMPTU_MCP_MOUNT_NAME: {
                "type": "streamable-http",
                "url": url,
                "headers": {
                    "Authorization": format!("Bearer {bearer_token}"),
                },
            }
        }
    })
}

/// Renders a ready-to-paste stdio MCP client JSON config snippet (no embedded secrets).
pub fn render_stdio_client_config(
    name: &str,
    endpoint: Option<&str>,
    state_token_env: Option<&str>,
) -> Value {
    let mut args = vec![
        "agent".to_string(),
        "mcp".to_string(),
        "--stdio".to_string(),
        "--name".to_string(),
        name.to_string(),
    ];
    if let Some(ep) = endpoint.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--endpoint".to_string());
        args.push(ep.to_string());
        let lower = ep.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            args.push("--static-agent".to_string());
        }
    }
    if let Some(var) = state_token_env.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--state-token-env".to_string());
        args.push(var.to_string());
    }
    json!({
        "mcpServers": {
            IMPROMPTU_MCP_MOUNT_NAME: {
                "command": "imp",
                "args": args,
            }
        }
    })
}
