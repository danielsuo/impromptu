//! Outbound-only `imp agent` CLI, fail-closed multi-store bipartite pool
//! ([`AgentStorePool`]), and zero-interrupt `imp store --http` SSE/lease loop.
//!
//! Performs a strictly subsystem-scoped boot: zero UI asset registration, zero
//! `imp_ui` HTTP listeners, zero inbound TCP sockets, and zero direct SQLite or
//! Postgres drivers/credentials.

use crate::cli::{AgentCli, EngineCommand, EngineOpts, OutputFormat};
use crate::scope_binding::{attach_scope_token_to_http_config, read_scope_token_from_env};
use crate::store_server::{
    debug_env_var_name, read_bounded_text_file, read_non_empty_env, sanitize_parse_message,
    try_run_store_cli_from_env, validate_env_var_name,
};
use async_trait::async_trait;
use clap::{Args, Parser};
use crate::runtime::spawn_signal_shutdown;
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_postgres_store::validate_argv_url_no_password;
use impromptu_store::adapter::StoreAccessMode;
use impromptu_store::backend::is_valid_store_uid;
use impromptu_store::{
    generate_store_secret, redact_store_uri, redact_uri_passwords_in_text, validate_identifier,
    Caller, CommitError, CommitMeta, CommitOp, CommitResult, Precondition, Store, StoreBackend,
    StoreEvent, StoreRouter, StoreSlot, StoreSyncMeta,
};
use impromptu_store_http::{
    validate_http_base_url, AuthStatusResponse, BearerToken, HelloResponse, HttpEventStream,
    HttpStoreBackend, HttpStoreClientConfig, HttpStoreError, HttpWatchOptions, LeaseAcquireRequest,
    LeaseReleaseRequest, LeaseRenewRequest, LeaseResponse, ReconnectBackoff, SseMessage,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Canonical store pool ID assigned to the primary Store attachment.
pub const PRIMARY_STORE_ID: &str = "primary";

const MAX_STORES_CONFIG_BYTES: u64 = 1024 * 1024;
const MAX_AGENT_NAME_BYTES: usize = 128;
const MAX_AGENT_ROLE_BYTES: usize = 64;
const DEFAULT_POOL_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_POOL_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_POOL_SSE_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_POOL_MAX_RETRIES: usize = 20;
const DEFAULT_LEASE_NAMESPACE: &str = "actor";
const DEFAULT_ACTOR_LEASE_TTL_MS: i64 = 30_000;
const DEFAULT_LEASE_RENEW_INTERVAL: Duration = Duration::from_secs(10);
const DEFAULT_RETRY_ATTEMPTS: usize = 16;
const LEASE_RELEASE_TIMEOUT: Duration = Duration::from_secs(2);
const SSE_FANIN_CAPACITY: usize = 256;
const DEFAULT_AFTER_SWEEP_INTERVAL: Duration = Duration::from_secs(5);
const REDACTED: &str = "<redacted>";

/// CLI arguments for `imp agent` (`EngineCommand::Agent`).
///
/// Secrets are never accepted on `argv`: `--store-token-env` and
/// `--secondary-token-env` accept only environment variable names, URLs reject
/// embedded passwords, and all `Debug` output redacts sensitive fields.
#[derive(Args, Clone, Default, PartialEq, Eq)]
pub struct AgentArgs {
    /// Primary Store HTTP(S) base URL (mutually exclusive with `--stores-config`).
    #[arg(long = "store-url", value_name = "URL", conflicts_with = "stores_config")]
    pub store_url: Option<String>,
    /// Environment variable name holding the primary Store Bearer token (never pass a raw secret).
    #[arg(long = "store-token-env", value_name = "VAR", conflicts_with = "stores_config")]
    pub store_token_env: Option<String>,
    /// Optional pinned 32-hex-char `store_uid` for the primary Store.
    #[arg(long = "store-uid", value_name = "UID", conflicts_with = "stores_config")]
    pub store_uid: Option<String>,
    /// Repeatable secondary Store attachment (`<id>=<url>`).
    #[arg(long = "secondary-store", value_name = "ID=URL", conflicts_with = "stores_config")]
    pub secondary_stores: Vec<String>,
    /// Repeatable secondary Store Bearer token env-var mapping (`<id>=<VAR>`).
    #[arg(long = "secondary-token-env", value_name = "ID=VAR", conflicts_with = "stores_config")]
    pub secondary_token_envs: Vec<String>,
    /// TOML or JSON config file binding primary and 0..N secondary Stores (`deny_unknown_fields`).
    #[arg(long = "stores-config", value_name = "PATH")]
    pub stores_config: Option<PathBuf>,
    /// Agent identity name (canonicalized as `agent:<name>`).
    #[arg(long)]
    pub name: Option<String>,
    /// Optional agent role label (e.g. `worker`, `reviewer`, `lead`).
    #[arg(long)]
    pub role: Option<String>,
    /// Opt-in flag allowing plaintext `http://` to non-loopback hosts (use `https://` in production).
    #[arg(long = "allow-insecure-http")]
    pub allow_insecure_http: bool,
    /// Connect, verify auth/handshake and optional lease, print status, and exit cleanly.
    #[arg(long, conflicts_with = "keep_alive")]
    pub once: bool,
    /// Keep running as a standing SSE-subscribing peer until SIGINT/SIGTERM (default when `--once` is omitted).
    #[arg(long = "keep-alive")]
    pub keep_alive: bool,
}

fn debug_secondary_entry(raw: &str) -> String {
    if let Some((id, rest)) = raw.split_once('=') {
        format!("{id}={}", redact_store_uri(rest))
    } else {
        redact_store_uri(raw)
    }
}

fn debug_secondary_env_entry(raw: &str) -> String {
    if let Some((id, var)) = raw.split_once('=') {
        format!("{id}={}", debug_env_var_name(var))
    } else {
        REDACTED.to_string()
    }
}

impl fmt::Debug for AgentArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sec_stores: Vec<String> =
            self.secondary_stores.iter().map(|s| debug_secondary_entry(s)).collect();
        let sec_envs: Vec<String> =
            self.secondary_token_envs.iter().map(|s| debug_secondary_env_entry(s)).collect();
        f.debug_struct("AgentArgs")
            .field("store_url", &self.store_url.as_deref().map(redact_store_uri))
            .field("store_token_env", &self.store_token_env.as_deref().map(debug_env_var_name))
            .field("store_uid", &self.store_uid)
            .field("secondary_stores", &sec_stores)
            .field("secondary_token_envs", &sec_envs)
            .field("stores_config", &self.stores_config)
            .field("name", &self.name)
            .field("role", &self.role)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("once", &self.once)
            .field("keep_alive", &self.keep_alive)
            .finish()
    }
}

/// Borrowed options passed from [`AgentArgs`] + [`EngineOpts`] into [`run_agent_cli`].
#[derive(Clone, Default)]
pub struct AgentCliOpts<'a> {
    pub store_url: Option<&'a str>,
    pub store_token_env: Option<&'a str>,
    pub store_uid: Option<&'a str>,
    pub scope_id: Option<&'a str>,
    pub scope_token_env: Option<&'a str>,
    pub secondary_stores: &'a [String],
    pub secondary_token_envs: &'a [String],
    pub stores_config: Option<&'a Path>,
    pub name: Option<&'a str>,
    pub role: Option<&'a str>,
    pub allow_insecure_http: bool,
    pub once: bool,
    pub keep_alive: bool,
    pub output_format: OutputFormat,
}

