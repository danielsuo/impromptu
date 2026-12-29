//! `core::rpc` v1 `store` contract opener and standalone server adapter for
//! `packages/postgres_store/` (zero `impromptu_store` dependency).
//!
//! [`PostgresStoreOpener`] implements [`impromptu_core::state::StoreServerBackendOpener`] so `imp`
//! hosts it directly atop the full authoritative store RPC/HTTP pipeline, while standalone
//! out-of-process `impromptu-postgres-store` serves the fail-closed `contract:store@1` surface via
//! [`crate::rpc_stdio`].

use crate::backend::PostgresBackend;
use crate::config::{
    is_postgres_url, leading_uri_scheme, parse_bool_env, read_password_secret_file,
    read_url_secret_file, validate_secret_env_var_name, ChannelBindingMode, PostgresConfig,
    PostgresStoreSection, SslMode, DEFAULT_LISTEN_CATCHUP_POLL_MS, DEFAULT_TX_POOLER_POLL_MS,
    ENV_DATABASE_URL, ENV_POSTGRES_ALLOW_INSECURE_TLS, ENV_POSTGRES_DATABASE,
    ENV_POSTGRES_DIRECT_URL, ENV_POSTGRES_PASSWORD_FILE, ENV_POSTGRES_SCHEMA, ENV_POSTGRES_SCOPE,
    ENV_POSTGRES_TARGET, ENV_POSTGRES_URL, ENV_POSTGRES_URL_FILE,
};
use crate::driver::PgDriver;
use crate::listen::{with_scoped_listen_mux, ListenMux};
use crate::local_io::{resolve_store_plugin_cmd, try_load_config_section};
use crate::schema::{validate_pg_schema, SchemaBootstrap, SchemaOpenError};
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{PluginsConfig, CORE_PLUGIN_RPC_VERSION};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{
    redact_store_uri, redact_uri_passwords_in_text, OpenedStoreBackend, StoreBackend,
    StoreBackendKind, StoreOpenParams, StoreServerBackendOpener, REDACTED_URI_PASSWORD,
    STORE_BACKEND_ENV_SCOPE, STORE_BACKEND_ENV_TARGET,
};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use zeroize::Zeroizing;

pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const PLUGIN_NAME: &str = "postgres_store";
pub const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PLUGIN_CMD: &str = "impromptu-postgres-store";
pub const STORE_BACKEND_POSTGRES: &str = "postgres";
pub const STORE_DEFAULT_ID: &str = "default";
const ENV_CONFIG_PATH: &str = "IMP_CONFIG_PATH";

/// Default environment/CLI options merged into [`PostgresStoreOpener`] when opening targets via
/// `store/open` or seeding the default store on startup.
#[derive(Clone, Default)]
pub struct PostgresStoreOptions {
    pub default_target: Option<String>,
    /// Optional PostgreSQL-specific URL secret file (`IMP_POSTGRES_URL_FILE`).
    pub default_target_file: Option<PathBuf>,
    /// Optional shared multi-backend URL secret file (`IMP_STORE_URL_FILE`), adopted only when its
    /// contents carry a `postgres://` or `postgresql://` URI.
    pub shared_target_file: Option<PathBuf>,
    /// Optional password secret file (`IMP_POSTGRES_PASSWORD_FILE` / `IMP_STORE_PASSWORD_FILE`)
    /// applied when the resolved connection URI omits a password.
    pub password_file: Option<PathBuf>,
    pub default_scope: Option<String>,
    pub default_schema: Option<String>,
    pub listen_url: Option<String>,
    pub config_path: Option<PathBuf>,
    /// Explicit dev/test opt-in allowing `sslmode=disable|prefer` on non-loopback TCP hosts.
    pub allow_insecure_tls: bool,
    /// Deferred fail-closed validation error captured while reading environment variables
    /// (e.g. malformed `IMP_POSTGRES_ALLOW_INSECURE_TLS` or conflicting `*_URL` + `*_URL_FILE`).
    pub env_error: Option<String>,
    /// Optional isolated env map consulted for `[store.postgres].password_env` (populated by
    /// [`Self::from_env_map`]; `None` reads the current process environment). Omitted from `Debug`.
    pub password_env_values: Option<BTreeMap<String, Zeroizing<String>>>,
    /// When `true`, skips `[store.postgres].{password_file, password_env}` so a caller-supplied
    /// endpoint `password_env` (e.g. from `--stores-config`) takes precedence cleanly.
    pub skip_config_password: bool,
    /// When `true` and built without `postgres-client`, open a real in-process
    /// [`PostgresBackend`] backed by a single pooled `impromptu-postgres-store driver`
    /// subprocess so host hooks, schema initialization, `advance_after_cursor`, and
    /// in-process store-scoped plugins remain authoritative inside this host.
    pub oop_driver_fallback: bool,
}

