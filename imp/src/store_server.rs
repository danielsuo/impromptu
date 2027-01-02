//! Pluggable [`StoreBackendRegistry`], neutral 6-primitive HTTP/SSE Store wiring,
//! fail-closed HTTP auth loading, and `imp store` (`--http`, `--listen`,
//! and stdio) execution.
//!
//! All SQLite-specific symbols remain isolated in [`crate::builtins`]; this
//! module stays free of `AgentServices`, LLM providers, domain plugins, UI
//! assets, and agent loops so `imp store` performs a strictly subsystem-scoped
//! boot.

use crate::builtins::{configure_builtin_store_schemas, register_oss_builtins};
use crate::cli::{AgentCli, OutputFormat};
use async_trait::async_trait;
use clap::Parser;
use crate::runtime::{spawn_signal_shutdown, try_load_config_section};
use crate::ui_static::{is_valid_static_store_id, StaticUiServePlan, StaticUiStoreConfig};
use impromptu_core::child::is_die_with_parent_enabled;
use impromptu_core::config::is_loopback_host;
use impromptu_core::lock_or_recover;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{
    inspect_sovereign_roster, is_valid_store_uid, store_members_is_populated,
    verify_pinned_store_uid_backend, SovereignRosterSummary, StoreAccessMode,
};
use impromptu_postgres_store::{
    is_postgres_url, validate_argv_url_no_password, validate_scope, PostgresConfig,
    PostgresStoreOpener, PostgresStoreOptions, ENV_POSTGRES_DATABASE, ENV_POSTGRES_TARGET,
    ENV_POSTGRES_URL, PLUGIN_NAME as POSTGRES_PLUGIN_NAME,
    PLUGIN_VERSION as POSTGRES_PLUGIN_VERSION,
};
use impromptu_store::{
    canonical_store_path_str, generate_store_secret, is_memory_target, is_remote_store_target,
    parse_store_uri_scheme, redact_store_path, redact_store_uri, redact_uri_passwords_in_text,
    BackendStoreServerOpener,
    resolve_store_db_path, resolve_ui_discovery_path, run_stdio_store_server_with_init,
    run_unix_store_server_with_init, store_caller, validate_identifier, CommitAuthResolver,
    CoreStoreSection,
    MemoryStoreServerOpener, OpenedStore, RpcStoreBackend, RpcStoreOpener, Store, StoreBackendKind,
    StoreConfig, StoreInitFn, StoreOpenParams, StoreServerAuth, StoreServerOpener,
    DEFAULT_HUMAN_PRINCIPAL, DEFAULT_STORE_ALIAS, STORE_BACKEND_ENV_TARGET,
    STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV, read_admin_token_file, socket_admin_token_path,
};
use impromptu_store_http::{
    build_pair_qr_uri, build_web_pair_url, generate_instance_id, normalize_base_path,
    probe_remote_access, register_store_http_graph_schemas, validate_auth_dir_outside_stores,
    validate_cors_origin, AuthBackend, AuthCredential, AuthError, AuthScope, AuthenticatedIdentity,
    BearerToken, DenyAllAuthBackend, DeviceAuthStore, DigestTokenAuthBackend, HmacTokenAuthBackend,
    IpCidr, PairStartOutput, Principal, RemoteAccessProbeOptions, RemoteAccessState,
    RemoteAccessStatus, ServerRole, StoreHttpConfig, StoreHttpHandle, StoreHttpServer,
    StoreHttpUnixHandle, TokenGrant, DEVICE_COOKIE_NAME, HOST_DEVICE_COOKIE_NAME,
    HOST_SESSION_COOKIE_NAME, MAX_REMOTE_ACCESS_PROBE_TIMEOUT, MIN_TAILSCALE_BRIDGE_TOKEN_BYTES,
    PRINCIPAL_HEADER, SESSION_COOKIE_NAME, STORE_UID_HEADER,
};
pub use impromptu_store_http::{
    TailscaleServeUnixListener, TailscaleUnixPeerCred, TAILSCALE_BRIDGE_TOKEN_HEADER,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Fallback environment variable holding a database connection URL (consulted
/// after `IMP_POSTGRES_URL` / `IMP_POSTGRES_DATABASE` / `IMP_POSTGRES_TARGET`
/// and before generic `DATABASE_URL`).
pub const ENV_IMP_DATABASE_URL: &str = "IMP_DATABASE_URL";

const ENV_CONFIG_PATH: &str = "IMP_CONFIG_PATH";
const ENV_STORE_PATH: &str = "IMP_STORE_PATH";
const POSTGRES_BACKEND_NAME: &str = "postgres";
const POSTGRES_ALIASES: &[&str] =
    &["postgresql", "postgres_store", "postgres-store", "postgresql_store", "postgresql-store"];
const DB_URL_ENV_HINT: &str = "IMP_POSTGRES_URL or IMP_DATABASE_URL (or --database-url-file)";
const MAX_ENV_VAR_NAME_BYTES: usize = 128;
const MAX_INSTANCE_ID_BYTES: usize = 128;
const MAX_SECRET_FILE_BYTES: u64 = 64 * 1024;
const MAX_AUTH_CONFIG_BYTES: u64 = 1024 * 1024;
const REDACTED: &str = "<redacted>";

/// Selected transport, backend, and auth options for `imp state` /
/// [`run_store_server_with_opts`].
#[derive(Clone, Default)]
pub struct StoreServerCliOpts<'a> {
    pub listen: Option<&'a Path>,
    pub http: Option<&'a str>,
    pub backend: Option<&'a str>,
    pub database_url: Option<&'a str>,
    pub database_url_file: Option<&'a Path>,
    pub scope: Option<&'a str>,
    pub store_path: Option<&'a Path>,
    pub config_path: Option<&'a Path>,
    pub principal: Option<&'a str>,
    pub auth_token_env: Option<&'a str>,
    pub auth_config: Option<&'a Path>,
    pub cors_origins: &'a [String],
    pub output_format: OutputFormat,
}

impl StoreServerCliOpts<'_> {
    /// Returns `true` strictly for passive `imp store --http` mode (zero OOP
    /// store-plugin background loops, zero `AgentServices`, zero UI serving).
    /// Legacy `--listen` and stdio `core::rpc` servers always return `false`.
    pub const fn pure_store(&self) -> bool {
        self.http.is_some()
    }
}

impl fmt::Debug for StoreServerCliOpts<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreServerCliOpts")
            .field("listen", &self.listen)
            .field("http", &self.http)
            .field("backend", &self.backend)
            .field("database_url", &self.database_url.map(redact_store_uri))
            .field("database_url_file", &self.database_url_file)
            .field("scope", &self.scope)
            .field("store_path", &self.store_path.map(redact_store_path))
            .field("config_path", &self.config_path)
            .field("principal", &self.principal)
            .field("auth_token_env", &self.auth_token_env.map(debug_env_var_name))
            .field("auth_config", &self.auth_config)
            .field("cors_origins", &self.cors_origins)
            .field("output_format", &self.output_format)
            .field("pure_store", &self.pure_store())
            .finish()
    }
}

fn is_valid_env_var_name(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_ENV_VAR_NAME_BYTES {
        return false;
    }
    let first = bytes[0];
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

pub(crate) fn debug_env_var_name(raw: &str) -> &str {
    if is_valid_env_var_name(raw.trim()) {
        raw.trim()
    } else {
        REDACTED
    }
}

pub(crate) fn validate_env_var_name<'a>(field: &str, raw: &'a str) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    if !is_valid_env_var_name(trimmed) {
        return Err(format!(
            "{field} must be an environment variable name matching [A-Za-z_][A-Za-z0-9_]* (never pass a raw secret value)"
        ));
    }
    Ok(trimmed)
}

pub(crate) fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

pub(crate) fn read_non_empty_env(name: &str) -> Option<Zeroizing<String>> {
    let raw = Zeroizing::new(std::env::var(name).ok()?);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(Zeroizing::new(trimmed.to_string()))
    }
}

pub(crate) use crate::ui_static::{read_bounded_text_file, sanitize_parse_message};

fn read_secret_file(label: &str, path: &Path) -> Result<Zeroizing<String>, String> {
    let raw = read_bounded_text_file(label, path, MAX_SECRET_FILE_BYTES)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} '{}' is empty", path.display()));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!(
            "{label} '{}' must not contain embedded control characters",
            path.display()
        ));
    }
    Ok(Zeroizing::new(trimmed.to_string()))
}

fn decode_hex_32(label: &str, raw: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    let mut out = Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(raw.trim(), out.as_mut())
        .map_err(|_| format!("{label} must be exactly 64 hex characters (32 bytes)"))?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// StoreBackendRegistry
// ---------------------------------------------------------------------------

/// Context supplied to a downstream [`StoreOpenerFactory`].
#[derive(Clone, Default)]
pub struct StoreBackendOpenCtx {
    pub config_path: Option<PathBuf>,
    pub target: Option<String>,
    pub scope: Option<String>,
    pub read_only: bool,
}

impl fmt::Debug for StoreBackendOpenCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreBackendOpenCtx")
            .field("config_path", &self.config_path)
            .field("target", &self.target.as_deref().map(redact_store_uri))
            .field("scope", &self.scope)
            .field("read_only", &self.read_only)
            .finish()
    }
}

/// Factory constructing a [`StoreServerOpener`] for a registered downstream backend.
pub type StoreOpenerFactory =
    Arc<dyn Fn(&StoreBackendOpenCtx) -> Result<Arc<dyn StoreServerOpener>, String> + Send + Sync>;

/// CLI capability flags advertised by a [`StoreBackendEntry`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StoreBackendCaps {
    pub accepts_database_url: bool,
    pub accepts_scope: bool,
}

#[derive(Clone)]
pub(crate) enum StoreBackendDriver {
    Sqlite,
    Memory,
    Postgres { oop_driver_fallback: bool },
    Opener { plugin_name: &'static str, factory: StoreOpenerFactory },
}

/// Single backend registration inside [`StoreBackendRegistry`].
#[derive(Clone)]
pub struct StoreBackendEntry {
    kind: StoreBackendKind,
    aliases: Vec<String>,
    caps: StoreBackendCaps,
    pub(crate) driver: StoreBackendDriver,
}

impl fmt::Debug for StoreBackendEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreBackendEntry")
            .field("kind", &self.kind)
            .field("aliases", &self.aliases)
            .field("caps", &self.caps)
            .finish()
    }
}

impl StoreBackendEntry {
    /// Creates a downstream-compiled backend entry backed by a [`StoreServerOpener`] factory.
    pub fn from_opener<I, S, F>(
        kind: StoreBackendKind,
        plugin_name: &'static str,
        aliases: I,
        caps: StoreBackendCaps,
        factory: F,
    ) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
        F: Fn(&StoreBackendOpenCtx) -> Result<Arc<dyn StoreServerOpener>, String>
            + Send
            + Sync
            + 'static,
    {
        let canonical = normalize_backend_kind(&kind)?;
        let mut norm_aliases = Vec::new();
        for alias in aliases {
            let a = normalize_backend_token(alias.as_ref())?;
            if a != canonical.as_str() && !norm_aliases.contains(&a) {
                norm_aliases.push(a);
            }
        }
        Ok(Self {
            kind: canonical,
            aliases: norm_aliases,
            caps,
            driver: StoreBackendDriver::Opener { plugin_name, factory: Arc::new(factory) },
        })
    }

    pub fn kind(&self) -> &StoreBackendKind {
        &self.kind
    }

    pub fn caps(&self) -> StoreBackendCaps {
        self.caps
    }
}

/// Builds the first-party PostgreSQL [`StoreBackendEntry`].
///
/// Downstream builds compiled without the embedded PostgreSQL wire driver can
/// pass `oop_driver_fallback = true` to delegate raw driver I/O to a pooled
/// `impromptu-postgres-store driver` subprocess while keeping `StoreHooks` and
/// schemas authoritative in-process.
pub fn postgres_backend_entry(oop_driver_fallback: bool) -> StoreBackendEntry {
    StoreBackendEntry {
        kind: StoreBackendKind::Plugin(POSTGRES_BACKEND_NAME.to_string()),
        aliases: POSTGRES_ALIASES.iter().map(|s| (*s).to_string()).collect(),
        caps: StoreBackendCaps { accepts_database_url: true, accepts_scope: true },
        driver: StoreBackendDriver::Postgres { oop_driver_fallback },
    }
}

fn sqlite_backend_entry() -> StoreBackendEntry {
    StoreBackendEntry {
        kind: StoreBackendKind::Sqlite,
        aliases: vec!["store".to_string()],
        caps: StoreBackendCaps::default(),
        driver: StoreBackendDriver::Sqlite,
    }
}

fn memory_backend_entry() -> StoreBackendEntry {
    StoreBackendEntry {
        kind: StoreBackendKind::Memory,
        aliases: vec![":memory:".to_string()],
        caps: StoreBackendCaps::default(),
        driver: StoreBackendDriver::Memory,
    }
}

fn normalize_backend_token(raw: &str) -> Result<String, String> {
    let norm = raw.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return Err("store backend name must not be empty".into());
    }
    if norm != ":memory:"
        && !norm.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    {
        return Err(format!(
            "invalid store backend name '{raw}' (expected ASCII alphanumeric, '_', or '-')"
        ));
    }
    Ok(norm)
}

fn normalize_backend_kind(kind: &StoreBackendKind) -> Result<StoreBackendKind, String> {
    match kind {
        StoreBackendKind::Sqlite => Ok(StoreBackendKind::Sqlite),
        StoreBackendKind::Memory => Ok(StoreBackendKind::Memory),
        StoreBackendKind::Plugin(name) => {
            let norm = normalize_backend_token(name)?;
            Ok(StoreBackendKind::Plugin(norm))
        }
    }
}

fn extra_store_backends() -> &'static Mutex<Vec<StoreBackendEntry>> {
    static EXTRA: OnceLock<Mutex<Vec<StoreBackendEntry>>> = OnceLock::new();
    EXTRA.get_or_init(|| Mutex::new(Vec::new()))
}

/// Registers (or replaces by canonical [`StoreBackendKind`]) a downstream
/// backend included in [`StoreBackendRegistry::with_defaults`].
pub fn register_store_backend(entry: StoreBackendEntry) {
    let mut guard = lock_or_recover(extra_store_backends());
    guard.retain(|cur| cur.kind != entry.kind);
    guard.push(entry);
}

/// Resolved backend selected by [`StoreBackendRegistry::resolve`].
#[derive(Debug, Clone)]
pub enum ResolvedStoreBackend {
    Registered(StoreBackendEntry),
    Oop { kind: StoreBackendKind, program: PathBuf, args: Vec<String> },
}

impl ResolvedStoreBackend {
    pub fn kind(&self) -> &StoreBackendKind {
        match self {
            Self::Registered(entry) => &entry.kind,
            Self::Oop { kind, .. } => kind,
        }
    }

    pub fn is_postgres(&self) -> bool {
        matches!(
            self,
            Self::Registered(StoreBackendEntry { driver: StoreBackendDriver::Postgres { .. }, .. })
        )
    }

    pub fn is_oop(&self) -> bool {
        matches!(self, Self::Oop { .. })
    }
}

/// Registry of `imp store` backends keyed by canonical [`StoreBackendKind`].
#[derive(Debug, Clone, Default)]
pub struct StoreBackendRegistry {
    entries: BTreeMap<String, StoreBackendEntry>,
    aliases: BTreeMap<String, String>,
}

impl StoreBackendRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a registry populated with `sqlite`, `memory`, `postgres`, and
    /// any downstream entries added via [`register_store_backend`].
    pub fn with_defaults() -> Self {
        let mut reg = Self::new();
        reg.register(sqlite_backend_entry());
        reg.register(memory_backend_entry());
        reg.register(postgres_backend_entry(false));
        let extras = lock_or_recover(extra_store_backends()).clone();
        for entry in extras {
            reg.register(entry);
        }
        reg
    }

    /// Inserts or replaces a backend entry by canonical [`StoreBackendKind`].
    pub fn register(&mut self, entry: StoreBackendEntry) {
        let key = entry.kind.as_str().to_ascii_lowercase();
        self.aliases.retain(|_, target| target != &key);
        for alias in &entry.aliases {
            self.aliases.insert(alias.clone(), key.clone());
        }
        self.entries.insert(key, entry);
    }

    /// Looks up a registered backend by [`StoreBackendKind`] (resolving aliases).
    pub fn get(&self, kind: &StoreBackendKind) -> Option<&StoreBackendEntry> {
        let raw = kind.as_str().to_ascii_lowercase();
        let key = self.aliases.get(&raw).map(String::as_str).unwrap_or(&raw);
        self.entries.get(key)
    }

    /// Returns the sorted canonical [`StoreBackendKind`]s in this registry.
    pub fn kinds(&self) -> Vec<StoreBackendKind> {
        self.entries.values().map(|e| e.kind.clone()).collect()
    }

    /// Validates transport/argv-secret flags and resolves the backend for `opts`.
    pub fn resolve(&self, opts: &StoreServerCliOpts<'_>) -> Result<ResolvedStoreBackend, String> {
        validate_store_cli_flags(opts)?;

        let raw_backend = non_empty_trimmed(opts.backend);
        let db_url = non_empty_trimmed(opts.database_url);
        let has_db_url = db_url.is_some() || opts.database_url_file.is_some();
        let scope = non_empty_trimmed(opts.scope);

        let requested_kind = if let Some(raw) = raw_backend {
            StoreBackendKind::parse(raw).map_err(|_| self.unsupported_backend_err(raw))?
        } else if has_db_url {
            StoreBackendKind::Plugin(POSTGRES_BACKEND_NAME.to_string())
        } else if opts.http.is_some() {
            infer_http_backend_kind(opts)?
        } else {
            StoreBackendKind::Sqlite
        };

        if let Some(entry) = self.get(&requested_kind) {
            if has_db_url && !entry.caps.accepts_database_url {
                return Err(format!(
                    "--database-url / --database-url-file is not valid with --backend {} (use [store].path or --state for SQLite)",
                    entry.kind.as_str()
                ));
            }
            if scope.is_some() && !entry.caps.accepts_scope {
                return Err(format!(
                    "--scope is only valid with a scope-capable backend such as --backend postgres (not '{}')",
                    entry.kind.as_str()
                ));
            }
            if matches!(entry.driver, StoreBackendDriver::Postgres { .. }) {
                if let Some(u) = db_url {
                    PostgresConfig::parse(u).map_err(|e| redact_uri_passwords_in_text(&e))?;
                }
                if let Some(s) = scope {
                    let _ = validate_scope(s)?;
                }
            }
            return Ok(ResolvedStoreBackend::Registered(entry.clone()));
        }

        if let StoreBackendKind::Plugin(ref name) = requested_kind {
            if let Some((program, args)) =
                resolve_oop_store_backend(&requested_kind, opts.config_path)?
            {
                return Ok(ResolvedStoreBackend::Oop { kind: requested_kind, program, args });
            }
            return Err(self.unsupported_backend_err(raw_backend.unwrap_or(name)));
        }

        Err(self.unsupported_backend_err(requested_kind.as_str()))
    }

    fn unsupported_backend_err(&self, raw: &str) -> String {
        let names: Vec<String> = self.entries.keys().map(|k| format!("'{k}'")).collect();
        format!(
            "unsupported --backend '{raw}' (expected one of {} or an installed store plugin)",
            names.join(", ")
        )
    }
}

pub(crate) fn validate_store_cli_flags(opts: &StoreServerCliOpts<'_>) -> Result<(), String> {
    // Reject embedded passwords in argv before any other flag or backend error.
    if let Some(raw_url) = opts.database_url {
        validate_argv_url_no_password("--database-url", raw_url, DB_URL_ENV_HINT)?;
    }
    if let Some(store_path) = opts.store_path {
        let raw = store_path.to_string_lossy();
        if is_remote_store_target(&raw) {
            validate_argv_url_no_password("--state", &raw, DB_URL_ENV_HINT)?;
        }
    }
    if opts.database_url.is_some() && opts.database_url_file.is_some() {
        return Err("--database-url and --database-url-file are mutually exclusive".into());
    }
    if opts.http.is_some() && opts.listen.is_some() {
        return Err("--http and --listen are mutually exclusive".into());
    }
    if let Some(addr) = opts.http {
        if addr.trim().is_empty() || addr.chars().any(char::is_control) {
            return Err("--http must be a non-empty socket address (host:port)".into());
        }
    } else {
        if opts.auth_token_env.is_some() {
            return Err("--auth-token-env requires --http".into());
        }
        if opts.auth_config.is_some() {
            return Err("--auth-config requires --http".into());
        }
        if !opts.cors_origins.is_empty() {
            return Err("--cors-origin requires --http".into());
        }
    }
    if opts.auth_token_env.is_some() && opts.auth_config.is_some() {
        return Err("--auth-token-env and --auth-config are mutually exclusive".into());
    }
    if let Some(var) = opts.auth_token_env {
        let _ = validate_env_var_name("--auth-token-env", var)?;
    }
    Ok(())
}

fn infer_http_backend_kind(opts: &StoreServerCliOpts<'_>) -> Result<StoreBackendKind, String> {
    if let Some(path) = opts.store_path {
        let raw = path.to_string_lossy();
        let trimmed = raw.trim();
        if is_memory_target(trimmed) {
            return Ok(StoreBackendKind::Memory);
        }
        if let Some((scheme, _)) = parse_store_uri_scheme(trimmed) {
            return StoreBackendKind::parse(scheme);
        }
        return Ok(StoreBackendKind::Sqlite);
    }
    let cfg_path = effective_http_config_path(opts.config_path)?;
    if let Some(ref p) = cfg_path {
        let sec = CoreStoreSection::load_from_path(Some(p))?;
        return sec.resolve_backend();
    }
    Ok(StoreBackendKind::Sqlite)
}

fn resolve_oop_store_backend(
    kind: &StoreBackendKind,
    config_path: Option<&Path>,
) -> Result<Option<(PathBuf, Vec<String>)>, String> {
    let opener = RpcStoreOpener::from_config_path(config_path)?;
    let Some((program, args)) = opener.resolve_plugin_cmd(kind) else {
        return Ok(None);
    };
    if program.is_file() {
        Ok(Some((program, args)))
    } else {
        Ok(None)
    }
}

struct OopStoreOpener {
    backend_name: String,
    program: PathBuf,
    args: Vec<String>,
    default_open: Option<StoreOpenParams>,
}

impl StoreServerOpener for OopStoreOpener {
    fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        let arg_refs: Vec<&str> = self.args.iter().map(String::as_str).collect();
        let backend = RpcStoreBackend::connect_stdio(
            &self.program,
            &arg_refs,
            &[(STORE_BACKEND_ENV_TARGET, "")],
            params.clone(),
        )
        .map_err(|e| {
            RpcError::new(RpcErrorCode::InternalError, redact_uri_passwords_in_text(&e))
        })?;
        Ok(OpenedStore {
            backend: Arc::new(backend),
            backend_name: self.backend_name.clone(),
            path: Some(redact_store_uri(&params.target)),
            shared_hooks: None,
        })
    }

    fn default_store(&self) -> Result<Option<(String, OpenedStore)>, RpcError> {
        let Some(ref params) = self.default_open else {
            return Ok(None);
        };
        Ok(Some(("default".to_string(), self.open(params)?)))
    }
}

// ---------------------------------------------------------------------------
// Neutral HTTP Store substrate helpers (L1 `lease`/`blob_ref` + generic RBAC)
// ---------------------------------------------------------------------------

pub(crate) fn apply_pure_store_http_substrate(
    store: &Store,
    auth_resolver: Option<&CommitAuthResolver>,
) -> Result<(), String> {
    if store.backend().is_remote_rpc() {
        return Err("cannot apply local StoreHooks onto a remote RPC backend".into());
    }
    let seed_store = store.clone().with_caller(store_caller());
    if seed_store.hooks().is_some_and(|h| h.has_schema_registry()) {
        seed_store.register_graph_schemas(register_store_http_graph_schemas)?;
        seed_store.set_enforce_registered_schemas(false)?;
        seed_store.set_require_non_empty_edge_kinds(false)?;
    }
    if let Some(resolver) = auth_resolver {
        let res = resolver.clone();
        seed_store.mutate_hook_context(|ctx| {
            if ctx.extensions.get::<CommitAuthResolver>().is_none() {
                ctx.extensions.insert(res);
            }
            Ok(())
        })?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Fail-closed HTTP auth configuration (env/file only; zero secrets in argv)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreHttpAuthFile {
    #[serde(default)]
    instance_id: Option<String>,
    #[serde(default)]
    hmac: Option<HmacAuthSection>,
    #[serde(default)]
    tokens: Vec<TokenAuthEntry>,
}

impl fmt::Debug for StoreHttpAuthFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreHttpAuthFile")
            .field("instance_id", &self.instance_id)
            .field("has_hmac", &self.hmac.is_some())
            .field("token_count", &self.tokens.len())
            .finish()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HmacAuthSection {
    #[serde(default)]
    secret_env: Option<String>,
    #[serde(default)]
    secret_file: Option<PathBuf>,
    #[serde(default)]
    auth_scope: Option<String>,
    #[serde(default)]
    default_scope: Option<AuthScope>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenAuthEntry {
    principal: String,
    scope: AuthScope,
    #[serde(default)]
    token_env: Option<String>,
    #[serde(default)]
    token_file: Option<PathBuf>,
    #[serde(default)]
    digest_sha256: Option<String>,
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    expires_at_ms: Option<i64>,
}

struct ChainedAuthBackend {
    instance_id: String,
    digest: Arc<DigestTokenAuthBackend>,
    hmac: Arc<HmacTokenAuthBackend>,
}

#[async_trait]
impl AuthBackend for ChainedAuthBackend {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn auth_modes(&self) -> Vec<&'static str> {
        let mut modes = self.digest.auth_modes();
        for m in self.hmac.auth_modes() {
            if !modes.contains(&m) {
                modes.push(m);
            }
        }
        modes
    }

    async fn authenticate(
        &self,
        credential: &AuthCredential,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        match self.digest.authenticate(credential).await {
            Err(AuthError::InvalidCredential) => self.hmac.authenticate(credential).await,
            other => other,
        }
    }

    async fn is_active(&self, identity: &AuthenticatedIdentity) -> Result<bool, AuthError> {
        if identity.session_id.is_some() {
            self.digest.is_active(identity).await
        } else {
            self.hmac.is_active(identity).await
        }
    }

    fn revocation_token(&self, identity: &AuthenticatedIdentity) -> Option<CancellationToken> {
        if identity.session_id.is_some() {
            self.digest.revocation_token(identity)
        } else {
            self.hmac.revocation_token(identity)
        }
    }
}

fn resolve_relative_to(base_dir: Option<&Path>, path: &Path) -> PathBuf {
    if path.is_relative() {
        if let Some(dir) = base_dir.filter(|d| !d.as_os_str().is_empty()) {
            return dir.join(path);
        }
    }
    path.to_path_buf()
}

fn parse_auth_config_file(path: &Path) -> Result<StoreHttpAuthFile, String> {
    let raw = read_bounded_text_file("--auth-config", path, MAX_AUTH_CONFIG_BYTES)?;
    let is_json =
        path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("json"));
    if is_json {
        serde_json::from_str::<StoreHttpAuthFile>(raw.as_str()).map_err(|e| {
            let msg = e.to_string();
            format!("invalid --auth-config '{}': {}", path.display(), sanitize_parse_message(&msg))
        })
    } else {
        toml::from_str::<StoreHttpAuthFile>(raw.as_str()).map_err(|e| {
            format!(
                "invalid --auth-config '{}': {}",
                path.display(),
                sanitize_parse_message(e.message())
            )
        })
    }
}

pub(crate) fn validate_instance_id(raw: Option<&str>) -> Result<String, String> {
    let Some(id) = non_empty_trimmed(raw) else {
        return generate_instance_id();
    };
    if id.len() > MAX_INSTANCE_ID_BYTES || id.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "auth config instance_id must be 1..={MAX_INSTANCE_ID_BYTES} bytes without whitespace or control characters"
        ));
    }
    Ok(id.to_string())
}

fn load_auth_backend(
    opts: &StoreServerCliOpts<'_>,
) -> Result<(Arc<dyn AuthBackend>, bool), String> {
    if let Some(raw_var) = opts.auth_token_env {
        let var = validate_env_var_name("--auth-token-env", raw_var)?;
        let token = read_non_empty_env(var)
            .ok_or_else(|| format!("--auth-token-env variable '{var}' is unset or empty"))?;
        let _ = BearerToken::new(token.as_str())
            .map_err(|e| format!("invalid Bearer token in --auth-token-env '{var}': {e}"))?;
        let principal = match non_empty_trimmed(opts.principal) {
            Some(raw) => Principal::parse(raw)
                .map_err(|e| format!("invalid --principal for --auth-token-env: {e}"))?,
            None => Principal::parse(DEFAULT_HUMAN_PRINCIPAL)?,
        };
        let scope = if principal.is_human() { AuthScope::Owner } else { AuthScope::Peer };
        let backend = DigestTokenAuthBackend::new(generate_instance_id()?);
        backend.insert(token.as_str(), TokenGrant::bearer(principal, scope))?;
        return Ok((Arc::new(backend), true));
    }

    if let Some(path) = opts.auth_config {
        let cfg = parse_auth_config_file(path)?;
        if cfg.hmac.is_none() && cfg.tokens.is_empty() {
            return Err(format!(
                "--auth-config '{}' must configure [hmac] and/or at least one [[tokens]] entry",
                path.display()
            ));
        }
        let instance_id = validate_instance_id(cfg.instance_id.as_deref())?;
        let base_dir = path.parent();

        let hmac = match cfg.hmac {
            Some(sec) => {
                let raw_secret = match (sec.secret_env.as_deref(), sec.secret_file.as_deref()) {
                    (Some(env_raw), None) => {
                        let var = validate_env_var_name("hmac.secret_env", env_raw)?;
                        read_non_empty_env(var).ok_or_else(|| {
                            format!("hmac.secret_env variable '{var}' is unset or empty")
                        })?
                    }
                    (None, Some(file)) => {
                        let resolved = resolve_relative_to(base_dir, file);
                        read_secret_file("hmac.secret_file", &resolved)?
                    }
                    _ => {
                        return Err(
                            "auth config [hmac] requires exactly one of secret_env or secret_file"
                                .into(),
                        );
                    }
                };
                let secret = decode_hex_32("auth config [hmac] secret", raw_secret.as_str())?;
                let auth_scope = non_empty_trimmed(sec.auth_scope.as_deref()).map(str::to_string);
                let mut backend =
                    HmacTokenAuthBackend::new(instance_id.clone(), *secret, auth_scope);
                if let Some(scope) = sec.default_scope {
                    backend = backend.with_default_scope(scope);
                }
                Some(Arc::new(backend))
            }
            None => None,
        };

        let digest = if cfg.tokens.is_empty() {
            None
        } else {
            let backend = DigestTokenAuthBackend::new(instance_id.clone());
            for (idx, entry) in cfg.tokens.into_iter().enumerate() {
                let principal = Principal::parse(&entry.principal)
                    .map_err(|e| format!("auth config tokens[{idx}].principal: {e}"))?;
                if principal.is_agent() && entry.scope.is_owner() {
                    return Err(format!(
                        "auth config tokens[{idx}]: agent principal '{}' cannot be granted 'owner' scope",
                        principal.as_str()
                    ));
                }
                let mut grant = TokenGrant::bearer(principal, entry.scope);
                grant.device_id = non_empty_trimmed(entry.device_id.as_deref()).map(str::to_string);
                grant.expires_at_ms = entry.expires_at_ms;
                match (
                    entry.token_env.as_deref(),
                    entry.token_file.as_deref(),
                    entry.digest_sha256.as_deref(),
                ) {
                    (Some(env_raw), None, None) => {
                        let label = format!("tokens[{idx}].token_env");
                        let var = validate_env_var_name(&label, env_raw)?;
                        let tok = read_non_empty_env(var)
                            .ok_or_else(|| format!("{label} variable '{var}' is unset or empty"))?;
                        let _ = BearerToken::new(tok.as_str())
                            .map_err(|e| format!("invalid Bearer token in {label} '{var}': {e}"))?;
                        backend.insert(tok.as_str(), grant)?;
                    }
                    (None, Some(file), None) => {
                        let label = format!("tokens[{idx}].token_file");
                        let resolved = resolve_relative_to(base_dir, file);
                        let tok = read_secret_file(&label, &resolved)?;
                        let _ = BearerToken::new(tok.as_str())
                            .map_err(|e| format!("invalid Bearer token in {label}: {e}"))?;
                        backend.insert(tok.as_str(), grant)?;
                    }
                    (None, None, Some(hex_digest)) => {
                        let label = format!("tokens[{idx}].digest_sha256");
                        let bytes = decode_hex_32(&label, hex_digest)?;
                        backend.insert_digest(*bytes, grant);
                    }
                    _ => {
                        return Err(format!(
                            "auth config tokens[{idx}] requires exactly one of token_env, token_file, or digest_sha256"
                        ));
                    }
                }
            }
            Some(Arc::new(backend))
        };

        let backend: Arc<dyn AuthBackend> = match (digest, hmac) {
            (Some(d), Some(h)) => Arc::new(ChainedAuthBackend { instance_id, digest: d, hmac: h }),
            (Some(d), None) => d,
            (None, Some(h)) => h,
            (None, None) => Arc::new(DenyAllAuthBackend::new(instance_id)),
        };
        return Ok((backend, true));
    }

    Ok((Arc::new(DenyAllAuthBackend::new_random()?), false))
}

// ---------------------------------------------------------------------------
// Backend opening & server execution
// ---------------------------------------------------------------------------

pub(crate) fn effective_http_config_path(explicit: Option<&Path>) -> Result<Option<PathBuf>, String> {
    if let Some(p) = explicit {
        if !p.is_file() {
            return Err(format!("--config '{}' does not exist or is not a file", p.display()));
        }
        return Ok(Some(p.to_path_buf()));
    }
    if let Some(raw) = read_non_empty_env(ENV_CONFIG_PATH) {
        let p = PathBuf::from(raw.as_str());
        if p.is_file() {
            return Ok(Some(p));
        }
    }
    Ok(None)
}

fn load_store_http_config(
    opts: &StoreServerCliOpts<'_>,
    cfg_path: Option<&Path>,
    bind_addr: &str,
) -> Result<StoreHttpConfig, String> {
    let mut cfg: StoreHttpConfig = match cfg_path {
        Some(p) => try_load_config_section(p, "store.http")?,
        None => StoreHttpConfig::default(),
    };
    cfg.bind = bind_addr.trim().to_string();
    cfg.cors_origins.extend(opts.cors_origins.iter().cloned());
    cfg.validated()
}

fn resolve_explicit_target(
    opts: &StoreServerCliOpts<'_>,
) -> Result<Option<Zeroizing<String>>, String> {
    if let Some(u) = non_empty_trimmed(opts.database_url) {
        return Ok(Some(Zeroizing::new(u.to_string())));
    }
    if let Some(file) = opts.database_url_file {
        return Ok(Some(read_secret_file("--database-url-file", file)?));
    }
    if let Some(p) = opts.store_path {
        let raw = p.to_string_lossy();
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(Some(Zeroizing::new(trimmed.to_string())));
        }
    }
    Ok(None)
}

