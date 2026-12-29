//! Fail-closed PostgreSQL connection configuration, URL/DSN parsing, SSL & pooler profiles
//! (Neon, Supabase Session Pooler, transaction poolers), and credential redaction.

use crate::local_io::{resolve_path, try_load_config_section};
use crate::schema::validate_pg_schema;
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::state::{
    redact_uri_passwords_in_text, validate_sql_ident, REDACTED_URI_PASSWORD,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;
use zeroize::Zeroizing;

pub const DEFAULT_PG_PORT: u16 = 5432;
pub const SUPABASE_TX_POOLER_PORT: u16 = 6543;
pub const DEFAULT_PG_SCHEMA: &str = "public";
pub const DEFAULT_SCOPE: &str = "default";
pub const DEFAULT_NOTIFY_CHANNEL: &str = "impromptu_store_events";
pub const DEFAULT_APPLICATION_NAME: &str = "impromptu-postgres-store";
pub const DEFAULT_STATEMENT_CACHE_CAPACITY: usize = 128;
pub const MAX_STATEMENT_CACHE_CAPACITY: usize = 4096;
pub const DEFAULT_MAX_CONNECTIONS: usize = 10;
pub const MAX_POOL_CONNECTIONS: usize = 256;
pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 10_000;
pub const MAX_CONNECT_TIMEOUT_MS: u64 = 300_000;
pub const DEFAULT_KEEPALIVE_IDLE_SECS: u64 = 30;
pub const DEFAULT_LISTEN_RECONNECT_BASE_MS: u64 = 200;
pub const DEFAULT_LISTEN_RECONNECT_MAX_MS: u64 = 30_000;
pub const DEFAULT_LISTEN_CATCHUP_POLL_MS: u64 = 5_000;
pub const DEFAULT_TX_POOLER_POLL_MS: u64 = 250;
pub const MAX_POLL_MS: u64 = 3_600_000;
pub const MAX_SCOPE_LEN: usize = 256;

pub const ENV_POSTGRES_URL: &str = "IMP_POSTGRES_URL";
pub const ENV_POSTGRES_URL_FILE: &str = "IMP_POSTGRES_URL_FILE";
pub const ENV_POSTGRES_PASSWORD_FILE: &str = "IMP_POSTGRES_PASSWORD_FILE";
pub const ENV_POSTGRES_ALLOW_INSECURE_TLS: &str = "IMP_POSTGRES_ALLOW_INSECURE_TLS";
pub const ENV_POSTGRES_DATABASE: &str = "IMP_POSTGRES_DATABASE";
pub const ENV_POSTGRES_TARGET: &str = "IMP_POSTGRES_TARGET";
pub const ENV_POSTGRES_DIRECT_URL: &str = "IMP_POSTGRES_DIRECT_URL";
pub const ENV_POSTGRES_SCOPE: &str = "IMP_POSTGRES_SCOPE";
pub const ENV_POSTGRES_SCHEMA: &str = "IMP_POSTGRES_SCHEMA";
pub const ENV_DATABASE_URL: &str = "DATABASE_URL";
pub const MAX_SECRET_FILE_BYTES: u64 = 64 * 1024;

/// Zeroized-on-drop password wrapper whose `Debug` output is always redacted and which
/// implements `Hash` so `PostgresConfig` and `ListenMuxKey` can key caches safely.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SecretPassword(Zeroizing<String>);

impl SecretPassword {
    pub(crate) fn new(raw: impl Into<String>) -> Self {
        Self(Zeroizing::new(raw.into()))
    }

    pub(crate) fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl Hash for SecretPassword {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.as_str().hash(state);
    }
}

impl fmt::Debug for SecretPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED_URI_PASSWORD)
    }
}

/// Validates that `raw` is a POSIX-style environment variable identifier (`[A-Za-z_][A-Za-z0-9_]*`)
/// without echoing the rejected value (in case a caller mistakenly supplied a raw secret).
pub fn validate_secret_env_var_name<'a>(field: &str, raw: &'a str) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty()
        || !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return Err(format!(
            "{field} must be an environment variable name matching [A-Za-z_][A-Za-z0-9_]* (never a raw secret)"
        ));
    }
    Ok(trimmed)
}

fn expand_tilde_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if raw.starts_with("~/") {
        resolve_path(&raw).unwrap_or_else(|| path.to_path_buf())
    } else {
        path.to_path_buf()
    }
}

fn read_bounded_secret_raw(label: &str, path: &Path) -> Result<(PathBuf, Zeroizing<String>), String> {
    let resolved = expand_tilde_path(path);
    // Stat before opening so pointing a secret-file path at a FIFO cannot block `File::open`.
    let pre_meta = std::fs::metadata(&resolved)
        .map_err(|e| format!("failed to stat {label} '{}': {e}", resolved.display()))?;
    if !pre_meta.is_file() {
        return Err(format!(
            "{label} '{}' must be a regular file",
            resolved.display()
        ));
    }
    let file = std::fs::File::open(&resolved)
        .map_err(|e| format!("failed to open {label} '{}': {e}", resolved.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("failed to stat {label} '{}': {e}", resolved.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "{label} '{}' must be a regular file",
            resolved.display()
        ));
    }
    if meta.len() > MAX_SECRET_FILE_BYTES {
        return Err(format!(
            "{label} '{}' exceeds {MAX_SECRET_FILE_BYTES} bytes",
            resolved.display()
        ));
    }
    let mut buf = Zeroizing::new(Vec::new());
    file.take(MAX_SECRET_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read {label} '{}': {e}", resolved.display()))?;
    if buf.len() as u64 > MAX_SECRET_FILE_BYTES {
        return Err(format!(
            "{label} '{}' exceeds {MAX_SECRET_FILE_BYTES} bytes",
            resolved.display()
        ));
    }
    let text = std::str::from_utf8(&buf)
        .map_err(|_| format!("{label} '{}' is not valid UTF-8", resolved.display()))?;
    Ok((resolved, Zeroizing::new(text.to_string())))
}

/// Reads a bounded password secret file, stripping trailing `\r`/`\n` while preserving any
/// intentional spaces, and rejecting empty files or embedded NUL/newline characters.
pub fn read_password_secret_file(label: &str, path: &Path) -> Result<Zeroizing<String>, String> {
    let (resolved, raw) = read_bounded_secret_raw(label, path)?;
    let stripped = raw.trim_end_matches(['\r', '\n']);
    if stripped.is_empty() {
        return Err(format!("{label} '{}' is empty", resolved.display()));
    }
    if stripped.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err(format!(
            "{label} '{}' must not contain NUL or embedded newline characters",
            resolved.display()
        ));
    }
    Ok(Zeroizing::new(stripped.to_string()))
}