impl std::fmt::Debug for PostgresStoreOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresStoreOptions")
            .field(
                "default_target",
                &self.default_target.as_deref().map(redact_store_uri),
            )
            .field("default_target_file", &self.default_target_file)
            .field("shared_target_file", &self.shared_target_file)
            .field("password_file", &self.password_file)
            .field("default_scope", &self.default_scope)
            .field("default_schema", &self.default_schema)
            .field(
                "listen_url",
                &self.listen_url.as_deref().map(redact_store_uri),
            )
            .field("config_path", &self.config_path)
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("env_error", &self.env_error)
            .field("oop_driver_fallback", &self.oop_driver_fallback)
            .finish()
    }
}

impl PostgresStoreOptions {
    /// Reads options from a plugin spec environment map without mutating process env.
    pub fn from_env_map(env: &BTreeMap<String, String>) -> Self {
        let lookup = |k: &str| {
            env.get(k)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let mut opts = Self::from_lookup(lookup);
        opts.password_env_values = Some(
            env.iter()
                .map(|(k, v)| (k.clone(), Zeroizing::new(v.clone())))
                .collect(),
        );
        opts
    }

    /// Reads options from the current process environment.
    pub fn from_process_env() -> Self {
        let lookup = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        Self::from_lookup(lookup)
    }

    /// Overrides the fallback `config.toml` path consulted when `StoreOpenParams.config_path` is
    /// absent (e.g. from `--config <path>` passed to `impromptu-postgres-store` or `imp store`).
    pub fn with_config_path(mut self, path: Option<PathBuf>) -> Self {
        if let Some(p) = path.filter(|p| !p.as_os_str().is_empty()) {
            self.config_path = Some(p);
        }
        self
    }

    /// Sets an explicit password secret file used when the target URI omits a password.
    pub fn with_password_file(mut self, path: Option<PathBuf>) -> Self {
        self.password_file = path.filter(|p| !p.as_os_str().is_empty());
        self
    }

    /// Explicitly opts into (or out of) permitting non-TLS / downgradeable `sslmode=disable|prefer`
    /// connections to non-loopback TCP hosts (strictly for isolated dev/test).
    pub fn with_allow_insecure_tls(mut self, allow: bool) -> Self {
        self.allow_insecure_tls = allow;
        self
    }

    /// Enables or disables delegating raw `PgDriver` I/O to an out-of-process
    /// `impromptu-postgres-store driver` child when compiled without `postgres-client`.
    pub fn with_oop_driver_fallback(mut self, enabled: bool) -> Self {
        self.oop_driver_fallback = enabled;
        self
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let pg_url = lookup(ENV_POSTGRES_URL);
        let pg_url_file = lookup(ENV_POSTGRES_URL_FILE).map(PathBuf::from);
        let mut env_error = None;
        if pg_url.is_some() && pg_url_file.is_some() {
            env_error = Some(format!(
                "{ENV_POSTGRES_URL} and {ENV_POSTGRES_URL_FILE} are mutually exclusive"
            ));
        }
        let allow_insecure_tls = match lookup(ENV_POSTGRES_ALLOW_INSECURE_TLS) {
            Some(raw) => match parse_bool_env(ENV_POSTGRES_ALLOW_INSECURE_TLS, &raw) {
                Ok(v) => v,
                Err(e) => {
                    if env_error.is_none() {
                        env_error = Some(e);
                    }
                    false
                }
            },
            None => false,
        };
        // `IMP_STORE_TARGET` is shared across all Store backends (including SQLite file paths and
        // HTTP URLs), so only adopt it as a fallback when it carries a `postgres://`/`postgresql://`
        // URI. Host-level `IMP_STORE_URL` / `IMP_STORE_URL_FILE` / `IMP_STORE_PASSWORD_FILE` are
        // owned by `impromptu_store` and injected via typed `PostgresStoreOptions` fields (or
        // mapped to `IMP_POSTGRES_*` / `IMP_STORE_TARGET` for OOP plugins).
        let shared_target = lookup(STORE_BACKEND_ENV_TARGET).filter(|s| is_postgres_url(s));
        let default_target = if pg_url_file.is_some() {
            pg_url
        } else {
            pg_url
                .or_else(|| lookup(ENV_POSTGRES_DATABASE))
                .or_else(|| lookup(ENV_POSTGRES_TARGET))
                .or(shared_target)
                .or_else(|| lookup(ENV_DATABASE_URL))
        };
        let password_file = lookup(ENV_POSTGRES_PASSWORD_FILE).map(PathBuf::from);
        Self {
            default_target,
            default_target_file: pg_url_file,
            shared_target_file: None,
            password_file,
            default_scope: lookup(ENV_POSTGRES_SCOPE).or_else(|| lookup(STORE_BACKEND_ENV_SCOPE)),
            default_schema: lookup(ENV_POSTGRES_SCHEMA),
            listen_url: lookup(ENV_POSTGRES_DIRECT_URL),
            config_path: lookup(ENV_CONFIG_PATH).map(PathBuf::from),
            allow_insecure_tls,
            env_error,
            password_env_values: None,
            skip_config_password: false,
            oop_driver_fallback: false,
        }
    }

    fn resolve_configured_default(
        &self,
        sec: &PostgresStoreSection,
    ) -> Result<Option<Zeroizing<String>>, String> {
        if let Some(raw) = self
            .default_target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(Some(Zeroizing::new(raw.to_string())));
        }
        if let Some(ref path) = self.default_target_file {
            return read_url_secret_file(ENV_POSTGRES_URL_FILE, path).map(Some);
        }
        if let Some(ref path) = self.shared_target_file {
            let raw = read_url_secret_file("url_file", path)?;
            if is_postgres_url(raw.as_str()) {
                return Ok(Some(raw));
            }
        }
        sec.resolve_configured_target()
    }