fn build_postgres_options(
    opts: &StoreServerCliOpts<'_>,
    oop_driver_fallback: bool,
) -> Result<PostgresStoreOptions, String> {
    let mut pg_opts = crate::builtins::postgres_options_from_process_env()
        .with_config_path(opts.config_path.map(Path::to_path_buf))
        .with_oop_driver_fallback(oop_driver_fallback);
    if let Some(u) = non_empty_trimmed(opts.database_url) {
        pg_opts.default_target = Some(u.to_string());
    } else if let Some(file) = opts.database_url_file {
        let raw = read_secret_file("--database-url-file", file)?;
        PostgresConfig::parse(raw.as_str()).map_err(|e| {
            format!("invalid --database-url-file: {}", redact_uri_passwords_in_text(&e))
        })?;
        pg_opts.default_target = Some(raw.as_str().to_string());
    } else if let Some(store_uri) = opts
        .store_path
        .map(|p| p.to_string_lossy().trim().to_string())
        .filter(|s| is_postgres_url(s))
    {
        PostgresConfig::parse(&store_uri).map_err(|e| redact_uri_passwords_in_text(&e))?;
        pg_opts.default_target = Some(store_uri);
    } else if read_non_empty_env(ENV_POSTGRES_URL).is_none()
        && read_non_empty_env(impromptu_postgres_store::ENV_POSTGRES_URL_FILE).is_none()
        && read_non_empty_env(ENV_POSTGRES_DATABASE).is_none()
        && read_non_empty_env(ENV_POSTGRES_TARGET).is_none()
    {
        if let Some(imp_db_url) = read_non_empty_env(ENV_IMP_DATABASE_URL) {
            pg_opts.default_target = Some(imp_db_url.as_str().to_string());
        }
    }
    if pg_opts.default_target.is_none()
        && pg_opts.default_target_file.is_none()
        && pg_opts.shared_target_file.is_none()
    {
        if let Some(p) = opts.config_path.filter(|p| p.is_file()) {
            let sec = CoreStoreSection::load_from_path(Some(p))?;
            let cfg_target = sec
                .resolve_store_url_field()?
                .or_else(|| non_empty_trimmed(sec.path.as_deref()).map(str::to_string));
            if let Some(raw) = cfg_target.filter(|s| is_postgres_url(s)) {
                PostgresConfig::parse(&raw).map_err(|e| redact_uri_passwords_in_text(&e))?;
                pg_opts.default_target = Some(raw);
            }
        }
    }
    if let Some(s) = non_empty_trimmed(opts.scope) {
        pg_opts.default_scope = Some(s.to_string());
    }
    Ok(pg_opts)
}

pub(crate) fn resolve_sqlite_http_target(
    opts: &StoreServerCliOpts<'_>,
    cfg_path: Option<&Path>,
) -> Result<String, String> {
    let is_sqlite_candidate = |s: &str| {
        let t = s.trim();
        !t.is_empty() && (!is_remote_store_target(t) || t.starts_with("sqlite://"))
    };
    if let Some(p) = opts.store_path {
        let raw = p.to_string_lossy().trim().to_string();
        if raw.is_empty() {
            return Err("--state must not be empty".into());
        }
        return Ok(raw);
    }
    for key in [STORE_BACKEND_ENV_TARGET, ENV_STORE_PATH] {
        if let Some(val) = read_non_empty_env(key) {
            if is_sqlite_candidate(val.as_str()) {
                return Ok(val.as_str().to_string());
            }
        }
    }
    if let Some(p) = cfg_path {
        let sec = CoreStoreSection::load_from_path(Some(p))?;
        if let Some(path) = non_empty_trimmed(sec.path.as_deref()) {
            if is_sqlite_candidate(path) {
                return Ok(path.to_string());
            }
        }
    }
    Err(
        "sqlite backend for --http requires --state <PATH>, IMP_STORE_PATH, IMP_STORE_TARGET, or [store].path (or pass --backend memory)"
            .into(),
    )
}

pub(crate) fn wrap_opened_http_store(
    opened: OpenedStore,
    server_auth: &StoreServerAuth,
    read_only: bool,
) -> Result<Store, String> {
    // Single-hook rule: remote RPC backends already enforce StoreHooks once on
    // the authoritative server; HTTP still enforces auth, ReadAuthorizer, and SSE ACLs.
    if opened.backend.is_remote_rpc() {
        let prefixes: Vec<String> = opened
            .backend
            .mutable_tag_prefixes()
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let mut store = Store::from_backend_unhooked(opened.backend);
        if !prefixes.is_empty() {
            let mut pw = store.protected_writes().clone();
            pw.mutable_tag_prefixes = prefixes;
            store = store.with_protected_writes(pw);
        }
        return Ok(store);
    }
    let store_key = opened.path.clone().unwrap_or_else(|| opened.backend_name.clone());
    let store = match opened.shared_hooks {
        Some(hooks) => Store::from_backend_unhooked(opened.backend).with_hooks(hooks),
        None => Store::from_backend_unhooked(opened.backend).ensure_hooks(store_key)?,
    };
    apply_pure_store_http_substrate(&store, server_auth.auth_resolver())?;
    if !read_only {
        let seed_store = store.clone().with_caller(store_caller());
        crate::store_seed::migrate_legacy_seeded_table_rules(&seed_store)?;
    }
    Ok(store)
}

fn open_from_server_opener(
    opener: &dyn StoreServerOpener,
    backend_label: &str,
    target: Option<&str>,
    scope: Option<&str>,
    cfg_path: Option<&Path>,
    read_only: bool,
) -> Result<OpenedStore, String> {
    if let Some(t) = target {
        let params = StoreOpenParams {
            target: t.to_string(),
            scope: scope.map(str::to_string),
            config_path: cfg_path.map(|p| p.display().to_string()),
            read_only,
            ..Default::default()
        };
        return opener.open(&params).map_err(|e| redact_uri_passwords_in_text(&e.message));
    }
    match opener
        .default_store()
        .map_err(|e| redact_uri_passwords_in_text(&e.message))?
    {
        Some((_id, opened)) => Ok(opened),
        None => Err(format!(
            "backend '{backend_label}' for --http requires a target via --state, --database-url, --database-url-file, environment, or config"
        )),
    }
}

/// Opens an already-validated [`PostgresConfig`] synchronously without re-serializing credentials
/// into a URI string, wrapping it with default `StoreHooks` and neutral L1 `store_http` schemas.
#[cfg(all(feature = "pkg-agents", feature = "pkg-turn"))]
pub(crate) fn open_postgres_config_blocking(
    cfg: PostgresConfig,
    cfg_path: Option<&Path>,
    read_only: bool,
    oop_driver_fallback: bool,
) -> Result<Store, String> {
    let pg_opts = PostgresStoreOptions::default()
        .with_config_path(cfg_path.map(Path::to_path_buf))
        .with_allow_insecure_tls(cfg.allow_insecure_tls)
        .with_oop_driver_fallback(oop_driver_fallback);
    let opener = PostgresStoreOpener::new(pg_opts);
    let opened_be = opener
        .open_config(cfg, read_only)
        .map_err(|e| redact_uri_passwords_in_text(&e.message))?;
    let protected = opened_be.protected_writes;
    let opened = OpenedStore {
        backend: opened_be.backend,
        backend_name: opened_be.backend_name,
        path: opened_be.path,
        shared_hooks: None,
    };
    let mut store = wrap_opened_http_store(opened, &StoreServerAuth::default(), read_only)?;
    if !protected {
        store = store.without_protected_writes();
    }
    Ok(store)
}

/// Opens a registered downstream `Opener` or out-of-process `store` plugin backend synchronously
/// for a typed `StoreBackendKind::Plugin` target.
#[cfg(all(feature = "pkg-agents", feature = "pkg-turn"))]
pub(crate) fn open_plugin_store_blocking(
    registry: &StoreBackendRegistry,
    kind: &StoreBackendKind,
    target: &str,
    scope: Option<&str>,
    cfg_path: Option<&Path>,
    read_only: bool,
) -> Result<Store, String> {
    let server_auth = StoreServerAuth::default();
    if let Some(entry) = registry.get(kind) {
        if let StoreBackendDriver::Opener { factory, .. } = &entry.driver {
            let ctx = StoreBackendOpenCtx {
                config_path: cfg_path.map(Path::to_path_buf),
                target: Some(target.to_string()),
                scope: scope.map(str::to_string),
                read_only,
            };
            let opener = factory(&ctx).map_err(|e| redact_uri_passwords_in_text(&e))?;
            let opened = open_from_server_opener(
                opener.as_ref(),
                entry.kind.as_str(),
                Some(target),
                scope,
                cfg_path,
                read_only,
            )?;
            return wrap_opened_http_store(opened, &server_auth, read_only);
        }
    }
    if let Some((program, args)) = resolve_oop_store_backend(kind, cfg_path)? {
        let opener = OopStoreOpener {
            backend_name: kind.as_str().to_string(),
            program,
            args,
            default_open: None,
        };
        let opened = open_from_server_opener(
            &opener,
            kind.as_str(),
            Some(target),
            scope,
            cfg_path,
            read_only,
        )?;
        return wrap_opened_http_store(opened, &server_auth, read_only);
    }
    Err(registry.unsupported_backend_err(kind.as_str()))
}

fn configured_http_url_matches(candidate: Option<&str>, normalized_url: &str) -> bool {
    match candidate {
        None => true,
        Some(cu) => impromptu_store_http::validate_http_base_url(cu)
            .is_ok_and(|norm| norm == normalized_url),
    }
}

fn configured_primary_http_url_from_section(
    sec: &CoreStoreSection,
) -> Result<Option<String>, String> {
    if let Some(u) = sec.resolve_store_url_field()?.filter(|s| is_http_store_target(s)) {
        return Ok(Some(u));
    }
    if let Some(p) = non_empty_trimmed(sec.path.as_deref()).filter(|s| is_http_store_target(s)) {
        return Ok(Some(p.to_string()));
    }
    Ok(sec.plugin_section("http").and_then(|s| s.configured_target()))
}

fn configured_primary_http_url(cfg_path: Option<&Path>) -> Result<Option<String>, String> {
    if let Some(env_url) =
        impromptu_store::resolve_store_url_from_env_lookup(|k| std::env::var(k).ok())?
    {
        if is_http_store_target(env_url.as_str()) {
            return Ok(Some(env_url.as_str().to_string()));
        }
    }
    if let Some(p) = cfg_path.filter(|p| p.is_file()) {
        let sec = CoreStoreSection::load_from_path(Some(p))?;
        return configured_primary_http_url_from_section(&sec);
    }
    Ok(None)
}

/// Resolves an HTTP Bearer token for a **primary** HTTP Store from `IMP_STORE_TOKEN` /
/// `IMP_STORE_TOKEN_FILE` (mutually exclusive) or `[store.http].{token_env, token_file}` in
/// `cfg_path`. Never attaches ambient credentials to a foreign origin when a primary HTTP URL is
/// configured (`IMP_STORE_URL` / `IMP_STORE_URL_FILE`, `[store].{url,url_file,path}`, or
/// `[store.http].url`).
pub(crate) fn resolve_http_bearer_from_env_or_config(
    normalized_url: &str,
    cfg_path: Option<&Path>,
) -> Result<Option<(BearerToken, bool)>, String> {
    let env_tok = read_non_empty_env(impromptu_store::STORE_ENV_TOKEN);
    let env_tok_file = read_non_empty_env(impromptu_store::STORE_ENV_TOKEN_FILE);
    let raw_secret = match (env_tok, env_tok_file) {
        (Some(_), Some(_)) => {
            return Err(format!(
                "{} and {} are mutually exclusive",
                impromptu_store::STORE_ENV_TOKEN,
                impromptu_store::STORE_ENV_TOKEN_FILE
            ));
        }
        (Some(t), None) => {
            let expected = configured_primary_http_url(cfg_path)?;
            configured_http_url_matches(expected.as_deref(), normalized_url)
                .then(|| (impromptu_store::STORE_ENV_TOKEN.to_string(), t))
        }
        (None, Some(f)) => {
            let expected = configured_primary_http_url(cfg_path)?;
            if configured_http_url_matches(expected.as_deref(), normalized_url) {
                Some((
                    impromptu_store::STORE_ENV_TOKEN_FILE.to_string(),
                    impromptu_store::read_store_secret_file(
                        impromptu_store::STORE_ENV_TOKEN_FILE,
                        Path::new(f.as_str()),
                    )?,
                ))
            } else {
                None
            }
        }
        (None, None) => {
            if let Some(p) = cfg_path.filter(|p| p.is_file()) {
                let sec = CoreStoreSection::load_from_path(Some(p))?;
                if let Some(http_sec) = sec.plugin_section("http") {
                    let expected = match http_sec.configured_target() {
                        Some(cu) => Some(cu),
                        None => configured_primary_http_url_from_section(&sec)?,
                    };
                    let cfg_url_matches =
                        configured_http_url_matches(expected.as_deref(), normalized_url);
                    if cfg_url_matches {
                        let tok_env = http_sec
                            .extra
                            .get("token_env")
                            .and_then(serde_json::Value::as_str)
                            .and_then(|s| non_empty_trimmed(Some(s)));
                        let tok_file = http_sec
                            .extra
                            .get("token_file")
                            .and_then(serde_json::Value::as_str)
                            .and_then(|s| non_empty_trimmed(Some(s)));
                        match (tok_env, tok_file) {
                            (Some(_), Some(_)) => {
                                return Err(
                                    "[store.http].token_env and [store.http].token_file are mutually exclusive"
                                        .into(),
                                );
                            }
                            (Some(raw_var), None) => {
                                let var = validate_env_var_name("[store.http].token_env", raw_var)?;
                                let val = read_non_empty_env(var).ok_or_else(|| {
                                    format!(
                                        "token environment variable '{var}' referenced by [store.http].token_env is missing or empty"
                                    )
                                })?;
                                Some((var.to_string(), val))
                            }
                            (None, Some(f)) => Some((
                                "[store.http].token_file".to_string(),
                                impromptu_store::read_store_secret_file(
                                    "[store.http].token_file",
                                    Path::new(f),
                                )?,
                            )),
                            (None, None) => None,
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        }
    };
    let Some((source, secret)) = raw_secret else {
        return Ok(None);
    };
    let is_scope_token = secret.as_str().starts_with(impromptu_store::SCOPE_TOKEN_PREFIX);
    let bearer = BearerToken::new(secret.as_str())
        .map_err(|e| format!("invalid Bearer token in {source}: {e}"))?;
    Ok(Some((bearer, is_scope_token)))
}

/// Opens a remote `http(s)://` Store via [`impromptu_store_http::HttpStoreBackend`] using
/// `IMP_STORE_TOKEN` / `IMP_STORE_TOKEN_FILE` or `[store.http].{token_env, token_file}`, rejecting
/// embedded URL credentials and plaintext `http://` to non-loopback hosts unless opted in.
pub(crate) fn open_http_store_from_env_or_config(
    raw_url: &str,
    cfg_path: Option<&Path>,
    allow_insecure_http: bool,
) -> Result<Store, String> {
    validate_argv_url_no_password(
        "store URL",
        raw_url,
        "IMP_STORE_TOKEN, IMP_STORE_TOKEN_FILE, or [store.http].token_env",
    )?;
    let normalized = impromptu_store_http::validate_http_base_url(raw_url)
        .map_err(|e| format!("invalid HTTP store URL: {}", redact_uri_passwords_in_text(&e)))?;
    if let Some(rest) = normalized.strip_prefix("http://") {
        let authority = rest.split('/').next().unwrap_or("");
        let host = if let Some(end) = authority.strip_prefix('[').and_then(|s| s.find(']')) {
            &authority[..=end + 1]
        } else {
            authority.split(':').next().unwrap_or(authority)
        };
        if !impromptu_core::pkg::runtime::is_loopback_host(host) && !allow_insecure_http {
            return Err(format!(
                "remote HTTP store uses plaintext http:// to non-loopback host '{host}'; use https://"
            ));
        }
    }
    let (bearer, _) = resolve_http_bearer_from_env_or_config(&normalized, cfg_path)?.ok_or_else(
        || {
            format!(
                "remote HTTP store '{}' requires a Bearer token via {}, {}, or [store.http].token_env/token_file",
                impromptu_store::redact_store_url_secrets(&normalized),
                impromptu_store::STORE_ENV_TOKEN,
                impromptu_store::STORE_ENV_TOKEN_FILE,
            )
        },
    )?;
    let client_cfg = impromptu_store_http::HttpStoreClientConfig::new(normalized, bearer);
    let backend = Arc::new(
        impromptu_store_http::HttpStoreBackend::connect(client_cfg)
            .map_err(|e| format!("failed to connect HTTP store: {e}"))?,
    );
    let auth_status = backend
        .auth_status()
        .map_err(|e| format!("HTTP store auth status failed: {e}"))?;
    let caller = impromptu_store::Caller::new(auth_status.principal.as_str());
    Ok(Store::from_backend(backend).with_caller(caller))
}

pub(crate) async fn open_store_for_opts(
    resolved: &ResolvedStoreBackend,
    opts: &StoreServerCliOpts<'_>,
    cfg_path: Option<&Path>,
    server_auth: &StoreServerAuth,
    read_only: bool,
) -> Result<Store, String> {
    open_store_for_opts_inner(resolved, opts, cfg_path, server_auth, read_only, None).await
}

async fn open_store_for_opts_inner(
    resolved: &ResolvedStoreBackend,
    opts: &StoreServerCliOpts<'_>,
    cfg_path: Option<&Path>,
    server_auth: &StoreServerAuth,
    read_only: bool,
    config_target: Option<&str>,
) -> Result<Store, String> {
    let cfg_owned = cfg_path.map(Path::to_path_buf);
    let auth_owned = server_auth.clone();

    match resolved {
        ResolvedStoreBackend::Registered(entry) => match &entry.driver {
            StoreBackendDriver::Sqlite => {
                let target = resolve_sqlite_http_target(opts, cfg_path)?;
                crate::builtins::open_sqlite_http_store(target, read_only, auth_owned).await
            }
            StoreBackendDriver::Memory => {
                let opened = MemoryStoreServerOpener
                    .open(&StoreOpenParams {
                        target: "memory://".to_string(),
                        ..Default::default()
                    })
                    .map_err(|e| e.message)?;
                wrap_opened_http_store(opened, server_auth, read_only)
            }
            StoreBackendDriver::Postgres { oop_driver_fallback } => {
                let mut pg_opts = build_postgres_options(opts, *oop_driver_fallback)?;
                let explicit_cfg_target = match config_target {
                    Some(ct) => {
                        PostgresConfig::parse(ct).map_err(|e| redact_uri_passwords_in_text(&e))?;
                        pg_opts.default_target = Some(ct.to_string());
                        Some(Zeroizing::new(ct.to_string()))
                    }
                    None => None,
                };
                tokio::task::spawn_blocking(move || {
                    let wake_hooks = if read_only {
                        None
                    } else {
                        crate::builtins::load_supervised_wake_hooks(auth_owned.config_path())?
                    };
                    let opener = BackendStoreServerOpener::new(PostgresStoreOpener::new(pg_opts));
                    let opened = open_from_server_opener(
                        &opener,
                        POSTGRES_BACKEND_NAME,
                        explicit_cfg_target.as_ref().map(|t| t.as_str()),
                        None,
                        cfg_owned.as_deref(),
                        read_only,
                    )
                    .map_err(|e| {
                        if e.contains("requires a target") {
                            "postgres backend for --http requires --database-url, --database-url-file, IMP_POSTGRES_URL, IMP_DATABASE_URL, or [store.postgres]".to_string()
                        } else {
                            e
                        }
                    })?;
                    let store = wrap_opened_http_store(opened, &auth_owned, read_only)?;
                    crate::builtins::attach_supervised_wake_hooks(&store, wake_hooks)?;
                    Ok(store)
                })
                .await
                .map_err(|e| format!("postgres store open task failed: {e}"))?
            }
            StoreBackendDriver::Opener { factory, .. } => {
                let target = resolve_explicit_target(opts)?
                    .or_else(|| config_target.map(|s| Zeroizing::new(s.to_string())));
                let scope = non_empty_trimmed(opts.scope).map(str::to_string);
                let label = entry.kind.as_str().to_string();
                let factory = Arc::clone(factory);
                let ctx = StoreBackendOpenCtx {
                    config_path: cfg_owned.clone(),
                    target: target.as_ref().map(|t| t.as_str().to_string()),
                    scope: scope.clone(),
                    read_only,
                };
                tokio::task::spawn_blocking(move || {
                    let opener = factory(&ctx).map_err(|e| redact_uri_passwords_in_text(&e))?;
                    let opened = open_from_server_opener(
                        opener.as_ref(),
                        &label,
                        target.as_ref().map(|t| t.as_str()),
                        scope.as_deref(),
                        cfg_owned.as_deref(),
                        read_only,
                    )?;
                    wrap_opened_http_store(opened, &auth_owned, read_only)
                })
                .await
                .map_err(|e| format!("store backend open task failed: {e}"))?
            }
        },
        ResolvedStoreBackend::Oop { kind, program, args } => {
            let target = resolve_explicit_target(opts)?
                .or_else(|| config_target.map(|s| Zeroizing::new(s.to_string())))
                .or_else(|| read_non_empty_env(STORE_BACKEND_ENV_TARGET))
                .ok_or_else(|| {
                    format!(
                        "OOP store backend '{}' requires --state, --database-url, --database-url-file, or {STORE_BACKEND_ENV_TARGET}",
                        kind.as_str()
                    )
                })?;
            let scope = non_empty_trimmed(opts.scope).map(str::to_string);
            let opener = OopStoreOpener {
                backend_name: kind.as_str().to_string(),
                program: program.clone(),
                args: args.clone(),
                default_open: None,
            };
            let label = kind.as_str().to_string();
            tokio::task::spawn_blocking(move || {
                let opened = open_from_server_opener(
                    &opener,
                    &label,
                    Some(target.as_str()),
                    scope.as_deref(),
                    cfg_owned.as_deref(),
                    read_only,
                )?;
                wrap_opened_http_store(opened, &auth_owned, read_only)
            })
            .await
            .map_err(|e| format!("OOP store backend open task failed: {e}"))?
        }
    }
}

async fn resolve_bind_addrs(bind: &str, auth_configured: bool) -> Result<Vec<SocketAddr>, String> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host(bind)
        .await
        .map_err(|e| format!("invalid --http address '{bind}': {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("--http address '{bind}' resolved to no socket addresses"));
    }
    if !auth_configured && addrs.iter().any(|a| !a.ip().is_loopback()) {
        return Err(format!(
            "--http on non-loopback address '{bind}' requires --auth-token-env or --auth-config"
        ));
    }
    Ok(addrs)
}

/// Handle to a running passive `imp store --http` server.
pub struct RunningStoreHttpServer {
    handle: StoreHttpHandle,
    unix_handle: Option<StoreHttpUnixHandle>,
    backend_kind: StoreBackendKind,
    pure_store: bool,
    auth_configured: bool,
}

impl RunningStoreHttpServer {
    pub fn local_addr(&self) -> SocketAddr {
        self.handle.local_addr()
    }

    pub fn base_url(&self) -> String {
        self.handle.base_url()
    }

    pub fn backend_kind(&self) -> &StoreBackendKind {
        &self.backend_kind
    }

    pub const fn pure_store(&self) -> bool {
        self.pure_store
    }

    pub const fn auth_configured(&self) -> bool {
        self.auth_configured
    }

    pub fn invalidate_acl(&self) {
        self.handle.invalidate_acl();
    }

    pub fn shutdown_token(&self) -> CancellationToken {
        self.handle.shutdown_token()
    }

    /// Signals graceful shutdown and awaits server exit.
    pub async fn shutdown(self) -> Result<(), String> {
        self.handle.shutdown_token().cancel();
        let (tcp_res, unix_res) = match self.unix_handle {
            Some(uh) => tokio::join!(self.handle.shutdown(), uh.shutdown()),
            None => (self.handle.shutdown().await, Ok(())),
        };
        tcp_res.map_err(|e| format!("store HTTP server shutdown error: {e}"))?;
        unix_res.map_err(|e| format!("store Tailscale Unix server shutdown error: {e}"))
    }
}

/// Starts a passive `imp store --http` server using the default backend
/// registry.
pub async fn start_store_http_server(
    opts: StoreServerCliOpts<'_>,
) -> Result<RunningStoreHttpServer, String> {
    start_store_http_server_with(opts, &StoreBackendRegistry::with_defaults()).await
}

/// Starts a passive `imp store --http` server using a caller-supplied backend
/// registry, without loading domain plugins, domain schemas/projections,
/// `AgentServices`, LLM providers, UI assets, or OOP store-plugin loops.
pub async fn start_store_http_server_with(
    opts: StoreServerCliOpts<'_>,
    backends: &StoreBackendRegistry,
) -> Result<RunningStoreHttpServer, String> {
    let resolved = backends.resolve(&opts)?;
    let bind_raw =
        opts.http.ok_or_else(|| "start_store_http_server requires --http <ADDR>".to_string())?;
    let cfg_path = effective_http_config_path(opts.config_path)?;
    let mut http_cfg = load_store_http_config(&opts, cfg_path.as_deref(), bind_raw)?;

    let (auth_backend, auth_configured) = load_auth_backend(&opts)?;
    let bind_addrs = resolve_bind_addrs(&http_cfg.bind, auth_configured).await?;

    let server_auth = StoreServerAuth::from_env()
        .with_config_path(cfg_path.clone())
        .with_plugin_roots(Vec::new())
        .with_auth_resolver(impromptu_services::rbac::build_commit_auth_resolver(None));

    let fresh_loopback_token_owner = if opts.auth_token_env.is_some()
        && !http_cfg.read_only
        && bind_addrs.iter().all(|a| a.ip().is_loopback())
        && !http_cfg.auth.oidc.enabled
        && !http_cfg.auth.proxy.enabled
        && !http_cfg.auth.tailscale.identity_auth
        && !is_rbac_config_shared(cfg_path.as_deref())?
        && match resolved.kind() {
            StoreBackendKind::Memory => true,
            StoreBackendKind::Sqlite => {
                resolve_sqlite_http_target(&opts, cfg_path.as_deref()).is_ok_and(|t| {
                    let s = t.trim();
                    is_memory_target(s)
                        || (!s.is_empty() && !Path::new(s.strip_prefix("sqlite://").unwrap_or(s)).exists())
                })
            }
            _ => false,
        } {
        let raw = non_empty_trimmed(opts.principal).unwrap_or(DEFAULT_HUMAN_PRINCIPAL);
        impromptu_core::state::is_human_principal(raw).then(|| raw.to_string())
    } else {
        None
    };

    let store =
        open_store_for_opts(&resolved, &opts, cfg_path.as_deref(), &server_auth, http_cfg.read_only)
            .await?;

    if let Some(owner) = fresh_loopback_token_owner {
        let st = store.clone();
        tokio::task::spawn_blocking(move || {
            if !st.backend().is_remote_rpc() && !store_members_is_populated(st.backend().as_ref())? {
                st.seed_owner(&owner)?;
            }
            Ok::<_, String>(())
        })
        .await
        .map_err(|e| format!("solo owner bootstrap task failed: {e}"))??;
    }

    let read_auth = store.declarative_policy_read_authorizer().unwrap_or_else(|| {
        Arc::new(impromptu_store::DeclarativePolicyEngine::new()).read_authorizer()
    });

    let device_store =
        if let Some(raw_dir) = read_non_empty_env(crate::supervise::ENV_SUPERVISOR_DEVICE_AUTH_DIR)
        {
            apply_supervised_store_http_defaults(&mut http_cfg, cfg_path.as_deref())?;
            let mut store_paths: Vec<&Path> = Vec::new();
            if let Some(sp) = opts.store_path {
                let s = sp.to_string_lossy();
                if !s.trim().is_empty() && !is_memory_target(&s) && !is_remote_store_target(&s) {
                    store_paths.push(sp);
                }
            }
            Some(DeviceAuthStore::open_outside_stores(Path::new(raw_dir.as_str()), &store_paths)?)
        } else {
            None
        };

    let mut builder = StoreHttpServer::from_store(store)
        .config(http_cfg)
        .server_auth(server_auth)
        .read_authorizer(read_auth)
        .auth_backend(auth_backend)
        .role(ServerRole::store())
        .server_version(crate::build_version());
    if let Some(dev) = device_store {
        builder = builder.device_auth(dev);
    }
    let server = builder.build()?;

    let listener = TcpListener::bind(bind_addrs.as_slice())
        .await
        .map_err(|e| format!("failed to bind --http '{}': {e}", server.config().bind))?;
    let unix_handle = spawn_configured_tailscale_unix(&server)?;
    let handle = match server.spawn(listener) {
        Ok(h) => h,
        Err(e) => {
            if let Some(uh) = unix_handle {
                let _ = uh.shutdown().await;
            }
            return Err(format!("failed to spawn store HTTP server: {e}"));
        }
    };

    Ok(RunningStoreHttpServer {
        handle,
        unix_handle,
        backend_kind: resolved.kind().clone(),
        pure_store: true,
        auth_configured,
    })
}

fn spawn_configured_tailscale_unix(
    server: &StoreHttpServer,
) -> Result<Option<StoreHttpUnixHandle>, String> {
    let ts_cfg = &server.config().auth.tailscale;
    if !ts_cfg.identity_auth {
        return Ok(None);
    }
    if let Some(bridge_sock) = read_non_empty_env(crate::supervise::ENV_SUPERVISOR_TS_STORE_SOCK) {
        let bridge_token = read_non_empty_env(crate::supervise::ENV_SUPERVISOR_TS_BRIDGE_TOKEN)
            .ok_or_else(|| {
                format!(
                    "{} requires {}",
                    crate::supervise::ENV_SUPERVISOR_TS_STORE_SOCK,
                    crate::supervise::ENV_SUPERVISOR_TS_BRIDGE_TOKEN
                )
            })?;
        if bridge_token.len() < MIN_TAILSCALE_BRIDGE_TOKEN_BYTES {
            return Err(format!(
                "{} must be at least {MIN_TAILSCALE_BRIDGE_TOKEN_BYTES} bytes",
                crate::supervise::ENV_SUPERVISOR_TS_BRIDGE_TOKEN
            ));
        }
        let euid = crate::supervise::current_process_uid()?;
        let sock_path = Path::new(bridge_sock.as_str());
        let ts_listener = TailscaleServeUnixListener::bind(sock_path, euid).map_err(|e| {
            format!(
                "failed to bind supervised Tailscale bridge socket '{}': {e}",
                sock_path.display()
            )
        })?;
        let handle = server
            .clone()
            .spawn_tailscale_unix_bridge(ts_listener, bridge_token)
            .map_err(|e| format!("failed to spawn Tailscale Unix bridge server: {e}"))?;
        return Ok(Some(handle));
    }
    let expected_uid = ts_cfg.expected_daemon_uid.unwrap_or(0);
    let sock_path = Path::new(&ts_cfg.serve_socket);
    let ts_listener = TailscaleServeUnixListener::bind(sock_path, expected_uid).map_err(|e| {
        format!(
            "failed to bind Tailscale serve_socket '{}': {e}",
            sock_path.display()
        )
    })?;
    let handle = server
        .clone()
        .spawn_tailscale_unix(ts_listener)
        .map_err(|e| format!("failed to spawn Tailscale Unix server: {e}"))?;
    Ok(Some(handle))
}

fn emit_listening_banner(running: &RunningStoreHttpServer, fmt: OutputFormat) {
    let addr = running.local_addr().to_string();
    let url = running.base_url();
    let backend = running.backend_kind().as_str();
    match fmt {
        OutputFormat::Json | OutputFormat::Jsonl => {
            println!(
                "{}",
                json!({
                    "event": "listening",
                    "role": "store",
                    "addr": addr,
                    "url": url,
                    "backend": backend,
                    "pure_store": running.pure_store(),
                    "auth_configured": running.auth_configured(),
                })
            );
        }
        OutputFormat::Text => {
            println!(
                "imp store listening on {url} (backend={backend}, pure_store={})",
                running.pure_store()
            );
        }
    }
    let _ = std::io::stdout().flush();
}

/// Runs the passive `imp store --http` server until SIGINT/SIGTERM (or
/// cancellation), printing the bound address once listening.
pub async fn run_store_http_server(opts: StoreServerCliOpts<'_>) -> Result<(), String> {
    let fmt = opts.output_format;
    let running = start_store_http_server(opts).await?;
    let shutdown = running.shutdown_token();
    arm_parent_death_watch(&shutdown);
    let sig_task = spawn_signal_shutdown(&shutdown);
    emit_listening_banner(&running, fmt);
    shutdown.cancelled().await;
    let res = running.shutdown().await;
    sig_task.abort();
    let _ = sig_task.await;
    res
}

fn legacy_builtin_store_init(operator_cfg: Option<PathBuf>) -> StoreInitFn {
    Arc::new(move |store, cfg_path| {
        configure_builtin_store_schemas(store, operator_cfg.as_deref().or(cfg_path)).map(|_| ())
    })
}

/// Runs the embedded `core::rpc` store server over a Unix domain socket
/// (`Some(sock)`) or stdio (`None`) with legacy `pure_store = false` wiring.
pub async fn run_store_server(listen: Option<&Path>) -> Result<(), String> {
    run_store_server_with_opts(StoreServerCliOpts { listen, ..Default::default() }).await
}

/// Runs `imp store` in either passive HTTP/SSE mode (`opts.http.is_some()`,
/// `pure_store = true`) or legacy `core::rpc` mode (`--listen` / stdio,
/// `pure_store = false`, keeping all built-in store-scoped plugins, domain
/// schemas, and `ProtectedWritesRules` intact).
pub async fn run_store_server_with_opts(opts: StoreServerCliOpts<'_>) -> Result<(), String> {
    if opts.http.is_some() {
        return run_store_http_server(opts).await;
    }
    let resolved = StoreBackendRegistry::with_defaults().resolve(&opts)?;
    register_oss_builtins();
    let operator_cfg = opts.config_path.map(Path::to_path_buf);
    match resolved {
        ResolvedStoreBackend::Registered(entry) => match entry.driver {
            StoreBackendDriver::Sqlite | StoreBackendDriver::Memory => {
                crate::builtins::run_sqlite_rpc_server(opts.listen, operator_cfg).await
            }
            StoreBackendDriver::Postgres { oop_driver_fallback } => {
                let init = legacy_builtin_store_init(operator_cfg);
                let pg_opts =
                    build_postgres_options(&opts, oop_driver_fallback || opts.listen.is_some())?;
                let opener: Arc<dyn StoreServerOpener> = Arc::new(
                    BackendStoreServerOpener::new(PostgresStoreOpener::new(pg_opts)),
                );
                let res = match opts.listen {
                    Some(sock) => {
                        run_unix_store_server_with_init(
                            POSTGRES_PLUGIN_NAME,
                            Some(POSTGRES_PLUGIN_VERSION),
                            opener,
                            sock,
                            Some(init),
                        )
                        .await
                    }
                    None => {
                        run_stdio_store_server_with_init(
                            POSTGRES_PLUGIN_NAME,
                            Some(POSTGRES_PLUGIN_VERSION),
                            opener,
                            Some(init),
                        )
                        .await
                    }
                };
                res.map_err(|e| redact_uri_passwords_in_text(&e))
            }
            StoreBackendDriver::Opener { plugin_name, factory } => {
                let target = resolve_explicit_target(&opts)?;
                let ctx = StoreBackendOpenCtx {
                    config_path: operator_cfg.clone(),
                    target: target.as_ref().map(|t| t.as_str().to_string()),
                    scope: non_empty_trimmed(opts.scope).map(str::to_string),
                    read_only: false,
                };
                let opener = factory(&ctx).map_err(|e| redact_uri_passwords_in_text(&e))?;
                let init = legacy_builtin_store_init(operator_cfg);
                match opts.listen {
                    Some(sock) => {
                        run_unix_store_server_with_init(
                            plugin_name,
                            Some(env!("CARGO_PKG_VERSION")),
                            opener,
                            sock,
                            Some(init),
                        )
                        .await
                    }
                    None => {
                        run_stdio_store_server_with_init(
                            plugin_name,
                            Some(env!("CARGO_PKG_VERSION")),
                            opener,
                            Some(init),
                        )
                        .await
                    }
                }
            }
        },
        ResolvedStoreBackend::Oop { kind, program, args } => {
            let target = resolve_explicit_target(&opts)?
                .or_else(|| read_non_empty_env(STORE_BACKEND_ENV_TARGET));
            let default_open = target.map(|t| StoreOpenParams {
                target: t.as_str().to_string(),
                scope: non_empty_trimmed(opts.scope).map(str::to_string),
                config_path: operator_cfg.as_ref().map(|p| p.display().to_string()),
                ..Default::default()
            });
            let opener: Arc<dyn StoreServerOpener> = Arc::new(OopStoreOpener {
                backend_name: kind.as_str().to_string(),
                program,
                args,
                default_open,
            });
            match opts.listen {
                Some(sock) => {
                    run_unix_store_server_with_init(
                        "store",
                        Some(env!("CARGO_PKG_VERSION")),
                        opener,
                        sock,
                        None,
                    )
                    .await
                }
                None => {
                    run_stdio_store_server_with_init(
                        "store",
                        Some(env!("CARGO_PKG_VERSION")),
                        opener,
                        None,
                    )
                    .await
                }
            }
        }
    }
}

/// Early subsystem-scoped entrypoint for `imp state` (and hidden `imp serve state`) called before
/// registering UI assets, `AgentServices`, or LLM provider plugins.
///
/// Returns `None` for all other subcommands (as well as `--help`, `--version`,
/// `--build-info`, and parse errors, which fall through to [`crate::Agent::run`]).
pub async fn try_run_store_cli_from_env() -> Option<Result<(), String>> {
    let cli = AgentCli::try_parse().ok()?;
    let serve_args = cli.command.as_ref()?.as_state_args()?;
    if serve_args.service {
        return None;
    }
    if cli.resume.is_some() && cli.opts.fork.is_some() {
        return Some(Err("--resume and --fork are mutually exclusive".into()));
    }
    let args = &serve_args.state;
    if let Some(ref st_sub) = args.command {
        return Some(crate::state_migrate::run_state_subcommand(st_sub, args, &cli.opts).await);
    }
    if args.http.is_none() {
        crate::builtins::register_self_store_daemon();
    }
    Some(run_store_server_with_opts(args.as_cli_opts(&cli.opts)).await)
}

/// Header carrying a store attachment's pinned UID (re-exported from `impromptu_store_http`).
pub const COLOCATED_STORE_UID_HEADER: &str = STORE_UID_HEADER;
/// Header marking requests arriving through Tailscale Funnel (never stripped via `Connection`).
pub const COLOCATED_TAILSCALE_FUNNEL_HEADER: &str = "tailscale-funnel-request";
pub use crate::cli::setup_tailscale::{
    COLOCATED_LOOPBACK_AUTO_AUTH_HEADER, COLOCATED_LOOPBACK_AUTO_AUTH_PROXY_GATED,
};

const COLOCATED_LOOPBACK_BIND: &str = "127.0.0.1:0";
const COLOCATED_AUTH_COOKIES: [&str; 4] = [
    SESSION_COOKIE_NAME,
    HOST_SESSION_COOKIE_NAME,
    DEVICE_COOKIE_NAME,
    HOST_DEVICE_COOKIE_NAME,
];
/// Forwarded / reverse-proxy identity headers stripped from untrusted peers before
/// `StaticUiHost` forwards a request over `127.0.0.1` to a colocated `store_http` server
/// (matching `state/http/src/auth.rs` `PROXY_USER_HEADERS` + `x-real-ip` + `forwarded`).
const UNTRUSTED_PROXY_IDENTITY_HEADERS: &[&str] = &[
    "x-real-ip",
    "forwarded",
    "x-forwarded-user",
    "x-forwarded-email",
    "x-remote-user",
    "remote-user",
    "x-auth-request-user",
    "x-auth-request-email",
    "tailscale-user-login",
    "tailscale-user-name",
    "tailscale-user-profile-pic",
    "tailscale-headers-info",
];

#[derive(Debug, Default, Deserialize)]
struct UiPushEnabledSection {
    #[serde(default)]
    enabled: bool,
}

/// Options for launching one or more loopback-only `impromptu_store_http` servers
/// colocated behind a default `StaticUiHost` (`/stores/<id>/api/v1/*`).
pub struct ColocatedStoreHttpOpts<'a> {
    /// Explicit CLI/caller `--store` override (or resolved agent store path).
    pub store: Option<&'a Path>,
    /// Whether `store` came directly from CLI argv (enforces no-password-in-argv).
    pub store_from_cli: bool,
    /// Fallback default store path from a UI preset when neither CLI nor config defines a store.
    pub preset_store: Option<&'a Path>,
    /// Optional explicit shared Unix store daemon socket (falls back to `IMP_STORE_SOCKET`
    /// when `None`, routed strictly for the matching primary non-memory store).
    pub store_socket: Option<&'a Path>,
    /// Optional config file path (explicit `--config` or resolved existing config).
    pub config_path: Option<&'a Path>,
    /// Raw UI bind host (for error diagnostics).
    pub bind_host: &'a str,
    /// Whether any resolved UI bind address is non-loopback.
    pub non_loopback: bool,
    /// Whether `--allow-remote` or `[ui].allow_remote` is enabled.
    pub allow_remote: bool,
    /// Whether `--no-auth` or `[ui].allow_unauthenticated` is enabled.
    pub allow_unauthenticated: bool,
    /// Resolved UI bearer auth token (`--auth-token-env`, env, or `[ui].auth_token`).
    pub auth_token: Option<&'a str>,
    /// Whether `[ui].device_auth` is enabled.
    pub device_auth: bool,
    /// Explicit `[ui].auth_dir`, if configured.
    pub auth_dir: Option<&'a Path>,
    /// Default `auth_dir` (e.g. `impromptu_ui::settings::default_auth_dir()`).
    pub default_auth_dir: &'a Path,
    /// UI `base_path` (empty or `/prefix`).
    pub ui_base_path: &'a str,
    /// Optional `[ui].public_url` forwarded when `[store.http].public_url` is empty.
    pub public_url: Option<&'a str>,
    /// Additional allowed CORS origins from `[ui].cors_origins`.
    pub cors_origins: &'a [String],
    /// Trusted reverse-proxy CIDRs from `[ui].trusted_proxies`.
    pub trusted_proxies: &'a [String],
}

impl fmt::Debug for ColocatedStoreHttpOpts<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ColocatedStoreHttpOpts")
            .field("store", &self.store.map(redact_store_path))
            .field("store_from_cli", &self.store_from_cli)
            .field("preset_store", &self.preset_store.map(redact_store_path))
            .field("store_socket", &self.store_socket)
            .field("config_path", &self.config_path)
            .field("bind_host", &self.bind_host)
            .field("non_loopback", &self.non_loopback)
            .field("allow_remote", &self.allow_remote)
            .field("allow_unauthenticated", &self.allow_unauthenticated)
            .field("auth_token", &self.auth_token.map(|_| REDACTED))
            .field("device_auth", &self.device_auth)
            .field("auth_dir", &self.auth_dir)
            .field("default_auth_dir", &self.default_auth_dir)
            .field("ui_base_path", &self.ui_base_path)
            .field("public_url", &self.public_url)
            .field("cors_origins", &self.cors_origins)
            .field("trusted_proxies", &self.trusted_proxies)
            .finish()
    }
}

struct ColocatedStoreSpec {
    id: String,
    cli_store_path: Option<PathBuf>,
    config_target: Option<Zeroizing<String>>,
    backend_override: Option<String>,
    scope: Option<String>,
    display_path: Option<PathBuf>,
    read_only: bool,
    pinned_store_uid: Option<String>,
}

struct ColocatedProxyStore {
    upstream_origin: String,
    auto_bearer: Option<Zeroizing<String>>,
    /// True when the colocated upstream `store_http` enforces live `S = 1`
    /// `loopback_auto_bearer(true)` instead of a static injected proxy bearer.
    upstream_loopback_auto_bearer: bool,
    pinned_store_uid: Option<String>,
    /// Lowercased `[store.http.auth.proxy].header` when `auth.proxy.enabled` is `true`.
    proxy_auth_header: Option<String>,
    /// Whether the upstream `store_http` server trusts the loopback proxy hop
    /// (`[store.http].trusted_proxies` contains the upstream loopback IP), so
    /// forwarded `X-Forwarded-{Proto,Host}` determine its expected `Origin`.
    upstream_trusts_loopback_proxy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyOriginScope {
    /// Loopback hosts only (plus `trusted_proxies`).
    LoopbackOnly,
    /// Loopback, RFC 1918 / link-local / non-Tailscale ULA LAN, and Tailscale
    /// peers & hosts only (plus `trusted_proxies`). Public peers are rejected `403`.
    LocalAndTailscale,
    /// Any same-origin remote host (explicit `--allow-remote` / `[ui].allow_remote = true`).
    AnyRemote,
}

struct ColocatedProxyPolicyInner {
    base_path: String,
    origin_scope: ProxyOriginScope,
    /// When `true`, `auto_bearer` is injected strictly on direct loopback
    /// `peer_ip` + loopback `Host` requests with zero forwarded headers.
    auto_bearer_loopback_only: bool,
    trusted_proxies: Vec<IpCidr>,
    default_store: Option<String>,
    stores: BTreeMap<String, ColocatedProxyStore>,
}

/// Pure, transport-agnostic auth/CSRF/DNS-rebinding policy applied to incoming
/// `{base_path}/stores/<id>/*` requests before `StaticUiHost`'s same-origin proxy
/// forwards them to a colocated loopback `store_http` server.
#[derive(Clone)]
pub struct ColocatedProxyPolicy(Arc<ColocatedProxyPolicyInner>);

impl fmt::Debug for ColocatedProxyPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ids: Vec<&str> = self.0.stores.keys().map(String::as_str).collect();
        f.debug_struct("ColocatedProxyPolicy")
            .field("base_path", &self.0.base_path)
            .field("origin_scope", &self.0.origin_scope)
            .field("auto_bearer_loopback_only", &self.0.auto_bearer_loopback_only)
            .field("trusted_proxies", &self.0.trusted_proxies.len())
            .field("stores", &ids)
            .finish()
    }
}