/// Reads a bounded store URL secret file, trimming surrounding whitespace and rejecting empty
/// files or embedded control characters.
pub(crate) fn read_url_secret_file(label: &str, path: &Path) -> Result<Zeroizing<String>, String> {
    let (resolved, raw) = read_bounded_secret_raw(label, path)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} '{}' is empty", resolved.display()));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!(
            "{label} '{}' must not contain embedded control characters",
            resolved.display()
        ));
    }
    Ok(Zeroizing::new(trimmed.to_string()))
}

pub(crate) fn parse_bool_env(name: &str, raw: &str) -> Result<bool, String> {
    parse_bool_param(name, raw)
}

/// PostgreSQL TLS negotiation mode (`sslmode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SslMode {
    Disable,
    #[default]
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

impl SslMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "disable" => Ok(Self::Disable),
            "prefer" => Ok(Self::Prefer),
            "require" => Ok(Self::Require),
            "verify-ca" => Ok(Self::VerifyCa),
            "verify-full" => Ok(Self::VerifyFull),
            other => Err(format!(
                "unsupported postgres sslmode '{other}' (expected disable, prefer, require, verify-ca, or verify-full)"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Prefer => "prefer",
            Self::Require => "require",
            Self::VerifyCa => "verify-ca",
            Self::VerifyFull => "verify-full",
        }
    }

    pub const fn requires_tls(self) -> bool {
        matches!(self, Self::Require | Self::VerifyCa | Self::VerifyFull)
    }
}

/// SCRAM channel binding mode (`channel_binding`, used by Neon and PostgreSQL 13+).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ChannelBindingMode {
    Disable,
    #[default]
    Prefer,
    Require,
}

impl ChannelBindingMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "disable" => Ok(Self::Disable),
            "prefer" => Ok(Self::Prefer),
            "require" => Ok(Self::Require),
            other => Err(format!(
                "unsupported postgres channel_binding '{other}' (expected disable, prefer, or require)"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Prefer => "prefer",
            Self::Require => "require",
        }
    }
}

/// Detected PostgreSQL connection topology for safe TLS, statement caching, and `LISTEN/NOTIFY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PoolerMode {
    /// Direct PostgreSQL server connection (session-stateful, supports `PREPARE` & `LISTEN`).
    #[default]
    Direct,
    /// Direct scale-to-zero Neon compute endpoint (requires TLS, auto-reconnect on idle drop).
    NeonDirect,
    /// Neon `-pooler` PgBouncer endpoint (requires TLS, transaction-pooled -> statement cache 0).
    NeonPooler,
    /// Supabase Supavisor Session Pooler (`*.pooler.supabase.com:5432`, session-stateful + TLS).
    SupabaseSession,
    /// Transaction-mode pooler (`*.pooler.supabase.com:6543` or `pgbouncer=true`; statement cache 0).
    TransactionPooler,
}

impl PoolerMode {
    pub fn detect(host: &str, port: u16, pgbouncer: bool) -> Self {
        let h = host.trim().to_ascii_lowercase();
        let is_neon = h.ends_with(".neon.tech") || h.contains(".neon.tech.");
        let is_supabase_pooler = h.ends_with(".pooler.supabase.com");
        if is_neon {
            if pgbouncer || is_neon_pooler_host(&h) {
                Self::NeonPooler
            } else {
                Self::NeonDirect
            }
        } else if is_supabase_pooler {
            if pgbouncer || port == SUPABASE_TX_POOLER_PORT {
                Self::TransactionPooler
            } else {
                Self::SupabaseSession
            }
        } else if pgbouncer {
            Self::TransactionPooler
        } else {
            Self::Direct
        }
    }

    pub const fn is_transaction_pooled(self) -> bool {
        matches!(self, Self::NeonPooler | Self::TransactionPooler)
    }

    pub const fn defaults_to_require_tls(self) -> bool {
        matches!(
            self,
            Self::NeonDirect | Self::NeonPooler | Self::SupabaseSession | Self::TransactionPooler
        )
    }

    pub const fn supports_native_listen(self) -> bool {
        !self.is_transaction_pooled()
    }
}

fn is_neon_pooler_host(host_lower: &str) -> bool {
    host_lower
        .split('.')
        .next()
        .is_some_and(|first| first.ends_with("-pooler"))
}

fn is_supabase_direct_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h.ends_with(".supabase.co") || h.ends_with(".supabase.com")
}

/// Typed `[store.postgres]` configuration table loaded from `config.toml`, aligned 1:1 with
/// `packages/postgres_store/plugin.toml`'s `[config_schema]` (`additionalProperties = false`).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PostgresStoreSection {
    pub target: Option<String>,
    pub database: Option<String>,
    pub uri: Option<String>,
    pub url_file: Option<String>,
    pub password_file: Option<String>,
    pub password_env: Option<String>,
    pub direct_url: Option<String>,
    pub scope: Option<String>,
    pub schema: Option<String>,
    pub sslmode: Option<String>,
    pub sslrootcert: Option<String>,
    pub allow_insecure_tls: Option<bool>,
    pub channel_binding: Option<String>,
    pub statement_cache_capacity: Option<usize>,
    pub max_connections: Option<usize>,
    pub listen: Option<bool>,
    pub poll_ms: Option<u64>,
    pub connect_timeout_ms: Option<u64>,
    pub notify_channel: Option<String>,
    pub application_name: Option<String>,
}