    fn lookup_password_env(&self, var: &str) -> Option<Zeroizing<String>> {
        match &self.password_env_values {
            Some(map) => map.get(var).cloned(),
            None => std::env::var(var).ok().map(Zeroizing::new),
        }
        .filter(|v| !v.is_empty())
    }

    fn effective_config_path<'a>(&'a self, params: &'a StoreOpenParams) -> Option<&'a Path> {
        params
            .config_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Path::new)
            .or(self.config_path.as_deref())
    }

    /// Resolves a full [`PostgresConfig`] from `raw_target` (plus env and `self.config_path`
    /// `[store.postgres]` fallbacks).
    pub fn resolve_config(&self, raw_target: &str) -> Result<PostgresConfig, String> {
        self.resolve_open_params(&StoreOpenParams {
            target: raw_target.to_string(),
            ..Default::default()
        })
    }

    /// Resolves a full [`PostgresConfig`] from a `store/open` request, layering:
    /// 1. Target URI: explicit `params.target` > CLI/env `self.default_target` >
    ///    `[store.postgres].{uri, target, database}` from `params.config_path` / `self.config_path`.
    /// 2. Connection, TLS, pooler, and `LISTEN` settings: explicit URI query params >
    ///    env overrides (`IMP_POSTGRES_{SCHEMA,DIRECT_URL}`) > `[store.postgres]` keys > defaults.
    /// 3. Tenant `scope`: explicit `params.scope` > URI `?scope=` > CLI/env `self.default_scope` >
    ///    `[store.postgres].scope` > `"default"`.
    /// 4. Watch catch-up `poll_ms`: explicit `params.poll_ms` > URI `?poll_ms=` >
    ///    `[store.postgres].poll_ms` > topology default (`5000` with `LISTEN`, `250` without).
    ///
    /// `params.read_only` intentionally leaves the resolved [`PostgresConfig`] unchanged so
    /// [`PostgresStoreOpener::open_backend`] can reuse a cached entry for the same target while
    /// enforcing no-DDL verification on cold misses (and the store RPC server enforces per-session
    /// read-only access).
    pub fn resolve_open_params(&self, params: &StoreOpenParams) -> Result<PostgresConfig, String> {
        if let Some(ref err) = self.env_error {
            return Err(err.clone());
        }
        if let Some(raw_cfg) = params.config_path.as_deref() {
            if raw_cfg.trim().is_empty() {
                return Err("postgres store config_path must not be empty when specified".into());
            }
        }
        let sec = match self.effective_config_path(params) {
            Some(path) => PostgresStoreSection::load_from_path(path)?,
            None => PostgresStoreSection::default(),
        };

        let candidate = params.target.trim();
        let needs_default = candidate.is_empty()
            || candidate == STORE_DEFAULT_ID
            || candidate.contains(REDACTED_URI_PASSWORD);
        let configured_default = if needs_default {
            self.resolve_configured_default(&sec)?
        } else {
            None
        };
        let configured_default_str = configured_default.as_deref().map(String::as_str);
        // Rehydrate an exact redacted echo of this server's own configured default
        // target (for example, `StoreOpenResult.path` passed back by a store-hosted
        // plugin or a redacted `IMP_STORE_TARGET` carried by a worker over a shared
        // Unix socket). Foreign hosts/databases/schemas/scopes never inherit creds.
        let matches_redacted_default = !candidate.is_empty()
            && candidate != STORE_DEFAULT_ID
            && candidate.contains(REDACTED_URI_PASSWORD)
            && configured_default_str.is_some_and(|def_raw| {
                candidate == redact_store_uri(def_raw)
                    || self
                        .resolve_open_params(&StoreOpenParams {
                            target: STORE_DEFAULT_ID.to_string(),
                            config_path: params.config_path.clone(),
                            ..Default::default()
                        })
                        .is_ok_and(|def_cfg| candidate == def_cfg.redacted_url())
            });
        let used_default =
            candidate.is_empty() || candidate == STORE_DEFAULT_ID || matches_redacted_default;
        let trimmed = if used_default {
            configured_default_str.ok_or_else(|| {
                "postgres store target must be non-empty (pass a postgres:// URL, set [store.postgres].target/url_file, or set IMP_POSTGRES_URL / IMP_STORE_URL / IMP_STORE_URL_FILE)"
                    .to_string()
            })?
        } else {
            candidate
        };
        if !is_postgres_url(trimmed) {
            return Err(format!(
                "unsupported postgres store target: expected postgres:// or postgresql:// URI (got scheme '{}')",
                leading_uri_scheme(trimmed).map_or("none", |(s, _)| s)
            ));
        }

        let (mut cfg, explicit_keys) = PostgresConfig::parse_with_explicit_keys(trimmed)?;
        let has_q = |key: &str| explicit_keys.contains(key);

        // Layer [store.postgres] connection / TLS / pooler knobs when absent from URI query params.
        if !has_q("sslmode") {
            if let Some(ref mode) = sec.sslmode {
                cfg = cfg.with_ssl_mode(SslMode::parse(mode)?);
            }
        }
        if !has_q("sslrootcert") {
            if let Some(ref rc) = sec.sslrootcert {
                cfg = cfg.with_ssl_root_cert(rc)?;
            }
        }
        if !has_q("channel_binding") {
            if let Some(ref cb) = sec.channel_binding {
                cfg = cfg.with_channel_binding(ChannelBindingMode::parse(cb)?);
            }
        }
        if !has_q("statement_cache_capacity") {
            if let Some(cap) = sec.statement_cache_capacity {
                cfg = cfg.with_statement_cache_capacity(cap)?;
            }
        }
        if !has_q("max_connections") && !has_q("pool_max") {
            if let Some(max_conns) = sec.max_connections {
                cfg = cfg.with_max_connections(max_conns)?;
            }
        }
        if !has_q("connect_timeout") {
            if let Some(ms) = sec.connect_timeout_ms {
                cfg = cfg.with_connect_timeout_ms(ms)?;
            }
        }
        if !has_q("notify_channel") {
            if let Some(ref ch) = sec.notify_channel {
                cfg = cfg.with_notify_channel(ch)?;
            }
        }
        if !has_q("application_name") {
            if let Some(ref app) = sec.application_name {
                cfg = cfg.with_application_name(app)?;
            }
        }

        // Schema: URI > env (`IMP_POSTGRES_SCHEMA`) > `[store.postgres].schema` > `"public"`.
        if !has_q("schema") && !has_q("currentschema") {
            if let Some(ref sch) = self.default_schema.as_ref().or(sec.schema.as_ref()) {
                cfg = cfg.with_pg_schema(sch)?;
            }
        }
        validate_pg_schema(&cfg.pg_schema)?;

        // Direct LISTEN URL & `listen` toggle: URI > env (`IMP_POSTGRES_DIRECT_URL`) > `[store.postgres]`.
        let prev_listen = cfg.listen_enabled;
        if !has_q("direct_url") {
            if let Some(lu) = self.listen_url.as_ref().or(sec.direct_url.as_ref()) {
                let saved_listen = cfg.listen_enabled;
                cfg = cfg.with_listen_direct_url(lu.as_str())?;
                if has_q("listen") {
                    cfg = cfg.with_listen_enabled(saved_listen);
                }
            }
        }
        if !has_q("listen") {
            if let Some(listen) = sec.listen {
                cfg = cfg.with_listen_enabled(listen);
            }
        }

        // Tenant scope: explicit `params.scope` > URI > CLI/env > `[store.postgres].scope` > `"default"`.
        if let Some(ref s) = params.scope {
            cfg = cfg.with_scope(s)?;
        } else if !has_q("scope") {
            if let Some(ref s) = self.default_scope.as_ref().or(sec.scope.as_ref()) {
                cfg = cfg.with_scope(s)?;
            }
        }

        // Watch catch-up poll interval: explicit `params.poll_ms` > URI > `[store.postgres].poll_ms`
        // > topology default (recomputed if `direct_url` or `listen` changed `cfg.listen_enabled`).
        if let Some(ms) = params.poll_ms {
            cfg = cfg.with_poll_ms(ms)?;
        } else if !has_q("poll_ms") {
            if let Some(ms) = sec.poll_ms {
                cfg = cfg.with_poll_ms(ms)?;
            } else if cfg.listen_enabled != prev_listen {
                let default_ms = if cfg.listen_enabled {
                    DEFAULT_LISTEN_CATCHUP_POLL_MS
                } else {
                    DEFAULT_TX_POOLER_POLL_MS
                };
                cfg.catchup_poll_interval = Some(Duration::from_millis(default_ms));
            }
        }

        // Layer password from secret file / env var when the URI omits an embedded password.
        // Never leak `[store.postgres]`'s configured password onto a foreign explicit target.
        if cfg.password().is_none() {
            let same_endpoint = |raw: &str| {
                PostgresConfig::parse(raw).is_ok_and(|other| {
                    other.host.eq_ignore_ascii_case(&cfg.host)
                        && other.port == cfg.port
                        && other.user == cfg.user
                        && other.dbname == cfg.dbname
                })
            };
            if let Some(ref pf) = self.password_file {
                let allow_opt_password = if used_default {
                    true
                } else if let Some(def_raw) = self.resolve_configured_default(&sec)? {
                    same_endpoint(def_raw.as_str())
                } else {
                    true
                };
                if allow_opt_password {
                    let pw = read_password_secret_file("password_file", pf)?;
                    cfg = cfg.with_password(pw.as_str())?;
                }
            } else if !self.skip_config_password
                && (sec.password_file.is_some() || sec.password_env.is_some())
            {
                let allow_sec_password = if !sec.has_configured_target() {
                    true
                } else if let Some(sec_raw) = sec.resolve_configured_target()? {
                    same_endpoint(sec_raw.as_str())
                } else {
                    false
                };
                if allow_sec_password {
                    if let Some(ref pf) = sec.password_file {
                        let pw = read_password_secret_file(
                            "[store.postgres].password_file",
                            Path::new(pf.trim()),
                        )?;
                        cfg = cfg.with_password(pw.as_str())?;
                    } else if let Some(ref raw_var) = sec.password_env {
                        let var =
                            validate_secret_env_var_name("[store.postgres].password_env", raw_var)?;
                        let pw = self.lookup_password_env(var).ok_or_else(|| {
                            format!(
                                "postgres password environment variable '{var}' referenced by [store.postgres].password_env is missing or empty"
                            )
                        })?;
                        cfg = cfg.with_password(pw.as_str())?;
                    }
                }
            }
        }

        cfg = cfg.with_allow_insecure_tls(
            self.allow_insecure_tls || sec.allow_insecure_tls.unwrap_or(false),
        );
        cfg.validate_tls_policy()?;

        Ok(cfg)
    }

    /// Returns `true` when either a CLI/env `default_target` (with a `postgres://`/`postgresql://`
    /// scheme) or a configured `[store.postgres]` target in `self.config_path` is available to seed
    /// the server's `"default"` store. Fails closed if `self.config_path` has a malformed
    /// `[store.postgres]` section or a non-postgres target in `default_target`/`[store.postgres]`.
    fn resolve_default_config(&self) -> Result<Option<PostgresConfig>, String> {
        if let Some(ref err) = self.env_error {
            return Err(err.clone());
        }
        let sec = match self.config_path.as_deref() {
            Some(path) => PostgresStoreSection::load_from_path(path)?,
            None => PostgresStoreSection::default(),
        };
        let has_target = self.resolve_configured_default(&sec)?.is_some();
        if !has_target {
            return Ok(None);
        }
        self.resolve_open_params(&StoreOpenParams {
            target: STORE_DEFAULT_ID.to_string(),
            ..Default::default()
        })
        .map(Some)
    }
}