/// Borrowed view of an incoming HTTP request inspected by [`ColocatedProxyPolicy`].
/// `None` elements inside header slices represent non-UTF-8 header values.
#[derive(Default)]
pub struct ColocatedProxyReq<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub peer_ip: Option<IpAddr>,
    pub has_authorization: bool,
    pub has_access_control_request_method: bool,
    pub has_tailscale_funnel: bool,
    pub hosts: &'a [Option<&'a str>],
    pub origins: &'a [Option<&'a str>],
    pub sec_fetch_sites: &'a [Option<&'a str>],
    pub cookies: &'a [Option<&'a str>],
    pub connections: &'a [Option<&'a str>],
    pub x_forwarded_hosts: &'a [Option<&'a str>],
    pub x_forwarded_protos: &'a [Option<&'a str>],
    pub has_any_forwarded_header: bool,
    pub store_uid_headers: &'a [Option<&'a str>],
}

impl fmt::Debug for ColocatedProxyReq<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cookie_summary = if self.cookies.is_empty() { "[]" } else { REDACTED };
        f.debug_struct("ColocatedProxyReq")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("peer_ip", &self.peer_ip)
            .field("has_authorization", &self.has_authorization)
            .field("has_access_control_request_method", &self.has_access_control_request_method)
            .field("has_tailscale_funnel", &self.has_tailscale_funnel)
            .field("hosts", &self.hosts)
            .field("origins", &self.origins)
            .field("sec_fetch_sites", &self.sec_fetch_sites)
            .field("cookies", &cookie_summary)
            .field("connections", &self.connections)
            .field("x_forwarded_hosts", &self.x_forwarded_hosts)
            .field("x_forwarded_protos", &self.x_forwarded_protos)
            .field("has_any_forwarded_header", &self.has_any_forwarded_header)
            .field("store_uid_headers", &self.store_uid_headers)
            .finish()
    }
}

/// Endpoint kind eligible for post-auth proxied response rewriting so internal
/// ephemeral loopback `imp state` ports never leak to pairing clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxiedAuthRewriteKind {
    PairStart,
    RemoteAccess,
}

/// Metadata attached to [`ColocatedProxyAction`] for rewriting a `200 OK`
/// response from a colocated/supervised pairing or remote-access route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxiedAuthRewrite {
    pub kind: ProxiedAuthRewriteKind,
    pub store_id: String,
    pub use_root: bool,
    pub upstream_origin: String,
    /// Non-loopback effective request origin, populated only when received from
    /// a trusted proxy or a non-loopback peer (never a spoofed loopback `Host`).
    pub trusted_request_origin: Option<String>,
}

/// Header mutations to apply when forwarding a request to a colocated `store_http`
/// instance and returning its response.
#[derive(Default)]
pub struct ColocatedProxyAction {
    inject_bearer: Option<Zeroizing<String>>,
    /// When `Some`, replace `Origin` with the colocated upstream's `http://127.0.0.1:<port>`.
    pub rewrite_origin: Option<String>,
    /// When `Some`, attach `x-imp-store-uid` with the attachment's pinned UID.
    pub inject_store_uid: Option<String>,
    /// Lowercased request header names to remove before proxying (populated for untrusted peers
    /// so reverse-proxy identity headers are never laundered across the `127.0.0.1` hop).
    pub strip_headers: Vec<String>,
    /// When `true`, ensure every returned `Set-Cookie` carries the `Secure` attribute.
    pub force_secure_cookie: bool,
    /// When `Some`, rewrite a `200 OK` JSON response so ephemeral upstream ports never leak.
    pub auth_rewrite: Option<ProxiedAuthRewrite>,
}

impl ColocatedProxyAction {
    /// Ephemeral single-user bearer token to inject as `Authorization: Bearer <tok>`.
    pub fn inject_bearer(&self) -> Option<&str> {
        self.inject_bearer.as_ref().map(|s| s.as_str())
    }
}

impl fmt::Debug for ColocatedProxyAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ColocatedProxyAction")
            .field("inject_bearer", &self.inject_bearer.as_ref().map(|_| REDACTED))
            .field("rewrite_origin", &self.rewrite_origin)
            .field("inject_store_uid", &self.inject_store_uid)
            .field("strip_headers", &self.strip_headers)
            .field("force_secure_cookie", &self.force_secure_cookie)
            .finish()
    }
}

/// Rejection returned by [`ColocatedProxyPolicy::evaluate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColocatedProxyReject {
    BadRequest(&'static str),
    Forbidden(&'static str),
}

fn single_optional_header<'a>(vals: &'a [Option<&'a str>]) -> Result<Option<&'a str>, ()> {
    match vals {
        [] => Ok(None),
        [Some(v)] => Ok(Some(v.trim())),
        _ => Err(()),
    }
}

fn is_forbidden_connection_token(tok: &str) -> bool {
    const TS_USER_PREFIX: &str = "tailscale-user-";
    tok.eq_ignore_ascii_case("origin")
        || tok.eq_ignore_ascii_case("sec-fetch-site")
        || tok.eq_ignore_ascii_case("cookie")
        || tok.eq_ignore_ascii_case("authorization")
        || tok.eq_ignore_ascii_case("host")
        || tok.eq_ignore_ascii_case(PRINCIPAL_HEADER)
        || tok.eq_ignore_ascii_case(STORE_UID_HEADER)
        || tok.eq_ignore_ascii_case(COLOCATED_TAILSCALE_FUNNEL_HEADER)
        || tok.eq_ignore_ascii_case("tailscale-headers-info")
        || tok.get(..TS_USER_PREFIX.len()).is_some_and(|p| p.eq_ignore_ascii_case(TS_USER_PREFIX))
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

fn extract_authority_host(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return &authority[..=end + 1];
        }
        return authority;
    }
    authority.rsplit_once(':').map_or(authority, |(h, _)| h)
}

fn normalize_http_origin(raw: &str) -> Option<(String, String)> {
    let norm = validate_cors_origin(raw).ok()?;
    let (scheme, auth) = norm.split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let host = extract_authority_host(auth).to_string();
    Some((norm, host))
}

fn has_auth_cookie_header(cookies: &[Option<&str>]) -> bool {
    for val in cookies {
        let Some(raw) = val else {
            // Non-UTF-8 Cookie header: fail closed and bypass ephemeral token injection.
            return true;
        };
        for pair in raw.split(';') {
            let trimmed = pair.trim();
            if trimmed.is_empty() {
                continue;
            }
            let name = trimmed.split_once('=').map_or(trimmed, |(k, _)| k).trim();
            if COLOCATED_AUTH_COOKIES.contains(&name) {
                return true;
            }
        }
    }
    false
}

fn has_valid_nonempty_auth_cookie(cookies: &[Option<&str>]) -> bool {
    for val in cookies {
        let Some(raw) = val else {
            continue;
        };
        for pair in raw.split(';') {
            if let Some((k, v)) = pair.trim().split_once('=') {
                if COLOCATED_AUTH_COOKIES.contains(&k.trim()) && !v.trim().is_empty() {
                    return true;
                }
            }
        }
    }
    false
}

fn has_any_cookie_header(cookies: &[Option<&str>]) -> bool {
    cookies.iter().any(|v| v.is_none_or(|s| !s.trim().is_empty()))
}

fn origins_match_upstream(origins: &[Option<&str>], upstream_origin: &str) -> bool {
    origins.iter().any(|o| {
        o.and_then(normalize_http_origin)
            .is_some_and(|(norm, _)| norm == upstream_origin)
    })
}

fn build_untrusted_strip_headers(
    proxy_auth_header: Option<&str>,
    has_definite_explicit_cred: bool,
) -> Vec<String> {
    let mut out: Vec<String> =
        UNTRUSTED_PROXY_IDENTITY_HEADERS.iter().map(|s| (*s).to_string()).collect();
    if let Some(custom) = proxy_auth_header.filter(|s| !s.is_empty()) {
        let is_principal = custom.eq_ignore_ascii_case(PRINCIPAL_HEADER);
        if (!is_principal || !has_definite_explicit_cred) && !out.iter().any(|h| h == custom) {
            out.push(custom.to_string());
        }
    }
    out
}

fn resolve_forwarded_proto(
    vals: &[Option<&str>],
    trusted_proxy: bool,
) -> Result<bool, ColocatedProxyReject> {
    if !trusted_proxy || vals.is_empty() {
        return Ok(false);
    }
    let raw = single_optional_header(vals)
        .map_err(|()| ColocatedProxyReject::Forbidden("invalid X-Forwarded-Proto header"))?;
    let Some(first) = raw.and_then(|s| s.split(',').next()).map(str::trim) else {
        return Ok(false);
    };
    if first.eq_ignore_ascii_case("https") {
        Ok(true)
    } else if first.eq_ignore_ascii_case("http") {
        Ok(false)
    } else {
        Err(ColocatedProxyReject::Forbidden("invalid X-Forwarded-Proto header"))
    }
}

fn resolve_effective_origin(
    req: &ColocatedProxyReq<'_>,
    trusted_proxy: bool,
    is_https: bool,
) -> Option<(String, String)> {
    let raw_host = if trusted_proxy && !req.x_forwarded_hosts.is_empty() {
        let v = single_optional_header(req.x_forwarded_hosts).ok()??;
        v.split(',').next()?.trim()
    } else {
        single_optional_header(req.hosts).ok()??
    };
    if raw_host.is_empty() {
        return None;
    }
    let scheme = if is_https { "https" } else { "http" };
    normalize_http_origin(&format!("{scheme}://{raw_host}"))
}

fn is_local_or_tailscale_ip(ip: IpAddr) -> bool {
    use crate::cli::pair::{classify_pair_ip, PairHostKind};
    matches!(
        classify_pair_ip(ip),
        PairHostKind::Loopback | PairHostKind::Lan | PairHostKind::Tailscale
    )
}

fn is_local_cleartext_ip(ip: IpAddr) -> bool {
    use crate::cli::pair::{classify_pair_ip, PairHostKind};
    matches!(classify_pair_ip(ip), PairHostKind::Loopback | PairHostKind::Lan)
}

fn is_lan_cleartext_host(host: &str) -> bool {
    use crate::cli::pair::{classify_pair_host, PairHostKind};
    classify_pair_host(host) == PairHostKind::Lan
}

fn is_allowed_host_for_scope(host: &str, scope: ProxyOriginScope, trusted_proxy: bool) -> bool {
    use crate::cli::pair::{classify_pair_host, PairHostKind};
    if trusted_proxy || is_loopback_host(host) {
        return true;
    }
    match scope {
        ProxyOriginScope::LoopbackOnly => false,
        ProxyOriginScope::LocalAndTailscale => {
            matches!(classify_pair_host(host), PairHostKind::Lan | PairHostKind::Tailscale)
        }
        ProxyOriginScope::AnyRemote => true,
    }
}

fn verify_same_origin(
    req: &ColocatedProxyReq<'_>,
    expected: Option<&(String, String)>,
    scope: ProxyOriginScope,
    trusted_proxy: bool,
    require_origin_or_sfs: bool,
) -> Result<bool, ColocatedProxyReject> {
    let sfs = single_optional_header(req.sec_fetch_sites)
        .map_err(|()| ColocatedProxyReject::Forbidden("invalid Sec-Fetch-Site header"))?;
    let origin = single_optional_header(req.origins)
        .map_err(|()| ColocatedProxyReject::Forbidden("invalid Origin header"))?;
    if let Some(v) = sfs {
        if !v.eq_ignore_ascii_case("same-origin") && !v.eq_ignore_ascii_case("none") {
            return Err(ColocatedProxyReject::Forbidden("cross-site request rejected"));
        }
    }
    let Some((expected_origin, req_host)) = expected else {
        return Err(ColocatedProxyReject::Forbidden("missing or invalid Host header"));
    };
    if !is_allowed_host_for_scope(req_host, scope, trusted_proxy) {
        return Err(ColocatedProxyReject::Forbidden("disallowed Host header"));
    }
    if let Some(raw_origin) = origin {
        let (norm_origin, origin_host) = normalize_http_origin(raw_origin)
            .ok_or(ColocatedProxyReject::Forbidden("invalid Origin header"))?;
        if !is_allowed_host_for_scope(&origin_host, scope, trusted_proxy) {
            return Err(ColocatedProxyReject::Forbidden("disallowed Origin host"));
        }
        if &norm_origin != expected_origin {
            return Err(ColocatedProxyReject::Forbidden("cross-origin request rejected"));
        }
        return Ok(true);
    }
    if require_origin_or_sfs && !sfs.is_some_and(|v| v.eq_ignore_ascii_case("same-origin")) {
        return Err(ColocatedProxyReject::Forbidden("missing Origin header"));
    }
    Ok(false)
}

#[derive(Default, Deserialize)]
struct SupervisedUiAuthSection {
    #[serde(default)]
    device_auth: Option<bool>,
    #[serde(default)]
    allow_unauthenticated: Option<bool>,
    #[serde(default)]
    allow_remote: Option<bool>,
    #[serde(default)]
    auth_token: Option<String>,
    #[serde(default)]
    auth_dir: Option<String>,
    #[serde(default)]
    public_url: Option<String>,
    #[serde(default)]
    trusted_proxies: Vec<String>,
}

fn has_non_loopback_public_url(raw: Option<&str>) -> bool {
    let Some(trimmed) = non_empty_trimmed(raw) else {
        return false;
    };
    match reqwest::Url::parse(trimmed) {
        Ok(url) => url.host_str().is_none_or(|h| !is_loopback_host(h)),
        Err(_) => true,
    }
}

#[derive(Default, Deserialize)]
struct OptionalStoreHttpProbeSection {
    #[serde(default)]
    enable_tailscale_probe: Option<bool>,
}

/// Applies supervised `imp up` defaults to `imp state`'s `StoreHttpConfig` when
/// `DeviceAuthStore` is mounted: forwards a non-loopback `[ui].public_url` when
/// `[store.http].public_url` is unset, and enables the owner-only read-only
/// Tailscale remote-access probe unless explicitly set to `false`.
fn apply_supervised_store_http_defaults(
    http_cfg: &mut StoreHttpConfig,
    cfg_path: Option<&Path>,
) -> Result<(), String> {
    let mut changed = false;
    let (ui_sec, probe_sec) = match cfg_path {
        Some(p) => (
            try_load_config_section::<SupervisedUiAuthSection>(p, "ui")?,
            try_load_config_section::<OptionalStoreHttpProbeSection>(p, "store.http")?,
        ),
        None => (
            SupervisedUiAuthSection::default(),
            OptionalStoreHttpProbeSection::default(),
        ),
    };
    if http_cfg.public_url.trim().is_empty()
        && has_non_loopback_public_url(ui_sec.public_url.as_deref())
    {
        if let Some(pu) = non_empty_trimmed(ui_sec.public_url.as_deref()) {
            http_cfg.public_url = pu.to_string();
            changed = true;
        }
    }
    if probe_sec.enable_tailscale_probe.is_none() && !http_cfg.enable_tailscale_probe {
        http_cfg.enable_tailscale_probe = true;
        changed = true;
    }
    if changed {
        *http_cfg = http_cfg.clone().validated()?;
    }
    Ok(())
}

/// Configured `[store.http.auth.tailscale]` Unix-socket listener settings for
/// Mode A zero-port `tailscale serve` ingress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisedTailscaleServe {
    pub serve_socket: PathBuf,
    pub expected_daemon_uid: u32,
}

/// Validated runtime wiring for a supervised `imp ui` process serving
/// `tailscale serve` on `serve_socket` and bridging verified requests to
/// `imp state`'s internal Unix socket.
#[derive(Clone)]
pub struct SupervisedTailscaleUiBridge {
    pub serve_socket: PathBuf,
    pub expected_daemon_uid: u32,
    pub store_id: String,
    pub store_socket: PathBuf,
    bridge_token: Zeroizing<String>,
}

impl SupervisedTailscaleUiBridge {
    pub fn bridge_token(&self) -> &str {
        self.bridge_token.as_str()
    }
}

impl fmt::Debug for SupervisedTailscaleUiBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SupervisedTailscaleUiBridge")
            .field("serve_socket", &self.serve_socket)
            .field("expected_daemon_uid", &self.expected_daemon_uid)
            .field("store_id", &self.store_id)
            .field("store_socket", &self.store_socket)
            .field("bridge_token", &REDACTED)
            .finish()
    }
}

/// Resolved auth posture for an `imp up`-supervised triad.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisedAuthMode {
    /// Whether `imp ui` may inject the supervisor's persistent loopback owner
    /// bearer on verified direct same-origin loopback requests (never on
    /// non-loopback peers or forwarded requests).
    pub allow_auto_bearer: bool,
    /// Whether `[ui].allow_remote = true` was explicitly configured (permitting
    /// peers outside same-network LAN and Tailscale, still gated by `device_auth`).
    pub allow_remote: bool,
    /// Persistent `DeviceAuthStore` directory when `[ui].device_auth = true`.
    pub device_auth_dir: Option<PathBuf>,
    /// Configured `[ui].trusted_proxies` (honored for forwarded `Origin` / `X-Forwarded-*` /
    /// `; Secure` handling; forwarded requests never receive loopback-only `auto_bearer`).
    pub trusted_proxies: Vec<String>,
    /// Lowercased `[store.http.auth.proxy].header` when proxy identity auth is enabled.
    pub proxy_auth_header: Option<String>,
    /// Configured `[store.http.auth.tailscale]` Unix socket when `identity_auth = true`
    /// and `serve_socket` is non-empty.
    pub tailscale_serve: Option<SupervisedTailscaleServe>,
    /// Configured `[store.http].trusted_proxies` used to keep `Origin` rewriting
    /// aligned with whether upstream `imp state` honors `X-Forwarded-{Proto,Host}`.
    pub(crate) store_trusted_proxies: Vec<IpCidr>,
}

/// Resolves whether an `imp up` triad may use direct, unforwarded, same-origin
/// loopback `auto_bearer` injection, failing closed on explicit `allow_remote`,
/// env UI auth tokens, standalone config `auth_token` without explicit
/// `device_auth = true`, proxy/remote `public_url` without `device_auth`,
/// external Store auth, or multi-user tenancy.
pub fn resolve_supervised_auth_mode(
    config_path: Option<&Path>,
    default_config_dir: &Path,
) -> Result<SupervisedAuthMode, String> {
    // The `imp` binary's UI bridge also checks `impromptu_ui::resolve_ui_auth_token`
    // (covering the UI-owned env alias) and passes `has_env_ui_token` into
    // `resolve_supervised_static_ui_policy`.
    let env_has_ui_token = read_non_empty_env("IMP_UI_AUTH_TOKEN").is_some();
    resolve_supervised_auth_mode_with_env(config_path, default_config_dir, env_has_ui_token)
}

fn is_rbac_config_shared(config_path: Option<&Path>) -> Result<bool, String> {
    Ok(impromptu_services::Rbac::from_config_path(config_path)?
        .config
        .roster
        .as_ref()
        .is_some_and(impromptu_services::StoreRoster::is_shared))
}

/// Returns the single configured `human:<id>` owner from `[plugins.rbac.roster]`
/// when the roster is solo (`S = 1`), otherwise [`DEFAULT_HUMAN_PRINCIPAL`].
pub(crate) fn configured_solo_owner_or_default(
    config_path: Option<&Path>,
) -> Result<String, String> {
    let rbac = impromptu_services::Rbac::from_config_path(config_path)?;
    if let Some(ref roster) = rbac.config.roster {
        if !roster.is_shared() && roster.owners.len() == 1 {
            if let Some(owner) = roster.owners.iter().next() {
                let trimmed = owner.trim();
                if impromptu_core::state::is_human_principal(trimmed)
                    && impromptu_core::state::validate_id("owner", trimmed).is_ok()
                    && !(trimmed.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                        && trimmed != DEFAULT_HUMAN_PRINCIPAL)
                {
                    return Ok(trimmed.to_string());
                }
            }
        }
    }
    Ok(DEFAULT_HUMAN_PRINCIPAL.to_string())
}

/// Returns `Some(owner)` iff `config_path` permits bootstrapping a solo (`S = 1`)
/// `Owner` onto a brand-new local Store (no `allow_remote`, no external auth, no
/// shared or explicitly-empty `[plugins.rbac.roster]`).
pub(crate) fn fresh_local_solo_bootstrap_owner(
    config_path: Option<&Path>,
) -> Result<Option<String>, String> {
    let (ui_sec, http_cfg) = match config_path {
        Some(p) if p.exists() => (
            try_load_config_section::<SupervisedUiAuthSection>(p, "ui")?,
            try_load_config_section::<StoreHttpConfig>(p, "store.http")?,
        ),
        _ => (SupervisedUiAuthSection::default(), StoreHttpConfig::default()),
    };
    let any_external_auth = http_cfg.auth.oidc.enabled
        || http_cfg.auth.proxy.enabled
        || http_cfg.auth.tailscale.identity_auth;
    if ui_sec.allow_remote.unwrap_or(false) || any_external_auth {
        return Ok(None);
    }
    let rbac = impromptu_services::Rbac::from_config_path(config_path)?;
    if let Some(ref roster) = rbac.config.roster {
        if roster.is_shared() || roster.owners.is_empty() {
            return Ok(None);
        }
    }
    configured_solo_owner_or_default(config_path).map(Some)
}

pub(crate) fn resolve_supervised_auth_mode_with_env(
    config_path: Option<&Path>,
    default_config_dir: &Path,
    env_has_ui_token: bool,
) -> Result<SupervisedAuthMode, String> {
    let (ui_sec, http_cfg) = match config_path {
        Some(p) => (
            try_load_config_section::<SupervisedUiAuthSection>(p, "ui")?,
            try_load_config_section::<StoreHttpConfig>(p, "store.http")?,
        ),
        None => (SupervisedUiAuthSection::default(), StoreHttpConfig::default()),
    };
    let allow_unauthenticated = ui_sec.allow_unauthenticated.unwrap_or(false);
    let device_auth = ui_sec.device_auth.unwrap_or(!allow_unauthenticated);
    let explicit_device_auth = ui_sec.device_auth == Some(true);
    let allow_remote = ui_sec.allow_remote.unwrap_or(false);
    let has_config_auth_token = non_empty_trimmed(ui_sec.auth_token.as_deref()).is_some();
    let has_trusted_proxies = !ui_sec.trusted_proxies.is_empty();
    let has_remote_public_url = has_non_loopback_public_url(ui_sec.public_url.as_deref());
    let any_external_auth = http_cfg.auth.oidc.enabled
        || http_cfg.auth.proxy.enabled
        || http_cfg.auth.tailscale.identity_auth;
    let proxy_auth_header = http_cfg
        .auth
        .proxy
        .enabled
        .then(|| http_cfg.auth.proxy.header.trim().to_ascii_lowercase());
    let server_shared = is_rbac_config_shared(config_path)?;
    let device_auth_dir = if device_auth {
        let dir = non_empty_trimmed(ui_sec.auth_dir.as_deref())
            .and_then(impromptu_core::config::resolve_path)
            .unwrap_or_else(|| default_config_dir.join("auth"));
        Some(dir)
    } else {
        None
    };
    // `device_auth` defaults to `true` so `DeviceAuthStore` is mounted for `imp pair` out of
    // the box, and `imp up` (via `setup_tailscale` / `converge_ui_pairing_config`) also writes
    // `device_auth = true`, `trusted_proxies = ["127.0.0.1/32", "::1/128"]`, a non-loopback
    // `public_url`, and a fallback `auth_token` (consumed only by standalone colocated `imp ui`;
    // supervised `imp state` uses `run/store_auth.toml` + `DeviceAuthStore`). Keep seamless
    // `auto_bearer` strictly for direct, unforwarded, same-origin loopback requests in single-user
    // `imp up` when `device_auth` gates remote/forwarded traffic; fail closed on explicit
    // `allow_remote`, env UI token, standalone config `auth_token` without explicit
    // `device_auth = true`, proxy/remote `public_url` without `device_auth`, external auth,
    // or multi-user tenancy.
    let config_token_blocks_loopback = has_config_auth_token && !explicit_device_auth;
    let remote_or_proxy_without_device_auth =
        (has_trusted_proxies || has_remote_public_url) && !device_auth;
    let allow_auto_bearer = !allow_remote
        && !env_has_ui_token
        && !config_token_blocks_loopback
        && !remote_or_proxy_without_device_auth
        && !any_external_auth
        && !server_shared;
    let tailscale_serve = if http_cfg.auth.tailscale.identity_auth {
        non_empty_trimmed(Some(&http_cfg.auth.tailscale.serve_socket)).map(|sock| {
            SupervisedTailscaleServe {
                serve_socket: PathBuf::from(sock),
                expected_daemon_uid: http_cfg.auth.tailscale.expected_daemon_uid.unwrap_or(0),
            }
        })
    } else {
        None
    };
    Ok(SupervisedAuthMode {
        allow_auto_bearer,
        allow_remote,
        device_auth_dir,
        trusted_proxies: ui_sec.trusted_proxies,
        proxy_auth_header,
        tailscale_serve,
        store_trusted_proxies: http_cfg.trusted_proxies,
    })
}