impl fmt::Debug for PostgresStoreSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let safe_pw_env = self.password_env.as_deref().map(|v| {
            validate_secret_env_var_name("password_env", v).unwrap_or(REDACTED_URI_PASSWORD)
        });
        f.debug_struct("PostgresStoreSection")
            .field("target", &self.target.as_ref().map(|_| "<redacted>"))
            .field("database", &self.database.as_ref().map(|_| "<redacted>"))
            .field("uri", &self.uri.as_ref().map(|_| "<redacted>"))
            .field("url_file", &self.url_file)
            .field("password_file", &self.password_file)
            .field("password_env", &safe_pw_env)
            .field(
                "direct_url",
                &self.direct_url.as_ref().map(|_| "<redacted>"),
            )
            .field("scope", &self.scope)
            .field("schema", &self.schema)
            .field("sslmode", &self.sslmode)
            .field("sslrootcert", &self.sslrootcert)
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("channel_binding", &self.channel_binding)
            .field("statement_cache_capacity", &self.statement_cache_capacity)
            .field("max_connections", &self.max_connections)
            .field("listen", &self.listen)
            .field("poll_ms", &self.poll_ms)
            .field("connect_timeout_ms", &self.connect_timeout_ms)
            .field("notify_channel", &self.notify_channel)
            .field("application_name", &self.application_name)
            .finish()
    }
}

impl PostgresStoreSection {
    /// Loads and validates `[store.postgres]` (or `[store.postgres_store]` when `[store.postgres]`
    /// is absent) from `path`. Missing files or missing sections yield `Self::default()`; unknown
    /// fields or malformed values fail closed.
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let primary: Self = try_load_config_section(path, "store.postgres")
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        let alt: Self = try_load_config_section(path, "store.postgres_store")
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        if primary != Self::default() && alt != Self::default() {
            return Err(format!(
                "ambiguous config in {}: specify [store.postgres] only (not both [store.postgres] and [store.postgres_store])",
                path.display()
            ));
        }
        let sec = if primary != Self::default() {
            primary
        } else {
            alt
        };
        sec.validate_non_empty_targets()?;
        Ok(sec)
    }

    fn validate_non_empty_targets(&self) -> Result<(), String> {
        for (field, val) in [
            ("target", self.target.as_deref()),
            ("database", self.database.as_deref()),
            ("uri", self.uri.as_deref()),
            ("url_file", self.url_file.as_deref()),
            ("password_file", self.password_file.as_deref()),
            ("password_env", self.password_env.as_deref()),
            ("direct_url", self.direct_url.as_deref()),
        ] {
            if let Some(raw) = val {
                if raw.trim().is_empty() {
                    return Err(format!(
                        "[store.postgres].{field} must not be empty when specified"
                    ));
                }
            }
        }
        if let Some(ref var) = self.password_env {
            let _ = validate_secret_env_var_name("[store.postgres].password_env", var)?;
        }
        if self.url_file.is_some() && self.configured_target().is_some() {
            return Err(
                "ambiguous [store.postgres]: specify either url_file or uri/target/database, not both"
                    .into(),
            );
        }
        if self.password_file.is_some() && self.password_env.is_some() {
            return Err(
                "ambiguous [store.postgres]: specify either password_file or password_env, not both"
                    .into(),
            );
        }
        Ok(())
    }

    /// Returns the configured connection target using the same `uri -> target -> database`
    /// precedence as `impromptu_store::StorePluginSection::configured_target`.
    pub fn configured_target(&self) -> Option<&str> {
        self.uri
            .as_deref()
            .or(self.target.as_deref())
            .or(self.database.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Returns `true` when either an inline target (`uri`/`target`/`database`) or `url_file` is set.
    pub fn has_configured_target(&self) -> bool {
        self.configured_target().is_some()
            || self
                .url_file
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    /// Resolves the configured inline target or reads `[store.postgres].url_file` into a zeroized
    /// buffer.
    pub fn resolve_configured_target(&self) -> Result<Option<Zeroizing<String>>, String> {
        if let Some(raw) = self.configured_target() {
            return Ok(Some(Zeroizing::new(raw.to_string())));
        }
        if let Some(file) = self
            .url_file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return read_url_secret_file("[store.postgres].url_file", Path::new(file)).map(Some);
        }
        Ok(None)
    }
}

/// Validated, credential-redacting configuration for [`crate::PostgresBackend`].
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PostgresConfig {
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub(crate) password: Option<SecretPassword>,
    pub dbname: Option<String>,
    pub options: Option<String>,
    pub application_name: String,
    pub ssl_mode: SslMode,
    pub ssl_root_cert: Option<PathBuf>,
    pub allow_insecure_tls: bool,
    pub channel_binding: ChannelBindingMode,
    pub pooler_mode: PoolerMode,
    pub statement_cache_capacity: usize,
    pub max_connections: usize,
    pub connect_timeout: Duration,
    pub keepalive_idle: Duration,
    pub pg_schema: String,
    pub scope: String,
    pub notify_channel: String,
    pub listen_enabled: bool,
    pub listen_direct_url: Option<String>,
    pub listen_reconnect_base: Duration,
    pub listen_reconnect_max: Duration,
    pub catchup_poll_interval: Option<Duration>,
    pub(crate) poll_ms_explicit: bool,
}

impl fmt::Debug for PostgresConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("dbname", &self.dbname)
            .field("options", &self.options)
            .field("application_name", &self.application_name)
            .field("ssl_mode", &self.ssl_mode)
            .field("ssl_root_cert", &self.ssl_root_cert)
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("channel_binding", &self.channel_binding)
            .field("pooler_mode", &self.pooler_mode)
            .field("statement_cache_capacity", &self.statement_cache_capacity)
            .field("max_connections", &self.max_connections)
            .field("connect_timeout", &self.connect_timeout)
            .field("keepalive_idle", &self.keepalive_idle)
            .field("pg_schema", &self.pg_schema)
            .field("scope", &self.scope)
            .field("notify_channel", &self.notify_channel)
            .field("listen_enabled", &self.listen_enabled)
            .field(
                "listen_direct_url",
                &self.listen_direct_url.as_ref().map(|_| "<redacted>"),
            )
            .field("listen_reconnect_base", &self.listen_reconnect_base)
            .field("listen_reconnect_max", &self.listen_reconnect_max)
            .field("catchup_poll_interval", &self.catchup_poll_interval)
            .finish()
    }
}