/// Factory function constructing a [`StoreBackend`] for a validated [`PostgresConfig`].
pub type PostgresBackendFactory =
    Arc<dyn Fn(PostgresConfig) -> Result<Arc<dyn StoreBackend>, String> + Send + Sync>;

/// Factory function constructing a raw [`PgDriver`] for a validated [`PostgresConfig`].
///
/// Unlike [`PostgresBackendFactory`], [`PostgresStoreOpener::with_driver_factory`] keeps schema
/// bootstrap inside [`PostgresStoreOpener`], so cold `read_only = true` opens verify existing
/// schema/scope state with zero DDL and later `read_only = false` opens promote via
/// [`PostgresBackend::migrate`].
pub type PostgresDriverFactory =
    Arc<dyn Fn(PostgresConfig) -> Result<Arc<dyn PgDriver>, String> + Send + Sync>;

#[derive(Clone)]
enum OpenerFactory {
    Driver(PostgresDriverFactory),
    Backend(PostgresBackendFactory),
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct OpenerCacheKey {
    cfg: PostgresConfig,
    disable_protected_writes: bool,
}

struct CachedOpenerEntry {
    backend: Weak<dyn StoreBackend>,
    /// Concrete handle sharing `backend`'s allocation for driver-backed entries so a later
    /// `read_only = false` open can promote in place via [`PostgresBackend::migrate`] without
    /// spawning a second pool, `OopPgDriver` child, or host hook hub.
    pg_backend: Option<Weak<PostgresBackend>>,
    read_only: bool,
}

enum CacheLookup {
    Hit(Arc<dyn StoreBackend>),
    Promote(Arc<PostgresBackend>),
    Miss,
}

type OpenerCache = Mutex<HashMap<OpenerCacheKey, CachedOpenerEntry>>;

fn config_disables_protected_writes(cfg_path: Option<&Path>) -> bool {
    let Some(path) = cfg_path.filter(|p| p.exists()) else {
        return false;
    };
    try_load_config_section::<PluginsConfig>(path, "plugins")
        .ok()
        .and_then(|plugins| plugins.entries.get("protected_writes").cloned())
        .is_some_and(|val| match val {
            serde_json::Value::Bool(enabled) => !enabled,
            serde_json::Value::Object(map) => {
                map.get("enabled").and_then(serde_json::Value::as_bool) == Some(false)
            }
            _ => false,
        })
}

fn driver_factory_for_options(opts: &PostgresStoreOptions) -> PostgresDriverFactory {
    if !opts.oop_driver_fallback || crate::HAS_POSTGRES_CLIENT {
        return Arc::new(PostgresBackend::open_default_driver);
    }
    let cfg_path = opts.config_path.clone();
    Arc::new(move |cfg| {
        let kind = StoreBackendKind::Plugin(PLUGIN_NAME.to_string());
        if let Some((program, args)) = resolve_store_plugin_cmd(&kind, None, cfg_path.as_deref())?
            .filter(|(p, _)| p.is_file())
        {
            let same_exe = std::env::current_exe()
                .ok()
                .and_then(|cur| std::fs::canonicalize(cur).ok())
                .is_some_and(|cur| std::fs::canonicalize(&program).ok().as_ref() == Some(&cur));
            if !same_exe {
                let drv = crate::oop_driver::OopPgDriver::new(program, args, cfg)?;
                return Ok(Arc::new(drv) as Arc<dyn PgDriver>);
            }
        }
        PostgresBackend::open_default_driver(cfg)
    })
}

fn build_opened(
    backend: Arc<dyn StoreBackend>,
    redacted: String,
    store_key: String,
    disable_protected_writes: bool,
) -> OpenedStoreBackend {
    OpenedStoreBackend {
        backend,
        backend_name: STORE_BACKEND_POSTGRES.to_string(),
        path: Some(redacted),
        store_key,
        protected_writes: !disable_protected_writes,
    }
}

fn redacted_rpc_error(code: RpcErrorCode, msg: &str) -> RpcError {
    RpcError::new(code, redact_uri_passwords_in_text(msg))
}

fn schema_open_rpc_error(err: SchemaOpenError, cfg: &PostgresConfig, redacted_target: &str) -> RpcError {
    match err {
        SchemaOpenError::InvalidTarget(msg) => redacted_rpc_error(
            RpcErrorCode::InvalidParams,
            &format!("{} (target '{redacted_target}')", cfg.redact_text(&msg)),
        ),
        SchemaOpenError::Backend(msg) => {
            let clean = cfg.redact_text(&msg);
            if clean.contains(redacted_target) {
                redacted_rpc_error(RpcErrorCode::InternalError, &clean)
            } else {
                redacted_rpc_error(
                    RpcErrorCode::InternalError,
                    &format!("{clean} (target '{redacted_target}')"),
                )
            }
        }
    }
}

/// [`StoreServerOpener`] opening [`PostgresBackend`] instances on `store/open` (and seeding
/// `"default"` when `IMP_POSTGRES_URL` / `[store.postgres]` is configured).
///
/// Caches live `(StoreBackend, StoreHooks)` pairs by the complete resolved [`PostgresConfig`]
/// (including `scope`, `pg_schema`, credentials, TLS/pooler settings, and `poll_ms`), so concurrent
/// same-tenant opens share one pool and hook hub while distinct `scope` / `schema` / `poll_ms`
/// opens — including `store/open { target: "default", scope: "a" }` vs `scope: "b"` — remain
/// strictly isolated while multiplexing one `LISTEN` connection per effective
/// `(endpoint/db/credentials/TLS, notify_channel)`.
///
/// `read_only = true` opens reuse any live cached entry with zero DDL, and on cache miss verify
/// existing `store_migrations` and per-scope `store_meta` with read-only `SELECT`s (for
/// driver-backed openers; custom [`Self::with_factory`] openers reject cold `read_only` misses).
/// A subsequent `read_only = false` open promotes a cached `read_only` entry in place by running
/// [`PostgresBackend::migrate`] before clearing its `read_only` flag.
#[derive(Clone)]
pub struct PostgresStoreOpener {
    opts: PostgresStoreOptions,
    factory: OpenerFactory,
    cache: Arc<OpenerCache>,
    listen_mux: Arc<ListenMux>,
}

impl Default for PostgresStoreOpener {
    fn default() -> Self {
        Self::new(PostgresStoreOptions::default())
    }
}

impl std::fmt::Debug for PostgresStoreOpener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresStoreOpener")
            .field("opts", &self.opts)
            .finish_non_exhaustive()
    }
}