/// Resolves effective `[ui].device_auth` for colocated `imp ui`.
///
/// Defaults to `true` on single-user loopback (unless `--no-auth` /
/// `[ui].allow_unauthenticated` is set) so `imp pair` works out of the box,
/// while leaving omitted `device_auth` as `false` for remote binds and
/// multi-user stores so those still require explicit operator auth config.
pub fn resolve_colocated_device_auth(
    explicit: Option<bool>,
    allow_unauthenticated: bool,
    allow_remote: bool,
    bind_host: &str,
    config_path: Option<&Path>,
) -> Result<bool, String> {
    if let Some(v) = explicit {
        return Ok(v);
    }
    if allow_unauthenticated || allow_remote || !is_loopback_host(bind_host.trim()) {
        return Ok(false);
    }
    Ok(!is_rbac_config_shared(config_path)?)
}

/// Builds a [`ColocatedProxyPolicy`] for a static `imp ui` process spawned by
/// `imp up` (gated by `IMP_SUPERVISOR_LOOPBACK_PROXY` / `IMP_SUPERVISOR_OWNER_TOKEN`).
/// Returns `Ok(None)` for standalone static `imp ui` invocations.
pub fn resolve_supervised_static_ui_policy(
    plan: &StaticUiServePlan,
    addrs: &[SocketAddr],
    config_path: Option<&Path>,
    has_env_ui_token: bool,
) -> Result<Option<ColocatedProxyPolicy>, String> {
    let proxy_flag = read_non_empty_env(crate::supervise::ENV_SUPERVISOR_LOOPBACK_PROXY)
        .is_some_and(|v| v.as_str() == "1");
    let owner_token = read_non_empty_env(crate::supervise::ENV_SUPERVISOR_OWNER_TOKEN);
    resolve_supervised_static_ui_policy_with_inputs(
        plan,
        addrs,
        config_path,
        proxy_flag,
        owner_token,
        has_env_ui_token,
    )
}

pub(crate) fn resolve_supervised_static_ui_policy_with_inputs(
    plan: &StaticUiServePlan,
    addrs: &[SocketAddr],
    config_path: Option<&Path>,
    proxy_flag: bool,
    owner_token: Option<Zeroizing<String>>,
    has_env_ui_token: bool,
) -> Result<Option<ColocatedProxyPolicy>, String> {
    if !proxy_flag && owner_token.is_none() {
        return Ok(None);
    }
    let addrs_all_loopback =
        !addrs.is_empty() && addrs.iter().all(|a| a.ip().to_canonical().is_loopback());
    let all_loopback = !plan.allow_remote && addrs_all_loopback;
    if !all_loopback && (!proxy_flag || !plan.allow_remote) {
        if owner_token.is_some() || !addrs_all_loopback {
            return Err(format!(
                "refusing {} on non-loopback or --allow-remote static imp ui without supervised proxy flag and --allow-remote",
                crate::supervise::ENV_SUPERVISOR_OWNER_TOKEN
            ));
        }
        return Ok(None);
    }
    let target_id = plan.default_store.as_deref().unwrap_or("primary");
    let Some(target) = plan.stores.iter().find(|s| s.id == target_id && s.same_origin_proxy) else {
        if owner_token.is_some() {
            return Err(format!(
                "{} requires a same-origin-proxied store '{target_id}'",
                crate::supervise::ENV_SUPERVISOR_OWNER_TOKEN
            ));
        }
        return Ok(None);
    };
    let cfg_path = effective_http_config_path(config_path)?
        .or_else(|| impromptu_core::config::resolve_config_path(None));
    let default_cfg_dir = cfg_path
        .as_deref()
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| {
            crate::runtime::default_config_path()
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
        })
        .unwrap_or_else(|| PathBuf::from(".config/impromptu"));
    let mode = resolve_supervised_auth_mode(cfg_path.as_deref(), &default_cfg_dir)?;
    if !all_loopback && mode.device_auth_dir.is_none() {
        return Err(
            "refusing non-loopback or --allow-remote supervised static imp ui without [ui].device_auth = true"
                .to_string(),
        );
    }
    let origin_scope = if all_loopback {
        ProxyOriginScope::LoopbackOnly
    } else if mode.allow_remote {
        ProxyOriginScope::AnyRemote
    } else {
        ProxyOriginScope::LocalAndTailscale
    };
    let auto_bearer =
        if mode.allow_auto_bearer && !has_env_ui_token { owner_token } else { None };
    let upstream_trusts_loopback =
        cidrs_trust_loopback_upstream(&mode.store_trusted_proxies, &target.url);
    let policy = ColocatedProxyPolicy::for_supervised_store(
        &target.id,
        &target.url,
        auto_bearer,
        &mode.trusted_proxies,
        mode.proxy_auth_header,
        origin_scope,
        upstream_trusts_loopback,
    )?;
    Ok(Some(policy))
}

fn cidrs_trust_loopback_upstream(cidrs: &[IpCidr], upstream_url: &str) -> bool {
    let Some((_, host)) = normalize_http_origin(upstream_url.trim().trim_end_matches('/')) else {
        return false;
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        let canon = ip.to_canonical();
        return canon.is_loopback() && cidrs.iter().any(|c| c.contains(ip) || c.contains(canon));
    }
    if !is_loopback_host(&host) {
        return false;
    }
    let v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
    cidrs.iter().any(|c| c.contains(v4)) && cidrs.iter().any(|c| c.contains(v6))
}

/// Resolves the Mode A Tailscale Serve Unix-socket listener and internal Store
/// bridge for a supervised static `imp ui` process. Returns `Ok(None)` for
/// standalone static `imp ui` or when `store.http.auth.tailscale.identity_auth`
/// is disabled.
pub fn resolve_supervised_tailscale_ui_bridge(
    plan: &StaticUiServePlan,
    config_path: Option<&Path>,
) -> Result<Option<SupervisedTailscaleUiBridge>, String> {
    let proxy_flag = read_non_empty_env(crate::supervise::ENV_SUPERVISOR_LOOPBACK_PROXY)
        .is_some_and(|v| v.as_str() == "1");
    if !proxy_flag {
        return Ok(None);
    }
    let cfg_path = effective_http_config_path(config_path)?
        .or_else(|| impromptu_core::config::resolve_config_path(None));
    let Some(cfg_p) = cfg_path.as_deref() else {
        return Ok(None);
    };
    let http_cfg = try_load_config_section::<StoreHttpConfig>(cfg_p, "store.http")?;
    let ts_cfg = &http_cfg.auth.tailscale;
    if !ts_cfg.identity_auth {
        return Ok(None);
    }
    let serve_socket = non_empty_trimmed(Some(&ts_cfg.serve_socket))
        .ok_or_else(|| "store.http.auth.tailscale.identity_auth requires non-empty serve_socket".to_string())?;
    let store_socket = read_non_empty_env(crate::supervise::ENV_SUPERVISOR_TS_STORE_SOCK)
        .ok_or_else(|| {
            format!(
                "supervised Tailscale identity_auth requires {}",
                crate::supervise::ENV_SUPERVISOR_TS_STORE_SOCK
            )
        })?;
    let bridge_token = read_non_empty_env(crate::supervise::ENV_SUPERVISOR_TS_BRIDGE_TOKEN)
        .ok_or_else(|| {
            format!(
                "supervised Tailscale identity_auth requires {}",
                crate::supervise::ENV_SUPERVISOR_TS_BRIDGE_TOKEN
            )
        })?;
    if bridge_token.len() < MIN_TAILSCALE_BRIDGE_TOKEN_BYTES {
        return Err(format!(
            "{} must be at least {MIN_TAILSCALE_BRIDGE_TOKEN_BYTES} bytes",
            crate::supervise::ENV_SUPERVISOR_TS_BRIDGE_TOKEN
        ));
    }
    let target_id = plan.default_store.as_deref().unwrap_or("primary");
    if !plan.stores.iter().any(|s| s.id == target_id && s.same_origin_proxy) {
        return Err(format!(
            "supervised Tailscale identity_auth requires a same-origin-proxied store '{target_id}'"
        ));
    }
    let serve_path = PathBuf::from(serve_socket);
    let store_path = PathBuf::from(store_socket.as_str());
    if serve_path == store_path {
        return Err(format!(
            "store.http.auth.tailscale.serve_socket '{}' must not collide with internal bridge socket",
            serve_path.display()
        ));
    }
    Ok(Some(SupervisedTailscaleUiBridge {
        serve_socket: serve_path,
        expected_daemon_uid: ts_cfg.expected_daemon_uid.unwrap_or(0),
        store_id: target_id.to_string(),
        store_socket: store_path,
        bridge_token,
    }))
}

impl ColocatedProxyPolicy {
    /// Constructs a loopback-only proxy policy for a single `imp up`-supervised
    /// `/stores/<store_id>/*` upstream. When `auto_bearer` is `Some`,
    /// `trusted_proxies` is forced empty so only direct loopback `peer_ip`,
    /// loopback `Host`, and verified same-origin requests ever receive it.
    pub fn for_supervised_loopback_store(
        store_id: &str,
        upstream_url: &str,
        auto_bearer: Option<Zeroizing<String>>,
        trusted_proxies: &[String],
        proxy_auth_header: Option<String>,
    ) -> Result<Self, String> {
        let effective_proxies = if auto_bearer.is_some() { &[][..] } else { trusted_proxies };
        Self::for_supervised_store(
            store_id,
            upstream_url,
            auto_bearer,
            effective_proxies,
            proxy_auth_header,
            ProxyOriginScope::LoopbackOnly,
            false,
        )
    }

    fn for_supervised_store(
        store_id: &str,
        upstream_url: &str,
        auto_bearer: Option<Zeroizing<String>>,
        trusted_proxies: &[String],
        proxy_auth_header: Option<String>,
        origin_scope: ProxyOriginScope,
        upstream_trusts_loopback_proxy: bool,
    ) -> Result<Self, String> {
        if !is_valid_static_store_id(store_id) {
            return Err(format!("invalid supervised proxy store id '{store_id}'"));
        }
        let trimmed_url = upstream_url.trim().trim_end_matches('/');
        let (upstream_origin, upstream_host) = normalize_http_origin(trimmed_url)
            .ok_or_else(|| format!("invalid supervised proxy upstream URL '{upstream_url}'"))?;
        if !upstream_origin.starts_with("http://") || !is_loopback_host(&upstream_host) {
            return Err(format!(
                "supervised proxy upstream '{upstream_url}' must be a loopback http:// origin"
            ));
        }
        if let Some(ref tok) = auto_bearer {
            BearerToken::new(tok.as_str())
                .map_err(|e| format!("invalid supervised owner bearer token: {e}"))?;
        }
        let mut parsed_proxies = Vec::with_capacity(trusted_proxies.len());
        for raw in trusted_proxies {
            let cidr = IpCidr::from_str(raw)
                .map_err(|e| format!("invalid trusted proxy CIDR '{raw}': {e}"))?;
            parsed_proxies.push(cidr);
        }
        let mut stores = BTreeMap::new();
        stores.insert(
            store_id.to_string(),
            ColocatedProxyStore {
                upstream_origin,
                auto_bearer,
                upstream_loopback_auto_bearer: false,
                pinned_store_uid: None,
                proxy_auth_header,
                upstream_trusts_loopback_proxy,
            },
        );
        Ok(Self(Arc::new(ColocatedProxyPolicyInner {
            base_path: String::new(),
            origin_scope,
            auto_bearer_loopback_only: true,
            trusted_proxies: parsed_proxies,
            default_store: Some(store_id.to_string()),
            stores,
        })))
    }

    /// Returns `true` when this policy trusts `127.0.0.1` or `::1` as a reverse proxy.
    pub fn has_loopback_trusted_proxy(&self) -> bool {
        self.0.trusted_proxies.iter().any(|cidr| {
            cidr.contains(IpAddr::V4(Ipv4Addr::LOCALHOST))
                || cidr.contains(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST))
        })
    }

    /// Returns `true` when `auto_bearer` is restricted strictly to direct,
    /// unforwarded loopback requests and a loopback reverse proxy CIDR is loaded
    /// (so forwarded Tailscale Serve traffic is gated behind `device_auth`).
    pub fn is_loopback_proxy_auth_gated(&self) -> bool {
        self.0.auto_bearer_loopback_only && self.has_loopback_trusted_proxy()
    }

    /// Returns the configured trusted reverse-proxy CIDRs as canonical strings.
    pub fn trusted_proxy_cidrs(&self) -> Vec<String> {
        self.0.trusted_proxies.iter().map(ToString::to_string).collect()
    }

    fn primary_store(&self) -> Option<(&str, &ColocatedProxyStore)> {
        if let Some(ref def) = self.0.default_store {
            if let Some(entry) = self.0.stores.get(def) {
                return Some((def.as_str(), entry));
            }
        }
        if self.0.stores.len() == 1 {
            return self.0.stores.iter().next().map(|(k, v)| (k.as_str(), v));
        }
        self.0.stores.get_key_value("primary").map(|(k, v)| (k.as_str(), v))
    }

    fn match_store<'a>(&'a self, path: &'a str) -> Option<(&'a str, &'a str, &'a ColocatedProxyStore)> {
        let after_base = if self.0.base_path.is_empty() {
            path
        } else {
            let rest = path.strip_prefix(&self.0.base_path)?;
            if !rest.starts_with('/') {
                return None;
            }
            rest
        };
        if after_base == "/api/auth/pair/web" {
            let (store_id, entry) = self.primary_store()?;
            return Some((store_id, "api/auth/pair/web", entry));
        }
        let rest = after_base.strip_prefix("/stores/")?;
        let (store_id, store_rest) = rest.split_once('/').unwrap_or((rest, ""));
        if store_id.is_empty() {
            return None;
        }
        let entry = self.0.stores.get(store_id)?;
        Some((store_id, store_rest, entry))
    }

    /// Evaluates an incoming request against this policy.
    ///
    /// In `LocalAndTailscale` mode (default `imp up` without explicit
    /// `[ui].allow_remote = true`), untrusted public-IP or missing-peer requests
    /// are rejected `403` on all paths. Otherwise non-`/stores/` paths (except
    /// the root `/api/auth/pair/web` alias) and external (non-colocated) proxy
    /// store IDs return a no-op [`ColocatedProxyAction`].
    pub fn evaluate(
        &self,
        req: &ColocatedProxyReq<'_>,
    ) -> Result<ColocatedProxyAction, ColocatedProxyReject> {
        self.evaluate_inner(req, false)
    }

    /// Evaluates an incoming request accepted on an `SO_PEERCRED`-verified
    /// [`TailscaleServeUnixListener`]. Rejects `Tailscale-Funnel-Request` on all
    /// paths, treats the connection as a trusted HTTPS reverse proxy, never
    /// injects loopback `auto_bearer`, and preserves verified same-origin
    /// `Origin` headers for the Unix-bridged upstream Store.
    pub fn evaluate_tailscale_unix(
        &self,
        req: &ColocatedProxyReq<'_>,
    ) -> Result<ColocatedProxyAction, ColocatedProxyReject> {
        self.evaluate_inner(req, true)
    }

    fn evaluate_inner(
        &self,
        req: &ColocatedProxyReq<'_>,
        is_tailscale_unix: bool,
    ) -> Result<ColocatedProxyAction, ColocatedProxyReject> {
        let single_exact_https = req.x_forwarded_protos.len() == 1
            && req.x_forwarded_protos[0].is_some_and(|s| s.trim().eq_ignore_ascii_case("https"));
        if is_tailscale_unix {
            if req.has_tailscale_funnel {
                return Err(ColocatedProxyReject::Forbidden(
                    "Tailscale Funnel requests are not accepted",
                ));
            }
            if !req.x_forwarded_protos.is_empty() && !single_exact_https {
                return Err(ColocatedProxyReject::Forbidden(
                    "Tailscale Serve Unix socket requires HTTPS",
                ));
            }
        }
        let trusted_proxy = is_tailscale_unix
            || req.peer_ip.is_some_and(|ip| {
                let canon = ip.to_canonical();
                self.0.trusted_proxies.iter().any(|c| c.contains(ip) || c.contains(canon))
            });
        if self.0.origin_scope == ProxyOriginScope::LocalAndTailscale
            && !trusted_proxy
            && !req.peer_ip.is_some_and(is_local_or_tailscale_ip)
        {
            return Err(ColocatedProxyReject::Forbidden(
                "remote access restricted to local network and Tailscale",
            ));
        }
        let Some((store_id, store_rest, entry)) = self.match_store(req.path) else {
            return Ok(ColocatedProxyAction::default());
        };
        for val in req.connections {
            let Some(raw) = val else {
                return Err(ColocatedProxyReject::BadRequest("invalid Connection header"));
            };
            for tok in raw.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                if is_forbidden_connection_token(tok) {
                    return Err(ColocatedProxyReject::BadRequest(
                        "forbidden Connection header token",
                    ));
                }
            }
        }
        let proto_res = if is_tailscale_unix {
            Ok(true)
        } else {
            resolve_forwarded_proto(req.x_forwarded_protos, trusted_proxy)
        };
        let is_https = proto_res.unwrap_or(false);
        let expected = match proto_res {
            Ok(https) => resolve_effective_origin(req, trusted_proxy, https),
            Err(_) => None,
        };
        let is_forwarded = is_tailscale_unix
            || req.has_any_forwarded_header
            || !req.x_forwarded_hosts.is_empty()
            || !req.x_forwarded_protos.is_empty();
        let peer_is_loopback = !is_tailscale_unix && req.peer_ip.is_some_and(is_loopback_ip);
        let is_direct_loopback = peer_is_loopback
            && expected.as_ref().is_some_and(|(_, h)| is_loopback_host(h))
            && !(trusted_proxy && is_forwarded);
        // Direct unforwarded cleartext LAN HTTP must omit `; Secure` so iOS WKWebView
        // (`SessionCookie.parse`) and mobile Safari/Chrome store session/device cookies.
        // HTTPS, forwarded, Tailscale, and public hosts always enforce `; Secure`.
        let is_direct_lan = !is_forwarded
            && req.peer_ip.is_some_and(is_local_cleartext_ip)
            && expected.as_ref().is_some_and(|(_, h)| is_lan_cleartext_host(h));
        let force_secure_cookie = is_https || (!is_direct_loopback && !is_direct_lan);

        let inject_store_uid = if let Some(ref pin) = entry.pinned_store_uid {
            match single_optional_header(req.store_uid_headers) {
                Ok(None) => Some(pin.clone()),
                Ok(Some(got)) if got == pin => None,
                _ => return Err(ColocatedProxyReject::Forbidden("store_uid mismatch")),
            }
        } else {
            None
        };

        let has_definite_explicit_cred =
            req.has_authorization || has_valid_nonempty_auth_cookie(req.cookies);
        let strip_headers = if trusted_proxy {
            Vec::new()
        } else {
            build_untrusted_strip_headers(
                entry.proxy_auth_header.as_deref(),
                has_definite_explicit_cred,
            )
        };

        // Never inject an ephemeral token or rewrite Origin on OPTIONS (including CORS preflight),
        // and reject a spoofed Origin matching the internal loopback upstream.
        if req.method.eq_ignore_ascii_case("OPTIONS") {
            let matches_expected =
                expected.as_ref().is_some_and(|(exp, _)| exp == &entry.upstream_origin);
            if !matches_expected && origins_match_upstream(req.origins, &entry.upstream_origin) {
                return Err(ColocatedProxyReject::Forbidden("cross-origin request rejected"));
            }
            return Ok(ColocatedProxyAction {
                inject_bearer: None,
                rewrite_origin: None,
                inject_store_uid,
                strip_headers,
                force_secure_cookie,
                auth_rewrite: None,
            });
        }

        let has_auth_cookie = has_auth_cookie_header(req.cookies);
        let has_any_cookie = has_any_cookie_header(req.cookies);
        let has_explicit_cred = req.has_authorization || has_auth_cookie;
        let host_is_local_non_loopback = self.0.origin_scope == ProxyOriginScope::LocalAndTailscale
            && expected.as_ref().is_some_and(|(_, h)| {
                use crate::cli::pair::{classify_pair_host, PairHostKind};
                matches!(classify_pair_host(h), PairHostKind::Lan | PairHostKind::Tailscale)
            });
        let is_public_pair_exchange =
            matches!(store_rest, "api/auth/pair/web" | "api/auth/pair/exchange");
        let auto_bearer_eligible = if self.0.auto_bearer_loopback_only {
            // Forwarded requests from a trusted loopback proxy (e.g. Tailscale Serve)
            // bypass `auto_bearer` completely and fall through to standard `device_auth`
            // + same-origin `Origin` rewriting below. Unforwarded (or untrusted-proxy)
            // unknown Hosts still enter `verify_same_origin(..., LoopbackOnly, false, ...)`
            // so DNS-rebinding attempts fail 403, while `can_inject` requires `!is_forwarded`.
            let forwarded_via_trusted_proxy = is_forwarded && trusted_proxy;
            peer_is_loopback
                && !forwarded_via_trusted_proxy
                && !host_is_local_non_loopback
                && !is_public_pair_exchange
        } else {
            true
        };
        let wants_auto_bearer = !has_explicit_cred
            && !req.has_access_control_request_method
            && !req.has_tailscale_funnel
            && auto_bearer_eligible
            && (entry.auto_bearer.is_some() || entry.upstream_loopback_auto_bearer);
        let is_safe_method =
            req.method.eq_ignore_ascii_case("GET") || req.method.eq_ignore_ascii_case("HEAD");
        let trusted_proxy_auth =
            is_tailscale_unix || (trusted_proxy && entry.proxy_auth_header.is_some());
        let is_primary = self.primary_store().is_some_and(|(id, _)| id == store_id);
        let preserve_forwarded_origin = (is_tailscale_unix && is_primary)
            || (trusted_proxy
                && peer_is_loopback
                && single_exact_https
                && entry.upstream_trusts_loopback_proxy);

        let mut inject_bearer = None;
        let mut rewrite_origin = None;
        if wants_auto_bearer {
            proto_res?;
            let (bearer_scope, bearer_trusted_proxy) = if self.0.auto_bearer_loopback_only {
                (ProxyOriginScope::LoopbackOnly, false)
            } else {
                (self.0.origin_scope, trusted_proxy)
            };
            let had_origin = verify_same_origin(
                req,
                expected.as_ref(),
                bearer_scope,
                bearer_trusted_proxy,
                !is_safe_method,
            )?;
            let can_inject = if self.0.auto_bearer_loopback_only {
                peer_is_loopback
                    && !is_forwarded
                    && !is_https
                    && expected.as_ref().is_some_and(|(_, h)| is_loopback_host(h))
            } else {
                // Keep standalone colocated policy keyed on `has_any_forwarded_header`:
                // live middleware folds `x-forwarded-{host,proto}` into it, while
                // standalone adapters may clear it on a validated re-evaluation view
                // that retains `x_forwarded_hosts`/`x_forwarded_protos`.
                !is_tailscale_unix && (!req.has_any_forwarded_header || trusted_proxy)
            };
            if can_inject {
                inject_bearer = entry.auto_bearer.clone();
            }
            if had_origin && !preserve_forwarded_origin {
                rewrite_origin = Some(entry.upstream_origin.clone());
            }
        } else if (has_any_cookie || trusted_proxy_auth) && !req.has_authorization && !is_safe_method
        {
            proto_res?;
            let had_origin = verify_same_origin(
                req,
                expected.as_ref(),
                self.0.origin_scope,
                trusted_proxy,
                true,
            )?;
            if had_origin && !preserve_forwarded_origin {
                rewrite_origin = Some(entry.upstream_origin.clone());
            }
        } else if !is_safe_method && !req.has_authorization {
            // Cookieless same-origin POSTs (e.g. `/api/auth/pair/web`) need `Origin`
            // rewritten to match the loopback upstream `Host` after strict validation,
            // unless `StaticUiHost` forwards `X-Forwarded-{Proto,Host}` to an upstream
            // that trusts the loopback proxy hop.
            let same_origin = proto_res.and_then(|_| {
                verify_same_origin(
                    req,
                    expected.as_ref(),
                    self.0.origin_scope,
                    trusted_proxy,
                    false,
                )
            });
            if matches!(same_origin, Ok(true)) {
                if !preserve_forwarded_origin {
                    rewrite_origin = Some(entry.upstream_origin.clone());
                }
            } else if origins_match_upstream(req.origins, &entry.upstream_origin) {
                return Err(ColocatedProxyReject::Forbidden("cross-origin request rejected"));
            }
        }

        let rewrite_kind = if req.method.eq_ignore_ascii_case("POST")
            && store_rest == "api/auth/pair/start"
        {
            Some(ProxiedAuthRewriteKind::PairStart)
        } else if req.method.eq_ignore_ascii_case("GET")
            && store_rest == "api/auth/remote-access"
        {
            Some(ProxiedAuthRewriteKind::RemoteAccess)
        } else {
            None
        };
        let auth_rewrite = rewrite_kind.map(|kind| ProxiedAuthRewrite {
            kind,
            store_id: store_id.to_string(),
            use_root: self.0.stores.len() == 1
                || self.0.default_store.as_deref() == Some(store_id),
            upstream_origin: entry.upstream_origin.clone(),
            trusted_request_origin: expected
                .as_ref()
                .filter(|(_, h)| !is_loopback_host(h) && (trusted_proxy || !peer_is_loopback))
                .map(|(o, _)| o.clone()),
        });

        Ok(ColocatedProxyAction {
            inject_bearer,
            rewrite_origin,
            inject_store_uid,
            strip_headers,
            force_secure_cookie,
            auth_rewrite,
        })
    }
}

/// Bound UI listener context used to rewrite proxied `/api/auth/pair/start` and
/// `/api/auth/remote-access` responses so the ephemeral internal `imp state`
/// port never leaks.
#[derive(Debug, Clone)]
pub struct ProxiedUiEndpointCtx {
    pub local_addr: SocketAddr,
    pub base_path: String,
    pub config_path: Option<PathBuf>,
    pub loopback_trusted_proxy: bool,
}

impl ProxiedUiEndpointCtx {
    fn loopback_base_url(&self) -> String {
        let host = if self.local_addr.is_ipv6() { "[::1]" } else { "127.0.0.1" };
        format!("http://{host}:{}{}", self.local_addr.port(), self.base_path)
    }

    fn effective_config_path(&self) -> Option<PathBuf> {
        effective_http_config_path(self.config_path.as_deref())
            .ok()
            .flatten()
            .or_else(|| impromptu_core::config::resolve_config_path(None))
    }
}

fn url_matches_upstream_or_loopback(
    raw: &str,
    upstream_origin: &str,
    configured_loopback_url: Option<&str>,
) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw) else {
        return false;
    };
    if parsed.origin().ascii_serialization() == upstream_origin {
        return true;
    }
    if let Some(cfg_lo) = configured_loopback_url {
        let clean = raw.trim_end_matches('/');
        if clean == cfg_lo.trim_end_matches('/') {
            return true;
        }
    }
    false
}

fn pair_offer_needs_rewrite(
    offer: &PairStartOutput,
    upstream_origin: &str,
    configured_loopback_url: Option<&str>,
) -> bool {
    if offer.qr_uri.is_none() && offer.web_pair_url.is_none() {
        return true;
    }
    if let Some(ref qr) = offer.qr_uri {
        if let Ok(parsed) = reqwest::Url::parse(qr) {
            if let Some((_, target)) = parsed.query_pairs().find(|(k, _)| k == "url") {
                if url_matches_upstream_or_loopback(
                    &target,
                    upstream_origin,
                    configured_loopback_url,
                ) {
                    return true;
                }
            }
        }
    }
    if let Some(ref web) = offer.web_pair_url {
        if let Ok(parsed) = reqwest::Url::parse(web) {
            let path = parsed.path().trim_end_matches('/');
            let base_path = path.strip_suffix("/pair").unwrap_or(path);
            let target = format!("{}{base_path}", parsed.origin().ascii_serialization());
            if url_matches_upstream_or_loopback(&target, upstream_origin, configured_loopback_url) {
                return true;
            }
        }
    }
    false
}

fn apply_pair_offer_base_url(
    offer: &mut PairStartOutput,
    reachable_base: &str,
    store_id: &str,
    use_root: bool,
) {
    let clean_base = reachable_base.trim_end_matches('/');
    let store_path = format!("/stores/{store_id}");
    let needs_suffix = !use_root && !clean_base.ends_with(&store_path);
    let native_target = if needs_suffix {
        format!("{clean_base}{store_path}")
    } else {
        clean_base.to_string()
    };
    offer.qr_uri = Some(build_pair_qr_uri(
        &native_target,
        &offer.qr_code,
        &offer.instance_id,
    ));
    offer.web_pair_url = build_web_pair_url(clean_base, &offer.qr_code).map(|u| {
        if needs_suffix {
            format!("{u}&store=%2Fstores%2F{store_id}")
        } else {
            u
        }
    });
}

fn scrub_remote_access_hints(
    hints: &mut [String],
    upstream_origin: &str,
    loopback_ui_url: &str,
    ui_port: u16,
) {
    let upstream_port = reqwest::Url::parse(upstream_origin)
        .ok()
        .and_then(|u| u.port_or_known_default());
    for hint in hints {
        if hint.contains(upstream_origin) {
            *hint = hint.replace(upstream_origin, loopback_ui_url);
        }
        if let Some(up) = upstream_port.filter(|&p| p != ui_port) {
            let old_flag = format!("--port {up}");
            if hint.contains(&old_flag) {
                *hint = hint.replace(&old_flag, &format!("--port {ui_port}"));
            }
        }
    }
}

/// Rewrites a `200 OK` JSON response from a proxied `/api/auth/pair/start` or
/// `/api/auth/remote-access` endpoint after `imp state` has enforced owner auth.
/// Returns `None` when the response already advertises a non-ephemeral URL and
/// should pass through verbatim.
pub async fn rewrite_proxied_auth_response(
    rewrite: &ProxiedAuthRewrite,
    ctx: &ProxiedUiEndpointCtx,
    body: &[u8],
) -> Option<Vec<u8>> {
    use crate::cli::pair::{
        classify_pair_url, read_configured_pair_public_url, resolve_auto_pair_endpoint_for_ui,
        LiveUiEndpoint, PairHostKind,
    };
    let cfg_path = ctx.effective_config_path();
    match rewrite.kind {
        ProxiedAuthRewriteKind::PairStart => {
            let mut offer: PairStartOutput = serde_json::from_slice(body).ok()?;
            let configured_loopback = read_configured_pair_public_url(cfg_path.as_deref())
                .ok()
                .flatten()
                .filter(|u| {
                    classify_pair_url(u).is_some_and(|(_, k)| k == PairHostKind::Loopback)
                });
            if !pair_offer_needs_rewrite(
                &offer,
                &rewrite.upstream_origin,
                configured_loopback.as_deref(),
            ) {
                return None;
            }
            let live_ui = LiveUiEndpoint {
                bind_host: ctx.local_addr.ip().to_string(),
                port: ctx.local_addr.port(),
                base_path: ctx.base_path.clone(),
            };
            let resolved = resolve_auto_pair_endpoint_for_ui(
                cfg_path.as_deref(),
                Some(&live_ui),
                rewrite.trusted_request_origin.as_deref(),
            )
            .await
            .ok()
            .and_then(|(url, _)| url)
            .filter(|u| !url_matches_upstream_or_loopback(u, &rewrite.upstream_origin, None));
            let reachable_base = resolved.unwrap_or_else(|| ctx.loopback_base_url());
            apply_pair_offer_base_url(
                &mut offer,
                &reachable_base,
                &rewrite.store_id,
                rewrite.use_root,
            );
            serde_json::to_vec(&offer).ok()
        }
        ProxiedAuthRewriteKind::RemoteAccess => {
            let mut upstream: RemoteAccessStatus = serde_json::from_slice(body).ok()?;
            let public_url = read_configured_pair_public_url(cfg_path.as_deref())
                .ok()
                .flatten()
                .or_else(|| upstream.public_url.clone())
                .filter(|u| !url_matches_upstream_or_loopback(u, &rewrite.upstream_origin, None));
            let trusted_proxies_configured =
                ctx.loopback_trusted_proxy || upstream.trusted_proxies_configured;
            let ui_port = ctx.local_addr.port();
            let loopback_ui = ctx.loopback_base_url();
            let mut status = match upstream.state {
                RemoteAccessState::NotInstalled
                | RemoteAccessState::DaemonStopped
                | RemoteAccessState::NeedsLogin
                | RemoteAccessState::NeedsMachineAuth => {
                    upstream.public_url = public_url;
                    upstream.trusted_proxies_configured = trusted_proxies_configured;
                    upstream
                }
                RemoteAccessState::Off
                | RemoteAccessState::CertPending
                | RemoteAccessState::Active
                | RemoteAccessState::FunnelWarning => {
                    probe_remote_access(
                        &RemoteAccessProbeOptions {
                            tailscale_bin: None,
                            listen_port: ui_port,
                            base_path: ctx.base_path.clone(),
                            public_url,
                            device_auth: upstream.device_auth,
                            auth_configured: true,
                            trusted_proxies_configured,
                            allow_funnel: upstream.allow_funnel,
                            funnel_allow_paths: upstream.funnel_allow_paths,
                            timeout: MAX_REMOTE_ACCESS_PROBE_TIMEOUT,
                        },
                        None,
                    )
                    .await
                }
            };
            scrub_remote_access_hints(
                &mut status.hints,
                &rewrite.upstream_origin,
                &loopback_ui,
                ui_port,
            );
            serde_json::to_vec(&status).ok()
        }
    }
}