impl fmt::Debug for AgentCliOpts<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sec_stores: Vec<String> =
            self.secondary_stores.iter().map(|s| debug_secondary_entry(s)).collect();
        let sec_envs: Vec<String> =
            self.secondary_token_envs.iter().map(|s| debug_secondary_env_entry(s)).collect();
        f.debug_struct("AgentCliOpts")
            .field("store_url", &self.store_url.map(redact_store_uri))
            .field("store_token_env", &self.store_token_env.map(debug_env_var_name))
            .field("store_uid", &self.store_uid)
            .field("scope_id", &self.scope_id)
            .field("scope_token_env", &self.scope_token_env.map(debug_env_var_name))
            .field("secondary_stores", &sec_stores)
            .field("secondary_token_envs", &sec_envs)
            .field("stores_config", &self.stores_config)
            .field("name", &self.name)
            .field("role", &self.role)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("once", &self.once)
            .field("keep_alive", &self.keep_alive)
            .field("output_format", &self.output_format)
            .finish()
    }
}

impl AgentArgs {
    /// Borrows these CLI arguments together with shared top-level [`EngineOpts`] and role.
    pub fn as_cli_opts<'a>(
        &'a self,
        engine: &'a EngineOpts,
        global_role: Option<&'a str>,
    ) -> AgentCliOpts<'a> {
        AgentCliOpts {
            store_url: self.store_url.as_deref(),
            store_token_env: self.store_token_env.as_deref(),
            store_uid: self.store_uid.as_deref(),
            scope_id: engine.scope_id.as_deref(),
            scope_token_env: engine.scope_token_env.as_deref(),
            secondary_stores: &self.secondary_stores,
            secondary_token_envs: &self.secondary_token_envs,
            stores_config: self.stores_config.as_deref(),
            name: self.name.as_deref().or(engine.principal.as_deref()),
            role: self.role.as_deref().or(global_role),
            allow_insecure_http: self.allow_insecure_http,
            once: self.once,
            keep_alive: self.keep_alive,
            output_format: engine.output_format,
        }
    }
}

/// Single Store endpoint entry inside [`StoresFileConfig`].
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreEndpointConfig {
    pub url: String,
    pub token_env: String,
    /// Optional env var holding a signed `st1.*` `ScopeToken` attached via
    /// `HttpStoreClientConfig::with_scope_token` (never a raw token value).
    #[serde(default)]
    pub scope_token_env: Option<String>,
    #[serde(default)]
    pub failover_urls: Vec<String>,
    #[serde(default)]
    pub store_uid: Option<String>,
    #[serde(default)]
    pub read_only: bool,
}

impl fmt::Debug for StoreEndpointConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let failover_redacted: Vec<String> =
            self.failover_urls.iter().map(|u| redact_store_uri(u)).collect();
        f.debug_struct("StoreEndpointConfig")
            .field("url", &redact_store_uri(&self.url))
            .field("token_env", &debug_env_var_name(&self.token_env))
            .field(
                "scope_token_env",
                &self.scope_token_env.as_deref().map(debug_env_var_name),
            )
            .field("failover_urls", &failover_redacted)
            .field("store_uid", &self.store_uid)
            .field("read_only", &self.read_only)
            .finish()
    }
}

/// Schema for `--stores-config <PATH>` (TOML or JSON, fail-closed `deny_unknown_fields`).
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoresFileConfig {
    #[serde(default)]
    pub allow_insecure_http: bool,
    pub primary: StoreEndpointConfig,
    #[serde(default)]
    pub secondary: BTreeMap<String, StoreEndpointConfig>,
}

impl fmt::Debug for StoresFileConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoresFileConfig")
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("primary", &self.primary)
            .field("secondary", &self.secondary)
            .finish()
    }
}

/// Resolved, credential-isolated endpoint config for [`AgentStorePool`].
#[derive(Clone, PartialEq)]
pub struct AgentStoreEndpointConfig {
    pub id: String,
    pub client: HttpStoreClientConfig,
    pub allow_insecure_http: bool,
    pub store_uid: Option<String>,
    pub read_only: bool,
}

impl fmt::Debug for AgentStoreEndpointConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentStoreEndpointConfig")
            .field("id", &self.id)
            .field("client", &self.client)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("store_uid", &self.store_uid)
            .field("read_only", &self.read_only)
            .finish()
    }
}

/// Multi-store bipartite configuration for [`AgentStorePool::connect`].
#[derive(Clone, PartialEq)]
pub struct AgentStorePoolConfig {
    pub agent_name: Option<String>,
    pub role: Option<String>,
    pub allow_insecure_http: bool,
    pub primary: AgentStoreEndpointConfig,
    pub secondary: Vec<AgentStoreEndpointConfig>,
}

impl fmt::Debug for AgentStorePoolConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentStorePoolConfig")
            .field("agent_name", &self.agent_name)
            .field("role", &self.role)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("primary", &self.primary)
            .field("secondary", &self.secondary)
            .finish()
    }
}

/// Live outbound-only connection to one `imp store --http` instance inside [`AgentStorePool`].
#[derive(Clone)]
pub struct BoundStore {
    id: String,
    primary: bool,
    read_only: bool,
    base_url: String,
    backend: Arc<HttpStoreBackend>,
    store: Store,
    hello: HelloResponse,
    auth_status: AuthStatusResponse,
    sync_meta: StoreSyncMeta,
}

impl fmt::Debug for BoundStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundStore")
            .field("id", &self.id)
            .field("primary", &self.primary)
            .field("read_only", &self.read_only)
            .field("base_url", &redact_store_uri(&self.base_url))
            .field("principal", &self.auth_status.principal.as_str())
            .field("store_uid", &self.sync_meta.store_uid)
            .field("head_seq", &self.sync_meta.head_seq)
            .finish()
    }
}

impl BoundStore {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub const fn is_primary(&self) -> bool {
        self.primary
    }

    pub const fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn backend(&self) -> &Arc<HttpStoreBackend> {
        &self.backend
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn hello(&self) -> &HelloResponse {
        &self.hello
    }

    pub fn auth_status(&self) -> &AuthStatusResponse {
        &self.auth_status
    }

    pub fn sync_meta(&self) -> &StoreSyncMeta {
        &self.sync_meta
    }

    pub fn caller_principal(&self) -> &str {
        self.auth_status.principal.as_str()
    }
}

/// Multi-store outbound bipartite connection pool binding 1 primary Store and
/// 0..N secondary Stores via isolated [`HttpStoreBackend`] instances.
#[derive(Clone)]
pub struct AgentStorePool {
    agent_name: String,
    agent_principal: String,
    role: Option<String>,
    primary: BoundStore,
    secondary: BTreeMap<String, BoundStore>,
}

impl fmt::Debug for AgentStorePool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentStorePool")
            .field("agent_name", &self.agent_name)
            .field("agent_principal", &self.agent_principal)
            .field("role", &self.role)
            .field("primary", &self.primary)
            .field("secondary", &self.secondary)
            .finish()
    }
}

fn validate_agent_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("--name must not be empty".into());
    }
    let bare = trimmed.strip_prefix("agent:").unwrap_or(trimmed);
    if trimmed.starts_with("human:")
        || bare.eq_ignore_ascii_case("store")
        || bare.eq_ignore_ascii_case("human")
    {
        return Err(format!(
            "--name '{trimmed}' cannot claim human:* or reserved 'store'/'human' identity"
        ));
    }
    if bare.is_empty()
        || bare.len() > MAX_AGENT_NAME_BYTES
        || !bare
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "invalid --name '{trimmed}': expected 1..={MAX_AGENT_NAME_BYTES} chars matching [A-Za-z0-9._-]"
        ));
    }
    Ok(bare.to_string())
}