impl PostgresStoreOpener {
    pub fn new(opts: PostgresStoreOptions) -> Self {
        let factory = driver_factory_for_options(&opts);
        Self::with_driver_factory(opts, factory)
    }

    /// Constructs an opener with a custom [`PostgresDriverFactory`], preserving the opener's
    /// shared `LISTEN` multiplexer, no-DDL cold `read_only` verification, and in-place
    /// `read_only` -> `read_write` migration promotion.
    pub fn with_driver_factory(opts: PostgresStoreOptions, factory: PostgresDriverFactory) -> Self {
        Self {
            opts,
            factory: OpenerFactory::Driver(factory),
            cache: Arc::new(Mutex::new(HashMap::new())),
            listen_mux: Arc::new(ListenMux::default()),
        }
    }

    /// Constructs an opener with a custom [`PostgresBackendFactory`] (used in hermetic RPC tests to
    /// inject a pre-built `StoreBackend` without external network sockets).
    ///
    /// Cached `read_only = true` opens reuse live entries, while cold `read_only = true` misses
    /// fail closed with `InvalidParams` because an opaque backend factory cannot guarantee no-DDL
    /// startup; use [`Self::with_driver_factory`] to test cold `read_only` opens.
    pub fn with_factory(opts: PostgresStoreOptions, factory: PostgresBackendFactory) -> Self {
        Self {
            opts,
            factory: OpenerFactory::Backend(factory),
            cache: Arc::new(Mutex::new(HashMap::new())),
            listen_mux: Arc::new(ListenMux::default()),
        }
    }