/// Appends `; Secure` to a `Set-Cookie` header value if it does not already carry
/// a `Secure` attribute. Returns `None` when no modification is needed.
pub fn ensure_set_cookie_secure(raw: &str) -> Option<String> {
    let already_secure = raw
        .split(';')
        .skip(1)
        .map(str::trim)
        .any(|attr| attr.split_once('=').map_or(attr, |(k, _)| k).trim().eq_ignore_ascii_case("secure"));
    if already_secure {
        None
    } else {
        Some(format!("{raw}; Secure"))
    }
}

fn validate_colocated_bind_auth(
    opts: &ColocatedStoreHttpOpts<'_>,
) -> Result<Option<Zeroizing<String>>, String> {
    let token = non_empty_trimmed(opts.auth_token).map(|s| Zeroizing::new(s.to_string()));
    if let Some(ref tok) = token {
        if tok.bytes().any(|b| b < 0x20 || b == 0x7f || b == b';') {
            return Err("auth_token must not contain control characters or ';'".into());
        }
        BearerToken::new(tok.as_str()).map_err(|e| format!("invalid auth_token: {e}"))?;
    }
    if opts.allow_unauthenticated && token.is_some() {
        return Err(
            "conflicting auth_token and --no-auth / [ui].allow_unauthenticated; remove auth_token or omit --no-auth"
                .into(),
        );
    }
    if opts.allow_unauthenticated && opts.device_auth {
        return Err(
            "conflicting [ui].device_auth and --no-auth / [ui].allow_unauthenticated; disable device_auth or omit --no-auth"
                .into(),
        );
    }
    if (opts.allow_remote || opts.non_loopback)
        && token.is_none()
        && !opts.device_auth
        && !opts.allow_unauthenticated
    {
        return Err(format!(
            "refusing to bind '{}' with --allow-remote / non-loopback without an auth token or device_auth; pass --auth-token-env <VAR>, set IMP_UI_TOKEN / IMP_UI_AUTH_TOKEN, set [ui].auth_token or [ui].device_auth = true in config, or pass --no-auth / set [ui].allow_unauthenticated = true",
            opts.bind_host.trim()
        ));
    }
    Ok(token)
}

pub(crate) fn is_postgres_backend_kind(kind: &StoreBackendKind) -> bool {
    let s = kind.as_str();
    s.eq_ignore_ascii_case(POSTGRES_BACKEND_NAME)
        || POSTGRES_ALIASES.iter().any(|a| s.eq_ignore_ascii_case(a))
}

fn validate_colocated_attachment_uid(
    alias: &str,
    uid: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(raw) = non_empty_trimmed(uid) else {
        return Ok(None);
    };
    if !is_valid_store_uid(raw) {
        let scrubbed = redact_uri_passwords_in_text(raw);
        return Err(format!(
            "store attachment '{alias}' has invalid store_uid '{scrubbed}' (expected 32 lowercase hex chars)"
        ));
    }
    Ok(Some(raw.to_string()))
}

fn spec_from_raw_target(
    id: String,
    raw: &str,
    from_cli: bool,
    read_only: bool,
    pinned_store_uid: Option<String>,
    scope: Option<String>,
) -> Result<ColocatedStoreSpec, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("store '{id}' target must not be empty"));
    }
    let pinned_store_uid = validate_colocated_attachment_uid(&id, pinned_store_uid.as_deref())?;
    if is_memory_target(trimmed) {
        return Ok(ColocatedStoreSpec {
            id,
            cli_store_path: Some(PathBuf::from(trimmed)),
            config_target: None,
            backend_override: Some("memory".to_string()),
            scope: None,
            display_path: Some(PathBuf::from(trimmed)),
            read_only,
            pinned_store_uid,
        });
    }
    if is_remote_store_target(trimmed) && !trimmed.starts_with("sqlite://") {
        if from_cli {
            validate_argv_url_no_password("--state", trimmed, DB_URL_ENV_HINT)?;
            return Ok(ColocatedStoreSpec {
                id,
                cli_store_path: Some(PathBuf::from(trimmed)),
                config_target: None,
                backend_override: None,
                scope,
                display_path: Some(PathBuf::from(trimmed)),
                read_only,
                pinned_store_uid,
            });
        }
        let backend_override = parse_store_uri_scheme(trimmed).map(|(s, _)| s.to_string());
        return Ok(ColocatedStoreSpec {
            id,
            cli_store_path: None,
            config_target: Some(Zeroizing::new(trimmed.to_string())),
            backend_override,
            scope,
            display_path: Some(PathBuf::from(trimmed)),
            read_only,
            pinned_store_uid,
        });
    }
    let resolved = resolve_store_db_path(Some(trimmed));
    Ok(ColocatedStoreSpec {
        id,
        cli_store_path: Some(resolved.clone()),
        config_target: None,
        backend_override: Some("sqlite".to_string()),
        scope: None,
        display_path: Some(resolved),
        read_only,
        pinned_store_uid,
    })
}

fn canonical_target_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if is_memory_target(trimmed) || (is_remote_store_target(trimmed) && !trimmed.starts_with("sqlite://")) {
        canonical_store_path_str(Path::new(trimmed))
    } else {
        canonical_store_path_str(&resolve_store_db_path(Some(trimmed)))
    }
}

fn resolve_colocated_store_specs(
    opts: &ColocatedStoreHttpOpts<'_>,
    cfg_path: Option<&Path>,
) -> Result<(Vec<ColocatedStoreSpec>, String, Option<PathBuf>), String> {
    let sc = match cfg_path {
        Some(p) => StoreConfig::load_from_path(Some(p))?,
        None => StoreConfig::default(),
    };
    let cfg_backend = match cfg_path {
        Some(p) => CoreStoreSection::load_from_path(Some(p))?.resolve_backend()?,
        None => StoreBackendKind::Sqlite,
    };
    let resolved_primary = cfg_path.and_then(|_| sc.resolve_primary_target(None).ok());
    let primary_scope = resolved_primary.as_ref().and_then(|r| r.scope.clone());
    let primary_cfg_key = resolved_primary
        .as_ref()
        .and_then(|r| non_empty_trimmed(r.target.as_deref()))
        .map(canonical_target_key);
    let mut synthesized_env_primary = false;
    let effective_sock = non_empty_socket_path(opts.store_socket)
        .or_else(|| read_non_empty_env(STORE_SOCKET_ENV).map(|s| PathBuf::from(s.as_str())));
    let socket_backend_env = read_non_empty_env(STORE_SOCKET_BACKEND_ENV);
    let has_matching_primary_socket = matching_colocated_store_socket(
        true,
        &cfg_backend,
        effective_sock.as_deref(),
        socket_backend_env.as_deref().map(String::as_str),
    )
    .is_some();
    let atts = if cfg_path.is_some() {
        match sc.effective_attachments() {
            Ok(list) => list,
            Err(_)
                if resolved_primary.is_none()
                    && (opts.store.is_some()
                        || (cfg_backend != StoreBackendKind::Sqlite
                            && (has_matching_primary_socket
                                || read_non_empty_env(ENV_IMP_DATABASE_URL).is_some()
                                || read_non_empty_env("DATABASE_URL").is_some()))) =>
            {
                synthesized_env_primary = opts.store.is_none();
                let mut validated = Vec::with_capacity(sc.attachments.len());
                for raw in &sc.attachments {
                    let mut att = raw.clone();
                    att.alias = validate_identifier("store alias", &att.alias)
                        .map_err(|e| redact_uri_passwords_in_text(&e.to_string()))?;
                    att.store_uid =
                        validate_colocated_attachment_uid(&att.alias, att.store_uid.as_deref())?;
                    let valid_target = non_empty_trimmed(att.path.as_deref()).is_some_and(|p| {
                        is_memory_target(p)
                            || is_remote_store_target(p)
                            || impromptu_core::config::resolve_path(p).is_some()
                    });
                    if !valid_target {
                        return Err(format!(
                            "store attachment '{}' requires a valid path",
                            att.alias
                        ));
                    }
                    validated.push(att);
                }
                validated
            }
            Err(err) => return Err(err),
        }
    } else {
        Vec::new()
    };

    let mut specs = Vec::new();
    let default_store: String;

    if let Some(store_path) = opts.store {
        let raw = store_path.to_string_lossy().trim().to_string();
        if raw.is_empty() {
            return Err("--state must not be empty".into());
        }
        let primary_key = canonical_target_key(&raw);
        let matched = atts.iter().find(|a| {
            non_empty_trimmed(a.path.as_deref())
                .is_some_and(|p| canonical_target_key(p) == primary_key)
        });
        let (primary_id, read_only, pinned_uid) = match matched {
            Some(a) => (
                a.alias.clone(),
                matches!(a.mode, StoreAccessMode::Ro),
                a.store_uid.clone(),
            ),
            None => (DEFAULT_STORE_ALIAS.to_string(), false, None),
        };
        let matched_primary_scope = if primary_cfg_key.as_deref() == Some(primary_key.as_str())
            && !is_postgres_backend_kind(&cfg_backend)
        {
            primary_scope.clone()
        } else {
            None
        };
        specs.push(spec_from_raw_target(
            primary_id.clone(),
            &raw,
            opts.store_from_cli,
            read_only,
            pinned_uid,
            matched_primary_scope,
        )?);
        default_store = primary_id.clone();

        for att in &atts {
            let Some(att_raw) = non_empty_trimmed(att.path.as_deref()) else {
                if att.primary && att.alias.eq_ignore_ascii_case(&primary_id) {
                    continue;
                }
                return Err(format!("store attachment '{}' is missing a path", att.alias));
            };
            if canonical_target_key(att_raw) == primary_key {
                continue;
            }
            if att.primary && att.alias.eq_ignore_ascii_case(&primary_id) {
                continue;
            }
            if att.alias.eq_ignore_ascii_case(&primary_id) {
                return Err(format!("duplicate store alias '{}'", att.alias));
            }
            specs.push(spec_from_raw_target(
                att.alias.clone(),
                att_raw,
                false,
                matches!(att.mode, StoreAccessMode::Ro),
                att.store_uid.clone(),
                None,
            )?);
        }
    } else if !atts.is_empty() {
        if synthesized_env_primary {
            specs.push(ColocatedStoreSpec {
                id: DEFAULT_STORE_ALIAS.to_string(),
                cli_store_path: None,
                config_target: None,
                backend_override: None,
                scope: None,
                display_path: None,
                read_only: false,
                pinned_store_uid: None,
            });
            default_store = atts
                .iter()
                .find(|a| a.primary)
                .map_or_else(|| DEFAULT_STORE_ALIAS.to_string(), |a| a.alias.clone());
        } else {
            let primary_idx = atts.iter().position(|a| a.primary).unwrap_or(0);
            default_store = atts[primary_idx].alias.clone();
        }
        for att in &atts {
            let is_explicit = sc
                .attachments
                .iter()
                .any(|e| e.alias.eq_ignore_ascii_case(&att.alias));
            let read_only = matches!(att.mode, StoreAccessMode::Ro);
            let pinned_uid = att.store_uid.clone();
            if !is_explicit && att.alias.eq_ignore_ascii_case(DEFAULT_STORE_ALIAS) {
                if cfg_backend != StoreBackendKind::Sqlite {
                    let raw_att = non_empty_trimmed(att.path.as_deref());
                    let display_path = raw_att.map(PathBuf::from);
                    // Non-Postgres plugin/OOP openers do not read `[store.<backend>]` inside
                    // `default_store()`, so carry the resolved target URI and `scope`. Keep
                    // `config_target: None` for implicit Postgres primaries so
                    // `PostgresStoreOpener` reads `[store.postgres]` directly (avoiding
                    // `format_store_uri("postgres", "db")` turning a bare db name into
                    // `postgres://db`).
                    let (config_target, scope) = if is_postgres_backend_kind(&cfg_backend) {
                        (None, None)
                    } else {
                        (
                            raw_att.map(|s| Zeroizing::new(s.to_string())),
                            primary_scope.clone(),
                        )
                    };
                    specs.push(ColocatedStoreSpec {
                        id: att.alias.clone(),
                        cli_store_path: None,
                        config_target,
                        backend_override: None,
                        scope,
                        display_path,
                        read_only,
                        pinned_store_uid: pinned_uid,
                    });
                } else if let Some(att_raw) = non_empty_trimmed(att.path.as_deref()) {
                    specs.push(spec_from_raw_target(
                        att.alias.clone(),
                        att_raw,
                        false,
                        read_only,
                        pinned_uid,
                        None,
                    )?);
                } else {
                    let probe = StoreServerCliOpts {
                        http: Some(COLOCATED_LOOPBACK_BIND),
                        config_path: cfg_path,
                        ..Default::default()
                    };
                    let fallback = resolve_sqlite_http_target(&probe, cfg_path)
                        .map(|s| resolve_store_db_path(Some(&s)))
                        .unwrap_or_else(|_| {
                            opts.preset_store
                                .filter(|p| !p.as_os_str().is_empty())
                                .map(Path::to_path_buf)
                                .unwrap_or_else(|| resolve_store_db_path(None))
                        });
                    specs.push(ColocatedStoreSpec {
                        id: att.alias.clone(),
                        cli_store_path: Some(fallback.clone()),
                        config_target: None,
                        backend_override: Some("sqlite".to_string()),
                        scope: None,
                        display_path: Some(fallback),
                        read_only,
                        pinned_store_uid: pinned_uid,
                    });
                }
            } else if let Some(att_raw) = non_empty_trimmed(att.path.as_deref()) {
                specs.push(spec_from_raw_target(
                    att.alias.clone(),
                    att_raw,
                    false,
                    read_only,
                    pinned_uid,
                    None,
                )?);
            } else if att.primary && cfg_backend != StoreBackendKind::Sqlite {
                specs.push(ColocatedStoreSpec {
                    id: att.alias.clone(),
                    cli_store_path: None,
                    config_target: None,
                    backend_override: None,
                    scope: (!is_postgres_backend_kind(&cfg_backend))
                        .then(|| primary_scope.clone())
                        .flatten(),
                    display_path: None,
                    read_only,
                    pinned_store_uid: pinned_uid,
                });
            } else {
                return Err(format!("store attachment '{}' is missing a path", att.alias));
            }
        }
    } else {
        default_store = DEFAULT_STORE_ALIAS.to_string();
        if cfg_backend != StoreBackendKind::Sqlite {
            specs.push(ColocatedStoreSpec {
                id: default_store.clone(),
                cli_store_path: None,
                config_target: None,
                backend_override: None,
                scope: (!is_postgres_backend_kind(&cfg_backend))
                    .then(|| primary_scope.clone())
                    .flatten(),
                display_path: None,
                read_only: false,
                pinned_store_uid: None,
            });
        } else {
            let probe = StoreServerCliOpts {
                http: Some(COLOCATED_LOOPBACK_BIND),
                config_path: cfg_path,
                ..Default::default()
            };
            let fallback = resolve_sqlite_http_target(&probe, cfg_path)
                .map(|s| resolve_store_db_path(Some(&s)))
                .unwrap_or_else(|_| {
                    opts.preset_store
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| resolve_store_db_path(None))
                });
            specs.push(ColocatedStoreSpec {
                id: default_store.clone(),
                cli_store_path: Some(fallback.clone()),
                config_target: None,
                backend_override: Some("sqlite".to_string()),
                scope: None,
                display_path: Some(fallback),
                read_only: false,
                pinned_store_uid: None,
            });
        }
    }

    let mut seen = BTreeSet::new();
    for spec in &specs {
        if !is_valid_static_store_id(&spec.id) {
            return Err(format!(
                "store alias '{}' is not a valid static UI store ID",
                spec.id
            ));
        }
        if !seen.insert(spec.id.to_ascii_lowercase()) {
            return Err(format!("duplicate store alias '{}'", spec.id));
        }
    }
    let primary_path = specs
        .iter()
        .find(|s| s.id == default_store)
        .and_then(|s| s.display_path.clone());
    Ok((specs, default_store, primary_path))
}

pub(crate) fn mint_ephemeral_bearer_token() -> Result<Zeroizing<String>, String> {
    use std::fmt::Write as _;
    let secret = Zeroizing::new(generate_store_secret()?);
    let mut hex = Zeroizing::new(String::with_capacity(secret.len() * 2));
    for b in secret.iter() {
        let _ = write!(&mut *hex, "{b:02x}");
    }
    Ok(hex)
}

fn build_owner_digest_auth(
    token: &str,
    owner_principal: &str,
    instance_id: Option<&str>,
    solo_only: bool,
) -> Result<Arc<dyn AuthBackend>, String> {
    let principal = Principal::parse(owner_principal)?;
    let iid = match instance_id {
        Some(id) => id.to_string(),
        None => generate_instance_id()?,
    };
    let backend = DigestTokenAuthBackend::new(iid);
    let grant = TokenGrant::bearer(principal, AuthScope::Owner);
    backend.insert(token, if solo_only { grant.solo_only() } else { grant })?;
    Ok(Arc::new(backend))
}

fn probe_store_roster_and_uid(
    store: &Store,
    alias: &str,
    pinned_uid: Option<&str>,
    bootstrap_solo_owner: Option<&str>,
) -> Result<(bool, SovereignRosterSummary), String> {
    if let Some(uid) = pinned_uid {
        verify_pinned_store_uid_backend(alias, store.backend().as_ref(), uid)?;
    }
    let mut has_members = store_members_is_populated(store.backend().as_ref())?;
    if let Some(owner) = bootstrap_solo_owner {
        if !has_members && !store.backend().is_remote_rpc() {
            store.seed_owner(owner)?;
            has_members = true;
        }
    }
    let roster = inspect_sovereign_roster(store.backend().as_ref())?;
    Ok((has_members, roster))
}

/// Running set of loopback-only `store_http` servers colocated behind `StaticUiHost`.
pub struct ColocatedStoreHttp {
    servers: Vec<RunningStoreHttpServer>,
    stores: Vec<StaticUiStoreConfig>,
    default_store: String,
    primary_store_path: Option<PathBuf>,
    primary_local_store: Option<Store>,
    policy: ColocatedProxyPolicy,
}

impl ColocatedStoreHttp {
    /// Same-origin proxied store entries to pass into `StaticUiServePlan::stores`.
    pub fn stores(&self) -> &[StaticUiStoreConfig] {
        &self.stores
    }

    /// Default (primary) store ID advertised in `/config.json`.
    pub fn default_store(&self) -> &str {
        &self.default_store
    }

    /// Resolved primary store path (when known), for `UiDiscoveryGuard` and `ui_construct`.
    pub fn primary_store_path(&self) -> Option<&Path> {
        self.primary_store_path.as_deref()
    }

    /// Writable, non-remote primary [`Store`] handle (when backed locally or via local socket),
    /// allowing colocated `imp ui` to run host-side package setup commands without mutating
    /// `imp store --http`'s passive `pure_store` contract.
    pub fn primary_local_store(&self) -> Option<&Store> {
        self.primary_local_store.as_ref()
    }

    /// Proxy auth/CSRF/DNS-rebinding policy for `/stores/<id>/*`.
    pub fn policy(&self) -> ColocatedProxyPolicy {
        self.policy.clone()
    }

    /// Signals shutdown to every colocated `store_http` server without waiting,
    /// allowing open proxied SSE/streaming responses to terminate concurrently with
    /// the outer `StaticUiHost` graceful shutdown.
    pub fn cancel(&self) {
        for srv in &self.servers {
            srv.shutdown_token().cancel();
        }
    }

    /// Gracefully shuts down all colocated `store_http` servers.
    pub async fn shutdown(self) {
        shutdown_colocated_servers(self.servers).await;
    }
}

async fn shutdown_colocated_servers(servers: Vec<RunningStoreHttpServer>) {
    for srv in &servers {
        srv.shutdown_token().cancel();
    }
    for srv in servers.into_iter().rev() {
        let _ = srv.shutdown().await;
    }
}

struct ColocatedLaunchCtx<'a> {
    opts: &'a ColocatedStoreHttpOpts<'a>,
    cfg_path: Option<&'a Path>,
    default_store: &'a str,
    effective_store_socket: Option<&'a Path>,
    socket_backend_env: Option<&'a str>,
    ui_base_path: &'a str,
    auth_token: Option<&'a str>,
    device_store: Option<&'a DeviceAuthStore>,
    server_shared: bool,
    backends: &'a StoreBackendRegistry,
}

fn short_socket_backend_name(kind: &StoreBackendKind) -> String {
    match kind {
        StoreBackendKind::Sqlite => "sqlite".to_string(),
        StoreBackendKind::Memory => "memory".to_string(),
        StoreBackendKind::Plugin(name) => {
            let low = name.trim().to_ascii_lowercase();
            let short = low
                .strip_suffix("_store")
                .or_else(|| low.strip_suffix("-store"))
                .unwrap_or(&low);
            if short == "postgresql" {
                POSTGRES_BACKEND_NAME.to_string()
            } else {
                short.to_string()
            }
        }
    }
}

fn socket_backend_matches(kind: &StoreBackendKind, raw_backend: Option<&str>) -> bool {
    let Some(raw) = non_empty_trimmed(raw_backend) else {
        return matches!(kind, StoreBackendKind::Sqlite);
    };
    let Ok(parsed) = StoreBackendKind::parse(raw) else {
        return false;
    };
    short_socket_backend_name(kind) == short_socket_backend_name(&parsed)
}

pub(crate) fn is_http_store_target(raw: &str) -> bool {
    parse_store_uri_scheme(raw)
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
}

fn non_empty_socket_path(raw: Option<&Path>) -> Option<PathBuf> {
    raw.and_then(|p| {
        let s = p.to_string_lossy();
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
    })
}

fn matching_colocated_store_socket<'a>(
    is_primary: bool,
    kind: &StoreBackendKind,
    socket: Option<&'a Path>,
    socket_backend_env: Option<&str>,
) -> Option<&'a Path> {
    if !is_primary || matches!(kind, StoreBackendKind::Memory) {
        return None;
    }
    let sock = socket.filter(|p| !p.to_string_lossy().trim().is_empty())?;
    socket_backend_matches(kind, socket_backend_env).then_some(sock)
}

fn resolve_colocated_socket_open_target(
    kind: &StoreBackendKind,
    cli_opts: &StoreServerCliOpts<'_>,
    spec: &ColocatedStoreSpec,
    cfg_path: Option<&Path>,
    env_store_target: Option<&str>,
) -> Result<String, String> {
    if matches!(kind, StoreBackendKind::Sqlite) {
        return resolve_sqlite_http_target(cli_opts, cfg_path);
    }
    if let Some(p) = spec.cli_store_path.as_deref() {
        let raw = p.to_string_lossy();
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    if let Some(ct) = spec.config_target.as_deref().and_then(|s| non_empty_trimmed(Some(s))) {
        return Ok(ct.to_string());
    }
    if let Some(env_t) = non_empty_trimmed(env_store_target) {
        let compatible = if is_postgres_backend_kind(kind) {
            is_postgres_url(env_t)
        } else if let Some((scheme, _)) = parse_store_uri_scheme(env_t) {
            StoreBackendKind::parse(scheme)
                .is_ok_and(|parsed| short_socket_backend_name(&parsed) == short_socket_backend_name(kind))
        } else {
            false
        };
        if compatible {
            return Ok(env_t.to_string());
        }
    }
    Ok(DEFAULT_STORE_ALIAS.to_string())
}

fn server_auth_with_socket_secret(
    server_auth: StoreServerAuth,
    sock: &Path,
) -> StoreServerAuth {
    if server_auth.secret().is_some() {
        return server_auth;
    }
    let Some(secret) = read_admin_token_file(&socket_admin_token_path(sock)) else {
        return server_auth;
    };
    let mut updated = StoreServerAuth::with_secret(secret, server_auth.scope().map(str::to_string))
        .with_config_path(server_auth.config_path().map(Path::to_path_buf))
        .with_plugin_roots(server_auth.plugin_roots().to_vec());
    if let Some(resolver) = server_auth.auth_resolver().cloned() {
        updated = updated.with_auth_resolver(resolver);
    }
    if let Some(read_auth) = server_auth.read_authorizer().cloned() {
        updated = updated.with_read_authorizer(read_auth);
    }
    updated
}

async fn open_colocated_socket_store(
    sock: &Path,
    kind: &StoreBackendKind,
    open_params: StoreOpenParams,
    server_auth: &StoreServerAuth,
    read_only: bool,
) -> Result<Store, String> {
    let sock_owned = sock.to_path_buf();
    let backend_name = short_socket_backend_name(kind);
    let auth_owned = server_auth.clone();
    tokio::task::spawn_blocking(move || {
        let backend = RpcStoreBackend::connect_unix(&sock_owned, open_params)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        let opened = OpenedStore {
            backend: Arc::new(backend),
            backend_name,
            path: None,
            shared_hooks: None,
        };
        wrap_opened_http_store(opened, &auth_owned, read_only)
            .map_err(|e| redact_uri_passwords_in_text(&e))
    })
    .await
    .map_err(|e| format!("colocated store socket open task failed: {e}"))?
}

async fn launch_single_colocated_store(
    ctx: &ColocatedLaunchCtx<'_>,
    spec: &ColocatedStoreSpec,
) -> Result<(RunningStoreHttpServer, StaticUiStoreConfig, ColocatedProxyStore, Option<Store>), String> {
    let cli_opts = StoreServerCliOpts {
        http: Some(COLOCATED_LOOPBACK_BIND),
        backend: spec.backend_override.as_deref(),
        scope: spec.scope.as_deref(),
        store_path: spec.cli_store_path.as_deref(),
        config_path: ctx.cfg_path,
        cors_origins: ctx.opts.cors_origins,
        ..Default::default()
    };
    let resolved = ctx.backends.resolve(&cli_opts)?;
    let mut http_cfg: StoreHttpConfig = match ctx.cfg_path {
        Some(p) => try_load_config_section(p, "store.http")?,
        None => StoreHttpConfig::default(),
    };
    http_cfg.bind = COLOCATED_LOOPBACK_BIND.to_string();
    http_cfg.allow_remote = false;
    if !http_cfg.auth.proxy.enabled {
        // Prevent the loopback proxy hop (127.0.0.1) from being treated as a trusted
        // reverse proxy when proxy identity auth is disabled.
        http_cfg.trusted_proxies.clear();
    }
    http_cfg.base_path = format!("{}/stores/{}", ctx.ui_base_path, spec.id);
    http_cfg.read_only = http_cfg.read_only || spec.read_only;
    if http_cfg.public_url.trim().is_empty() {
        if let Some(pu) = non_empty_trimmed(ctx.opts.public_url) {
            http_cfg.public_url = pu.to_string();
        }
    }
    http_cfg.cors_origins.extend(ctx.opts.cors_origins.iter().cloned());
    let mut http_cfg = http_cfg.validated()?;
    if ctx.device_store.is_some() {
        apply_supervised_store_http_defaults(&mut http_cfg, ctx.cfg_path)?;
    }

    let proxy_auth_header = http_cfg
        .auth
        .proxy
        .enabled
        .then(|| http_cfg.auth.proxy.header.trim().to_ascii_lowercase());
    let proxy_auth_usable = proxy_auth_header.as_deref().is_some_and(|hdr| {
        !ctx.opts.trusted_proxies.is_empty() && !hdr.is_empty() && !hdr.starts_with("x-forwarded-")
    });
    // `tailscale.identity_auth` is Unix-socket-only and `x-forwarded-*` headers are stripped by
    // `StaticUiHost`'s proxy, so neither counts as usable sole auth behind the colocated TCP hop.
    let usable_external_auth = http_cfg.auth.oidc.enabled || proxy_auth_usable;
    let any_external_auth = http_cfg.auth.oidc.enabled
        || http_cfg.auth.proxy.enabled
        || http_cfg.auth.tailscale.identity_auth;
    if ctx.server_shared
        && ctx.auth_token.is_none()
        && !ctx.opts.device_auth
        && !usable_external_auth
    {
        return Err(format!(
            "refusing to serve shared store '{}' without authentication; pass --auth-token-env <VAR>, set IMP_UI_TOKEN / IMP_UI_AUTH_TOKEN, set [ui].auth_token, or enable [ui].device_auth",
            spec.id
        ));
    }

    let mut server_auth = StoreServerAuth::from_env()
        .with_config_path(ctx.cfg_path.map(Path::to_path_buf))
        .with_plugin_roots(Vec::new())
        .with_auth_resolver(impromptu_services::rbac::build_commit_auth_resolver(None));

    let has_http_target = spec
        .cli_store_path
        .as_deref()
        .is_some_and(|p| is_http_store_target(&p.to_string_lossy()))
        || spec
            .config_target
            .as_deref()
            .is_some_and(|s| is_http_store_target(s.as_str()));
    let matched_socket = (!has_http_target)
        .then(|| {
            matching_colocated_store_socket(
                spec.id == ctx.default_store,
                resolved.kind(),
                ctx.effective_store_socket,
                ctx.socket_backend_env,
            )
        })
        .flatten();

    let pure_loopback = !ctx.opts.allow_remote
        && !ctx.opts.non_loopback
        && ctx.opts.trusted_proxies.is_empty()
        && !has_non_loopback_public_url(ctx.opts.public_url);
    let is_fresh_local_store = matched_socket.is_none()
        && !has_http_target
        && !http_cfg.read_only
        && match resolved.kind() {
            StoreBackendKind::Memory => true,
            StoreBackendKind::Sqlite => {
                let raw_target = spec
                    .cli_store_path
                    .as_deref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .or_else(|| spec.config_target.as_ref().map(|s| s.to_string()))
                    .or_else(|| resolve_sqlite_http_target(&cli_opts, ctx.cfg_path).ok());
                match raw_target.as_deref().map(str::trim) {
                    Some(t) if is_memory_target(t) => true,
                    Some(t) if !t.is_empty() => {
                        let fs_path = t.strip_prefix("sqlite://").unwrap_or(t);
                        let p = spec.display_path.as_deref().unwrap_or_else(|| Path::new(fs_path));
                        !p.exists()
                    }
                    _ => false,
                }
            }
            _ => false,
        };
    let bootstrap_solo_owner = if is_fresh_local_store
        && pure_loopback
        && !ctx.server_shared
        && !any_external_auth
    {
        Some(configured_solo_owner_or_default(ctx.cfg_path)?)
    } else {
        None
    };

    let store = if let Some(sock) = matched_socket {
        server_auth = server_auth_with_socket_secret(server_auth, sock);
        let env_target = read_non_empty_env(STORE_BACKEND_ENV_TARGET);
        let target = resolve_colocated_socket_open_target(
            resolved.kind(),
            &cli_opts,
            spec,
            ctx.cfg_path,
            env_target.as_deref().map(String::as_str),
        )?;
        let open_params = StoreOpenParams {
            target,
            scope: spec.scope.clone(),
            config_path: ctx.cfg_path.map(|p| p.display().to_string()),
            read_only: http_cfg.read_only,
            ..Default::default()
        };
        open_colocated_socket_store(sock, resolved.kind(), open_params, &server_auth, http_cfg.read_only)
            .await?
    } else {
        open_store_for_opts_inner(
            &resolved,
            &cli_opts,
            ctx.cfg_path,
            &server_auth,
            http_cfg.read_only,
            spec.config_target.as_ref().map(|s| s.as_str()),
        )
        .await?
    };

    let alias = spec.id.clone();
    let pinned_uid = spec.pinned_store_uid.clone();
    let (store, has_members, roster) = tokio::task::spawn_blocking(move || {
        let (has_members, roster) = probe_store_roster_and_uid(
            &store,
            &alias,
            pinned_uid.as_deref(),
            bootstrap_solo_owner.as_deref(),
        )?;
        Ok::<_, String>((store, has_members, roster))
    })
    .await
    .map_err(|e| format!("store probe task failed: {e}"))??;

    // ADR 0001: pure-loopback colocated `imp ui` delegates solo `S = 1`
    // binding to `StoreHttpServerBuilder::loopback_auto_bearer(true)` for live
    // mid-process `S = 1 -> 2` shutoff; `StaticUiHost` stamps `Via` on any
    // forwarded or non-loopback ingress while keeping untrusted spoofable
    // `x-forwarded-*` values stripped.
    let solo_owner = roster.sole_active_owner().map(str::to_string);
    let solo_unauth_ok = solo_owner
        .as_deref()
        .filter(|_| (pure_loopback || ctx.opts.allow_unauthenticated) && !ctx.server_shared);
    let requires_shared_auth =
        ctx.server_shared || roster.is_shared() || (has_members && solo_unauth_ok.is_none());

    if requires_shared_auth
        && ctx.auth_token.is_none()
        && !ctx.opts.device_auth
        && !usable_external_auth
    {
        return Err(format!(
            "refusing to serve shared store '{}' without authentication; pass --auth-token-env <VAR>, set IMP_UI_TOKEN / IMP_UI_AUTH_TOKEN, set [ui].auth_token, or enable [ui].device_auth",
            spec.id
        ));
    }

    // Colocated UI stores accept direct-store `ui_read_markers` `TablePut` commits from the
    // browser (matching `imp up`'s supervised store init); keep standalone `imp state --http`
    // passive and leave rejected/read-only/remote stores untouched.
    if !http_cfg.read_only && !store.backend().is_remote_rpc() {
        let store_for_rm = store.clone();
        tokio::task::spawn_blocking(move || {
            impromptu_swarm::ensure_read_marker_table(&store_for_rm)
        })
        .await
        .map_err(|e| format!("read marker table init task failed: {e}"))??;
    }

    let persistent_iid = ctx.device_store.map(DeviceAuthStore::instance_id);
    let require_explicit_device_auth =
        ctx.opts.device_auth && (!pure_loopback || requires_shared_auth);
    let (auth_backend, auto_bearer, upstream_loopback_auto_bearer, auth_configured) =
        if let Some(tok) = ctx.auth_token {
            // Reuse the persistent `<auth_dir>/instance_id` when `device_auth` is enabled so
            // `CompositeAuthBackend::instance_id()` matches `imp pair` `&iid=` and survives
            // restarts; bind to `solo_owner` when present (e.g. a solo Store seeded with a
            // distinct `policy:rbac` owner).
            let owner_principal = solo_owner.as_deref().unwrap_or(DEFAULT_HUMAN_PRINCIPAL);
            (
                Some(build_owner_digest_auth(tok, owner_principal, persistent_iid, false)?),
                None,
                false,
                true,
            )
        } else if require_explicit_device_auth || any_external_auth {
            (None, None, false, true)
        } else if pure_loopback {
            (None, None, true, true)
        } else {
            let ephem = mint_ephemeral_bearer_token()?;
            let owner_principal = solo_owner.as_deref().unwrap_or(DEFAULT_HUMAN_PRINCIPAL);
            let backend =
                build_owner_digest_auth(ephem.as_str(), owner_principal, persistent_iid, true)?;
            (Some(backend), Some(ephem), false, true)
        };

    let read_auth = store.declarative_policy_read_authorizer().unwrap_or_else(|| {
        Arc::new(impromptu_store::DeclarativePolicyEngine::new()).read_authorizer()
    });

    let local_store = (spec.id == ctx.default_store && !http_cfg.read_only && !has_http_target)
        .then(|| store.clone());

    let upstream_trusts_loopback_proxy = http_cfg
        .trusted_proxies
        .iter()
        .any(|c| c.contains(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    let mut builder = StoreHttpServer::from_store(store)
        .config(http_cfg)
        .server_auth(server_auth)
        .read_authorizer(read_auth)
        .loopback_auto_bearer(upstream_loopback_auto_bearer)
        .role(ServerRole::store())
        .server_version(crate::build_version());
    if let Some(backend) = auth_backend {
        builder = builder.auth_backend(backend);
    }
    if let Some(dev) = ctx.device_store {
        builder = builder.device_auth(dev.clone());
    }
    let server = builder.build()?;

    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
        .await
        .map_err(|e| format!("failed to bind colocated store '{}' on loopback: {e}", spec.id))?;
    let handle = server
        .spawn(listener)
        .map_err(|e| format!("failed to spawn colocated store '{}' HTTP server: {e}", spec.id))?;
    let running = RunningStoreHttpServer {
        handle,
        unix_handle: None,
        backend_kind: resolved.kind().clone(),
        pure_store: true,
        auth_configured,
    };
    let upstream_origin = format!("http://{}", running.local_addr());
    let static_cfg = StaticUiStoreConfig {
        id: spec.id.clone(),
        url: running.base_url(),
        label: None,
        same_origin_proxy: true,
    };
    let proxy_entry = ColocatedProxyStore {
        upstream_origin,
        auto_bearer,
        upstream_loopback_auto_bearer,
        pinned_store_uid: spec.pinned_store_uid.clone(),
        proxy_auth_header,
        upstream_trusts_loopback_proxy,
    };
    Ok((running, static_cfg, proxy_entry, local_store))
}

/// Starts loopback-only `store_http` servers for all configured/requested stores
/// and returns their same-origin proxy descriptors and [`ColocatedProxyPolicy`].
///
/// On partial startup failure, every already-spawned server is shut down before
/// returning the error.
pub async fn start_colocated_store_http(
    opts: ColocatedStoreHttpOpts<'_>,
) -> Result<ColocatedStoreHttp, String> {
    let auth_token = validate_colocated_bind_auth(&opts)?;
    let ui_base_path = normalize_base_path(opts.ui_base_path)?;
    let mut trusted_proxies = Vec::with_capacity(opts.trusted_proxies.len());
    for raw in opts.trusted_proxies {
        let cidr = IpCidr::from_str(raw)
            .map_err(|e| format!("invalid trusted proxy CIDR '{raw}': {e}"))?;
        trusted_proxies.push(cidr);
    }
    let cfg_path = effective_http_config_path(opts.config_path)?;
    let (specs, default_store, primary_store_path) =
        resolve_colocated_store_specs(&opts, cfg_path.as_deref())?;

    let store_paths: Vec<&Path> = specs.iter().filter_map(|s| s.display_path.as_deref()).collect();
    let push_enabled = match cfg_path.as_deref() {
        Some(p) => try_load_config_section::<UiPushEnabledSection>(p, "ui.push")?.enabled,
        None => false,
    };
    let validated_auth_dir = if let Some(raw) = opts.auth_dir {
        Some(validate_auth_dir_outside_stores(raw, store_paths.iter().copied())?)
    } else if opts.allow_remote
        || opts.non_loopback
        || auth_token.is_some()
        || opts.device_auth
        || push_enabled
        || !trusted_proxies.is_empty()
    {
        Some(validate_auth_dir_outside_stores(
            opts.default_auth_dir,
            store_paths.iter().copied(),
        )?)
    } else {
        None
    };
    let device_store = if opts.device_auth {
        let dir = validated_auth_dir.as_deref().unwrap_or(opts.default_auth_dir);
        Some(DeviceAuthStore::open_outside_stores(dir, &store_paths)?)
    } else {
        None
    };

    let server_shared = is_rbac_config_shared(cfg_path.as_deref())?;

    let effective_store_socket = non_empty_socket_path(opts.store_socket)
        .or_else(|| read_non_empty_env(STORE_SOCKET_ENV).map(|s| PathBuf::from(s.as_str())));
    let socket_backend_env = read_non_empty_env(STORE_SOCKET_BACKEND_ENV);

    let backends = StoreBackendRegistry::with_defaults();
    let ctx = ColocatedLaunchCtx {
        opts: &opts,
        cfg_path: cfg_path.as_deref(),
        default_store: &default_store,
        effective_store_socket: effective_store_socket.as_deref(),
        socket_backend_env: socket_backend_env.as_deref().map(String::as_str),
        ui_base_path: &ui_base_path,
        auth_token: auth_token.as_ref().map(|s| s.as_str()),
        device_store: device_store.as_ref(),
        server_shared,
        backends: &backends,
    };

    let mut servers = Vec::with_capacity(specs.len());
    let mut stores = Vec::with_capacity(specs.len());
    let mut proxy_stores = BTreeMap::new();
    let mut primary_local_store = None;
    for spec in &specs {
        match launch_single_colocated_store(&ctx, spec).await {
            Ok((srv, static_cfg, proxy_entry, local_store)) => {
                if local_store.is_some() {
                    primary_local_store = local_store;
                }
                proxy_stores.insert(spec.id.clone(), proxy_entry);
                stores.push(static_cfg);
                servers.push(srv);
            }
            Err(err) => {
                shutdown_colocated_servers(servers).await;
                return Err(err);
            }
        }
    }

    let policy = ColocatedProxyPolicy(Arc::new(ColocatedProxyPolicyInner {
        base_path: ui_base_path,
        origin_scope: if opts.allow_remote {
            ProxyOriginScope::AnyRemote
        } else {
            ProxyOriginScope::LoopbackOnly
        },
        auto_bearer_loopback_only: false,
        trusted_proxies,
        default_store: Some(default_store.clone()),
        stores: proxy_stores,
    }));
    Ok(ColocatedStoreHttp {
        servers,
        stores,
        default_store,
        primary_store_path,
        primary_local_store,
        policy,
    })
}

/// Atomically writes the `0600` UI peer discovery JSON descriptor for a non-memory
/// store and removes it on drop only when the recorded PID still matches this process.
pub struct UiDiscoveryGuard {
    path: Option<PathBuf>,
    pid: u32,
}

impl UiDiscoveryGuard {
    /// Writes the discovery descriptor for `store_path` (no-op for `None` or memory stores).
    pub fn write(
        store_path: Option<&Path>,
        addr: SocketAddr,
        base_path: &str,
        store_socket: Option<&Path>,
    ) -> Self {
        let own_pid = std::process::id();
        let Some(sp) = store_path.filter(|p| !is_memory_target(&p.to_string_lossy())) else {
            return Self { path: None, pid: own_pid };
        };
        let connect_addr = if addr.ip().is_unspecified() {
            let ip = if addr.is_ipv6() {
                IpAddr::V6(Ipv6Addr::LOCALHOST)
            } else {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            };
            SocketAddr::new(ip, addr.port())
        } else {
            addr
        };
        let p = resolve_ui_discovery_path(sp);
        let desc = json!({
            "pid": own_pid,
            "url": format!("http://{connect_addr}{base_path}"),
            "bind": addr.ip().to_string(),
            "port": addr.port(),
            "store_path": canonical_store_path_str(sp),
            "store_socket": store_socket.map(|s| s.to_string_lossy().into_owned()),
        });
        if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        if let (Ok(raw), Ok(nonce)) = (serde_json::to_vec(&desc), generate_store_secret()) {
            let suffix = u64::from_le_bytes([
                nonce[0], nonce[1], nonce[2], nonce[3], nonce[4], nonce[5], nonce[6], nonce[7],
            ]);
            let tmp = p.with_extension(format!("tmp.{own_pid}.{suffix:016x}"));
            let mut open_opts = std::fs::OpenOptions::new();
            open_opts.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                open_opts.mode(0o600);
            }
            if let Ok(mut f) = open_opts.open(&tmp) {
                if f.write_all(&raw).is_err() || std::fs::rename(&tmp, &p).is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
            }
        }
        Self { path: Some(p), pid: own_pid }
    }
}

impl Drop for UiDiscoveryGuard {
    fn drop(&mut self) {
        let Some(ref p) = self.path else {
            return;
        };
        let matches_pid = std::fs::read(p)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| v.get("pid")?.as_u64())
            .is_some_and(|pid| pid == u64::from(self.pid));
        if matches_pid {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(target_os = "linux")]
fn parse_linux_ppid(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("PPid:"))
        .and_then(|v| v.trim().parse::<u32>().ok())
}

/// Cancels `shutdown` when `IMP_DIE_WITH_PARENT` is enabled and the parent PID changes
/// (Linux `/proc/self/status` polling, matching the legacy UI host).
pub fn arm_parent_death_watch(shutdown: &CancellationToken) {
    if !is_die_with_parent_enabled() {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        let Some(initial_ppid) =
            std::fs::read_to_string("/proc/self/status").ok().and_then(|s| parse_linux_ppid(&s))
        else {
            return;
        };
        if initial_ppid <= 1 {
            shutdown.cancel();
            return;
        }
        let tok = shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tok.cancelled() => break,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(150)) => {}
                }
                if let Some(cur) = tokio::fs::read_to_string("/proc/self/status")
                    .await
                    .ok()
                    .and_then(|s| parse_linux_ppid(&s))
                {
                    if cur != initial_ppid || cur <= 1 {
                        tok.cancel();
                        break;
                    }
                }
            }
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = shutdown;
}