fn validate_agent_role(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_AGENT_ROLE_BYTES
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(format!(
            "invalid --role '{trimmed}': expected 1..={MAX_AGENT_ROLE_BYTES} chars matching [A-Za-z0-9_-]"
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_secondary_id(raw: &str) -> Result<String, String> {
    let clean = validate_identifier("secondary store id", raw).map_err(|e| e.to_string())?;
    if clean.eq_ignore_ascii_case(PRIMARY_STORE_ID) {
        return Err(format!(
            "secondary store id cannot be reserved '{PRIMARY_STORE_ID}'"
        ));
    }
    Ok(clean)
}

fn parse_id_value_pair<'a>(flag: &str, raw: &'a str, value_label: &str) -> Result<(String, &'a str), String> {
    let Some((raw_id, raw_val)) = raw.split_once('=') else {
        return Err(format!(
            "{flag} requires <id>={value_label} syntax (missing '=')"
        ));
    };
    let id = validate_secondary_id(raw_id)?;
    let val = raw_val.trim();
    if val.is_empty() {
        return Err(format!(
            "{flag} for store '{id}' requires a non-empty {value_label}"
        ));
    }
    Ok((id, val))
}

fn extract_http_host(normalized_url: &str) -> Option<&str> {
    let rest = normalized_url
        .strip_prefix("http://")
        .or_else(|| normalized_url.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?;
    if let Some(bracketed_end) = authority.strip_prefix('[').and_then(|s| s.find(']')) {
        Some(&authority[..=bracketed_end + 1])
    } else {
        Some(authority.split(':').next().unwrap_or(authority))
    }
}

fn validate_store_http_url(
    flag: &str,
    store_id: &str,
    raw_url: &str,
    token_hint: &str,
    allow_insecure_http: bool,
) -> Result<String, String> {
    validate_argv_url_no_password(flag, raw_url, token_hint)?;
    let normalized = validate_http_base_url(raw_url)
        .map_err(|e| format!("store '{store_id}' invalid URL: {}", redact_uri_passwords_in_text(&e)))?;
    if normalized.starts_with("http://") {
        let host = extract_http_host(&normalized).unwrap_or("");
        if !is_loopback_host(host) && !allow_insecure_http {
            return Err(format!(
                "store '{store_id}' uses plaintext http:// to non-loopback host '{host}'; use https:// or pass --allow-insecure-http"
            ));
        }
    }
    Ok(normalized)
}

fn load_bearer_from_env(
    field: &str,
    store_id: &str,
    raw_var: &str,
) -> Result<(BearerToken, bool), String> {
    let var = validate_env_var_name(field, raw_var)?;
    let secret = read_non_empty_env(var).ok_or_else(|| {
        format!("token environment variable '{var}' for store '{store_id}' is missing or empty")
    })?;
    let is_scope_token = secret.as_str().starts_with(impromptu_store::SCOPE_TOKEN_PREFIX);
    let bearer = BearerToken::new(secret.as_str()).map_err(|e| {
        format!("invalid Bearer token in environment variable '{var}' for store '{store_id}': {e}")
    })?;
    Ok((bearer, is_scope_token))
}

fn build_resilient_client_config(
    base_url: String,
    failover_urls: Vec<String>,
    auth: BearerToken,
) -> HttpStoreClientConfig {
    let mut cfg = HttpStoreClientConfig::new(base_url, auth);
    cfg.failover_urls = failover_urls;
    cfg.connect_timeout = DEFAULT_POOL_CONNECT_TIMEOUT;
    cfg.request_timeout = DEFAULT_POOL_REQUEST_TIMEOUT;
    cfg.sse_idle_timeout = DEFAULT_POOL_SSE_IDLE_TIMEOUT;
    cfg.max_retries = DEFAULT_POOL_MAX_RETRIES;
    cfg.backoff = ReconnectBackoff {
        initial_ms: 50,
        max_ms: 500,
        jitter_ratio: 0.25,
    };
    cfg
}

fn parse_stores_config_file(path: &Path) -> Result<StoresFileConfig, String> {
    let raw = read_bounded_text_file("--stores-config", path, MAX_STORES_CONFIG_BYTES)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("--stores-config '{}' is empty", path.display()));
    }
    let is_json = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        || trimmed.starts_with('{');
    if is_json {
        serde_json::from_str::<StoresFileConfig>(trimmed).map_err(|e| {
            let msg = redact_uri_passwords_in_text(&e.to_string());
            format!(
                "invalid JSON --stores-config '{}': {}",
                path.display(),
                sanitize_parse_message(&msg)
            )
        })
    } else {
        toml::from_str::<StoresFileConfig>(trimmed).map_err(|e| {
            let msg = redact_uri_passwords_in_text(e.message());
            format!(
                "invalid TOML --stores-config '{}': {}",
                path.display(),
                sanitize_parse_message(&msg)
            )
        })
    }
}

fn resolve_endpoint_config(
    id: String,
    flag: &str,
    token_flag: &str,
    scope_token_flag: &str,
    ep: &StoreEndpointConfig,
    allow_insecure_http: bool,
) -> Result<(AgentStoreEndpointConfig, bool), String> {
    let url = validate_store_http_url(flag, &id, &ep.url, token_flag, allow_insecure_http)?;
    let mut failover_urls = Vec::with_capacity(ep.failover_urls.len());
    for raw_fo in &ep.failover_urls {
        let norm = validate_store_http_url(
            flag,
            &id,
            raw_fo,
            token_flag,
            allow_insecure_http,
        )?;
        failover_urls.push(norm);
    }
    let store_uid = match ep.store_uid.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(uid) => {
            if !is_valid_store_uid(uid) {
                return Err(format!(
                    "store '{id}' has invalid store_uid '{uid}' (expected 32 lowercase hex chars)"
                ));
            }
            Some(uid.to_string())
        }
        None => None,
    };
    let (auth, auth_is_scope_token) = load_bearer_from_env(token_flag, &id, &ep.token_env)?;
    let mut client = build_resilient_client_config(url, failover_urls, auth);
    let mut has_scope_token = auth_is_scope_token;
    if let Some(ref raw_scope_var) = ep.scope_token_env {
        let raw_st = read_scope_token_from_env(scope_token_flag, raw_scope_var)?;
        client = attach_scope_token_to_http_config(client, raw_st.as_str())
            .map_err(|e| format!("store '{id}' invalid scope token: {e}"))?;
        has_scope_token = true;
    }
    Ok((
        AgentStoreEndpointConfig {
            id,
            client,
            allow_insecure_http,
            store_uid,
            read_only: ep.read_only,
        },
        has_scope_token,
    ))
}

fn require_http_scope_token_if_scoped(
    store_id: &str,
    scope_id: Option<&str>,
    has_scope_token: bool,
) -> Result<(), String> {
    if let Some(raw) = scope_id {
        let clean = impromptu_store::validate_scope_id(raw.trim()).map_err(|e| e.to_string())?;
        if !has_scope_token {
            return Err(format!(
                "imp agent --scope-id '{clean}' requires a signed ScopeToken for store '{store_id}' (--scope-token-env <VAR>, scope_token_env, or an st1.* token in its token env var) so the HTTP peer never runs unscoped"
            ));
        }
    }
    Ok(())
}