    pub fn from_process_env() -> Self {
        Self::new(PostgresStoreOptions::from_process_env())
    }

    pub fn from_env_map(env: &BTreeMap<String, String>) -> Self {
        Self::new(PostgresStoreOptions::from_env_map(env))
    }

    pub fn options(&self) -> &PostgresStoreOptions {
        &self.opts
    }

    /// Opens a backend directly from an already-resolved [`PostgresConfig`] without re-serializing
    /// credentials into a URI string. Enforces [`PostgresConfig::validate_tls_policy`] fail-closed.
    pub fn open_config(
        &self,
        cfg: PostgresConfig,
        read_only: bool,
    ) -> Result<OpenedStoreBackend, RpcError> {
        cfg.validate_tls_policy()
            .map_err(|e| redacted_rpc_error(RpcErrorCode::InvalidParams, &e))?;
        let disable_pw = config_disables_protected_writes(self.opts.config_path.as_deref());
        self.open_resolved(cfg, disable_pw, read_only)
    }

    fn promote_cached(
        &self,
        key: OpenerCacheKey,
        pg: Arc<PostgresBackend>,
        disable_protected_writes: bool,
        redacted: String,
        store_key: String,
    ) -> Result<OpenedStoreBackend, RpcError> {
        pg.migrate()
            .map_err(|e| redacted_rpc_error(RpcErrorCode::InternalError, &e))?;
        let weak_pg = Arc::downgrade(&pg);
        let mut guard = lock_or_recover(&self.cache);
        guard.retain(|_, e| e.backend.strong_count() > 0);
        if let Some(entry) = guard.get_mut(&key) {
            if entry
                .pg_backend
                .as_ref()
                .is_some_and(|cur| Weak::ptr_eq(cur, &weak_pg))
            {
                entry.read_only = false;
                return Ok(build_opened(pg, redacted, store_key, disable_protected_writes));
            }
            if !entry.read_only {
                if let Some(existing) = entry.backend.upgrade() {
                    return Ok(build_opened(
                        existing,
                        redacted,
                        store_key,
                        disable_protected_writes,
                    ));
                }
            }
        }
        let backend: Arc<dyn StoreBackend> = pg;
        guard.insert(
            key,
            CachedOpenerEntry {
                backend: Arc::downgrade(&backend),
                pg_backend: Some(weak_pg),
                read_only: false,
            },
        );
        Ok(build_opened(
            backend,
            redacted,
            store_key,
            disable_protected_writes,
        ))
    }