#[cfg(test)]
mod colocated_tests {
    use super::*;

    fn test_policy(base_path: &str, allow_remote: bool, trusted: &[&str]) -> ColocatedProxyPolicy {
        let mut stores = BTreeMap::new();
        stores.insert(
            "default".into(),
            ColocatedProxyStore {
                upstream_loopback_auto_bearer: false,
                upstream_origin: "http://127.0.0.1:41001".into(),
                auto_bearer: Some(Zeroizing::new("tok-default".into())),
                pinned_store_uid: None,
                proxy_auth_header: None,
                upstream_trusts_loopback_proxy: false,
            },
        );
        stores.insert(
            "pinned".into(),
            ColocatedProxyStore {
                upstream_loopback_auto_bearer: false,
                upstream_origin: "http://127.0.0.1:41002".into(),
                auto_bearer: None,
                pinned_store_uid: Some("0123456789abcdef0123456789abcdef".into()),
                proxy_auth_header: None,
                upstream_trusts_loopback_proxy: false,
            },
        );
        stores.insert(
            "proxied".into(),
            ColocatedProxyStore {
                upstream_loopback_auto_bearer: false,
                upstream_origin: "http://127.0.0.1:41003".into(),
                auto_bearer: None,
                pinned_store_uid: None,
                proxy_auth_header: Some("x-custom-sso-user".into()),
                upstream_trusts_loopback_proxy: false,
            },
        );
        stores.insert(
            "proxied_principal".into(),
            ColocatedProxyStore {
                upstream_loopback_auto_bearer: false,
                upstream_origin: "http://127.0.0.1:41004".into(),
                auto_bearer: None,
                pinned_store_uid: None,
                proxy_auth_header: Some(PRINCIPAL_HEADER.to_ascii_lowercase()),
                upstream_trusts_loopback_proxy: false,
            },
        );
        ColocatedProxyPolicy(Arc::new(ColocatedProxyPolicyInner {
            base_path: base_path.into(),
            origin_scope: if allow_remote {
                ProxyOriginScope::AnyRemote
            } else {
                ProxyOriginScope::LoopbackOnly
            },
            auto_bearer_loopback_only: false,
            trusted_proxies: trusted.iter().map(|s| IpCidr::from_str(s).unwrap()).collect(),
            default_store: Some("default".into()),
            stores,
        }))
    }