/// Resolves and validates an [`AgentStorePoolConfig`] from [`AgentCliOpts`] without
/// performing any network I/O or loading UI/DB subsystems.
pub fn resolve_agent_pool_config(opts: &AgentCliOpts<'_>) -> Result<AgentStorePoolConfig, String> {
    let agent_name = opts.name.map(validate_agent_name).transpose()?;
    let role = opts.role.map(validate_agent_role).transpose()?;

    if let Some(cfg_path) = opts.stores_config {
        if opts.store_url.is_some()
            || opts.store_token_env.is_some()
            || opts.store_uid.is_some()
            || opts.scope_token_env.is_some()
            || !opts.secondary_stores.is_empty()
            || !opts.secondary_token_envs.is_empty()
        {
            return Err(
                "--stores-config cannot be combined with --store-url, --store-token-env, --store-uid, --scope-token-env, --secondary-store, or --secondary-token-env"
                    .into(),
            );
        }
        let file_cfg = parse_stores_config_file(cfg_path)?;
        let allow_http = opts.allow_insecure_http || file_cfg.allow_insecure_http;
        let (primary, primary_scoped) = resolve_endpoint_config(
            PRIMARY_STORE_ID.to_string(),
            "primary.url",
            "primary.token_env",
            "primary.scope_token_env",
            &file_cfg.primary,
            allow_http,
        )?;
        require_http_scope_token_if_scoped(PRIMARY_STORE_ID, opts.scope_id, primary_scoped)?;
        let mut seen = BTreeSet::new();
        seen.insert(PRIMARY_STORE_ID.to_string());
        let mut secondary = Vec::with_capacity(file_cfg.secondary.len());
        for (raw_id, ep) in &file_cfg.secondary {
            let id = validate_secondary_id(raw_id)?;
            let lower = id.to_ascii_lowercase();
            if !seen.insert(lower) {
                return Err(format!("duplicate secondary store id '{id}'"));
            }
            let flag = format!("secondary.{id}.url");
            let token_flag = format!("secondary.{id}.token_env");
            let scope_flag = format!("secondary.{id}.scope_token_env");
            let (sec_ep, sec_scoped) = resolve_endpoint_config(
                id,
                &flag,
                &token_flag,
                &scope_flag,
                ep,
                allow_http,
            )?;
            require_http_scope_token_if_scoped(&sec_ep.id, opts.scope_id, sec_scoped)?;
            secondary.push(sec_ep);
        }
        return Ok(AgentStorePoolConfig {
            agent_name,
            role,
            allow_insecure_http: allow_http,
            primary,
            secondary,
        });
    }

    let raw_primary_url = opts
        .store_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "imp agent requires --store-url <URL> (with --store-token-env <VAR>) or --stores-config <PATH>"
                .to_string()
        })?;
    let raw_primary_env = opts
        .store_token_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "imp agent requires --store-token-env <VAR> when --store-url is set".to_string()
        })?;

    let primary_ep = StoreEndpointConfig {
        url: raw_primary_url.to_string(),
        token_env: raw_primary_env.to_string(),
        scope_token_env: opts.scope_token_env.map(str::to_string),
        failover_urls: Vec::new(),
        store_uid: opts.store_uid.map(str::to_string),
        read_only: false,
    };
    let (primary, primary_scoped) = resolve_endpoint_config(
        PRIMARY_STORE_ID.to_string(),
        "--store-url",
        "--store-token-env",
        "--scope-token-env",
        &primary_ep,
        opts.allow_insecure_http,
    )?;
    require_http_scope_token_if_scoped(PRIMARY_STORE_ID, opts.scope_id, primary_scoped)?;

    let mut sec_urls: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut seen_lower = BTreeSet::new();
    seen_lower.insert(PRIMARY_STORE_ID.to_string());
    for raw in opts.secondary_stores {
        let (id, url) = parse_id_value_pair("--secondary-store", raw, "<url>")?;
        let lower = id.to_ascii_lowercase();
        if !seen_lower.insert(lower.clone()) {
            return Err(format!("duplicate secondary store id '{id}'"));
        }
        sec_urls.insert(lower, (id, url.to_string()));
    }

    let mut sec_envs: BTreeMap<String, (String, String)> = BTreeMap::new();
    for raw in opts.secondary_token_envs {
        let (id, var) = parse_id_value_pair("--secondary-token-env", raw, "<VAR>")?;
        let lower = id.to_ascii_lowercase();
        if sec_envs.contains_key(&lower) {
            return Err(format!(
                "duplicate --secondary-token-env for store '{id}'"
            ));
        }
        if !sec_urls.contains_key(&lower) {
            return Err(format!(
                "--secondary-token-env provided for unknown secondary store '{id}' (missing --secondary-store {id}=<url>)"
            ));
        }
        sec_envs.insert(lower, (id, var.to_string()));
    }

    let mut secondary = Vec::with_capacity(sec_urls.len());
    for (lower, (id, url)) in sec_urls {
        let (_, token_env) = sec_envs.remove(&lower).ok_or_else(|| {
            format!(
                "secondary store '{id}' requires its own --secondary-token-env {id}=<VAR> (primary token is never reused)"
            )
        })?;
        let ep = StoreEndpointConfig {
            url,
            token_env,
            scope_token_env: None,
            failover_urls: Vec::new(),
            store_uid: None,
            read_only: false,
        };
        let (sec_ep, sec_scoped) = resolve_endpoint_config(
            id,
            "--secondary-store",
            "--secondary-token-env",
            "--scope-token-env",
            &ep,
            opts.allow_insecure_http,
        )?;
        require_http_scope_token_if_scoped(&sec_ep.id, opts.scope_id, sec_scoped)?;
        if opts.scope_token_env.is_some() && !sec_scoped {
            return Err(format!(
                "imp agent --scope-token-env requires secondary store '{}' to also carry a signed st1.* ScopeToken (via --secondary-token-env or --stores-config with secondary.{}.scope_token_env) so it never runs unscoped",
                sec_ep.id, sec_ep.id
            ));
        }
        secondary.push(sec_ep);
    }

    Ok(AgentStorePoolConfig {
        agent_name,
        role,
        allow_insecure_http: opts.allow_insecure_http,
        primary,
        secondary,
    })
}

fn validate_endpoint_security(ep: &AgentStoreEndpointConfig) -> Result<(), String> {
    let check_url = |raw: &str| -> Result<(), String> {
        validate_argv_url_no_password("store url", raw, "use token_env")?;
        let norm = validate_http_base_url(raw)
            .map_err(|e| format!("store '{}' invalid URL: {}", ep.id, redact_uri_passwords_in_text(&e)))?;
        if norm.starts_with("http://") {
            let host = extract_http_host(&norm).unwrap_or("");
            if !is_loopback_host(host) && !ep.allow_insecure_http {
                return Err(format!(
                    "store '{}' uses plaintext http:// to non-loopback host '{host}'; set allow_insecure_http or use https://",
                    ep.id
                ));
            }
        }
        Ok(())
    };
    check_url(&ep.client.base_url)?;
    for fo in &ep.client.failover_urls {
        check_url(fo)?;
    }
    Ok(())
}

fn connect_bound_store(
    ep: &AgentStoreEndpointConfig,
    primary: bool,
    expected_agent_name: Option<&str>,
) -> Result<BoundStore, String> {
    validate_endpoint_security(ep)?;
    let backend = Arc::new(
        HttpStoreBackend::connect(ep.client.clone())
            .map_err(|e| format!("failed to connect store '{}': {e}", ep.id))?,
    );
    let hello = backend
        .hello()
        .map_err(|e| format!("store '{}' hello failed: {e}", ep.id))?;
    let auth_status = backend
        .auth_status()
        .map_err(|e| format!("store '{}' auth status failed: {e}", ep.id))?;

    if primary {
        if let Some(name) = expected_agent_name {
            let expected_principal = format!("agent:{name}");
            let bound_principal = auth_status.principal.as_str();
            if bound_principal != expected_principal {
                return Err(format!(
                    "store '{}' token principal '{bound_principal}' does not match --name '{expected_principal}'",
                    ep.id
                ));
            }
        }
    }

    let dyn_backend: Arc<dyn StoreBackend> = Arc::clone(&backend) as Arc<dyn StoreBackend>;
    let caller = Caller::new(auth_status.principal.as_str());
    let store = Store::from_backend(dyn_backend).with_caller(caller);
    let sync_meta = store
        .sync_meta()
        .map_err(|e| format!("store '{}' sync_meta failed: {e}", ep.id))?;
    if let Some(ref pinned) = ep.store_uid {
        if sync_meta.store_uid.trim() != pinned {
            return Err(format!(
                "store '{}' store_uid mismatch: expected '{pinned}', got '{}'",
                ep.id, sync_meta.store_uid
            ));
        }
    }
    let read_only = ep.read_only || auth_status.read_only;
    Ok(BoundStore {
        id: ep.id.clone(),
        primary,
        read_only,
        base_url: backend.active_base_url(),
        backend,
        store,
        hello,
        auth_status,
        sync_meta,
    })
}