impl fmt::Display for PostgresConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted_url())
    }
}

/// Validates a store partition `scope` (`1..=256` bytes, trimmed, zero control chars).
pub fn validate_scope(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("postgres scope must not be empty".into());
    }
    if s.len() > MAX_SCOPE_LEN {
        return Err(format!(
            "postgres scope exceeds {MAX_SCOPE_LEN} bytes (got {})",
            s.len()
        ));
    }
    if s.chars().any(char::is_control) {
        return Err("postgres scope must not contain control characters".into());
    }
    Ok(s.to_string())
}

/// Returns `true` when `raw` starts with `postgres://` or `postgresql://` (case-insensitive).
pub fn is_postgres_url(raw: &str) -> bool {
    strip_postgres_scheme(raw.trim()).is_some()
}

/// Returns the leading URI scheme of `raw` only when it matches `[A-Za-z][A-Za-z0-9+.-]*://`
/// (avoiding misclassifying key-value DSNs whose values contain `://`).
pub(crate) fn leading_uri_scheme(raw: &str) -> Option<(&str, &str)> {
    let idx = raw.find("://")?;
    let scheme = &raw[..idx];
    let bytes = scheme.as_bytes();
    if bytes.is_empty()
        || !bytes[0].is_ascii_alphabetic()
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }
    Some((scheme, &raw[idx + 3..]))
}

fn strip_postgres_scheme(raw: &str) -> Option<&str> {
    let (scheme, rest) = leading_uri_scheme(raw)?;
    if scheme.eq_ignore_ascii_case("postgres") || scheme.eq_ignore_ascii_case("postgresql") {
        Some(rest)
    } else {
        None
    }
}

fn parse_ssl_root_cert(raw: &str) -> Result<Option<PathBuf>, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("postgres sslrootcert must not be empty".into());
    }
    if t.eq_ignore_ascii_case("system") {
        return Ok(None);
    }
    if t.starts_with("~/") {
        Ok(Some(resolve_path(t).unwrap_or_else(|| PathBuf::from(t))))
    } else {
        Ok(Some(PathBuf::from(t)))
    }
}