    fn open_resolved(
        &self,
        cfg: PostgresConfig,
        disable_protected_writes: bool,
        read_only: bool,
    ) -> Result<OpenedStoreBackend, RpcError> {
        // Never echo credentials back in `StoreOpenResult.path` or error payloads.
        let redacted = cfg.redacted_url();
        let store_key = cfg.canonical_target_key();
        let key = OpenerCacheKey {
            cfg: cfg.clone(),
            disable_protected_writes,
        };

        let lookup = {
            let mut guard = lock_or_recover(&self.cache);
            guard.retain(|_, e| e.backend.strong_count() > 0);
            match guard.get(&key) {
                Some(entry) if read_only || !entry.read_only => match entry.backend.upgrade() {
                    Some(backend) => CacheLookup::Hit(backend),
                    None => CacheLookup::Miss,
                },
                Some(entry) => match entry.pg_backend.as_ref().and_then(Weak::upgrade) {
                    Some(pg) => CacheLookup::Promote(pg),
                    None => CacheLookup::Miss,
                },
                None => CacheLookup::Miss,
            }
        };
        match lookup {
            CacheLookup::Hit(backend) => {
                return Ok(build_opened(
                    backend,
                    redacted,
                    store_key,
                    disable_protected_writes,
                ));
            }
            CacheLookup::Promote(pg) => {
                return self.promote_cached(
                    key,
                    pg,
                    disable_protected_writes,
                    redacted,
                    store_key,
                );
            }
            CacheLookup::Miss => {}
        }

        let (backend, pg_backend) = match &self.factory {
            OpenerFactory::Driver(factory) => {
                let driver = factory(cfg.clone())
                    .map_err(|e| redacted_rpc_error(RpcErrorCode::InternalError, &e))?;
                let bootstrap = if read_only {
                    SchemaBootstrap::VerifyReadOnly
                } else {
                    SchemaBootstrap::Migrate
                };
                let redact_cfg = cfg.clone();
                let concrete = Arc::new(
                    PostgresBackend::from_driver_with_mux(
                        driver,
                        cfg,
                        Arc::clone(&self.listen_mux),
                        bootstrap,
                    )
                    .map_err(|e| schema_open_rpc_error(e, &redact_cfg, &redacted))?,
                );
                let weak_pg = Arc::downgrade(&concrete);
                (concrete as Arc<dyn StoreBackend>, Some(weak_pg))
            }
            OpenerFactory::Backend(_) if read_only => {
                return Err(redacted_rpc_error(
                    RpcErrorCode::InvalidParams,
                    &format!(
                        "postgres read_only store/open cannot open uncached target '{redacted}': \
                         custom backend factory cannot guarantee no-DDL startup"
                    ),
                ));
            }
            OpenerFactory::Backend(factory) => {
                let backend = with_scoped_listen_mux(Arc::clone(&self.listen_mux), || factory(cfg))
                    .map_err(|e| redacted_rpc_error(RpcErrorCode::InternalError, &e))?;
                (backend, None)
            }
        };

        let mut guard = lock_or_recover(&self.cache);
        guard.retain(|_, e| e.backend.strong_count() > 0);
        if let Some(entry) = guard.get_mut(&key) {
            // Reuse a concurrent winner without ever downgrading a writable entry. When this
            // writable open just completed `run_migrations` against the same `OpenerCacheKey`,
            // promote a concurrent driver-backed `read_only` winner in place to keep one pool/hub.
            if read_only || !entry.read_only || entry.pg_backend.is_some() {
                if let Some(existing) = entry.backend.upgrade() {
                    if !read_only {
                        entry.read_only = false;
                    }
                    return Ok(build_opened(
                        existing,
                        redacted,
                        store_key,
                        disable_protected_writes,
                    ));
                }
            }
        }

        guard.insert(
            key,
            CachedOpenerEntry {
                backend: Arc::downgrade(&backend),
                pg_backend,
                read_only,
            },
        );
        Ok(build_opened(
            backend,
            redacted,
            store_key,
            disable_protected_writes,
        ))
    }
}