fn is_transient_commit_error(err: &CommitError) -> bool {
    match err {
        CommitError::Backend(msg) => {
            msg.contains("E_UNAVAILABLE") || msg.contains("store_http transport error")
        }
        _ => false,
    }
}

impl AgentStorePool {
    /// Connects to the primary Store and all 0..N secondary Stores via
    /// credential-isolated [`HttpStoreBackend`] clients, failing closed on any
    /// auth, protocol, or pinned `store_uid` error.
    pub fn connect(cfg: AgentStorePoolConfig) -> Result<Self, String> {
        let primary_ep = cfg.primary;
        let expected_name = cfg.agent_name.as_deref();
        let primary = connect_bound_store(&primary_ep, true, expected_name)?;
        let mut secondary = BTreeMap::new();
        let mut seen = BTreeSet::new();
        seen.insert(primary.id.to_ascii_lowercase());
        for ep in &cfg.secondary {
            let clean_id = validate_secondary_id(&ep.id)?;
            let lower = clean_id.to_ascii_lowercase();
            if !seen.insert(lower) {
                return Err(format!("duplicate store id '{clean_id}'"));
            }
            let bound = connect_bound_store(ep, false, None)?;
            secondary.insert(clean_id, bound);
        }
        let agent_principal = primary.caller_principal().to_string();
        let agent_name = cfg.agent_name.unwrap_or_else(|| {
            agent_principal
                .strip_prefix("agent:")
                .unwrap_or(&agent_principal)
                .to_string()
        });
        Ok(Self {
            agent_name,
            agent_principal,
            role: cfg.role,
            primary,
            secondary,
        })
    }

    /// Convenience entrypoint building and connecting [`AgentStorePool`] from CLI options.
    pub fn connect_from_opts(opts: &AgentCliOpts<'_>) -> Result<Self, String> {
        let cfg = resolve_agent_pool_config(opts)?;
        Self::connect(cfg)
    }

    pub fn agent_name(&self) -> &str {
        &self.agent_name
    }

    pub fn agent_principal(&self) -> &str {
        &self.agent_principal
    }

    pub fn role(&self) -> Option<&str> {
        self.role.as_deref()
    }

    pub fn primary(&self) -> &BoundStore {
        &self.primary
    }

    pub fn get(&self, id: &str) -> Option<&BoundStore> {
        if id == self.primary.id {
            Some(&self.primary)
        } else {
            self.secondary.get(id)
        }
    }

    pub fn secondary_ids(&self) -> Vec<&str> {
        self.secondary.keys().map(String::as_str).collect()
    }

    pub fn store_ids(&self) -> Vec<&str> {
        let mut out = Vec::with_capacity(1 + self.secondary.len());
        out.push(self.primary.id.as_str());
        out.extend(self.secondary.keys().map(String::as_str));
        out
    }

    pub fn stores(&self) -> impl Iterator<Item = &BoundStore> {
        std::iter::once(&self.primary).chain(self.secondary.values())
    }

    /// Mounts the primary and all secondary Stores into a [`StoreRouter`] with
    /// per-store [`StoreAccessMode`] enforcement.
    pub fn into_store_router(&self) -> Result<StoreRouter, String> {
        let mut slots = Vec::with_capacity(1 + self.secondary.len());
        let mut modes = BTreeMap::new();
        for bound in self.stores() {
            let mode = if bound.read_only {
                StoreAccessMode::Ro
            } else {
                StoreAccessMode::Rw
            };
            modes.insert(bound.id.clone(), mode);
            slots.push(StoreSlot {
                alias: bound.id.clone(),
                store: bound.store.clone(),
                default_caller: Caller::new(bound.caller_principal()),
                primary: bound.primary,
            });
        }
        Ok(StoreRouter::from_stores(slots)?.with_modes(modes))
    }

    /// Opens an auto-reconnecting `Last-Event-ID`-resuming SSE stream for `id`.
    pub fn watch_events(
        &self,
        id: &str,
        opts: HttpWatchOptions,
    ) -> Result<HttpEventStream, HttpStoreError> {
        let bound = self
            .get(id)
            .ok_or_else(|| HttpStoreError::NotFound(format!("unknown store '{id}'")))?;
        bound.backend.watch_events(opts)
    }

    /// Executes an idempotent `commit_with_meta` (when `meta.client_op_id` is set)
    /// against `id`, retrying transient transport or `502`/`503`/`504` errors
    /// across `imp store --http` restarts.
    pub async fn commit_with_retry(
        &self,
        id: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        let bound = self
            .get(id)
            .ok_or_else(|| CommitError::Validation(format!("unknown store '{id}'")))?
            .clone();
        if bound.read_only {
            return Err(CommitError::PermissionDenied(format!(
                "store '{id}' is read-only"
            )));
        }
        let pre = preconditions.to_vec();
        let ops_owned = ops.to_vec();
        let meta_owned = meta.clone();
        let can_retry = meta_owned.client_op_id.is_some();
        let mut delay = Duration::from_millis(50);
        for attempt in 0..DEFAULT_RETRY_ATTEMPTS {
            let b = bound.clone();
            let p = pre.clone();
            let o = ops_owned.clone();
            let m = meta_owned.clone();
            let res = tokio::task::spawn_blocking(move || {
                b.backend
                    .commit_with_meta(b.caller_principal(), &p, &o, &m)
            })
            .await
            .map_err(|e| CommitError::Backend(format!("commit task panicked: {e}")))?;
            match res {
                Ok(ok) => return Ok(ok),
                Err(err)
                    if can_retry
                        && attempt + 1 < DEFAULT_RETRY_ATTEMPTS
                        && is_transient_commit_error(&err) =>
                {
                    tokio::time::sleep(delay).await;
                    delay = delay.saturating_mul(2).min(Duration::from_millis(500));
                }
                Err(err) => return Err(err),
            }
        }
        Err(CommitError::Backend(format!(
            "store '{id}' remained unavailable after retries"
        )))
    }

    async fn retry_http_op<T, F>(
        &self,
        id: &str,
        require_writable: bool,
        op: F,
    ) -> Result<T, HttpStoreError>
    where
        T: Send + 'static,
        F: FnMut(&HttpStoreBackend) -> Result<T, HttpStoreError> + Send + Clone + 'static,
    {
        let bound = self
            .get(id)
            .ok_or_else(|| HttpStoreError::NotFound(format!("unknown store '{id}'")))?
            .clone();
        if require_writable && bound.read_only {
            return Err(HttpStoreError::Forbidden(format!(
                "store '{id}' is read-only"
            )));
        }
        let mut delay = Duration::from_millis(50);
        for attempt in 0..DEFAULT_RETRY_ATTEMPTS {
            let backend = Arc::clone(&bound.backend);
            let mut f = op.clone();
            let res = tokio::task::spawn_blocking(move || f(&backend))
                .await
                .map_err(|e| HttpStoreError::Transport(format!("store task failed: {e}")))?;
            match res {
                Ok(ok) => return Ok(ok),
                Err(err) if attempt + 1 < DEFAULT_RETRY_ATTEMPTS && err.is_retryable() => {
                    tokio::time::sleep(delay).await;
                    delay = delay.saturating_mul(2).min(Duration::from_millis(500));
                }
                Err(err) => return Err(err),
            }
        }
        Err(HttpStoreError::Unavailable(format!(
            "store '{id}' remained unavailable after retries"
        )))
    }