impl PostgresConfig {
    /// Parses and validates a PostgreSQL URL (`postgres://...` / `postgresql://...`) or
    /// key-value DSN (`host=... port=... user=... dbname=... sslmode=require`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        Self::parse_with_explicit_keys(raw).map(|(cfg, _)| cfg)
    }

    /// Parses `raw` and returns the set of lowercase connection parameters explicitly supplied in
    /// the URL query string or key-value DSN (used for deterministic URI > env > `[store.postgres]`
    /// option layering).
    pub(crate) fn parse_with_explicit_keys(raw: &str) -> Result<(Self, BTreeSet<String>), String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("postgres database URL/DSN must not be empty".into());
        }
        if trimmed.chars().any(|c| c == '\0' || c == '\r' || c == '\n') {
            return Err(
                "postgres database URL/DSN must not contain NUL or newline characters".into(),
            );
        }
        let parsed = if let Some(rest) = strip_postgres_scheme(trimmed) {
            parse_url_body(rest)?
        } else if let Some((scheme, _)) = leading_uri_scheme(trimmed) {
            return Err(format!(
                "unsupported postgres URL scheme '{scheme}://' (expected postgres:// or postgresql://)"
            ));
        } else {
            parse_kv_dsn(trimmed)?
        };
        let keys = parsed.params.keys().cloned().collect();
        let cfg = Self::from_raw_parts(parsed)?;
        Ok((cfg, keys))
    }

    fn from_raw_parts(mut p: RawDsnParts) -> Result<Self, String> {
        let host = p
            .host
            .or_else(|| p.params.remove("host"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "postgres URL/DSN requires a non-empty host".to_string())?;
        let port = match p.port.or_else(|| p.params.remove("port")) {
            Some(raw_p) => {
                let n: u16 = raw_p
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid postgres port '{raw_p}'"))?;
                if n == 0 {
                    return Err("postgres port must be in 1..=65535".into());
                }
                n
            }
            None => DEFAULT_PG_PORT,
        };
        let user = p
            .user
            .or_else(|| p.params.remove("user"))
            .filter(|s| !s.is_empty());
        let password = p
            .password
            .or_else(|| p.params.remove("password"))
            .map(SecretPassword::new);
        let dbname = p
            .dbname
            .or_else(|| p.params.remove("dbname"))
            .filter(|s| !s.is_empty());
        let options = p.params.remove("options").filter(|s| !s.is_empty());
        let application_name = p
            .params
            .remove("application_name")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_APPLICATION_NAME.to_string());

        let pgbouncer = match p.params.remove("pgbouncer") {
            Some(v) => parse_bool_param("pgbouncer", &v)?,
            None => false,
        };
        let pooler_mode = PoolerMode::detect(&host, port, pgbouncer);

        let ssl_mode = match p.params.remove("sslmode") {
            Some(v) => SslMode::parse(&v)?,
            None if host.starts_with('/') => SslMode::Disable,
            None if pooler_mode.defaults_to_require_tls() || is_supabase_direct_host(&host) => {
                SslMode::Require
            }
            None if !is_loopback_host(&host) => SslMode::VerifyFull,
            None => SslMode::Prefer,
        };
        let ssl_root_cert = p
            .params
            .remove("sslrootcert")
            .map(|v| parse_ssl_root_cert(&v))
            .transpose()?
            .flatten();
        let channel_binding = match p.params.remove("channel_binding") {
            Some(v) => ChannelBindingMode::parse(&v)?,
            None => ChannelBindingMode::Prefer,
        };
        let statement_cache_capacity = match p.params.remove("statement_cache_capacity") {
            Some(v) => parse_bounded_usize(
                "statement_cache_capacity",
                &v,
                0,
                MAX_STATEMENT_CACHE_CAPACITY,
            )?,
            None if pooler_mode.is_transaction_pooled() => 0,
            None => DEFAULT_STATEMENT_CACHE_CAPACITY,
        };
        let max_connections = match p
            .params
            .remove("max_connections")
            .or_else(|| p.params.remove("pool_max"))
        {
            Some(v) => parse_bounded_usize("max_connections", &v, 1, MAX_POOL_CONNECTIONS)?,
            None => DEFAULT_MAX_CONNECTIONS,
        };
        let connect_timeout = match p.params.remove("connect_timeout") {
            Some(v) => {
                let secs: u64 = v
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid postgres connect_timeout '{v}'"))?;
                let ms = secs.saturating_mul(1000);
                if ms == 0 || ms > MAX_CONNECT_TIMEOUT_MS {
                    return Err(format!(
                        "postgres connect_timeout must be 1..={} seconds (got {secs})",
                        MAX_CONNECT_TIMEOUT_MS / 1000
                    ));
                }
                Duration::from_millis(ms)
            }
            None => Duration::from_millis(DEFAULT_CONNECT_TIMEOUT_MS),
        };
        let keepalive_idle = match p.params.remove("keepalives_idle") {
            Some(v) => {
                let secs: u64 = v
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid postgres keepalives_idle '{v}'"))?;
                if secs > 3600 {
                    return Err(format!(
                        "postgres keepalives_idle must be <= 3600s (got {secs})"
                    ));
                }
                Duration::from_secs(secs)
            }
            None => Duration::from_secs(DEFAULT_KEEPALIVE_IDLE_SECS),
        };
        let pg_schema = match p
            .params
            .remove("schema")
            .or_else(|| p.params.remove("currentschema"))
        {
            Some(v) => {
                let cleaned = validate_sql_ident("postgres schema", v.trim())?;
                validate_pg_schema(cleaned)?;
                cleaned.to_string()
            }
            None => DEFAULT_PG_SCHEMA.to_string(),
        };
        let scope = match p.params.remove("scope") {
            Some(v) => validate_scope(&v)?,
            None => DEFAULT_SCOPE.to_string(),
        };
        let notify_channel = match p.params.remove("notify_channel") {
            Some(v) => validate_sql_ident("notify_channel", v.trim())?.to_string(),
            None => DEFAULT_NOTIFY_CHANNEL.to_string(),
        };
        let listen_direct_url = match p.params.remove("direct_url") {
            Some(v) => {
                // Validate up front so malformed direct URLs fail closed at config time.
                let direct_cfg = Self::parse(&v)?;
                if direct_cfg.listen_direct_url.is_some() {
                    return Err("nested direct_url inside direct_url is not allowed".into());
                }
                Some(v)
            }
            None => None,
        };
        let listen_enabled = match p.params.remove("listen") {
            Some(v) => parse_bool_param("listen", &v)?,
            None => pooler_mode.supports_native_listen() || listen_direct_url.is_some(),
        };
        let default_poll_ms = if listen_enabled {
            DEFAULT_LISTEN_CATCHUP_POLL_MS
        } else {
            DEFAULT_TX_POOLER_POLL_MS
        };
        let (catchup_poll_interval, poll_ms_explicit) = match p.params.remove("poll_ms") {
            Some(v) => {
                let ms: u64 = v
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid postgres poll_ms '{v}'"))?;
                (parse_poll_interval(ms)?, true)
            }
            None => (Some(Duration::from_millis(default_poll_ms)), false),
        };

        if let Some((unknown, _)) = p.params.into_iter().next() {
            return Err(format!(
                "unsupported postgres connection parameter '{unknown}'"
            ));
        }

        Ok(Self {
            host,
            port,
            user,
            password,
            dbname,
            options,
            application_name,
            ssl_mode,
            ssl_root_cert,
            allow_insecure_tls: false,
            channel_binding,
            pooler_mode,
            statement_cache_capacity,
            max_connections,
            connect_timeout,
            keepalive_idle,
            pg_schema,
            scope,
            notify_channel,
            listen_enabled,
            listen_direct_url,
            listen_reconnect_base: Duration::from_millis(DEFAULT_LISTEN_RECONNECT_BASE_MS),
            listen_reconnect_max: Duration::from_millis(DEFAULT_LISTEN_RECONNECT_MAX_MS),
            catchup_poll_interval,
            poll_ms_explicit,
        })
    }

    pub fn password(&self) -> Option<&str> {
        self.password.as_ref().map(SecretPassword::as_str)
    }

    /// Returns `true` when this config (or its embedded `direct_url`) carries a non-empty password.
    pub fn has_embedded_password(&self) -> bool {
        if self.password().is_some_and(|p| !p.is_empty()) {
            return true;
        }
        self.listen_direct_url
            .as_deref()
            .and_then(|u| Self::parse(u).ok())
            .is_some_and(|d| d.password().is_some_and(|p| !p.is_empty()))
    }

    /// Returns `true` when `host` refers to a local Unix-domain socket directory (`/...`).
    pub fn is_unix_socket(&self) -> bool {
        self.host.starts_with('/')
    }

    /// Returns `true` when `host` is a TCP loopback host (`localhost`, `127.0.0.0/8`, or `::1`).
    pub fn is_loopback(&self) -> bool {
        !self.is_unix_socket() && is_loopback_host(&self.host)
    }

    /// Sets the connection password (e.g. loaded from a secret file or environment variable),
    /// rejecting NUL or newline characters and storing it in a zeroized-on-drop buffer.
    pub fn with_password(mut self, password: impl Into<String>) -> Result<Self, String> {
        let pw = Zeroizing::new(password.into());
        if pw.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
            return Err("postgres password must not contain NUL or newline characters".into());
        }
        self.password = Some(SecretPassword(pw));
        Ok(self)
    }

    /// Explicitly opts into (or out of) permitting non-TLS / downgradeable `sslmode=disable|prefer`
    /// connections to non-loopback TCP hosts (intended strictly for isolated dev/test).
    pub fn with_allow_insecure_tls(mut self, allow: bool) -> Self {
        self.allow_insecure_tls = allow;
        self
    }

    /// Enforces fail-closed TLS policy: non-loopback TCP connections (including any configured
    /// `direct_url` listener) must use `sslmode=require|verify-ca|verify-full` unless
    /// `allow_insecure_tls` is explicitly enabled. Unix sockets and loopback TCP remain allowed.
    pub fn validate_tls_policy(&self) -> Result<(), String> {
        self.validate_single_tls_policy()?;
        if self.listen_direct_url.is_some() {
            let listen_cfg = self.effective_listen_config()?;
            listen_cfg.validate_single_tls_policy()?;
        }
        Ok(())
    }

    fn validate_single_tls_policy(&self) -> Result<(), String> {
        if !self.is_unix_socket()
            && !self.is_loopback()
            && !self.ssl_mode.requires_tls()
            && !self.allow_insecure_tls
        {
            return Err(format!(
                "postgres connection to non-loopback host '{}' (target '{}') requires verified TLS, got sslmode={}; use sslmode=verify-full (or require/verify-ca), or explicitly opt in for dev/test via [store.postgres].allow_insecure_tls = true, {ENV_POSTGRES_ALLOW_INSECURE_TLS}=1, or --allow-insecure-tls",
                self.host,
                self.redacted_url(),
                self.ssl_mode.as_str(),
            ));
        }
        Ok(())
    }

    /// Redacts embedded URI passwords plus any exact occurrence of this config's (or its
    /// `direct_url`'s) non-empty password from `raw`.
    pub fn redact_text(&self, raw: &str) -> String {
        let mut out = redact_uri_passwords_in_text(raw);
        if let Some(pw) = self.password().filter(|p| !p.is_empty()) {
            if out.contains(pw) {
                out = out.replace(pw, REDACTED_URI_PASSWORD);
            }
        }
        if let Some(direct) = self
            .listen_direct_url
            .as_deref()
            .and_then(|u| Self::parse(u).ok())
        {
            if let Some(pw) = direct.password().filter(|p| !p.is_empty()) {
                if out.contains(pw) {
                    out = out.replace(pw, REDACTED_URI_PASSWORD);
                }
            }
        }
        out
    }

    pub fn with_scope(mut self, scope: impl AsRef<str>) -> Result<Self, String> {
        self.scope = validate_scope(scope.as_ref())?;
        Ok(self)
    }

    pub fn with_pg_schema(mut self, pg_schema: impl AsRef<str>) -> Result<Self, String> {
        let cleaned = validate_sql_ident("postgres schema", pg_schema.as_ref().trim())?;
        validate_pg_schema(cleaned)?;
        self.pg_schema = cleaned.to_string();
        Ok(self)
    }

    pub fn with_ssl_mode(mut self, ssl_mode: SslMode) -> Self {
        self.ssl_mode = ssl_mode;
        self
    }

    pub fn with_ssl_root_cert(mut self, raw: impl AsRef<str>) -> Result<Self, String> {
        self.ssl_root_cert = parse_ssl_root_cert(raw.as_ref())?;
        Ok(self)
    }

    pub fn with_channel_binding(mut self, mode: ChannelBindingMode) -> Self {
        self.channel_binding = mode;
        self
    }

    pub fn with_connect_timeout_ms(mut self, ms: u64) -> Result<Self, String> {
        if ms == 0 || ms > MAX_CONNECT_TIMEOUT_MS {
            return Err(format!(
                "postgres connect_timeout_ms must be 1..={MAX_CONNECT_TIMEOUT_MS} ms (got {ms})"
            ));
        }
        self.connect_timeout = Duration::from_millis(ms);
        Ok(self)
    }

    pub fn with_application_name(mut self, name: impl AsRef<str>) -> Result<Self, String> {
        let t = name.as_ref().trim();
        if t.is_empty() || t.len() > 63 {
            return Err(format!(
                "postgres application_name must be 1..=63 bytes (got {} bytes)",
                t.len()
            ));
        }
        if t.chars().any(|c| c == '\0' || c == '\r' || c == '\n') {
            return Err(
                "postgres application_name must not contain NUL or newline characters".into(),
            );
        }
        self.application_name = t.to_string();
        Ok(self)
    }

    pub fn with_listen_enabled(mut self, enabled: bool) -> Self {
        self.listen_enabled = enabled;
        self
    }

    pub fn with_notify_channel(mut self, channel: impl AsRef<str>) -> Result<Self, String> {
        self.notify_channel =
            validate_sql_ident("notify_channel", channel.as_ref().trim())?.to_string();
        Ok(self)
    }

    pub fn with_statement_cache_capacity(mut self, capacity: usize) -> Result<Self, String> {
        if capacity > MAX_STATEMENT_CACHE_CAPACITY {
            return Err(format!(
                "statement_cache_capacity {capacity} exceeds maximum {MAX_STATEMENT_CACHE_CAPACITY}"
            ));
        }
        self.statement_cache_capacity = capacity;
        Ok(self)
    }

    pub fn with_max_connections(mut self, max_connections: usize) -> Result<Self, String> {
        if max_connections == 0 || max_connections > MAX_POOL_CONNECTIONS {
            return Err(format!(
                "max_connections must be in 1..={MAX_POOL_CONNECTIONS} (got {max_connections})"
            ));
        }
        self.max_connections = max_connections;
        Ok(self)
    }

    pub fn with_listen_direct_url(mut self, direct_url: impl Into<String>) -> Result<Self, String> {
        let raw = direct_url.into();
        let parsed = Self::parse(&raw)?;
        if parsed.listen_direct_url.is_some() {
            return Err("nested direct_url inside direct_url is not allowed".into());
        }
        self.listen_direct_url = Some(raw);
        self.listen_enabled = true;
        Ok(self)
    }

    pub fn with_listen_reconnect_backoff(
        mut self,
        base: Duration,
        max: Duration,
    ) -> Result<Self, String> {
        if base.is_zero() {
            return Err("listen_reconnect_base must be > 0".into());
        }
        if max < base {
            return Err("listen_reconnect_max must be >= listen_reconnect_base".into());
        }
        self.listen_reconnect_base = base;
        self.listen_reconnect_max = max;
        Ok(self)
    }

    pub fn with_poll_ms(mut self, poll_ms: u64) -> Result<Self, String> {
        self.catchup_poll_interval = parse_poll_interval(poll_ms)?;
        self.poll_ms_explicit = true;
        Ok(self)
    }

    /// Returns the catch-up poll interval used while `LISTEN` is disconnected in reconnect
    /// backoff. Uses [`DEFAULT_TX_POOLER_POLL_MS`] when `poll_ms` remained at its topology default,
    /// while honoring explicit `poll_ms` (including `0` = disabled) and direct mutations of
    /// [`Self::catchup_poll_interval`].
    pub(crate) fn backoff_poll_interval(&self) -> Option<Duration> {
        if self.poll_ms_explicit {
            return self.catchup_poll_interval;
        }
        let default_ms = if self.listen_enabled {
            DEFAULT_LISTEN_CATCHUP_POLL_MS
        } else {
            DEFAULT_TX_POOLER_POLL_MS
        };
        if self.catchup_poll_interval == Some(Duration::from_millis(default_ms))
            || self.catchup_poll_interval == Some(Duration::from_millis(DEFAULT_TX_POOLER_POLL_MS))
        {
            Some(Duration::from_millis(DEFAULT_TX_POOLER_POLL_MS))
        } else {
            self.catchup_poll_interval
        }
    }

    /// Resolves the effective configuration used for the dedicated `LISTEN` socket
    /// (`listen_direct_url` when configured, otherwise a 1-connection clone of `self`).
    /// Inherits TLS/CA/channel-binding/timeout/keepalive/application-name settings from `self`
    /// whenever `listen_direct_url` omits those query parameters (without forcing TLS onto a
    /// Unix-socket listener or downgrading a TLS-required managed host).
    pub fn effective_listen_config(&self) -> Result<Self, String> {
        match self.listen_direct_url.as_deref() {
            Some(raw) => {
                let (mut c, keys) = Self::parse_with_explicit_keys(raw)?;
                if !keys.contains("sslmode")
                    && !c.is_unix_socket()
                    && (!c.ssl_mode.requires_tls() || self.ssl_mode.requires_tls())
                {
                    c.ssl_mode = self.ssl_mode;
                }
                if !keys.contains("sslrootcert") {
                    c.ssl_root_cert = self.ssl_root_cert.clone();
                }
                if !keys.contains("channel_binding") {
                    c.channel_binding = self.channel_binding;
                }
                if !keys.contains("connect_timeout") {
                    c.connect_timeout = self.connect_timeout;
                }
                if !keys.contains("keepalives_idle") {
                    c.keepalive_idle = self.keepalive_idle;
                }
                if !keys.contains("application_name") {
                    c.application_name = self.application_name.clone();
                }
                c.allow_insecure_tls = self.allow_insecure_tls;
                c.pg_schema = self.pg_schema.clone();
                c.scope = self.scope.clone();
                c.notify_channel = self.notify_channel.clone();
                c.max_connections = 1;
                c.statement_cache_capacity = 0;
                c.listen_enabled = true;
                Ok(c)
            }
            None => {
                let mut c = self.clone();
                c.max_connections = 1;
                c.statement_cache_capacity = 0;
                Ok(c)
            }
        }
    }

    /// Canonical credential-free cache & anchor key identifying `(host, port, user, dbname, schema, scope)`.
    pub fn canonical_target_key(&self) -> String {
        let user = self.user.as_deref().unwrap_or("");
        let db = self.dbname.as_deref().unwrap_or("");
        if self.is_unix_socket() {
            return format!(
                "postgres://{user}@:{}/{db}?host={}&schema={}&scope={}",
                self.port,
                percent_encode_component(&self.host),
                self.pg_schema,
                self.scope,
            );
        }
        format!(
            "postgres://{user}@{}:{}/{db}?schema={}&scope={}",
            format_host_for_url(&self.host),
            self.port,
            self.pg_schema,
            self.scope,
        )
    }

    /// Human-safe URL representation with passwords replaced by `<redacted>`.
    pub fn redacted_url(&self) -> String {
        let auth = match (self.user.as_deref(), self.password()) {
            (Some(u), Some(_)) => format!("{u}:<redacted>@"),
            (Some(u), None) => format!("{u}@"),
            (None, Some(_)) => ":<redacted>@".to_string(),
            (None, None) => String::new(),
        };
        let db = self.dbname.as_deref().unwrap_or("");
        if self.is_unix_socket() {
            return format!(
                "postgres://{auth}:{}/{db}?host={}&sslmode={}&schema={}&scope={}",
                self.port,
                percent_encode_component(&self.host),
                self.ssl_mode.as_str(),
                self.pg_schema,
                self.scope,
            );
        }
        let host = format_host_for_url(&self.host);
        format!(
            "postgres://{auth}{host}:{}/{db}?sslmode={}&schema={}&scope={}",
            self.port,
            self.ssl_mode.as_str(),
            self.pg_schema,
            self.scope,
        )
    }
}