    fn base_opts<'a>(default_auth_dir: &'a Path) -> ColocatedStoreHttpOpts<'a> {
        ColocatedStoreHttpOpts {
            store: None,
            store_from_cli: false,
            preset_store: None,
            store_socket: None,
            config_path: None,
            bind_host: "127.0.0.1",
            non_loopback: false,
            allow_remote: false,
            allow_unauthenticated: false,
            auth_token: None,
            device_auth: false,
            auth_dir: None,
            default_auth_dir,
            ui_base_path: "",
            public_url: None,
            cors_origins: &[],
            trusted_proxies: &[],
        }
    }

    #[test]
    fn infer_backend_uses_resolve_backend_and_does_not_shadow_postgres() {
        let tmp = tempfile::tempdir().unwrap();
        let auth_dir = tmp.path().join("auth");
        for (name, body) in [
            ("path.toml", "[store]\npath = \"postgres://u:secret@127.0.0.1:5432/db\"\n"),
            ("sub.toml", "[store.postgres]\ndatabase = \"postgres://127.0.0.1:5432/db\"\n"),
            ("only_backend.toml", "[store]\nbackend = \"postgres\"\n"),
        ] {
            let cfg = tmp.path().join(name);
            std::fs::write(&cfg, body).unwrap();
            let cli = StoreServerCliOpts {
                http: Some("127.0.0.1:0"),
                config_path: Some(&cfg),
                ..Default::default()
            };
            let kind = infer_http_backend_kind(&cli).unwrap();
            assert_eq!(kind, StoreBackendKind::parse("postgres").unwrap(), "{name}");
            let opts = base_opts(&auth_dir);
            if name == "only_backend.toml" {
                match resolve_colocated_store_specs(&opts, Some(&cfg)) {
                    Ok((specs, default_id, _)) => {
                        assert_eq!(default_id, "default", "{name}");
                        assert_eq!(specs.len(), 1, "{name}");
                        assert!(specs[0].cli_store_path.is_none(), "{name}");
                    }
                    Err(e) => assert!(e.contains("postgres"), "{name}: {e}"),
                }
                // CLI `--store` still overrides `[store] backend = "postgres"` cleanly.
                let local_db = tmp.path().join("override.db");
                let mut ov = base_opts(&auth_dir);
                ov.store = Some(&local_db);
                ov.store_from_cli = true;
                let (ov_specs, _, _) = resolve_colocated_store_specs(&ov, Some(&cfg)).unwrap();
                assert_eq!(ov_specs[0].backend_override.as_deref(), Some("sqlite"));
            } else {
                let (specs, default_id, _) =
                    resolve_colocated_store_specs(&opts, Some(&cfg)).unwrap();
                assert_eq!(default_id, "default", "{name}");
                assert_eq!(specs.len(), 1, "{name}");
                assert!(
                    specs[0].cli_store_path.is_none(),
                    "{name} must not pass config postgres URI via cli_store_path or shadow with store.db"
                );
            }
        }
    }

    #[test]
    fn resolve_specs_handles_attachments_ro_uid_config_password_and_override() {
        let tmp = tempfile::tempdir().unwrap();
        let auth_dir = tmp.path().join("auth");
        let p1 = tmp.path().join("p1.db");
        let p2 = tmp.path().join("p2.db");
        let override_db = tmp.path().join("override.db");
        let uid = "0123456789abcdef0123456789abcdef";
        let cfg = tmp.path().join("c.toml");
        std::fs::write(
            &cfg,
            format!(
                "[store]\npath = \"{}\"\n\n[[stores]]\nalias = \"ro_db\"\npath = \"{}\"\nmode = \"ro\"\nstore_uid = \"{uid}\"\n\n[[stores]]\nalias = \"pg_sec\"\npath = \"postgres://u:pw@127.0.0.1:5432/sec\"\n",
                p1.display(),
                p2.display(),
            ),
        )
        .unwrap();
        let (specs, def, _) = resolve_colocated_store_specs(&base_opts(&auth_dir), Some(&cfg)).unwrap();
        assert_eq!(def, "default");
        assert_eq!(specs.len(), 3);
        let ro = specs.iter().find(|s| s.id == "ro_db").unwrap();
        assert!(ro.read_only);
        assert_eq!(ro.pinned_store_uid.as_deref(), Some(uid));
        let pg = specs.iter().find(|s| s.id == "pg_sec").unwrap();
        assert!(pg.cli_store_path.is_none());
        assert_eq!(pg.config_target.as_ref().map(|s| s.as_str()), Some("postgres://u:pw@127.0.0.1:5432/sec"));
        assert_eq!(pg.backend_override.as_deref(), Some("postgres"));

        // CLI `--store` overrides primary `[store]` while retaining secondary attachments.
        let mut ov = base_opts(&auth_dir);
        ov.store = Some(&override_db);
        ov.store_from_cli = true;
        let (ov_specs, ov_def, ov_primary) = resolve_colocated_store_specs(&ov, Some(&cfg)).unwrap();
        assert_eq!(ov_def, "default");
        assert_eq!(ov_specs.len(), 3);
        assert_eq!(ov_primary.as_deref(), Some(resolve_store_db_path(override_db.to_str()).as_path()));

        // CLI `--store` with embedded password is still rejected.
        let bad_cli = PathBuf::from("postgres://u:pw@127.0.0.1:5432/db");
        ov.store = Some(&bad_cli);
        assert!(resolve_colocated_store_specs(&ov, None).is_err());
    }

    #[test]
    fn validate_bind_auth_matches_legacy_parity() {
        let auth_dir = Path::new("/tmp/auth");
        let mut o = base_opts(auth_dir);
        o.allow_unauthenticated = true;
        o.auth_token = Some("tok");
        assert!(validate_colocated_bind_auth(&o).unwrap_err().contains("conflicting auth_token"));

        let mut o = base_opts(auth_dir);
        o.allow_unauthenticated = true;
        o.device_auth = true;
        assert!(validate_colocated_bind_auth(&o).unwrap_err().contains("device_auth"));

        let mut o = base_opts(auth_dir);
        o.auth_token = Some("bad;tok");
        assert!(validate_colocated_bind_auth(&o).unwrap_err().contains("control characters"));

        let mut o = base_opts(auth_dir);
        o.allow_remote = true;
        assert!(validate_colocated_bind_auth(&o).unwrap_err().contains("auth token"));
    }

    #[test]
    fn proxy_policy_enforces_dns_rebinding_csrf_smuggling_cookies_and_uid() {
        let lo = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let remote = Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9)));
        let p = test_policy("/imp", false, &["10.0.0.1/32"]);
        let proxy_ip = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)));

        // Non-colocated / wrong base_path segment -> noop.
        for path in ["/imp/config.json", "/imp/stores/external/api/v1/read", "/imp2/stores/default/api/v1/read"] {
            let act = p.evaluate(&ColocatedProxyReq { method: "GET", path, peer_ip: lo, ..Default::default() }).unwrap();
            assert!(act.inject_bearer().is_none());
            assert!(act.rewrite_origin.is_none());
        }

        // Loopback GET injects; DNS rebinding blocked on GET & POST.
        let act = p.evaluate(&ColocatedProxyReq {
            method: "GET",
            path: "/imp/stores/default/api/v1/events",
            peer_ip: lo,
            hosts: &[Some("127.0.0.1:7700")],
            ..Default::default()
        }).unwrap();
        assert_eq!(act.inject_bearer(), Some("tok-default"));
        assert!(!act.force_secure_cookie);

        for method in ["GET", "HEAD", "POST"] {
            let err = p.evaluate(&ColocatedProxyReq {
                method,
                path: "/imp/stores/default/api/v1/read",
                peer_ip: lo,
                hosts: &[Some("evil.com:7700")],
                origins: &[Some("http://evil.com:7700")],
                ..Default::default()
            }).unwrap_err();
            assert!(matches!(err, ColocatedProxyReject::Forbidden(_)), "{method}: {err:?}");
        }

        // Duplicate / non-UTF-8 Origin & Sec-Fetch-Site, null Origin, missing Origin without SFS.
        for (origins, sfs) in [
            (&[Some("http://127.0.0.1:7700"), Some("http://127.0.0.1:7700")][..], &[][..]),
            (&[None][..], &[][..]),
            (&[Some("null")][..], &[][..]),
            (&[Some("https://127.0.0.1:7700")][..], &[][..]),
            (&[Some("http://127.0.0.1:7700")][..], &[Some("same-origin"), Some("same-origin")][..]),
            (&[Some("http://127.0.0.1:7700")][..], &[None][..]),
            (&[Some("http://127.0.0.1:7700")][..], &[Some("same-site")][..]),
            (&[][..], &[][..]),
            (&[][..], &[Some("none")][..]),
        ] {
            let err = p.evaluate(&ColocatedProxyReq {
                method: "POST",
                path: "/imp/stores/default/api/v1/commit",
                peer_ip: lo,
                hosts: &[Some("127.0.0.1:7700")],
                origins,
                sec_fetch_sites: sfs,
                ..Default::default()
            }).unwrap_err();
            assert!(matches!(err, ColocatedProxyReject::Forbidden(_)));
        }

        // Missing Origin allowed with Sec-Fetch-Site: same-origin.
        let sfs_ok = p.evaluate(&ColocatedProxyReq {
            method: "POST",
            path: "/imp/stores/default/api/v1/commit",
            peer_ip: lo,
            hosts: &[Some("127.0.0.1:7700")],
            sec_fetch_sites: &[Some("same-origin")],
            ..Default::default()
        }).unwrap();
        assert_eq!(sfs_ok.inject_bearer(), Some("tok-default"));
        assert!(sfs_ok.rewrite_origin.is_none());

        // OPTIONS preflight never injects.
        let opt = p.evaluate(&ColocatedProxyReq {
            method: "OPTIONS",
            path: "/imp/stores/default/api/v1/commit",
            peer_ip: lo,
            has_access_control_request_method: true,
            hosts: &[Some("127.0.0.1:7700")],
            origins: &[Some("http://127.0.0.1:7700")],
            ..Default::default()
        }).unwrap();
        assert!(opt.inject_bearer().is_none());
        assert!(opt.rewrite_origin.is_none());

        // Connection smuggling rejected with 400.
        for tok in [
            "origin",
            "Sec-Fetch-Site",
            "cookie",
            "authorization",
            "host",
            PRINCIPAL_HEADER,
            STORE_UID_HEADER,
            COLOCATED_TAILSCALE_FUNNEL_HEADER,
        ] {
            let err = p.evaluate(&ColocatedProxyReq {
                method: "GET",
                path: "/imp/stores/default/api/auth/status",
                peer_ip: lo,
                hosts: &[Some("127.0.0.1:7700")],
                connections: &[Some(tok)],
                ..Default::default()
            }).unwrap_err();
            assert!(matches!(err, ColocatedProxyReject::BadRequest(_)), "{tok}");
        }
        assert!(matches!(
            p.evaluate(&ColocatedProxyReq {
                method: "GET",
                path: "/imp/stores/default/api/auth/status",
                peer_ip: lo,
                hosts: &[Some("127.0.0.1:7700")],
                connections: &[None],
                ..Default::default()
            }),
            Err(ColocatedProxyReject::BadRequest(_))
        ));

        // All 4 cookies + non-UTF-8 Cookie + Authorization bypass injection.
        for cname in COLOCATED_AUTH_COOKIES {
            let hdr = format!("theme=dark; {cname}=abc");
            let act = p.evaluate(&ColocatedProxyReq {
                method: "GET",
                path: "/imp/stores/default/api/auth/status",
                peer_ip: lo,
                hosts: &[Some("127.0.0.1:7700")],
                cookies: &[Some(&hdr)],
                ..Default::default()
            }).unwrap();
            assert!(act.inject_bearer().is_none(), "{cname}");
        }
        let bad_cookie = p.evaluate(&ColocatedProxyReq {
            method: "GET",
            path: "/imp/stores/default/api/auth/status",
            peer_ip: lo,
            hosts: &[Some("127.0.0.1:7700")],
            cookies: &[None],
            ..Default::default()
        }).unwrap();
        assert!(bad_cookie.inject_bearer().is_none());

        // X-Forwarded-{Host,Proto} honored ONLY from trusted proxy.
        let trusted_ok = p.evaluate(&ColocatedProxyReq {
            method: "POST",
            path: "/imp/stores/pinned/api/auth/pair/web",
            peer_ip: proxy_ip,
            hosts: &[Some("127.0.0.1:7700")],
            x_forwarded_hosts: &[Some("ui.example.test")],
            x_forwarded_protos: &[Some("https")],
            has_any_forwarded_header: true,
            origins: &[Some("https://ui.example.test")],
            ..Default::default()
        }).unwrap();
        assert_eq!(trusted_ok.rewrite_origin.as_deref(), Some("http://127.0.0.1:41002"));
        assert_eq!(trusted_ok.inject_store_uid.as_deref(), Some("0123456789abcdef0123456789abcdef"));
        assert!(trusted_ok.force_secure_cookie);

        let untrusted = p.evaluate(&ColocatedProxyReq {
            method: "POST",
            path: "/imp/stores/default/api/v1/commit",
            peer_ip: remote,
            hosts: &[Some("127.0.0.1:7700")],
            x_forwarded_hosts: &[Some("ui.example.test")],
            x_forwarded_protos: &[Some("https")],
            has_any_forwarded_header: true,
            origins: &[Some("https://ui.example.test")],
            ..Default::default()
        });
        assert!(matches!(untrusted, Err(ColocatedProxyReject::Forbidden(_))));

        // Even with a rewritten loopback Host, forwarded headers from an untrusted peer
        // must never receive auto_bearer injection.
        let untrusted_fwd_get = p.evaluate(&ColocatedProxyReq {
            method: "GET",
            path: "/imp/stores/default/api/auth/status",
            peer_ip: lo,
            hosts: &[Some("127.0.0.1:7700")],
            has_any_forwarded_header: true,
            ..Default::default()
        }).unwrap();
        assert!(untrusted_fwd_get.inject_bearer().is_none());

        // Standalone colocated adapters may clear `has_any_forwarded_header` on a
        // validated re-evaluation view while keeping `x_forwarded_{hosts,protos}` set;
        // preserve `auto_bearer` injection there (unlike `auto_bearer_loopback_only`).
        let remote_pol = test_policy("/imp", true, &[]);
        let cleared_view = remote_pol.evaluate(&ColocatedProxyReq {
            method: "GET",
            path: "/imp/stores/default/api/auth/status",
            peer_ip: remote,
            hosts: &[Some("ui.example.test")],
            x_forwarded_hosts: &[Some("ui.example.test")],
            x_forwarded_protos: &[Some("https")],
            has_any_forwarded_header: false,
            ..Default::default()
        }).unwrap();
        assert!(cleared_view.inject_bearer().is_some());
        assert!(cleared_view.force_secure_cookie);

        // Spoofed Origin == upstream_origin rejected (even with Access-Control-Request-Method on POST).
        let spoof = p.evaluate(&ColocatedProxyReq {
            method: "POST",
            path: "/imp/stores/pinned/api/auth/pair/web",
            peer_ip: lo,
            has_access_control_request_method: true,
            hosts: &[Some("127.0.0.1:7700")],
            origins: &[Some("http://127.0.0.1:41002")],
            ..Default::default()
        });
        assert!(matches!(spoof, Err(ColocatedProxyReject::Forbidden(_))));

        // Pinned store_uid mismatch rejected.
        let bad_uid = p.evaluate(&ColocatedProxyReq {
            method: "GET",
            path: "/imp/stores/pinned/api/hello",
            peer_ip: lo,
            hosts: &[Some("127.0.0.1:7700")],
            store_uid_headers: &[Some("ffffffffffffffffffffffffffffffff")],
            ..Default::default()
        });
        assert!(matches!(bad_uid, Err(ColocatedProxyReject::Forbidden(_))));

        // ensure_set_cookie_secure
        assert_eq!(
            ensure_set_cookie_secure("imp_ui_device=x; HttpOnly; Path=/stores/default/").as_deref(),
            Some("imp_ui_device=x; HttpOnly; Path=/stores/default/; Secure")
        );
        assert_eq!(ensure_set_cookie_secure("imp_ui_device=x; Secure; HttpOnly"), None);

        // P0: untrusted peers strip all proxy identity headers + custom auth.proxy.header;
        // trusted proxy preserves them and enforces CSRF on mutating requests.
        let untrusted_px = p.evaluate(&ColocatedProxyReq {
            method: "GET",
            path: "/imp/stores/proxied/api/v1/read",
            peer_ip: remote,
            hosts: &[Some("127.0.0.1:7700")],
            ..Default::default()
        }).unwrap();
        for expected_hdr in UNTRUSTED_PROXY_IDENTITY_HEADERS {
            assert!(
                untrusted_px.strip_headers.iter().any(|h| h == expected_hdr),
                "missing strip header {expected_hdr}"
            );
        }
        assert!(untrusted_px.strip_headers.iter().any(|h| h == "x-custom-sso-user"));

        let trusted_px_get = p.evaluate(&ColocatedProxyReq {
            method: "GET",
            path: "/imp/stores/proxied/api/v1/read",
            peer_ip: proxy_ip,
            hosts: &[Some("127.0.0.1:7700")],
            ..Default::default()
        }).unwrap();
        assert!(trusted_px_get.strip_headers.is_empty());

        // P2.4: trusted_proxy + auth.proxy requires same-origin on mutating requests.
        let trusted_px_post_no_origin = p.evaluate(&ColocatedProxyReq {
            method: "POST",
            path: "/imp/stores/proxied/api/v1/commit",
            peer_ip: proxy_ip,
            hosts: &[Some("127.0.0.1:7700")],
            ..Default::default()
        });
        assert!(matches!(trusted_px_post_no_origin, Err(ColocatedProxyReject::Forbidden(_))));

        // P0: when auth.proxy.header == PRINCIPAL_HEADER, strip for untrusted peer without
        // definite explicit cred (including empty/non-UTF-8 Cookie), keep with Authorization.
        for cookies in [&[][..], &[None][..], &[Some("imp_ui_session=")][..]] {
            let act = p.evaluate(&ColocatedProxyReq {
                method: "GET",
                path: "/imp/stores/proxied_principal/api/auth/status",
                peer_ip: remote,
                hosts: &[Some("127.0.0.1:7700")],
                cookies,
                ..Default::default()
            }).unwrap();
            assert!(act.strip_headers.iter().any(|h| h.eq_ignore_ascii_case(PRINCIPAL_HEADER)));
        }
        let with_bearer = p.evaluate(&ColocatedProxyReq {
            method: "GET",
            path: "/imp/stores/proxied_principal/api/auth/status",
            peer_ip: remote,
            has_authorization: true,
            hosts: &[Some("127.0.0.1:7700")],
            ..Default::default()
        }).unwrap();
        assert!(!with_bearer.strip_headers.iter().any(|h| h.eq_ignore_ascii_case(PRINCIPAL_HEADER)));

        // P0: Tailscale Funnel suppresses auto_bearer injection.
        let funnel = p.evaluate(&ColocatedProxyReq {
            method: "GET",
            path: "/imp/stores/default/api/auth/status",
            peer_ip: lo,
            has_tailscale_funnel: true,
            hosts: &[Some("127.0.0.1:7700")],
            ..Default::default()
        }).unwrap();
        assert!(funnel.inject_bearer().is_none());

        // P2.4: spoofed Origin == upstream_origin rejected on OPTIONS too.
        let opt_spoof = p.evaluate(&ColocatedProxyReq {
            method: "OPTIONS",
            path: "/imp/stores/pinned/api/v1/commit",
            peer_ip: lo,
            has_access_control_request_method: true,
            hosts: &[Some("127.0.0.1:7700")],
            origins: &[Some("http://127.0.0.1:41002")],
            ..Default::default()
        });
        assert!(matches!(opt_spoof, Err(ColocatedProxyReject::Forbidden(_))));

        // P2.5: ColocatedProxyReq Debug redacts raw cookies.
        let dbg_str = format!(
            "{:?}",
            ColocatedProxyReq {
                cookies: &[Some("imp_ui_session=super-secret-cookie-val")],
                ..Default::default()
            }
        );
        assert!(!dbg_str.contains("super-secret-cookie-val"), "{dbg_str}");
        assert!(dbg_str.contains(REDACTED), "{dbg_str}");
    }

    #[test]
    fn resolve_specs_carries_plugin_backend_target_and_scope_and_validates_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let auth_dir = tmp.path().join("auth");
        // P1.3: config-backed non-Postgres plugin backend carries config_target & scope
        // both for implicit primary and when opts.store matches the primary URI without ?scope=.
        let cfg = tmp.path().join("plugin.toml");
        std::fs::write(
            &cfg,
            "[store]\nbackend = \"customdb\"\n\n[store.customdb]\ndatabase = \"/db/prod/main\"\nscope = \"my-scope\"\n",
        )
        .unwrap();
        let (specs, def, _) = resolve_colocated_store_specs(&base_opts(&auth_dir), Some(&cfg)).unwrap();
        assert_eq!(def, "default");
        assert_eq!(specs.len(), 1);
        assert!(specs[0].cli_store_path.is_none());
        let expected_uri = specs[0].config_target.as_ref().map(|s| s.as_str()).unwrap().to_string();
        assert!(expected_uri.starts_with("customdb://") && expected_uri.contains("/db/prod/main"), "{expected_uri}");
        assert_eq!(specs[0].scope.as_deref(), Some("my-scope"));

        let matched_path = PathBuf::from(&expected_uri);
        let mut wire_opts = base_opts(&auth_dir);
        wire_opts.store = Some(&matched_path);
        wire_opts.store_from_cli = false;
        let (wspecs, _, _) = resolve_colocated_store_specs(&wire_opts, Some(&cfg)).unwrap();
        assert_eq!(wspecs[0].config_target.as_ref().map(|s| s.as_str()), Some(expected_uri.as_str()));
        assert_eq!(wspecs[0].scope.as_deref(), Some("my-scope"));

        // Implicit Postgres primary keeps config_target: None even for bare db name.
        let pg_cfg = tmp.path().join("pg_bare.toml");
        std::fs::write(&pg_cfg, "[store]\nbackend = \"postgres\"\n\n[store.postgres]\ndatabase = \"mydb\"\n").unwrap();
        let (pg_specs, _, _) = resolve_colocated_store_specs(&base_opts(&auth_dir), Some(&pg_cfg)).unwrap();
        assert!(pg_specs[0].config_target.is_none());

        // P2.1: fallback when primary fails to resolve still rejects pathless & bad-UID attachments.
        let local_db = tmp.path().join("local.db");
        let mut ov = base_opts(&auth_dir);
        ov.store = Some(&local_db);
        ov.store_from_cli = true;
        let pathless = tmp.path().join("pathless.toml");
        std::fs::write(&pathless, "[store]\nbackend = \"customdb\"\n\n[[stores]]\nalias = \"sec\"\n").unwrap();
        assert!(resolve_colocated_store_specs(&ov, Some(&pathless)).is_err());

        let bad_uid = tmp.path().join("bad_uid_fb.toml");
        std::fs::write(
            &bad_uid,
            format!(
                "[store]\nbackend = \"customdb\"\n\n[[stores]]\nalias = \"sec\"\npath = \"{}\"\nstore_uid = \"not-hex\"\n",
                tmp.path().join("s.db").display()
            ),
        )
        .unwrap();
        assert!(resolve_colocated_store_specs(&ov, Some(&bad_uid)).is_err());
    }

    #[tokio::test]
    async fn start_colocated_distinct_tokens_auth_dir_uid_and_multi_user_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let stores_dir = tmp.path().join("stores");
        let auth_dir = tmp.path().join("auth");
        std::fs::create_dir_all(&stores_dir).unwrap();
        let p1 = stores_dir.join("p1.db");
        let p2 = stores_dir.join("p2.db");
        let cfg = tmp.path().join("ok.toml");
        std::fs::write(
            &cfg,
            format!(
                "[store]\npath = \"{}\"\n\n[stores.sec]\npath = \"{}\"\n",
                p1.display(),
                p2.display()
            ),
        )
        .unwrap();

        // auth_dir inside store directory fails closed.
        let inside_auth = stores_dir.join("auth_inside");
        let mut bad_auth = base_opts(&auth_dir);
        bad_auth.config_path = Some(&cfg);
        bad_auth.auth_dir = Some(&inside_auth);
        assert!(start_colocated_store_http(bad_auth).await.is_err());

        // Pure-loopback delegates solo S = 1 auth to upstream `loopback_auto_bearer(true)`
        // (no static proxy bearer injected) and bootstraps fresh local stores; explicit
        // `allow_remote + allow_unauthenticated` mints distinct ephemeral tokens per store.
        let lo = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let mut ok_lo = base_opts(&auth_dir);
        ok_lo.config_path = Some(&cfg);
        let running_lo = start_colocated_store_http(ok_lo).await.unwrap();
        for path in ["/stores/default/api/auth/status", "/stores/sec/api/auth/status"] {
            assert!(running_lo.policy().evaluate(&ColocatedProxyReq {
                method: "GET",
                path,
                peer_ip: lo,
                hosts: &[Some("127.0.0.1:7700")],
                ..Default::default()
            }).unwrap().inject_bearer().is_none());
        }
        running_lo.shutdown().await;

        let mut ok = base_opts(&auth_dir);
        ok.config_path = Some(&cfg);
        ok.allow_remote = true;
        ok.allow_unauthenticated = true;
        let running = start_colocated_store_http(ok).await.unwrap();
        let pol = running.policy();
        let t1 = pol.evaluate(&ColocatedProxyReq {
            method: "GET",
            path: "/stores/default/api/auth/status",
            peer_ip: lo,
            hosts: &[Some("127.0.0.1:7700")],
            ..Default::default()
        }).unwrap().inject_bearer().unwrap().to_string();
        let t2 = pol.evaluate(&ColocatedProxyReq {
            method: "GET",
            path: "/stores/sec/api/auth/status",
            peer_ip: lo,
            hosts: &[Some("127.0.0.1:7700")],
            ..Default::default()
        }).unwrap().inject_bearer().unwrap().to_string();
        assert_eq!(t1.len(), 64);
        assert_ne!(t1, t2);
        running.shutdown().await;

        // Partial startup failure (bad store_uid on secondary store) fails closed cleanly.
        let bad_uid_cfg = tmp.path().join("bad_uid.toml");
        std::fs::write(
            &bad_uid_cfg,
            format!(
                "[store]\npath = \"{}\"\n\n[stores.sec]\npath = \"{}\"\nstore_uid = \"ffffffffffffffffffffffffffffffff\"\n",
                p1.display(),
                p2.display()
            ),
        )
        .unwrap();
        let mut bad_uid = base_opts(&auth_dir);
        bad_uid.config_path = Some(&bad_uid_cfg);
        assert!(start_colocated_store_http(bad_uid).await.is_err());

        // Secondary store marked multi-user fails closed without auth (and `probe_store_multi_user_and_uid`
        // also detects `store:meta` `profile = "shared"` on an in-memory store).
        {
            let opened = MemoryStoreServerOpener
                .open(&StoreOpenParams { target: "memory://".into(), ..Default::default() })
                .unwrap();
            let mem = Store::from_backend_unhooked(opened.backend);
            use impromptu_services::rbac::{
                ensure_store_members_table, StoreMember, StoreMemberRole, StoreMemberStatus,
            };
            assert_eq!(
                probe_store_roster_and_uid(&mem, "mem", None, None).unwrap(),
                (false, SovereignRosterSummary::Empty)
            );
            let (has_m, r) =
                probe_store_roster_and_uid(&mem, "mem", None, Some("human:alice")).unwrap();
            assert!(has_m && r.sole_active_owner() == Some("human:alice"));
            mem.table_put(
                &store_caller(),
                &StoreMember::new("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active, 2),
                None,
                false,
            )
            .unwrap();
            assert_eq!(
                probe_store_roster_and_uid(&mem, "mem", None, None).unwrap(),
                (true, SovereignRosterSummary::Multiple)
            );

            let s2 = crate::builtins::open_sqlite_http_store(
                p2.to_string_lossy().into_owned(),
                false,
                StoreServerAuth::from_env(),
            )
            .await
            .unwrap();
            ensure_store_members_table(&s2).unwrap();
            s2.table_put(
                &store_caller(),
                &StoreMember::new("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active, 2),
                None,
                false,
            )
            .unwrap();
        }
        let mut mu = base_opts(&auth_dir);
        mu.config_path = Some(&cfg);
        let err = match start_colocated_store_http(mu).await {
            Ok(r) => {
                r.shutdown().await;
                panic!("expected multi-user secondary store to fail closed");
            }
            Err(e) => e,
        };
        assert!(err.contains("shared") && err.contains("sec"), "{err}");

        // `[plugins.rbac]` multi_user tenancy also fails closed before opening/creating the store.
        let uncreated = stores_dir.join("uncreated_mu.db");
        let rbac_cfg = tmp.path().join("rbac.toml");
        std::fs::write(
            &rbac_cfg,
            format!(
                "[store]\npath = \"{}\"\n\n[plugins.rbac.roster]\nowners = [\"human:alice\", \"human:bob\"]\n",
                uncreated.display()
            ),
        )
        .unwrap();
        let mut rbac_opts = base_opts(&auth_dir);
        rbac_opts.config_path = Some(&rbac_cfg);
        let err = match start_colocated_store_http(rbac_opts).await {
            Ok(r) => {
                r.shutdown().await;
                panic!("expected rbac multi_user to fail closed");
            }
            Err(e) => e,
        };
        assert!(err.contains("shared"), "{err}");
        assert!(!uncreated.exists(), "rejected multi-user boot must not create store on disk");

        // P2.4: unusable external_auth (`x-forwarded-*` proxy header or Unix-only tailscale)
        // is rejected as sole auth on a multi-user store behind the colocated TCP proxy.
        for (name, extra) in [
            (
                "mu_xfwd.toml",
                "[store.http]\ntrusted_proxies = [\"127.0.0.1/32\"]\n[store.http.auth.proxy]\nenabled = true\nheader = \"x-forwarded-email\"\n",
            ),
            (
                "mu_ts.toml",
                "[store.http.auth.tailscale]\nidentity_auth = true\n",
            ),
        ] {
            let c = tmp.path().join(name);
            std::fs::write(
                &c,
                format!(
                    "[store]\npath = \"{}\"\n\n[plugins.rbac.roster]\nowners = [\"human:alice\", \"human:bob\"]\n\n{extra}",
                    uncreated.display()
                ),
            )
            .unwrap();
            let tp = vec!["10.0.0.1/32".to_string()];
            let mut o = base_opts(&auth_dir);
            o.config_path = Some(&c);
            o.trusted_proxies = &tp;
            assert!(start_colocated_store_http(o).await.is_err(), "{name}");
            assert!(!uncreated.exists(), "{name}");
        }
    }

    #[test]
    fn ui_discovery_guard_writes_0600_and_checks_pid_on_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("d.db");
        let disc = resolve_ui_discovery_path(&db);
        let addr: SocketAddr = "127.0.0.1:45678".parse().unwrap();
        {
            let _g = UiDiscoveryGuard::write(Some(&db), addr, "/imp", None);
            assert!(disc.is_file());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(std::fs::metadata(&disc).unwrap().permissions().mode() & 0o777, 0o600);
            }
            let v: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&disc).unwrap()).unwrap();
            assert_eq!(v["url"], "http://127.0.0.1:45678/imp");
            assert_eq!(v["pid"], std::process::id());
        }
        assert!(!disc.exists());

        // Does not delete another PID's descriptor.
        {
            let _g = UiDiscoveryGuard::write(Some(&db), addr, "", None);
            std::fs::write(&disc, r#"{"pid": 4294967290}"#).unwrap();
        }
        assert!(disc.exists());
    }

    #[test]
    fn matching_colocated_store_socket_enforces_primary_non_memory_and_backend_match() {
        let sock = Path::new("/tmp/test-store.sock");
        let pg = StoreBackendKind::parse("postgres").unwrap();
        let pg_alias = StoreBackendKind::parse("postgresql_store").unwrap();
        let custom_plugin = StoreBackendKind::parse("kv_store").unwrap();

        // Unset/empty backend env matches SQLite only.
        assert_eq!(
            matching_colocated_store_socket(true, &StoreBackendKind::Sqlite, Some(sock), None),
            Some(sock)
        );
        assert_eq!(
            matching_colocated_store_socket(true, &StoreBackendKind::Sqlite, Some(sock), Some("   ")),
            Some(sock)
        );
        assert_eq!(matching_colocated_store_socket(true, &pg, Some(sock), None), None);

        // Postgres backend aliases match postgres and reject sqlite/other backends.
        for env_val in ["postgres", "postgresql", "postgres_store", "postgres-store", "POSTGRES"] {
            assert_eq!(
                matching_colocated_store_socket(true, &pg, Some(sock), Some(env_val)),
                Some(sock),
                "expected match for {env_val}"
            );
            assert_eq!(
                matching_colocated_store_socket(true, &pg_alias, Some(sock), Some(env_val)),
                Some(sock),
                "expected alias match for {env_val}"
            );
            assert_eq!(
                matching_colocated_store_socket(true, &StoreBackendKind::Sqlite, Some(sock), Some(env_val)),
                None,
                "postgres socket must never hijack sqlite ({env_val})"
            );
        }

        // Plugin backend strips `_store`/`-store`.
        assert_eq!(
            matching_colocated_store_socket(true, &custom_plugin, Some(sock), Some("kv-store")),
            Some(sock)
        );
        assert_eq!(
            matching_colocated_store_socket(true, &custom_plugin, Some(sock), Some("postgres")),
            None
        );

        // Secondary stores, Memory backend, and blank socket paths are never routed.
        assert_eq!(
            matching_colocated_store_socket(false, &pg, Some(sock), Some("postgres")),
            None
        );
        assert_eq!(
            matching_colocated_store_socket(false, &StoreBackendKind::Sqlite, Some(sock), None),
            None
        );
        assert_eq!(
            matching_colocated_store_socket(true, &StoreBackendKind::Memory, Some(sock), Some("memory")),
            None
        );
        assert_eq!(
            matching_colocated_store_socket(true, &StoreBackendKind::Sqlite, Some(Path::new("  ")), None),
            None
        );
        assert_eq!(
            matching_colocated_store_socket(true, &pg, None, Some("postgres")),
            None
        );

        // HTTP(S) targets are identified so they never dial the local Unix socket.
        assert!(is_http_store_target("https://store.example.test/api"));
        assert!(is_http_store_target("http://127.0.0.1:7710"));
        assert!(!is_http_store_target("postgres://impromptu:<redacted>@127.0.0.1:5432/db"));
        assert!(!is_http_store_target("/tmp/store.db"));
    }

    #[test]
    fn resolve_colocated_socket_open_target_precedence_and_compatibility() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("local.db");
        let pg = StoreBackendKind::parse("postgres").unwrap();
        let cli_opts = StoreServerCliOpts {
            http: Some(COLOCATED_LOOPBACK_BIND),
            store_path: Some(&db),
            ..Default::default()
        };
        let sqlite_spec = ColocatedStoreSpec {
            id: "default".into(),
            cli_store_path: Some(db.clone()),
            config_target: None,
            backend_override: Some("sqlite".into()),
            scope: None,
            display_path: Some(db.clone()),
            read_only: false,
            pinned_store_uid: None,
        };
        assert_eq!(
            resolve_colocated_socket_open_target(
                &StoreBackendKind::Sqlite,
                &cli_opts,
                &sqlite_spec,
                None,
                None,
            )
            .unwrap(),
            db.to_string_lossy()
        );

        let redacted_pg = "postgres://impromptu:<redacted>@127.0.0.1:5432/impromptu?schema=impromptu";
        let cli_pg = "postgres://impromptu@127.0.0.1:5432/cli_db";
        let env_pg = "postgres://impromptu:<redacted>@127.0.0.1:5432/env_db";

        let pg_cli_spec = ColocatedStoreSpec {
            id: "default".into(),
            cli_store_path: Some(PathBuf::from(cli_pg)),
            config_target: Some(Zeroizing::new(redacted_pg.into())),
            backend_override: Some("postgres".into()),
            scope: None,
            display_path: Some(PathBuf::from(cli_pg)),
            read_only: false,
            pinned_store_uid: None,
        };
        assert_eq!(
            resolve_colocated_socket_open_target(
                &pg,
                &StoreServerCliOpts::default(),
                &pg_cli_spec,
                None,
                Some(env_pg),
            )
            .unwrap(),
            cli_pg
        );

        let pg_cfg_spec = ColocatedStoreSpec {
            id: "default".into(),
            cli_store_path: None,
            config_target: Some(Zeroizing::new(redacted_pg.into())),
            backend_override: Some("postgres".into()),
            scope: None,
            display_path: Some(PathBuf::from(redacted_pg)),
            read_only: false,
            pinned_store_uid: None,
        };
        assert_eq!(
            resolve_colocated_socket_open_target(
                &pg,
                &StoreServerCliOpts::default(),
                &pg_cfg_spec,
                None,
                Some(env_pg),
            )
            .unwrap(),
            redacted_pg
        );

        let pg_omitted_spec = ColocatedStoreSpec {
            id: "default".into(),
            cli_store_path: None,
            config_target: None,
            backend_override: None,
            scope: None,
            display_path: None,
            read_only: false,
            pinned_store_uid: None,
        };
        assert_eq!(
            resolve_colocated_socket_open_target(
                &pg,
                &StoreServerCliOpts::default(),
                &pg_omitted_spec,
                None,
                Some(env_pg),
            )
            .unwrap(),
            env_pg
        );
        // Incompatible SQLite path in IMP_STORE_TARGET falls back to "default".
        assert_eq!(
            resolve_colocated_socket_open_target(
                &pg,
                &StoreServerCliOpts::default(),
                &pg_omitted_spec,
                None,
                Some("/tmp/stale.db"),
            )
            .unwrap(),
            DEFAULT_STORE_ALIAS
        );
        assert_eq!(
            resolve_colocated_socket_open_target(
                &pg,
                &StoreServerCliOpts::default(),
                &pg_omitted_spec,
                None,
                None,
            )
            .unwrap(),
            DEFAULT_STORE_ALIAS
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn colocated_socket_helper_routes_postgres_sqlite_fail_closed_and_mutable_prefixes() {
        use impromptu_core::state::CommitOp;
        use impromptu_store::{
            run_unix_store_server_with_opts_and_init, UnixStoreServerOpts,
        };

        struct RecordingPgOpener {
            mem: MemoryStoreServerOpener,
            seen_opens: Arc<Mutex<Vec<StoreOpenParams>>>,
        }

        impl StoreServerOpener for RecordingPgOpener {
            fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
                lock_or_recover(&self.seen_opens).push(params.clone());
                let t = params.target.trim();
                let accepted = t.is_empty()
                    || t == DEFAULT_STORE_ALIAS
                    || t == "postgres://impromptu:<redacted>@127.0.0.1:5432/impromptu?schema=impromptu";
                if !accepted {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidParams,
                        format!("unexpected target with secret: postgres://u:s3cr3tpass@127.0.0.1:5432/db ({t})"),
                    ));
                }
                let mut opened = self.mem.open(&StoreOpenParams {
                    target: "memory://".into(),
                    read_only: params.read_only,
                    ..Default::default()
                })?;
                opened.backend_name = "postgres".into();
                Ok(opened)
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("pg.sock");
        let auth_dir = tmp.path().join("auth");
        let seen_opens = Arc::new(Mutex::new(Vec::new()));
        let prefix = "custom_lane:".to_string();
        let init_prefix = prefix.clone();
        let init: StoreInitFn = Arc::new(move |store, _cfg| {
            store.update_protected_writes(|pw| {
                if !pw.mutable_tag_prefixes.iter().any(|p| p == &init_prefix) {
                    pw.mutable_tag_prefixes.push(init_prefix.clone());
                }
            })?;
            Ok(())
        });

        let opener: Arc<dyn StoreServerOpener> = Arc::new(RecordingPgOpener {
            mem: MemoryStoreServerOpener,
            seen_opens: Arc::clone(&seen_opens),
        });
        let sock_srv = sock.clone();
        let srv_task = tokio::spawn(async move {
            run_unix_store_server_with_opts_and_init(
                "postgres_store",
                Some("0.1.0"),
                opener,
                &sock_srv,
                UnixStoreServerOpts::default(),
                Some(init),
            )
            .await
        });

        let tok_path = socket_admin_token_path(&sock);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while (!sock.exists() || !tok_path.exists()) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        assert!(sock.exists() && tok_path.exists(), "socket and 0600 .token sidecar must exist");

        // 1. Redacted postgres URI + omitted "default" target open via socket, hydrate
        //    mutable_tag_prefixes, share <sock>.token secret onto server_auth, and reject
        //    server_mu mismatch cleanly.
        let pg_kind = StoreBackendKind::parse("postgres").unwrap();
        let base_auth = StoreServerAuth::unarmed();
        let armed_auth = server_auth_with_socket_secret(base_auth, &sock);
        assert!(armed_auth.secret().is_some(), "server_auth must pick up <sock>.token secret");

        let redacted_uri =
            "postgres://impromptu:<redacted>@127.0.0.1:5432/impromptu?schema=impromptu";
        let store = open_colocated_socket_store(
            &sock,
            &pg_kind,
            StoreOpenParams {
                target: redacted_uri.into(),
                read_only: false,
                ..Default::default()
            },
            &armed_auth,
            false,
        )
        .await
        .expect("redacted postgres URI must open over shared unix socket");
        assert!(store.backend().is_remote_rpc());
        assert!(
            store.mutable_tag_prefixes().iter().any(|p| p == &prefix),
            "mutable_tag_prefixes must be hydrated from remote RPC session: {:?}",
            store.mutable_tag_prefixes()
        );
        // Committing as `human:owner` works through the admin-authenticated socket session.
        let owner_caller = impromptu_store::human_caller();
        store
            .commit_as(
                &owner_caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some("n-sock-1".into()),
                    tags: vec!["message".into()],
                    owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                    body: json!({"text": "hello via socket"}),
                }],
            )
            .expect("commit as human:owner over unix socket");
        let n = store.node_get("n-sock-1").unwrap().expect("committed node must be readable");
        assert_eq!(n.owner, DEFAULT_HUMAN_PRINCIPAL);
        assert_eq!(n.body["text"], "hello via socket");

        // Omitted target (`"default"`) + `read_only = true` forwards cleanly.
        let ro_store = open_colocated_socket_store(
            &sock,
            &pg_kind,
            StoreOpenParams {
                target: DEFAULT_STORE_ALIAS.into(),
                read_only: true,
                ..Default::default()
            },
            &armed_auth,
            true,
        )
        .await
        .expect("default target read_only open must succeed");
        assert!(ro_store.backend().is_remote_rpc());
        drop(ro_store);

        // Error password redaction on server-side error.
        let bad_target_err = open_colocated_socket_store(
            &sock,
            &pg_kind,
            StoreOpenParams {
                target: "postgres://u:s3cr3tpass@127.0.0.1:5432/other".into(),
                ..Default::default()
            },
            &armed_auth,
            false,
        )
        .await
        .expect_err("unexpected target must fail closed");
        assert!(!bad_target_err.contains("s3cr3tpass"), "secret leaked: {bad_target_err}");
        assert!(bad_target_err.contains("<redacted>"), "{bad_target_err}");

        // Dead / missing socket fails closed (never falls back to local/direct open).
        let dead_sock = tmp.path().join("missing.sock");
        let dead_err = open_colocated_socket_store(
            &dead_sock,
            &pg_kind,
            StoreOpenParams { target: DEFAULT_STORE_ALIAS.into(), ..Default::default() },
            &armed_auth,
            false,
        )
        .await
        .expect_err("missing socket must fail closed");
        assert!(
            dead_err.contains("missing.sock") || dead_err.contains("connect"),
            "{dead_err}"
        );

        // Verify `validate_auth_dir_outside_stores` accepts redacted postgres:// display_path
        // with `allow_remote = true` and `allow_unauthenticated = true` (full `launch_single_colocated_store`
        // via `ColocatedLaunchCtx` without mutating process env).
        let pg_cfg = tmp.path().join("live.toml");
        std::fs::write(
            &pg_cfg,
            "[store]\nbackend = \"postgres\"\n\n[store.postgres]\nschema = \"impromptu\"\nscope = \"default\"\n",
        )
        .unwrap();
        let redacted_path = PathBuf::from(redacted_uri);
        let mut live_opts = base_opts(&auth_dir);
        live_opts.store = Some(&redacted_path);
        live_opts.store_socket = Some(&sock);
        live_opts.config_path = Some(&pg_cfg);
        live_opts.bind_host = "0.0.0.0";
        live_opts.non_loopback = true;
        live_opts.allow_remote = true;
        live_opts.allow_unauthenticated = true;

        let (specs, default_store, primary_path) =
            resolve_colocated_store_specs(&live_opts, Some(&pg_cfg)).unwrap();
        assert_eq!(default_store, "default");
        assert_eq!(specs.len(), 1);
        assert_eq!(primary_path.as_deref(), Some(redacted_path.as_path()));
        let store_paths: Vec<&Path> = specs.iter().filter_map(|s| s.display_path.as_deref()).collect();
        validate_auth_dir_outside_stores(&auth_dir, store_paths.iter().copied())
            .expect("validate_auth_dir_outside_stores must accept redacted postgres URI");

        let backends = StoreBackendRegistry::with_defaults();
        let ctx = ColocatedLaunchCtx {
            opts: &live_opts,
            cfg_path: Some(&pg_cfg),
            default_store: &default_store,
            effective_store_socket: Some(&sock),
            socket_backend_env: Some("postgres"),
            ui_base_path: "",
            auth_token: None,
            device_store: None,
            server_shared: false,
            backends: &backends,
        };
        let (running, _static_cfg, proxy_entry, _setup_store) =
            launch_single_colocated_store(&ctx, &specs[0]).await.expect("launch colocated over pg.sock");
        assert!(running.backend_kind().as_str().eq_ignore_ascii_case("postgres"));
        assert!(proxy_entry.auto_bearer.is_some());
        running.shutdown().await.expect("colocated store shutdown");

        let recorded = lock_or_recover(&seen_opens).clone();
        assert!(
            recorded.iter().any(|p| p.target == redacted_uri && !p.read_only),
            "expected redacted target open on daemon: {recorded:?}"
        );
        assert!(
            recorded.iter().any(|p| p.target == DEFAULT_STORE_ALIAS && p.read_only),
            "expected default read_only target open on daemon: {recorded:?}"
        );

        drop(store);
        srv_task.abort();
        let _ = srv_task.await;
    }

    #[test]
    fn supervised_auth_mode_and_policy_fail_closed() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let cfg_dir = tmp.path().join("cfg");
        std::fs::create_dir_all(&cfg_dir).unwrap();

        // Zero-config single-user loopback permits auto_bearer and mounts default DeviceAuthStore.
        let base = resolve_supervised_auth_mode_with_env(None, &cfg_dir, false).unwrap();
        assert!(base.allow_auto_bearer);
        assert_eq!(base.device_auth_dir, Some(cfg_dir.join("auth")));

        // Env-level UI token or multi-user disables auto_bearer.
        assert!(!resolve_supervised_auth_mode_with_env(None, &cfg_dir, true).unwrap().allow_auto_bearer);

        // Pure loopback `device_auth = true` (matching omitted default) keeps auto_bearer while
        // mounting DeviceAuthStore; explicit `device_auth = false` or `allow_unauthenticated = true`
        // skips mounting DeviceAuthStore.
        let custom_auth = tmp.path().join("custom_auth");
        let dev_default = cfg_dir.join("device_auth_default.toml");
        std::fs::write(&dev_default, "[ui]\ndevice_auth = true\n").unwrap();
        let dev_default_mode =
            resolve_supervised_auth_mode_with_env(Some(&dev_default), &cfg_dir, false).unwrap();
        assert!(dev_default_mode.allow_auto_bearer);
        assert_eq!(dev_default_mode.device_auth_dir, Some(cfg_dir.join("auth")));

        let dev_off = cfg_dir.join("device_auth_off.toml");
        std::fs::write(&dev_off, "[ui]\ndevice_auth = false\n").unwrap();
        let dev_off_mode =
            resolve_supervised_auth_mode_with_env(Some(&dev_off), &cfg_dir, false).unwrap();
        assert!(dev_off_mode.allow_auto_bearer);
        assert!(dev_off_mode.device_auth_dir.is_none());

        let unauth_cfg = cfg_dir.join("allow_unauth.toml");
        std::fs::write(&unauth_cfg, "[ui]\nallow_unauthenticated = true\n").unwrap();
        let unauth_mode =
            resolve_supervised_auth_mode_with_env(Some(&unauth_cfg), &cfg_dir, false).unwrap();
        assert!(unauth_mode.device_auth_dir.is_none());

        // Single-user `device_auth = true` configs hardened by Tailscale / `imp up --setup`
        // (trusted_proxies, non-loopback public_url, and fallback config auth_token) KEEP
        // direct-loopback `auto_bearer` while retaining `trusted_proxies` and `device_auth_dir`
        // so `ColocatedProxyPolicy` gates all forwarded/LAN/Tailscale traffic behind `device_auth`.
        let loopback_allowed_cases = [
            (
                "device_auth_proxied",
                "[ui]\ndevice_auth = true\ntrusted_proxies = [\"127.0.0.1/32\"]\n".to_string(),
                cfg_dir.join("auth"),
            ),
            (
                "device_auth_custom",
                format!(
                    "[ui]\ndevice_auth = true\nauth_dir = {:?}\npublic_url = \"https://mac.tail1234.ts.net\"\n",
                    custom_auth.display().to_string()
                ),
                custom_auth.clone(),
            ),
            (
                "tailscale_hardened",
                format!(
                    "[ui]\nport = 7700\ndevice_auth = true\ntrusted_proxies = [\"127.0.0.1/32\", \"::1/128\"]\npublic_url = \"https://mac.tail1234.ts.net\"\nauth_token = \"{}\"\n",
                    "b".repeat(64)
                ),
                cfg_dir.join("auth"),
            ),
        ];
        for (label, body, expected_dir) in loopback_allowed_cases {
            let p = cfg_dir.join(format!("{label}.toml"));
            std::fs::write(&p, body).unwrap();
            let mode = resolve_supervised_auth_mode_with_env(Some(&p), &cfg_dir, false)
                .unwrap_or_else(|e| panic!("{label}: {e}"));
            assert!(mode.allow_auto_bearer, "{label} must keep direct-loopback auto_bearer");
            assert_eq!(mode.device_auth_dir, Some(expected_dir), "{label}");
        }

        // Explicit allow_remote, standalone config auth_token (without explicit device_auth = true),
        // proxy/remote public_url without device_auth, and external-auth configs disable auto_bearer.
        let cases = [
            (
                "proxied_no_device_auth",
                "[ui]\ndevice_auth = false\ntrusted_proxies = [\"127.0.0.1/32\"]\n".to_string(),
            ),
            (
                "public_url_no_device_auth",
                "[ui]\ndevice_auth = false\npublic_url = \"https://mac.tail1234.ts.net\"\n".to_string(),
            ),
            (
                "auth_token_no_device_auth",
                "[ui]\ndevice_auth = false\nauth_token = \"secret-token-value-123456\"\n".to_string(),
            ),
            ("allow_remote", "[ui]\nallow_remote = true\n".to_string()),
            ("auth_token", "[ui]\nauth_token = \"secret-token-value-123456\"\n".to_string()),
            ("oidc", "[store.http.auth.oidc]\nenabled = true\n".to_string()),
            ("proxy", "[store.http.auth.proxy]\nenabled = true\nheader = \"X-Remote-User\"\n".to_string()),
            ("tailscale", "[store.http.auth.tailscale]\nidentity_auth = true\n".to_string()),
        ];
        for (label, body) in cases {
            let p = cfg_dir.join(format!("{label}.toml"));
            std::fs::write(&p, body).unwrap();
            let mode = resolve_supervised_auth_mode_with_env(Some(&p), &cfg_dir, false)
                .unwrap_or_else(|e| panic!("{label}: {e}"));
            assert!(!mode.allow_auto_bearer, "{label} must disable auto_bearer");
            if label == "proxy" {
                assert_eq!(mode.proxy_auth_header.as_deref(), Some("x-remote-user"));
            }
        }

        // Plain loopback starter config (and loopback public_url) permits auto_bearer.
        let starter = cfg_dir.join("starter.toml");
        std::fs::write(
            &starter,
            "[ui]\nbind = \"127.0.0.1\"\nport = 7700\ndevice_auth = true\npublic_url = \"http://localhost:7700\"\n",
        )
        .unwrap();
        let starter_mode =
            resolve_supervised_auth_mode_with_env(Some(&starter), &cfg_dir, false).unwrap();
        assert!(starter_mode.allow_auto_bearer);
        assert_eq!(starter_mode.device_auth_dir, Some(cfg_dir.join("auth")));

        // Colocated default device_auth: true on single-user loopback, false on --no-auth or remote.
        assert!(resolve_colocated_device_auth(None, false, false, "127.0.0.1", Some(&starter)).unwrap());
        assert!(!resolve_colocated_device_auth(None, true, false, "127.0.0.1", Some(&starter)).unwrap());
        assert!(!resolve_colocated_device_auth(None, false, true, "127.0.0.1", Some(&starter)).unwrap());
        assert!(!resolve_colocated_device_auth(None, false, false, "0.0.0.0", Some(&starter)).unwrap());
        assert!(resolve_colocated_device_auth(Some(true), true, false, "127.0.0.1", Some(&starter)).unwrap());
        assert!(!resolve_colocated_device_auth(Some(false), false, false, "127.0.0.1", Some(&starter)).unwrap());

        let tok = Zeroizing::new("a".repeat(64));
        let lo_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 7700);
        let any_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 7700);
        let make_plan = |allow_remote: bool, same_origin_proxy: bool, url: &str| StaticUiServePlan {
            listen: "127.0.0.1:7700".into(),
            allow_remote,
            ui_dir: None,
            default_store: Some("primary".into()),
            stores: vec![StaticUiStoreConfig {
                id: "primary".into(),
                url: url.into(),
                label: None,
                same_origin_proxy,
            }],
            cors_origins: Vec::new(),
            allow_any_https_store: false,
            max_proxy_body_bytes: None,
            proxy_connect_timeout: None,
            trusted_proxies: Vec::new(),
            output_format: OutputFormat::Jsonl,
        };

        // Standalone static imp ui (no supervisor env) stays completely untouched.
        assert!(
            resolve_supervised_static_ui_policy_with_inputs(
                &make_plan(false, true, "http://127.0.0.1:41234"),
                &[lo_addr],
                Some(&starter),
                false,
                None,
                false,
            )
            .unwrap()
            .is_none()
        );
        // UI-bridge-reported env auth token suppresses auto_bearer even on loopback.
        let env_tok_pol = resolve_supervised_static_ui_policy_with_inputs(
            &make_plan(false, true, "http://127.0.0.1:41234"),
            &[lo_addr],
            Some(&starter),
            true,
            Some(tok.clone()),
            true,
        )
        .unwrap()
        .expect("policy retained without auto_bearer");
        assert!(env_tok_pol.0.stores["primary"].auto_bearer.is_none());
        // Non-loopback bind, --allow-remote, non-proxied store, or non-loopback upstream fail closed.
        assert!(resolve_supervised_static_ui_policy_with_inputs(
            &make_plan(false, true, "http://127.0.0.1:41234"),
            &[any_addr],
            Some(&starter),
            true,
            Some(tok.clone()),
            false,
        )
        .is_err());
        // --allow-remote without the supervised proxy flag fails closed; with the flag and
        // default device_auth = true it restricts to LocalAndTailscale with loopback-only
        // auto_bearer, and without device_auth it fails closed.
        assert!(resolve_supervised_static_ui_policy_with_inputs(
            &make_plan(true, true, "http://127.0.0.1:41234"),
            &[lo_addr],
            Some(&starter),
            false,
            Some(tok.clone()),
            false,
        )
        .is_err());
        let no_dev_auth = tmp.path().join("no_dev_auth.toml");
        std::fs::write(&no_dev_auth, "[ui]\ndevice_auth = false\n").unwrap();
        assert!(resolve_supervised_static_ui_policy_with_inputs(
            &make_plan(true, true, "http://127.0.0.1:41234"),
            &[lo_addr],
            Some(&no_dev_auth),
            true,
            Some(tok.clone()),
            false,
        )
        .is_err());
        let lan_pol = resolve_supervised_static_ui_policy_with_inputs(
            &make_plan(true, true, "http://127.0.0.1:41234"),
            &[any_addr],
            Some(&starter),
            true,
            Some(tok.clone()),
            false,
        )
        .unwrap()
        .expect("device-auth-gated supervised LAN policy");
        assert_eq!(lan_pol.0.origin_scope, ProxyOriginScope::LocalAndTailscale);
        assert!(lan_pol.0.auto_bearer_loopback_only);
        assert!(resolve_supervised_static_ui_policy_with_inputs(
            &make_plan(false, false, "http://127.0.0.1:41234"),
            &[lo_addr],
            Some(&starter),
            true,
            Some(tok.clone()),
            false,
        )
        .is_err());
        assert!(ColocatedProxyPolicy::for_supervised_loopback_store(
            "primary",
            "http://example.com:41234",
            Some(tok.clone()),
            &[],
            None,
        )
        .is_err());
        assert!(ColocatedProxyPolicy::for_supervised_loopback_store(
            "primary",
            "https://127.0.0.1:41234",
            Some(tok.clone()),
            &[],
            None,
        )
        .is_err());

        // With auto_bearer, trusted_proxies is forced empty; localhost & 127.0.0.1 work,
        // cross-origin / DNS-rebinding / cross-site fail 403, Funnel & explicit creds bypass injection.
        let pol = ColocatedProxyPolicy::for_supervised_loopback_store(
            "primary",
            "http://127.0.0.1:41234",
            Some(tok.clone()),
            &["127.0.0.1/32".to_string()],
            None,
        )
        .unwrap();
        let lo = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        for host in ["localhost:7700", "127.0.0.1:7700"] {
            let origin = format!("http://{host}");
            let get_act = pol
                .evaluate(&ColocatedProxyReq {
                    method: "GET",
                    path: "/stores/primary/api/v1/events",
                    peer_ip: lo,
                    hosts: &[Some(host)],
                    sec_fetch_sites: &[Some("same-origin")],
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(get_act.inject_bearer(), Some(tok.as_str()), "{host}");
            let post_act = pol
                .evaluate(&ColocatedProxyReq {
                    method: "POST",
                    path: "/stores/primary/api/v1/read",
                    peer_ip: lo,
                    hosts: &[Some(host)],
                    origins: &[Some(&origin)],
                    sec_fetch_sites: &[Some("same-origin")],
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(post_act.inject_bearer(), Some(tok.as_str()), "{host}");
            assert_eq!(post_act.rewrite_origin.as_deref(), Some("http://127.0.0.1:41234"), "{host}");
        }
        // Reverse-proxy non-loopback Host is rejected even though 127.0.0.1/32 was passed.
        assert!(matches!(
            pol.evaluate(&ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/auth/status",
                peer_ip: lo,
                hosts: &[Some("evil.example")],
                x_forwarded_hosts: &[Some("evil.example")],
                ..Default::default()
            }),
            Err(ColocatedProxyReject::Forbidden(_))
        ));
        assert!(matches!(
            pol.evaluate(&ColocatedProxyReq {
                method: "POST",
                path: "/stores/primary/api/v1/read",
                peer_ip: lo,
                hosts: &[Some("localhost:7700")],
                origins: &[Some("https://evil.example")],
                ..Default::default()
            }),
            Err(ColocatedProxyReject::Forbidden(_))
        ));
        assert!(matches!(
            pol.evaluate(&ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/auth/status",
                peer_ip: lo,
                hosts: &[Some("localhost:7700")],
                sec_fetch_sites: &[Some("cross-site")],
                ..Default::default()
            }),
            Err(ColocatedProxyReject::Forbidden(_))
        ));
        for req in [
            ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/auth/status",
                peer_ip: lo,
                hosts: &[Some("localhost:7700")],
                has_tailscale_funnel: true,
                ..Default::default()
            },
            ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/auth/status",
                peer_ip: lo,
                hosts: &[Some("localhost:7700")],
                has_authorization: true,
                ..Default::default()
            },
            ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/auth/status",
                peer_ip: lo,
                hosts: &[Some("localhost:7700")],
                cookies: &[Some("imp_ui_device=stale")],
                ..Default::default()
            },
        ] {
            assert!(pol.evaluate(&req).unwrap().inject_bearer().is_none());
        }

        // Without auto_bearer (device_auth mode), Origin is still rewritten for /api/auth/pair/web.
        let pair_pol = ColocatedProxyPolicy::for_supervised_loopback_store(
            "primary",
            "http://127.0.0.1:41234",
            None,
            &["127.0.0.1/32".to_string()],
            None,
        )
        .unwrap();
        let pair_act = pair_pol
            .evaluate(&ColocatedProxyReq {
                method: "POST",
                path: "/stores/primary/api/auth/pair/web",
                peer_ip: lo,
                hosts: &[Some("localhost:7700")],
                origins: &[Some("http://localhost:7700")],
                ..Default::default()
            })
            .unwrap();
        assert!(pair_act.inject_bearer().is_none());
        assert_eq!(pair_act.rewrite_origin.as_deref(), Some("http://127.0.0.1:41234"));
    }

    #[tokio::test]
    async fn supervised_local_and_tailscale_policy_gates_peers_and_rewrites_auth_urls() {
        let tok = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let lo = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let lan_peer = Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)));
        let ts_peer = Some(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 5)));
        let pub_v4 = Some(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)));
        let pub_v6 = Some("2001:db8::1".parse::<IpAddr>().unwrap());

        let pol = ColocatedProxyPolicy::for_supervised_store(
            "primary",
            "http://127.0.0.1:52342",
            Some(Zeroizing::new(tok.to_string())),
            &[],
            None,
            ProxyOriginScope::LocalAndTailscale,
            false,
        )
        .unwrap();

        // Direct loopback desktop keeps seamless auto_bearer and Origin rewrite.
        let lo_act = pol
            .evaluate(&ColocatedProxyReq {
                method: "POST",
                path: "/stores/primary/api/auth/pair/start",
                peer_ip: lo,
                hosts: &[Some("localhost:7700")],
                origins: &[Some("http://localhost:7700")],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(lo_act.inject_bearer(), Some(tok));
        assert_eq!(lo_act.rewrite_origin.as_deref(), Some("http://127.0.0.1:52342"));
        assert!(!lo_act.force_secure_cookie);
        let lo_rw = lo_act.auth_rewrite.expect("pair/start rewrite");
        assert_eq!(lo_rw.kind, ProxiedAuthRewriteKind::PairStart);
        assert_eq!(lo_rw.trusted_request_origin, None);

        // DNS rebinding on loopback is rejected; forwarded loopback never gets auto_bearer.
        assert!(matches!(
            pol.evaluate(&ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/hello",
                peer_ip: lo,
                hosts: &[Some("evil.example.com:7700")],
                ..Default::default()
            }),
            Err(ColocatedProxyReject::Forbidden(_))
        ));
        let lo_lan_host = pol
            .evaluate(&ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/auth/devices",
                peer_ip: lo,
                hosts: &[Some("192.168.1.42:7700")],
                ..Default::default()
            })
            .unwrap();
        assert!(lo_lan_host.inject_bearer().is_none());
        let lo_fwd = pol
            .evaluate(&ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/auth/devices",
                peer_ip: lo,
                hosts: &[Some("127.0.0.1:7700")],
                has_any_forwarded_header: true,
                ..Default::default()
            })
            .unwrap();
        assert!(lo_fwd.inject_bearer().is_none());

        // Same-network LAN peer NEVER gets auto_bearer, can POST same-origin pair/web
        // without forced `; Secure` (so WKWebView/Safari stores cookie), and rejects cross-origin.
        let lan_get = pol
            .evaluate(&ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/auth/devices",
                peer_ip: lan_peer,
                hosts: &[Some("192.168.1.42:7700")],
                ..Default::default()
            })
            .unwrap();
        assert!(lan_get.inject_bearer().is_none());
        let lan_pair = pol
            .evaluate(&ColocatedProxyReq {
                method: "POST",
                path: "/stores/primary/api/auth/pair/web",
                peer_ip: lan_peer,
                hosts: &[Some("192.168.1.42:7700")],
                origins: &[Some("http://192.168.1.42:7700")],
                ..Default::default()
            })
            .unwrap();
        assert!(lan_pair.inject_bearer().is_none());
        assert_eq!(lan_pair.rewrite_origin.as_deref(), Some("http://127.0.0.1:52342"));
        assert!(!lan_pair.force_secure_cookie);
        let lan_spoof = pol.evaluate(&ColocatedProxyReq {
            method: "POST",
            path: "/stores/primary/api/auth/pair/web",
            peer_ip: lan_peer,
            hosts: &[Some("192.168.1.42:7700")],
            origins: &[Some("http://127.0.0.1:52342")],
            ..Default::default()
        });
        assert!(matches!(lan_spoof, Err(ColocatedProxyReject::Forbidden(_))));
        let lan_start = pol
            .evaluate(&ColocatedProxyReq {
                method: "POST",
                path: "/stores/primary/api/auth/pair/start",
                peer_ip: lan_peer,
                hosts: &[Some("192.168.1.42:7700")],
                origins: &[Some("http://192.168.1.42:7700")],
                cookies: &[Some("imp_ui_device=devtok")],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            lan_start.auth_rewrite.as_ref().and_then(|r| r.trusted_request_origin.as_deref()),
            Some("http://192.168.1.42:7700")
        );

        // Tailscale peer never gets auto_bearer and always enforces `; Secure`.
        let ts_act = pol
            .evaluate(&ColocatedProxyReq {
                method: "POST",
                path: "/stores/primary/api/auth/pair/web",
                peer_ip: ts_peer,
                hosts: &[Some("100.64.0.1:7700")],
                origins: &[Some("http://100.64.0.1:7700")],
                ..Default::default()
            })
            .unwrap();
        assert!(ts_act.inject_bearer().is_none());
        assert!(ts_act.force_secure_cookie);

        // Public IPs and missing peer_ip are rejected 403 on ALL paths.
        for peer in [pub_v4, pub_v6, None] {
            for path in ["/healthz", "/", "/stores/primary/api/auth/pair/web"] {
                assert!(
                    matches!(
                        pol.evaluate(&ColocatedProxyReq {
                            method: "GET",
                            path,
                            peer_ip: peer,
                            hosts: &[Some("192.168.1.42:7700")],
                            ..Default::default()
                        }),
                        Err(ColocatedProxyReject::Forbidden(_))
                    ),
                    "expected 403 for {peer:?} on {path}"
                );
            }
        }

        // Tailscale Serve via trusted loopback proxy with loopback-only auto_bearer active:
        // direct unforwarded localhost/127.0.0.1 gets auto_bearer, while forwarded requests,
        // spoofed-Host LAN/Tailscale peers, DNS rebinding, and pair/web NEVER get auto_bearer,
        // and forwarded HTTPS origin + `; Secure` are still propagated.
        let ts_serve_pol = ColocatedProxyPolicy::for_supervised_store(
            "primary",
            "http://127.0.0.1:52342",
            Some(Zeroizing::new(tok.to_string())),
            &["127.0.0.1/32".to_string(), "::1/128".to_string()],
            None,
            ProxyOriginScope::LocalAndTailscale,
            false,
        )
        .unwrap();
        assert!(ts_serve_pol.has_loopback_trusted_proxy());
        assert!(ts_serve_pol.is_loopback_proxy_auth_gated());
        for host in ["localhost:7700", "127.0.0.1:7700"] {
            let direct = ts_serve_pol
                .evaluate(&ColocatedProxyReq {
                    method: "GET",
                    path: "/stores/primary/api/auth/status",
                    peer_ip: lo,
                    hosts: &[Some(host)],
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(direct.inject_bearer(), Some(tok), "{host}");
            // Public pairing exchange never receives auto_bearer even on direct loopback.
            let lo_origin = format!("http://{host}");
            let lo_pair = ts_serve_pol
                .evaluate(&ColocatedProxyReq {
                    method: "POST",
                    path: "/stores/primary/api/auth/pair/web",
                    peer_ip: lo,
                    hosts: &[Some(host)],
                    origins: &[Some(&lo_origin)],
                    ..Default::default()
                })
                .unwrap();
            assert!(lo_pair.inject_bearer().is_none(), "{host}");
            assert_eq!(lo_pair.rewrite_origin.as_deref(), Some("http://127.0.0.1:52342"));
            // LAN/Tailscale peers spoofing a loopback Host NEVER receive auto_bearer.
            for remote_peer in [lan_peer, ts_peer] {
                let spoofed = ts_serve_pol
                    .evaluate(&ColocatedProxyReq {
                        method: "GET",
                        path: "/stores/primary/api/auth/status",
                        peer_ip: remote_peer,
                        hosts: &[Some(host)],
                        ..Default::default()
                    })
                    .unwrap();
                assert!(spoofed.inject_bearer().is_none(), "{remote_peer:?} {host}");
            }
        }
        // Unforwarded DNS rebinding is still rejected 403 even with 127.0.0.1/32 trusted.
        assert!(matches!(
            ts_serve_pol.evaluate(&ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/auth/status",
                peer_ip: lo,
                hosts: &[Some("evil.example:7700")],
                ..Default::default()
            }),
            Err(ColocatedProxyReject::Forbidden(_))
        ));
        // Any forwarded header from trusted 127.0.0.1 (even with rewritten loopback Host)
        // withholds auto_bearer and enforces `; Secure`.
        for fwd_req in [
            ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/auth/status",
                peer_ip: lo,
                hosts: &[Some("127.0.0.1:7700")],
                has_any_forwarded_header: true,
                ..Default::default()
            },
            ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/auth/status",
                peer_ip: lo,
                hosts: &[Some("127.0.0.1:7700")],
                x_forwarded_hosts: &[Some("localhost:7700")],
                x_forwarded_protos: &[Some("https")],
                ..Default::default()
            },
            ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/auth/status",
                peer_ip: lo,
                hosts: &[Some("box.tail1234.ts.net")],
                ..Default::default()
            },
        ] {
            let act = ts_serve_pol.evaluate(&fwd_req).unwrap();
            assert!(act.inject_bearer().is_none(), "{fwd_req:?}");
            assert!(act.force_secure_cookie, "{fwd_req:?}");
        }
        let ts_pair_web = ts_serve_pol
            .evaluate(&ColocatedProxyReq {
                method: "POST",
                path: "/stores/primary/api/auth/pair/web",
                peer_ip: lo,
                hosts: &[Some("127.0.0.1:7700")],
                origins: &[Some("https://box.tail1234.ts.net")],
                x_forwarded_hosts: &[Some("box.tail1234.ts.net")],
                x_forwarded_protos: &[Some("https")],
                has_any_forwarded_header: true,
                ..Default::default()
            })
            .unwrap();
        assert!(ts_pair_web.inject_bearer().is_none());
        assert_eq!(ts_pair_web.rewrite_origin.as_deref(), Some("http://127.0.0.1:52342"));
        assert!(ts_pair_web.force_secure_cookie);
        let ts_serve_act = ts_serve_pol
            .evaluate(&ColocatedProxyReq {
                method: "POST",
                path: "/stores/primary/api/auth/pair/start",
                peer_ip: lo,
                hosts: &[Some("127.0.0.1:7700")],
                x_forwarded_hosts: &[Some("box.tail1234.ts.net")],
                x_forwarded_protos: &[Some("https")],
                has_any_forwarded_header: true,
                has_authorization: true,
                ..Default::default()
            })
            .unwrap();
        assert!(ts_serve_act.inject_bearer().is_none());
        assert!(ts_serve_act.force_secure_cookie);
        let ts_rw = ts_serve_act.auth_rewrite.expect("ts pair/start rewrite");
        assert_eq!(ts_rw.trusted_request_origin.as_deref(), Some("https://box.tail1234.ts.net"));

        // Non-loopback supervised static UI fails closed when device_auth is disabled.
        let tmp = tempfile::TempDir::new().unwrap();
        let make_plan = || StaticUiServePlan {
            listen: "0.0.0.0:7700".into(),
            allow_remote: true,
            ui_dir: None,
            default_store: Some("primary".into()),
            stores: vec![crate::StaticUiStoreConfig {
                id: "primary".into(),
                label: None,
                url: "http://127.0.0.1:52342".into(),
                same_origin_proxy: true,
            }],
            cors_origins: Vec::new(),
            allow_any_https_store: false,
            max_proxy_body_bytes: None,
            proxy_connect_timeout: None,
            trusted_proxies: Vec::new(),
            output_format: crate::OutputFormat::Text,
        };
        let wildcard = ["0.0.0.0:7700".parse::<SocketAddr>().unwrap()];
        for (name, body) in [
            ("off.toml", "[ui]\ndevice_auth = false\n"),
            ("unauth.toml", "[ui]\nallow_unauthenticated = true\n"),
        ] {
            let cfg = tmp.path().join(name);
            std::fs::write(&cfg, body).unwrap();
            let err = resolve_supervised_static_ui_policy_with_inputs(
                &make_plan(),
                &wildcard,
                Some(&cfg),
                true,
                None,
                false,
            )
            .expect_err(name);
            assert!(err.contains("device_auth"), "{name}: {err}");
        }
        let on_cfg = tmp.path().join("on.toml");
        std::fs::write(&on_cfg, "[ui]\ndevice_auth = true\n").unwrap();
        let on_pol = resolve_supervised_static_ui_policy_with_inputs(
            &make_plan(),
            &wildcard,
            Some(&on_cfg),
            true,
            Some(Zeroizing::new(tok.to_string())),
            false,
        )
        .unwrap()
        .expect("policy");
        assert!(on_pol
            .evaluate(&ColocatedProxyReq {
                method: "GET",
                path: "/stores/primary/api/auth/devices",
                peer_ip: lan_peer,
                hosts: &[Some("192.168.1.42:7700")],
                ..Default::default()
            })
            .unwrap()
            .inject_bearer()
            .is_none());

        // Response rewriting scrubs ephemeral 127.0.0.1:52342 on pair/start & remote-access.
        let leaked_offer = serde_json::json!({
            "pairing_id": "pair_1",
            "code": "K7M4-P9Q2",
            "qr_code": "K7M4P9Q2abcdefghijkl12",
            "qr_uri": "impromptu://pair?v=1&url=http%3A%2F%2F127.0.0.1%3A52342&code=K7M4P9Q2abcdefghijkl12&iid=inst_1",
            "web_pair_url": "http://127.0.0.1:52342/pair#code=K7M4P9Q2abcdefghijkl12",
            "instance_id": "inst_1",
            "principal": "human:owner",
            "scopes": ["owner"],
            "label": "Phone",
            "expires_in": 300,
            "expires_at_ms": 1_700_000_300_000_i64,
        });
        let leaked_bytes = serde_json::to_vec(&leaked_offer).unwrap();
        let lan_ctx = ProxiedUiEndpointCtx {
            local_addr: "0.0.0.0:7700".parse().unwrap(),
            base_path: String::new(),
            config_path: Some(on_cfg.clone()),
            loopback_trusted_proxy: false,
        };
        let ts_out: serde_json::Value = serde_json::from_slice(
            &rewrite_proxied_auth_response(&ts_rw, &lan_ctx, &leaked_bytes).await.unwrap(),
        )
        .unwrap();
        assert!(!ts_out.to_string().contains("52342"), "{ts_out}");
        assert_eq!(
            ts_out["web_pair_url"].as_str(),
            Some("https://box.tail1234.ts.net/pair#code=K7M4P9Q2abcdefghijkl12")
        );

        let lan_out: serde_json::Value = serde_json::from_slice(
            &rewrite_proxied_auth_response(
                lan_start.auth_rewrite.as_ref().unwrap(),
                &lan_ctx,
                &leaked_bytes,
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert!(!lan_out.to_string().contains("52342"), "{lan_out}");
        assert!(lan_out["qr_uri"]
            .as_str()
            .unwrap()
            .contains("url=http%3A%2F%2F192.168.1.42%3A7700"));
        assert!(lan_out["web_pair_url"].is_null());

        // Non-root secondary store preserves /stores/work.
        let mut work_rw = ts_rw.clone();
        work_rw.store_id = "work".into();
        work_rw.use_root = false;
        let work_out: serde_json::Value = serde_json::from_slice(
            &rewrite_proxied_auth_response(&work_rw, &lan_ctx, &leaked_bytes).await.unwrap(),
        )
        .unwrap();
        assert_eq!(
            work_out["web_pair_url"].as_str(),
            Some("https://box.tail1234.ts.net/pair#code=K7M4P9Q2abcdefghijkl12&store=%2Fstores%2Fwork")
        );
        assert!(work_out["qr_uri"].as_str().unwrap().contains("%2Fstores%2Fwork"));

        // Non-ephemeral public URL passes through verbatim (None).
        let mut custom_offer = leaked_offer.clone();
        custom_offer["qr_uri"] = serde_json::json!(
            "impromptu://pair?v=1&url=https%3A%2F%2Fcustom.example.com&code=K7M4P9Q2abcdefghijkl12&iid=inst_1"
        );
        custom_offer["web_pair_url"] =
            serde_json::json!("https://custom.example.com/pair#code=K7M4P9Q2abcdefghijkl12");
        assert!(rewrite_proxied_auth_response(
            &lo_rw,
            &lan_ctx,
            &serde_json::to_vec(&custom_offer).unwrap(),
        )
        .await
        .is_none());

        // Loopback-only UI falls back to UI port 7700, never 52342.
        let lo_ctx = ProxiedUiEndpointCtx {
            local_addr: "127.0.0.1:7700".parse().unwrap(),
            base_path: String::new(),
            config_path: Some(on_cfg.clone()),
            loopback_trusted_proxy: false,
        };
        let lo_out: serde_json::Value = serde_json::from_slice(
            &rewrite_proxied_auth_response(&lo_rw, &lo_ctx, &leaked_bytes).await.unwrap(),
        )
        .unwrap();
        assert!(!lo_out.to_string().contains("52342"), "{lo_out}");
        assert_eq!(
            lo_out["web_pair_url"].as_str(),
            Some("http://127.0.0.1:7700/pair#code=K7M4P9Q2abcdefghijkl12")
        );

        // RemoteAccess NotInstalled scrubs upstream origin and --port 52342 from hints/public_url.
        let mut ra = probe_remote_access(
            &RemoteAccessProbeOptions {
                tailscale_bin: Some(tmp.path().join("no-such-tailscale")),
                listen_port: 52342,
                base_path: String::new(),
                public_url: Some("http://127.0.0.1:52342".into()),
                device_auth: true,
                auth_configured: true,
                trusted_proxies_configured: false,
                allow_funnel: false,
                funnel_allow_paths: Vec::new(),
                timeout: MAX_REMOTE_ACCESS_PROBE_TIMEOUT,
            },
            None,
        )
        .await;
        ra.hints.push("tailscale serve http://127.0.0.1:52342 or imp up --port 52342".into());
        let ra_rw = ProxiedAuthRewrite {
            kind: ProxiedAuthRewriteKind::RemoteAccess,
            store_id: "primary".into(),
            use_root: true,
            upstream_origin: "http://127.0.0.1:52342".into(),
            trusted_request_origin: None,
        };
        let ra_out: RemoteAccessStatus = serde_json::from_slice(
            &rewrite_proxied_auth_response(&ra_rw, &lan_ctx, &serde_json::to_vec(&ra).unwrap())
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(ra_out.public_url.is_none());
        assert!(ra_out.hints.iter().all(|h| !h.contains("52342")), "{:?}", ra_out.hints);
        assert!(ra_out
            .hints
            .iter()
            .any(|h| h.contains("http://127.0.0.1:7700") && h.contains("--port 7700")));
    }

    #[test]
    fn supervised_policy_cloud_origin_parity_and_tailscale_unix() {
        let tok = "a".repeat(64);
        let pol = ColocatedProxyPolicy::for_supervised_store(
            "primary",
            "http://127.0.0.1:52342",
            Some(Zeroizing::new(tok)),
            &["127.0.0.1/32".to_string(), "10.0.0.1/32".to_string()],
            None,
            ProxyOriginScope::LoopbackOnly,
            true,
        )
        .unwrap();
        let lo = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let non_lo_proxy = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)));

        // Root `/api/auth/pair/web` alias & cookie POST preserve verified HTTPS Origin
        // when upstream trusts loopback and peer is a trusted loopback proxy.
        for (path, cookies) in [
            ("/api/auth/pair/web", &[][..]),
            ("/stores/primary/api/v1/read", &[Some("__Host-imp_ui_session=abc")][..]),
        ] {
            let act = pol
                .evaluate(&ColocatedProxyReq {
                    method: "POST",
                    path,
                    peer_ip: lo,
                    hosts: &[Some("1-2-3-4.sslip.io")],
                    origins: &[Some("https://1-2-3-4.sslip.io")],
                    x_forwarded_hosts: &[Some("1-2-3-4.sslip.io")],
                    x_forwarded_protos: &[Some("https")],
                    has_any_forwarded_header: true,
                    cookies,
                    ..Default::default()
                })
                .unwrap();
            assert!(act.inject_bearer().is_none(), "{path}");
            assert!(act.rewrite_origin.is_none(), "{path} should preserve HTTPS Origin");
            assert!(act.force_secure_cookie, "{path}");
        }

        // Non-loopback trusted proxy and multi-value `https, http` still rewrite Origin
        // because `StaticUiHost` only forwards single exact `https` from loopback peers.
        for (peer_ip, proto) in [(non_lo_proxy, "https"), (lo, "https, http")] {
            let act = pol
                .evaluate(&ColocatedProxyReq {
                    method: "POST",
                    path: "/api/auth/pair/web",
                    peer_ip,
                    hosts: &[Some("1-2-3-4.sslip.io")],
                    origins: &[Some("https://1-2-3-4.sslip.io")],
                    x_forwarded_hosts: &[Some("1-2-3-4.sslip.io")],
                    x_forwarded_protos: &[Some(proto)],
                    has_any_forwarded_header: true,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(act.rewrite_origin.as_deref(), Some("http://127.0.0.1:52342"));
        }

        // Direct loopback POST still gets auto_bearer and rewritten upstream Origin.
        let direct = pol
            .evaluate(&ColocatedProxyReq {
                method: "POST",
                path: "/stores/primary/api/v1/read",
                peer_ip: lo,
                hosts: &[Some("127.0.0.1:7700")],
                origins: &[Some("http://127.0.0.1:7700")],
                ..Default::default()
            })
            .unwrap();
        assert!(direct.inject_bearer().is_some());
        assert_eq!(direct.rewrite_origin.as_deref(), Some("http://127.0.0.1:52342"));

        // Tailscale Unix listener: rejects Funnel on all paths, rejects HTTP proto,
        // rejects cross-origin POST, never injects auto_bearer, preserves Origin.
        assert!(matches!(
            pol.evaluate_tailscale_unix(&ColocatedProxyReq {
                method: "GET",
                path: "/",
                has_tailscale_funnel: true,
                hosts: &[Some("imp.tail1234.ts.net")],
                ..Default::default()
            }),
            Err(ColocatedProxyReject::Forbidden(_))
        ));
        for bad_protos in [
            &[Some("http")][..],
            &[Some("https, http")][..],
            &[Some("https"), Some("https")][..],
            &[None][..],
        ] {
            for (method, path, has_auth) in [
                ("GET", "/", false),
                ("HEAD", "/stores/primary/api/auth/status", false),
                ("GET", "/stores/primary/api/auth/status", false),
                ("POST", "/stores/primary/api/v1/read", false),
                ("POST", "/stores/primary/api/v1/read", true),
            ] {
                assert!(
                    matches!(
                        pol.evaluate_tailscale_unix(&ColocatedProxyReq {
                            method,
                            path,
                            has_authorization: has_auth,
                            hosts: &[Some("imp.tail1234.ts.net")],
                            origins: &[Some("https://imp.tail1234.ts.net")],
                            x_forwarded_protos: bad_protos,
                            ..Default::default()
                        }),
                        Err(ColocatedProxyReject::Forbidden(_))
                    ),
                    "expected 403 for {method} {path} auth={has_auth} protos={bad_protos:?}"
                );
            }
        }
        for conn_tok in ["tailscale-user-login", "Tailscale-User-Name", "tailscale-headers-info"] {
            assert!(
                matches!(
                    pol.evaluate_tailscale_unix(&ColocatedProxyReq {
                        method: "GET",
                        path: "/stores/primary/api/auth/status",
                        hosts: &[Some("imp.tail1234.ts.net")],
                        connections: &[Some(conn_tok)],
                        ..Default::default()
                    }),
                    Err(ColocatedProxyReject::BadRequest(_))
                ),
                "expected 400 for Connection: {conn_tok}"
            );
        }
        let both_lo: Vec<IpCidr> =
            vec!["127.0.0.1/32".parse().unwrap(), "::1/128".parse().unwrap()];
        assert!(cidrs_trust_loopback_upstream(&both_lo, "http://localhost:7710"));
        assert!(!cidrs_trust_loopback_upstream(&both_lo, "http://store.example.test:7710"));
        assert!(matches!(
            pol.evaluate_tailscale_unix(&ColocatedProxyReq {
                method: "POST",
                path: "/stores/primary/api/v1/read",
                hosts: &[Some("imp.tail1234.ts.net")],
                origins: &[Some("https://evil.example")],
                ..Default::default()
            }),
            Err(ColocatedProxyReject::Forbidden(_))
        ));
        let ts_ok = pol
            .evaluate_tailscale_unix(&ColocatedProxyReq {
                method: "POST",
                path: "/stores/primary/api/v1/read",
                hosts: &[Some("imp.tail1234.ts.net")],
                origins: &[Some("https://imp.tail1234.ts.net")],
                ..Default::default()
            })
            .unwrap();
        assert!(ts_ok.inject_bearer().is_none());
        assert!(ts_ok.rewrite_origin.is_none());
        assert!(ts_ok.force_secure_cookie);
    }

    #[tokio::test]
    async fn colocated_solo_roster_allow_unauthenticated_and_fail_closed_boundaries() {
        use impromptu_services::rbac::{
            ensure_store_members_table, StoreMember, StoreMemberRole, StoreMemberStatus,
        };

        type MemberSpec = (&'static str, StoreMemberRole, StoreMemberStatus);

        fn remote_unauth_opts<'a>(auth_dir: &'a Path, cfg: &'a Path) -> ColocatedStoreHttpOpts<'a> {
            let mut opts = base_opts(auth_dir);
            opts.config_path = Some(cfg);
            opts.bind_host = "0.0.0.0";
            opts.non_loopback = true;
            opts.allow_remote = true;
            opts.allow_unauthenticated = true;
            opts
        }

        async fn seed_store(path: &Path, members: &[MemberSpec]) {
            let store = crate::builtins::open_sqlite_http_store(
                path.to_string_lossy().into_owned(),
                false,
                StoreServerAuth::from_env(),
            )
            .await
            .unwrap();
            ensure_store_members_table(&store).unwrap();
            let now_ms = store.backend().now_ms();
            for &(principal, role, status) in members {
                let member = StoreMember::new(principal, role, status, now_ms);
                store.table_put(&store_caller(), &member, None, false).unwrap();
            }
            let (has_members, _) =
                probe_store_roster_and_uid(&store, "default", None, None).unwrap();
            assert!(has_members);
        }

        let tmp = tempfile::tempdir().unwrap();
        let stores_dir = tmp.path().join("stores");
        let auth_dir = tmp.path().join("auth");
        std::fs::create_dir_all(&stores_dir).unwrap();
        let write_cfg = |name: &str, db: &Path, extra: &str| {
            let cfg = tmp.path().join(name);
            std::fs::write(&cfg, format!("[store]\npath = \"{}\"\n{extra}", db.display())).unwrap();
            cfg
        };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // Migrated S = 1 solo Stores (default `human:owner` and distinct configured owner)
        // boot under explicit `--allow-remote` + `allow_unauthenticated` and bind the
        // ephemeral `auto_bearer` to the exact sole active owner.
        for (label, owner) in [("default_owner", DEFAULT_HUMAN_PRINCIPAL), ("alice", "human:alice")]
        {
            let db = stores_dir.join(format!("{label}.db"));
            seed_store(&db, &[(owner, StoreMemberRole::Owner, StoreMemberStatus::Active)]).await;
            let cfg = write_cfg(&format!("{label}.toml"), &db, "");
            let running = start_colocated_store_http(remote_unauth_opts(&auth_dir, &cfg))
                .await
                .unwrap_or_else(|e| panic!("{label}: expected S=1 allow_unauthenticated boot: {e}"));
            let bearer = running
                .policy()
                .evaluate(&ColocatedProxyReq {
                    method: "GET",
                    path: "/stores/default/api/auth/status",
                    peer_ip: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
                    hosts: &[Some("127.0.0.1:7700")],
                    ..Default::default()
                })
                .unwrap()
                .inject_bearer()
                .expect("solo allow_unauthenticated must inject ephemeral auto_bearer")
                .to_string();
            let base_url = &running.stores()[0].url;
            let status: serde_json::Value = client
                .get(format!("{base_url}/api/auth/status"))
                .bearer_auth(&bearer)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(status["principal"], owner, "{label}");
            let hello = client
                .get(format!("{base_url}/api/hello"))
                .bearer_auth(&bearer)
                .send()
                .await
                .unwrap();
            assert!(hello.status().is_success(), "{label}: /api/hello {}", hello.status());
            running.shutdown().await;
        }

        // Without `allow_unauthenticated`, non-loopback, proxied, and remote-public-url
        // S = 1 launches still fail closed.
        let solo_cfg = tmp.path().join("default_owner.toml");
        let mut remote_no_flag = base_opts(&auth_dir);
        remote_no_flag.config_path = Some(&solo_cfg);
        remote_no_flag.bind_host = "0.0.0.0";
        remote_no_flag.non_loopback = true;
        remote_no_flag.allow_remote = true;
        assert!(start_colocated_store_http(remote_no_flag).await.is_err());

        let proxies = ["127.0.0.1/32".to_string()];
        let mut proxied_no_flag = base_opts(&auth_dir);
        proxied_no_flag.config_path = Some(&solo_cfg);
        proxied_no_flag.trusted_proxies = &proxies;
        let proxied_err = match start_colocated_store_http(proxied_no_flag).await {
            Ok(r) => {
                r.shutdown().await;
                panic!("expected proxied S=1 without allow_unauthenticated to fail closed");
            }
            Err(e) => e,
        };
        assert!(proxied_err.contains("shared store"), "{proxied_err}");

        let mut public_url_no_flag = base_opts(&auth_dir);
        public_url_no_flag.config_path = Some(&solo_cfg);
        public_url_no_flag.public_url = Some("https://imp.example.test");
        let pub_err = match start_colocated_store_http(public_url_no_flag).await {
            Ok(r) => {
                r.shutdown().await;
                panic!("expected remote public_url S=1 without allow_unauthenticated to fail closed");
            }
            Err(e) => e,
        };
        assert!(pub_err.contains("shared store"), "{pub_err}");

        // Shared (S > 1) and non-owner/suspended/revoked-only rosters still fail closed
        // even when `allow_unauthenticated = true`.
        let rejected_cases: &[(&str, &[MemberSpec])] = &[
            (
                "two_active",
                &[
                    (DEFAULT_HUMAN_PRINCIPAL, StoreMemberRole::Owner, StoreMemberStatus::Active),
                    ("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active),
                ],
            ),
            (
                "sole_member",
                &[("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active)],
            ),
            (
                "suspended_owner",
                &[(
                    DEFAULT_HUMAN_PRINCIPAL,
                    StoreMemberRole::Owner,
                    StoreMemberStatus::Suspended,
                )],
            ),
            (
                "revoked_owner",
                &[(DEFAULT_HUMAN_PRINCIPAL, StoreMemberRole::Owner, StoreMemberStatus::Revoked)],
            ),
        ];
        for &(label, members) in rejected_cases {
            let db = stores_dir.join(format!("{label}.db"));
            seed_store(&db, members).await;
            let cfg = write_cfg(&format!("{label}.toml"), &db, "");
            let err = match start_colocated_store_http(remote_unauth_opts(&auth_dir, &cfg)).await {
                Ok(r) => {
                    r.shutdown().await;
                    panic!("{label}: expected fail-closed even with allow_unauthenticated");
                }
                Err(e) => e,
            };
            assert!(err.contains("shared store"), "{label}: {err}");
        }

        // `server_shared` via `[plugins.rbac.roster]` (S > 1) also fails closed with
        // `allow_unauthenticated`.
        let rbac_cfg = write_cfg(
            "solo_rbac_shared.toml",
            &stores_dir.join("alice.db"),
            "\n[plugins.rbac.roster]\nowners = [\"human:alice\", \"human:bob\"]\n",
        );
        let rbac_err =
            match start_colocated_store_http(remote_unauth_opts(&auth_dir, &rbac_cfg)).await {
                Ok(r) => {
                    r.shutdown().await;
                    panic!("expected server_shared to fail closed even with allow_unauthenticated");
                }
                Err(e) => e,
            };
        assert!(rbac_err.contains("refusing to serve shared store"), "{rbac_err}");
    }
}