    /// Acquires (or steals an expired) fenced lease on `id` with transient retry.
    pub async fn acquire_lease_with_retry(
        &self,
        id: &str,
        req: &LeaseAcquireRequest,
    ) -> Result<LeaseResponse, HttpStoreError> {
        let req = req.clone();
        self.retry_http_op(id, true, move |b| b.acquire_lease(&req))
            .await
    }

    /// Renews an active fenced lease on `id` with transient retry.
    pub async fn renew_lease_with_retry(
        &self,
        id: &str,
        req: &LeaseRenewRequest,
    ) -> Result<LeaseResponse, HttpStoreError> {
        let req = req.clone();
        self.retry_http_op(id, true, move |b| b.renew_lease(&req))
            .await
    }

    /// Releases (or completes) a fenced lease on `id` with transient retry.
    pub async fn release_lease_with_retry(
        &self,
        id: &str,
        req: &LeaseReleaseRequest,
    ) -> Result<LeaseResponse, HttpStoreError> {
        let req = req.clone();
        self.retry_http_op(id, true, move |b| b.release_lease(&req))
            .await
    }
}

fn generate_boot_id() -> Result<String, String> {
    let secret = generate_store_secret()?;
    Ok(format!("boot_{}_{}", std::process::id(), hex::encode(&secret[..8])))
}

async fn await_initial_sse_hello(
    store_id: &str,
    stream: &mut HttpEventStream,
) -> Result<u64, String> {
    let deadline = tokio::time::Instant::now() + DEFAULT_POOL_REQUEST_TIMEOUT;
    loop {
        let msg = tokio::time::timeout_at(deadline, stream.recv())
            .await
            .map_err(|_| format!("timed out waiting for SSE hello from store '{store_id}'"))?
            .ok_or_else(|| format!("SSE stream closed before hello on store '{store_id}'"))?;
        match msg {
            SseMessage::Hello(hello) => return Ok(hello.head_seq),
            SseMessage::Closed(err) => {
                return Err(format!("SSE stream rejected on store '{store_id}': {err}"));
            }
            SseMessage::Heartbeat { .. } => continue,
            SseMessage::Event(ev) => return Ok(ev.seq),
            SseMessage::Resync(r) => return Ok(r.head_seq),
        }
    }
}

pub(crate) fn emit_agent_line(fmt: OutputFormat, json_val: &serde_json::Value, text_line: &str) {
    match fmt {
        OutputFormat::Json | OutputFormat::Jsonl => {
            println!("{json_val}");
        }
        OutputFormat::Text => {
            println!("{text_line}");
        }
    }
    let _ = std::io::stdout().flush();
}

async fn acquire_or_renew_actor_lease(
    pool: &AgentStorePool,
    boot_id: &str,
    fencing_token: &mut Option<u64>,
) -> Result<(), HttpStoreError> {
    let key = pool.agent_name().to_string();
    if let Some(tok) = *fencing_token {
        match pool
            .renew_lease_with_retry(
                PRIMARY_STORE_ID,
                &LeaseRenewRequest {
                    namespace: DEFAULT_LEASE_NAMESPACE.to_string(),
                    key: key.clone(),
                    holder_boot_id: boot_id.to_string(),
                    fencing_token: tok,
                    ttl_ms: Some(DEFAULT_ACTOR_LEASE_TTL_MS),
                },
            )
            .await
        {
            Ok(resp) => {
                *fencing_token = Some(resp.lease.fencing_token);
                return Ok(());
            }
            Err(HttpStoreError::NotFound(_) | HttpStoreError::PreconditionFailed(_)) => {
                *fencing_token = None;
            }
            Err(err) => return Err(err),
        }
    }
    let acq = pool
        .acquire_lease_with_retry(
            PRIMARY_STORE_ID,
            &LeaseAcquireRequest {
                namespace: DEFAULT_LEASE_NAMESPACE.to_string(),
                key,
                holder_boot_id: boot_id.to_string(),
                ttl_ms: Some(DEFAULT_ACTOR_LEASE_TTL_MS),
            },
        )
        .await?;
    *fencing_token = Some(acq.lease.fencing_token);
    Ok(())
}

async fn release_actor_lease_best_effort(
    pool: &AgentStorePool,
    boot_id: &str,
    fencing_token: Option<u64>,
) {
    let Some(tok) = fencing_token else {
        return;
    };
    let req = LeaseReleaseRequest {
        namespace: DEFAULT_LEASE_NAMESPACE.to_string(),
        key: pool.agent_name().to_string(),
        holder_boot_id: boot_id.to_string(),
        fencing_token: tok,
        complete: false,
    };
    let backend = Arc::clone(pool.primary().backend());
    let _ = tokio::time::timeout(
        LEASE_RELEASE_TIMEOUT,
        tokio::task::spawn_blocking(move || backend.release_lease(&req)),
    )
    .await;
}

/// Runtime driver invoked by [`run_agent_cli_with_runner`] for SSE events, catch-up scans,
/// and periodic post-commit sweeps (implemented in `builtins` over `impromptu_agents`).
#[async_trait]
pub trait AgentCommandRunner: Send + Sync {
    async fn start(&self, pool: &AgentStorePool, boot_id: &str, shutdown: &CancellationToken);
    fn on_hello(&self, store_id: &str);
    fn on_resync(&self, store_id: &str);
    fn on_event(&self, store_id: &str, event: StoreEvent);
    fn on_tick(&self);
    async fn shutdown(&self);
}

/// Runs the outbound-only `imp agent` peer runtime over `HttpStoreBackend` with default
/// built-in L1 `agent_command` handlers (`agent.ping`) and TTL sweep hooks,
/// without booting UI assets, HTTP listeners, or direct SQLite/Postgres drivers.
pub async fn run_agent_cli(opts: AgentCliOpts<'_>) -> Result<(), String> {
    let runner = crate::builtins::default_agent_command_runner(opts.output_format)?;
    run_agent_cli_with_runner(opts, Some(runner)).await
}