impl StoreServerBackendOpener for PostgresStoreOpener {
    fn open_backend(&self, params: &StoreOpenParams) -> Result<OpenedStoreBackend, RpcError> {
        let cfg = self
            .opts
            .resolve_open_params(params)
            .map_err(|e| redacted_rpc_error(RpcErrorCode::InvalidParams, &e))?;
        let disable_pw = config_disables_protected_writes(self.opts.effective_config_path(params));
        self.open_resolved(cfg, disable_pw, params.read_only)
    }

    fn default_backend(&self) -> Result<Option<(String, OpenedStoreBackend)>, RpcError> {
        let Some(cfg) = self
            .opts
            .resolve_default_config()
            .map_err(|e| redacted_rpc_error(RpcErrorCode::InvalidParams, &e))?
        else {
            return Ok(None);
        };
        let disable_pw = config_disables_protected_writes(self.opts.config_path.as_deref());
        let opened = self.open_resolved(cfg, disable_pw, false)?;
        Ok(Some((STORE_DEFAULT_ID.to_string(), opened)))
    }

    fn operator_config_path(&self) -> Option<&Path> {
        self.opts.config_path.as_deref()
    }
}

/// Runs the standalone `core::rpc` NDJSON `postgres_store` plugin over `(reader, writer)`.
pub async fn run_plugin_io_with_env<R, W>(
    env: &BTreeMap<String, String>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io_with_config_and_env(None, env, reader, writer).await
}

/// Runs the standalone `core::rpc` NDJSON `postgres_store` plugin over `(reader, writer)` with an
/// optional host `--config` path fallback for `[store.postgres]` resolution.
pub async fn run_plugin_io_with_config_and_env<R, W>(
    config_path: Option<&Path>,
    env: &BTreeMap<String, String>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let opts = PostgresStoreOptions::from_env_map(env).with_config_path(config_path.map(Into::into));
    run_io_postgres_store_server(
        Arc::new(PostgresStoreOpener::new(opts)),
        env,
        reader,
        writer,
    )
    .await
}

/// Runs the standalone fail-closed `postgres_store` `core::rpc` NDJSON server over
/// `(reader, writer)` using a pre-configured [`PostgresStoreOpener`].
pub async fn run_io_postgres_store_server<R, W>(
    opener: Arc<PostgresStoreOpener>,
    env: &BTreeMap<String, String>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    crate::rpc_stdio::serve_postgres_store_io(opener, env, reader, writer)
        .await
        .map_err(|e| redact_uri_passwords_in_text(&e))
}

/// Runs the out-of-process stdio `impromptu-postgres-store` `core::rpc` v1 plugin server.
pub async fn run_stdio_postgres_store_server() -> Result<(), String> {
    run_stdio_postgres_store_server_with_options(PostgresStoreOptions::from_process_env()).await
}

/// Runs the out-of-process stdio `store` v1 plugin server with explicit [`PostgresStoreOptions`].
pub async fn run_stdio_postgres_store_server_with_options(
    opts: PostgresStoreOptions,
) -> Result<(), String> {
    let opener = Arc::new(PostgresStoreOpener::new(opts));
    crate::rpc_stdio::serve_postgres_store_stdio(opener)
        .await
        .map_err(|e| redact_uri_passwords_in_text(&e))
}