pub fn parse_poll_interval(poll_ms: u64) -> Result<Option<Duration>, String> {
    if poll_ms > MAX_POLL_MS {
        return Err(format!("poll_ms {poll_ms} exceeds maximum {MAX_POLL_MS}"));
    }
    if poll_ms == 0 {
        Ok(None)
    } else {
        Ok(Some(Duration::from_millis(poll_ms)))
    }
}

fn format_host_for_url(host: &str) -> String {
    if host.contains(':') && !host.starts_with('/') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

fn percent_encode_component(raw: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn parse_bool_param(name: &str, raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(format!(
            "invalid boolean value '{other}' for postgres parameter '{name}'"
        )),
    }
}

fn parse_bounded_usize(name: &str, raw: &str, min: usize, max: usize) -> Result<usize, String> {
    let n: usize = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid integer '{raw}' for postgres parameter '{name}'"))?;
    if n < min || n > max {
        return Err(format!(
            "postgres parameter '{name}' must be in {min}..={max} (got {n})"
        ));
    }
    Ok(n)
}

#[derive(Default)]
struct RawDsnParts {
    host: Option<String>,
    port: Option<String>,
    user: Option<String>,
    password: Option<String>,
    dbname: Option<String>,
    params: BTreeMap<String, String>,
}

fn parse_url_body(rest: &str) -> Result<RawDsnParts, String> {
    if rest.contains('#') {
        return Err("postgres URL must not contain an unencoded '#' fragment".into());
    }
    let (authority_and_path, query) = match rest.split_once('?') {
        Some((ap, q)) => (ap, Some(q)),
        None => (rest, None),
    };
    let (authority, path) = match authority_and_path.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (authority_and_path, None),
    };
    let mut out = RawDsnParts::default();
    let hostport = match authority.rsplit_once('@') {
        Some((userinfo, hp)) => {
            match userinfo.split_once(':') {
                Some((u, pw)) => {
                    out.user = Some(percent_decode("user", u)?);
                    out.password = Some(percent_decode("password", pw)?);
                }
                None => {
                    out.user = Some(percent_decode("user", userinfo)?);
                }
            }
            hp
        }
        None => authority,
    };
    if !hostport.is_empty() {
        if let Some(after_open) = hostport.strip_prefix('[') {
            let (ipv6, after_close) = after_open
                .split_once(']')
                .ok_or_else(|| "unterminated IPv6 host '[' in postgres URL".to_string())?;
            if ipv6.is_empty() {
                return Err("empty IPv6 host in postgres URL".into());
            }
            out.host = Some(ipv6.to_string());
            if let Some(p) = after_close.strip_prefix(':') {
                out.port = Some(p.to_string());
            } else if !after_close.is_empty() {
                return Err(format!(
                    "invalid trailing host syntax '{after_close}' in postgres URL"
                ));
            }
        } else if let Some((h, p)) = hostport.split_once(':') {
            if p.contains(':') {
                return Err("IPv6 host in postgres URL must be enclosed in '[...]'".to_string());
            }
            if !h.is_empty() {
                out.host = Some(percent_decode("host", h)?);
            }
            if !p.is_empty() {
                out.port = Some(p.to_string());
            }
        } else {
            out.host = Some(percent_decode("host", hostport)?);
        }
    }
    if let Some(p) = path {
        if !p.is_empty() {
            if p.contains('/') {
                return Err(format!("invalid postgres database name path '/{p}'"));
            }
            out.dbname = Some(percent_decode("dbname", p)?);
        }
    }
    if let Some(q) = query {
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').ok_or_else(|| {
                format!(
                    "postgres URL query parameter '{}' must have key=value form",
                    redact_uri_passwords_in_text(pair)
                )
            })?;
            let key = percent_decode("query key", k)?.trim().to_ascii_lowercase();
            if key.is_empty() {
                return Err("postgres URL contains an empty query parameter key".into());
            }
            let val = percent_decode(&key, v)?;
            if out.params.insert(key.clone(), val).is_some() {
                return Err(format!("duplicate postgres URL query parameter '{key}'"));
            }
        }
    }
    Ok(out)
}