/// Runs `imp agent` with an optional [`AgentCommandRunner`] driver.
pub async fn run_agent_cli_with_runner(
    opts: AgentCliOpts<'_>,
    runner: Option<Arc<dyn AgentCommandRunner>>,
) -> Result<(), String> {
    let fmt = opts.output_format;
    let once = opts.once;
    let pool_cfg = resolve_agent_pool_config(&opts)?;
    let pool = tokio::task::spawn_blocking(move || AgentStorePool::connect(pool_cfg))
        .await
        .map_err(|e| format!("agent connect task failed: {e}"))??;

    let boot_id = generate_boot_id()?;
    let mut streams = Vec::with_capacity(1 + pool.secondary_ids().len());
    for bound in pool.stores() {
        let meta = bound.sync_meta();
        let watch_opts = HttpWatchOptions {
            since_seq: Some(meta.head_seq),
            store_uid: (!meta.store_uid.is_empty()).then(|| meta.store_uid.clone()),
            schema_version: Some(meta.schema_version),
            ..Default::default()
        };
        let mut stream = pool
            .watch_events(bound.id(), watch_opts)
            .map_err(|e| format!("failed to open SSE stream on store '{}': {e}", bound.id()))?;
        let _ = await_initial_sse_hello(bound.id(), &mut stream).await?;
        streams.push((bound.id().to_string(), stream));
    }

    let mut fencing_token = None;
    if !pool.primary().is_read_only() {
        if let Err(err) = acquire_or_renew_actor_lease(&pool, &boot_id, &mut fencing_token).await {
            if !matches!(err, HttpStoreError::Forbidden(_)) {
                return Err(format!("failed to acquire primary actor lease: {err}"));
            }
        }
    }

    let sec_ids: Vec<&str> = pool.secondary_ids();
    let ready_json = json!({
        "event": "ready",
        "agent": pool.agent_name(),
        "principal": pool.agent_principal(),
        "role": pool.role(),
        "primary": pool.primary().id(),
        "primary_url": redact_store_uri(pool.primary().base_url()),
        "primary_head_seq": pool.primary().sync_meta().head_seq,
        "secondary_ids": sec_ids,
        "fencing_token": fencing_token,
        "listening": false,
    });
    let ready_text = format!(
        "imp agent '{}' connected outbound-only (principal={}, primary={}, secondaries={:?}, listening=false)",
        pool.agent_name(),
        pool.agent_principal(),
        redact_store_uri(pool.primary().base_url()),
        pool.secondary_ids()
    );
    emit_agent_line(fmt, &ready_json, &ready_text);

    if once {
        release_actor_lease_best_effort(&pool, &boot_id, fencing_token).await;
        return Ok(());
    }

    let shutdown = CancellationToken::new();
    let sig_task = spawn_signal_shutdown(&shutdown);

    if let Some(ref r) = runner {
        r.start(&pool, &boot_id, &shutdown).await;
    }

    let (ev_tx, mut ev_rx) = mpsc::channel::<(String, SseMessage)>(SSE_FANIN_CAPACITY);
    let mut pump_tasks = Vec::with_capacity(streams.len());
    for (store_id, mut stream) in streams {
        let tx = ev_tx.clone();
        let stop = shutdown.clone();
        pump_tasks.push(tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    () = stop.cancelled() => break,
                    msg = stream.recv() => {
                        match msg {
                            Some(m) => {
                                let is_closed = matches!(m, SseMessage::Closed(_));
                                if tx.send((store_id.clone(), m)).await.is_err() || is_closed {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                }
            }
        }));
    }
    drop(ev_tx);

    let mut lease_tick = tokio::time::interval_at(
        tokio::time::Instant::now() + DEFAULT_LEASE_RENEW_INTERVAL,
        DEFAULT_LEASE_RENEW_INTERVAL,
    );
    lease_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut after_tick = tokio::time::interval_at(
        tokio::time::Instant::now() + DEFAULT_AFTER_SWEEP_INTERVAL,
        DEFAULT_AFTER_SWEEP_INTERVAL,
    );
    after_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut terminal_err: Option<String> = None;
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            _ = lease_tick.tick() => {
                if !pool.primary().is_read_only() {
                    match acquire_or_renew_actor_lease(&pool, &boot_id, &mut fencing_token).await {
                        Ok(()) => {}
                        Err(err) if err.is_retryable() => {
                            eprintln!("[imp agent] transient lease renew error (continuing): {err}");
                        }
                        Err(HttpStoreError::Forbidden(_)) => {}
                        Err(err) => {
                            terminal_err = Some(format!("primary actor lease failed: {err}"));
                            shutdown.cancel();
                            break;
                        }
                    }
                }
            }
            _ = after_tick.tick() => {
                if let Some(ref r) = runner {
                    r.on_tick();
                }
            }
            item = ev_rx.recv() => {
                let Some((store_id, msg)) = item else {
                    if !shutdown.is_cancelled() {
                        terminal_err = Some("all Store SSE streams closed unexpectedly".into());
                    }
                    break;
                };
                match msg {
                    SseMessage::Hello(hello) => {
                        let v = json!({
                            "event": "store_hello",
                            "store": store_id,
                            "store_uid": hello.store_uid,
                            "head_seq": hello.head_seq,
                        });
                        if fmt != OutputFormat::Text {
                            println!("{v}");
                            let _ = std::io::stdout().flush();
                        }
                        if let Some(ref r) = runner {
                            r.on_hello(&store_id);
                        }
                    }
                    SseMessage::Event(ev) => {
                        let v = json!({
                            "event": "store_event",
                            "store": store_id,
                            "seq": ev.seq,
                            "kind": ev.kind,
                            "actor": ev.actor,
                            "target": ev.target,
                            "payload": ev.payload,
                        });
                        let text = format!(
                            "[agent:{}] store={} seq={} kind={} target={}",
                            pool.agent_name(),
                            store_id,
                            ev.seq,
                            ev.kind,
                            ev.target
                        );
                        emit_agent_line(fmt, &v, &text);
                        if let Some(ref r) = runner {
                            r.on_event(&store_id, ev);
                        }
                    }
                    SseMessage::Resync(resync) => {
                        let v = json!({
                            "event": "store_resync",
                            "store": store_id,
                            "head_seq": resync.head_seq,
                            "reason": resync.reason,
                        });
                        let text = format!(
                            "[agent:{}] store={} resync head_seq={} reason={}",
                            pool.agent_name(),
                            store_id,
                            resync.head_seq,
                            resync.reason.as_str()
                        );
                        emit_agent_line(fmt, &v, &text);
                        if let Some(ref r) = runner {
                            r.on_resync(&store_id);
                        }
                    }
                    SseMessage::Heartbeat { .. } => {}
                    SseMessage::Closed(err) => {
                        terminal_err = Some(format!("store '{store_id}' SSE stream closed: {err}"));
                        shutdown.cancel();
                        break;
                    }
                }
            }
        }
    }

    shutdown.cancel();
    if let Some(ref r) = runner {
        r.shutdown().await;
    }
    for t in pump_tasks {
        let _ = t.await;
    }
    sig_task.abort();
    let _ = sig_task.await;
    release_actor_lease_best_effort(&pool, &boot_id, fencing_token).await;

    match terminal_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Early subsystem-scoped entrypoint for `imp agent` called before registering
/// UI assets, `AgentServices`, or LLM provider plugins.
pub async fn try_run_agent_cli_from_env() -> Option<Result<(), String>> {
    let cli = AgentCli::try_parse().ok()?;
    let EngineCommand::Agent(ref args) = *cli.command.as_ref()? else {
        return None;
    };
    if cli.resume.is_some() && cli.opts.fork.is_some() {
        return Some(Err("--resume and --fork are mutually exclusive".into()));
    }
    Some(run_agent_cli(args.as_cli_opts(&cli.opts, cli.role.as_deref())).await)
}

/// Unified subsystem-scoped entrypoint for both `imp store` and `imp agent`,
/// bypassing UI asset registration, `imp_ui`, and `AgentServices`.
pub async fn try_run_subsystem_cli_from_env() -> Option<Result<(), String>> {
    if let Some(res) = try_run_store_cli_from_env().await {
        return Some(res);
    }
    try_run_agent_cli_from_env().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_raw_secrets_embedded_passwords_and_non_loopback_http() {
        let secret = "tok-secret-value-abc123";
        for bad_var in [secret, "tok=123", "Bearer xyz", "123BAD", ""] {
            let cli = AgentCli::try_parse_from([
                "imp",
                "agent",
                "--store-url",
                "http://127.0.0.1:7710",
                "--store-token-env",
                bad_var,
                "--name",
                "w1",
            ])
            .unwrap();
            let EngineCommand::Agent(ref args) = *cli.command.as_ref().unwrap() else {
                panic!("expected Agent");
            };
            let dbg = format!("{args:?}");
            assert!(!dbg.contains(secret));
            let err = resolve_agent_pool_config(&args.as_cli_opts(&cli.opts, None)).unwrap_err();
            assert!(!err.contains(secret));
        }

        // Embedded password in --store-url or --secondary-store fails closed and redacts.
        let pw_url = "http://alice:pw_999@127.0.0.1:7710";
        std::env::set_var("IMP_TEST_AGENT_PRI_TOK", "tok_pri");
        let cli = AgentCli::try_parse_from([
            "imp",
            "agent",
            "--store-url",
            pw_url,
            "--store-token-env",
            "IMP_TEST_AGENT_PRI_TOK",
            "--name",
            "w1",
        ])
        .unwrap();
        let EngineCommand::Agent(ref args) = *cli.command.as_ref().unwrap() else {
            panic!("expected Agent");
        };
        assert!(!format!("{args:?}").contains("pw_999"));
        let err = resolve_agent_pool_config(&args.as_cli_opts(&cli.opts, None)).unwrap_err();
        assert!(!err.contains("pw_999"));

        // Non-loopback plaintext http:// fails closed unless --allow-insecure-http is set.
        let remote_cli = AgentCli::try_parse_from([
            "imp",
            "agent",
            "--store-url",
            "http://192.168.10.25:7710",
            "--store-token-env",
            "IMP_TEST_AGENT_PRI_TOK",
            "--name",
            "w1",
        ])
        .unwrap();
        let EngineCommand::Agent(ref remote_args) = *remote_cli.command.as_ref().unwrap() else {
            panic!("expected Agent");
        };
        let err =
            resolve_agent_pool_config(&remote_args.as_cli_opts(&remote_cli.opts, None)).unwrap_err();
        assert!(err.contains("--allow-insecure-http"), "{err}");

        let allowed_cli = AgentCli::try_parse_from([
            "imp",
            "agent",
            "--store-url",
            "http://192.168.10.25:7710",
            "--store-token-env",
            "IMP_TEST_AGENT_PRI_TOK",
            "--allow-insecure-http",
            "--name",
            "w1",
        ])
        .unwrap();
        let EngineCommand::Agent(ref allowed_args) = *allowed_cli.command.as_ref().unwrap() else {
            panic!("expected Agent");
        };
        let resolved =
            resolve_agent_pool_config(&allowed_args.as_cli_opts(&allowed_cli.opts, None))
                .expect("explicit --allow-insecure-http permits LAN http://");
        assert!(resolved.allow_insecure_http);
        let dbg = format!("{resolved:?}");
        assert!(!dbg.contains("tok_pri"));
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn rejects_duplicate_secondary_ids_missing_env_and_unknown_config_fields() {
        std::env::set_var("IMP_TEST_AGENT_PRI_TOK2", "tok_pri2");
        std::env::set_var("IMP_TEST_AGENT_SEC_TOK2", "tok_sec2");
        std::env::remove_var("IMP_TEST_AGENT_MISSING_VAR");

        // Missing primary token env fails fast.
        let cli_missing = AgentCli::try_parse_from([
            "imp",
            "agent",
            "--store-url",
            "http://127.0.0.1:7710",
            "--store-token-env",
            "IMP_TEST_AGENT_MISSING_VAR",
        ])
        .unwrap();
        let EngineCommand::Agent(ref args_missing) = *cli_missing.command.as_ref().unwrap() else {
            panic!("expected Agent");
        };
        let err =
            resolve_agent_pool_config(&args_missing.as_cli_opts(&cli_missing.opts, None))
                .unwrap_err();
        assert!(err.contains("IMP_TEST_AGENT_MISSING_VAR"), "{err}");

        // Duplicate secondary ID fails fast.
        let cli_dup = AgentCli::try_parse_from([
            "imp",
            "agent",
            "--store-url",
            "http://127.0.0.1:7710",
            "--store-token-env",
            "IMP_TEST_AGENT_PRI_TOK2",
            "--secondary-store",
            "shared=http://127.0.0.1:7711",
            "--secondary-store",
            "SHARED=http://127.0.0.1:7712",
            "--secondary-token-env",
            "shared=IMP_TEST_AGENT_SEC_TOK2",
        ])
        .unwrap();
        let EngineCommand::Agent(ref args_dup) = *cli_dup.command.as_ref().unwrap() else {
            panic!("expected Agent");
        };
        let err = resolve_agent_pool_config(&args_dup.as_cli_opts(&cli_dup.opts, None)).unwrap_err();
        assert!(err.contains("duplicate secondary store id"), "{err}");

        // Secondary without its own --secondary-token-env fails fast (never reuses primary).
        let cli_no_sec_tok = AgentCli::try_parse_from([
            "imp",
            "agent",
            "--store-url",
            "http://127.0.0.1:7710",
            "--store-token-env",
            "IMP_TEST_AGENT_PRI_TOK2",
            "--secondary-store",
            "shared=http://127.0.0.1:7711",
        ])
        .unwrap();
        let EngineCommand::Agent(ref args_no_sec) = *cli_no_sec_tok.command.as_ref().unwrap()
        else {
            panic!("expected Agent");
        };
        let err = resolve_agent_pool_config(&args_no_sec.as_cli_opts(&cli_no_sec_tok.opts, None))
            .unwrap_err();
        assert!(err.contains("--secondary-token-env"), "{err}");

        // TOML and JSON --stores-config enforce deny_unknown_fields.
        let tmp = tempfile::tempdir().unwrap();
        let bad_toml = tmp.path().join("stores.toml");
        std::fs::write(
            &bad_toml,
            "[primary]\nurl = \"http://127.0.0.1:7710\"\ntoken_env = \"IMP_TEST_AGENT_PRI_TOK2\"\nextra_bad = 1\n",
        )
        .unwrap();
        let cli_bad_toml = AgentCli::try_parse_from([
            "imp",
            "agent",
            "--stores-config",
            bad_toml.to_str().unwrap(),
        ])
        .unwrap();
        let EngineCommand::Agent(ref args_bad_toml) = *cli_bad_toml.command.as_ref().unwrap()
        else {
            panic!("expected Agent");
        };
        assert!(
            resolve_agent_pool_config(&args_bad_toml.as_cli_opts(&cli_bad_toml.opts, None))
                .is_err()
        );

        let good_json = tmp.path().join("stores.json");
        std::fs::write(
            &good_json,
            r#"{"primary":{"url":"http://127.0.0.1:7710","token_env":"IMP_TEST_AGENT_PRI_TOK2"},"secondary":{"shared":{"url":"https://shared.example","token_env":"IMP_TEST_AGENT_SEC_TOK2","read_only":true}}}"#,
        )
        .unwrap();
        let cli_good_json = AgentCli::try_parse_from([
            "imp",
            "agent",
            "--stores-config",
            good_json.to_str().unwrap(),
            "--name",
            "worker-1",
            "--role",
            "worker",
        ])
        .unwrap();
        let EngineCommand::Agent(ref args_good_json) = *cli_good_json.command.as_ref().unwrap()
        else {
            panic!("expected Agent");
        };
        let cfg = resolve_agent_pool_config(&args_good_json.as_cli_opts(&cli_good_json.opts, None))
            .expect("valid JSON stores-config");
        assert_eq!(cfg.agent_name.as_deref(), Some("worker-1"));
        assert_eq!(cfg.role.as_deref(), Some("worker"));
        assert_eq!(cfg.secondary.len(), 1);
        assert!(cfg.secondary[0].read_only);

        // Reserved identities (`store`, `agent:store`, `human`, `agent:human`, `human:*`) fail closed.
        for bad_name in [
            "store",
            "STORE",
            "agent:store",
            "agent:STORE",
            "human",
            "agent:human",
            "human:alice",
        ] {
            let cli_bad_name = AgentCli::try_parse_from([
                "imp",
                "agent",
                "--store-url",
                "http://127.0.0.1:7710",
                "--store-token-env",
                "IMP_TEST_AGENT_PRI_TOK2",
                "--name",
                bad_name,
            ])
            .unwrap();
            let EngineCommand::Agent(ref args_bad_name) = *cli_bad_name.command.as_ref().unwrap()
            else {
                panic!("expected Agent");
            };
            assert!(
                resolve_agent_pool_config(&args_bad_name.as_cli_opts(&cli_bad_name.opts, None))
                    .is_err(),
                "expected reserved --name '{bad_name}' to be rejected"
            );
        }
    }
}