fn parse_kv_dsn(raw: &str) -> Result<RawDsnParts, String> {
    let mut out = RawDsnParts::default();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let k_start = i;
        while i < bytes.len() && bytes[i] != b'=' && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let key = raw[k_start..i].trim().to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if key.is_empty() || i >= bytes.len() || bytes[i] != b'=' {
            return Err(
                "invalid postgres key-value DSN (expected key=value pairs or postgres:// URL)"
                    .into(),
            );
        }
        i += 1; // skip '='
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let val = if i < bytes.len() && bytes[i] == b'\'' {
            i += 1;
            let mut buf = Vec::new();
            let mut closed = false;
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' => {
                        i += 1;
                        if i >= bytes.len() {
                            return Err(format!(
                                "unterminated escape in postgres DSN parameter '{key}'"
                            ));
                        }
                        buf.push(bytes[i]);
                        i += 1;
                    }
                    b'\'' => {
                        i += 1;
                        closed = true;
                        break;
                    }
                    b => {
                        buf.push(b);
                        i += 1;
                    }
                }
            }
            if !closed {
                return Err(format!(
                    "unterminated quoted value in postgres DSN parameter '{key}'"
                ));
            }
            String::from_utf8(buf)
                .map_err(|_| format!("non-UTF-8 value in postgres DSN parameter '{key}'"))?
        } else {
            let v_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            raw[v_start..i].to_string()
        };
        if out.params.insert(key.clone(), val).is_some() {
            return Err(format!("duplicate postgres DSN parameter '{key}'"));
        }
    }
    Ok(out)
}

fn percent_decode(label: &str, raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(format!("incomplete percent-escape in postgres {label}"));
            }
            let hi = hex_nibble(bytes[i + 1])
                .ok_or_else(|| format!("invalid percent-escape in postgres {label}"))?;
            let lo = hex_nibble(bytes[i + 2])
                .ok_or_else(|| format!("invalid percent-escape in postgres {label}"))?;
            let decoded = (hi << 4) | lo;
            if decoded == 0 {
                return Err(format!("postgres {label} must not contain NUL byte"));
            }
            out.push(decoded);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| format!("postgres {label} is not valid UTF-8"))
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
