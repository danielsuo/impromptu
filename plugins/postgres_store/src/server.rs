//! `core::rpc` v1 `store` contract adapter for `plugins/postgres_store/`.
//!
//! Reuses `impromptu_store::rpc_server` directly (zero duplicate RPC method wiring) so both the
//! out-of-process `impromptu-postgres-store` stdio binary and the in-process `imp`
//! builtin & Unix-socket store daemon expose the complete, HMAC-authenticated `store` v1 surface.

use crate::backend::PostgresBackend;
use crate::config::{
    is_postgres_url, leading_uri_scheme, ChannelBindingMode, PostgresConfig, PostgresStoreSection,
    SslMode, DEFAULT_LISTEN_CATCHUP_POLL_MS, DEFAULT_TX_POOLER_POLL_MS, ENV_DATABASE_URL,
    ENV_POSTGRES_DATABASE, ENV_POSTGRES_DIRECT_URL, ENV_POSTGRES_SCHEMA, ENV_POSTGRES_SCOPE,
    ENV_POSTGRES_TARGET, ENV_POSTGRES_URL,
};
use crate::listen::{with_scoped_listen_mux, ListenMux};
use crate::schema::validate_pg_schema;
use impromptu_core::config::try_load_config_section;
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{PluginsConfig, CORE_PLUGIN_RPC_VERSION};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_store::rpc_server::{
    run_io_store_server_with_env_and_init, run_stdio_store_server_with_init,
    run_unix_store_server_with_opts_and_init, OpenedStore, StoreInitFn, StoreServerOpener,
    UnixStoreServerOpts,
};
use impromptu_store::{
    redact_store_uri, redact_uri_passwords_in_text, ProtectedWrites, RpcStoreOpener, StoreBackend,
    StoreBackendKind, StoreHooks, StoreOpenParams, REDACTED_URI_PASSWORD, STORE_BACKEND_ENV_SCOPE,
    STORE_BACKEND_ENV_TARGET,
};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};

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
    pub default_scope: Option<String>,
    pub default_schema: Option<String>,
    pub listen_url: Option<String>,
    pub config_path: Option<PathBuf>,
    pub store_initializer: Option<StoreInitFn>,
    /// When `true` and built without `postgres-client`, open a real in-process
    /// [`PostgresBackend`] backed by a single pooled `impromptu-postgres-store driver`
    /// subprocess so `StoreHooks`, `StoreInitFn`, `advance_after_cursor`, and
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
            .field("default_scope", &self.default_scope)
            .field("default_schema", &self.default_schema)
            .field(
                "listen_url",
                &self.listen_url.as_deref().map(redact_store_uri),
            )
            .field("config_path", &self.config_path)
            .field("has_store_initializer", &self.store_initializer.is_some())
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
        Self::from_lookup(lookup)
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

    /// Attaches an authoritative [`StoreInitFn`] (e.g. registering graph schemas and applying
    /// `[store].schema_mode`) invoked once on each newly opened hooked [`PostgresBackend`] store.
    pub fn with_store_initializer(mut self, init: Option<StoreInitFn>) -> Self {
        self.store_initializer = init;
        self
    }

    /// Enables or disables delegating raw `PgDriver` I/O to an out-of-process
    /// `impromptu-postgres-store driver` child when compiled without `postgres-client`.
    pub fn with_oop_driver_fallback(mut self, enabled: bool) -> Self {
        self.oop_driver_fallback = enabled;
        self
    }

    fn effective_store_initializer(&self) -> Option<StoreInitFn> {
        let init = self.store_initializer.clone()?;
        let Some(operator_cfg) = self.config_path.clone() else {
            return Some(init);
        };
        Some(Arc::new(move |store, _cfg_path| {
            init(store, Some(operator_cfg.as_path()))
        }))
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        // `IMP_STORE_TARGET` is shared across all Store backends (including SQLite file paths), so
        // only adopt it as a fallback when it actually carries a `postgres://`/`postgresql://` URI.
        let shared_target = lookup(STORE_BACKEND_ENV_TARGET).filter(|s| is_postgres_url(s));
        Self {
            default_target: lookup(ENV_POSTGRES_URL)
                .or_else(|| lookup(ENV_POSTGRES_DATABASE))
                .or_else(|| lookup(ENV_POSTGRES_TARGET))
                .or(shared_target)
                .or_else(|| lookup(ENV_DATABASE_URL)),
            default_scope: lookup(ENV_POSTGRES_SCOPE).or_else(|| lookup(STORE_BACKEND_ENV_SCOPE)),
            default_schema: lookup(ENV_POSTGRES_SCHEMA),
            listen_url: lookup(ENV_POSTGRES_DIRECT_URL),
            config_path: lookup(ENV_CONFIG_PATH).map(PathBuf::from),
            store_initializer: None,
            oop_driver_fallback: false,
        }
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
    /// 1. `params.read_only == true` -> fail closed (schema bootstrap requires write access).
    /// 2. Target URI: explicit `params.target` > CLI/env `self.default_target` >
    ///    `[store.postgres].{uri, target, database}` from `params.config_path` / `self.config_path`.
    /// 3. Connection, TLS, pooler, and `LISTEN` settings: explicit URI query params >
    ///    env overrides (`IMP_POSTGRES_{SCHEMA,DIRECT_URL}`) > `[store.postgres]` keys > defaults.
    /// 4. Tenant `scope`: explicit `params.scope` > URI `?scope=` > CLI/env `self.default_scope` >
    ///    `[store.postgres].scope` > `"default"`.
    /// 5. Watch catch-up `poll_ms`: explicit `params.poll_ms` > URI `?poll_ms=` >
    ///    `[store.postgres].poll_ms` > topology default (`5000` with `LISTEN`, `250` without).
    pub fn resolve_open_params(&self, params: &StoreOpenParams) -> Result<PostgresConfig, String> {
        if params.read_only {
            return Err(
                "postgres store does not support read_only store/open mode (schema bootstrap requires write access)"
                    .to_string(),
            );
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
        let configured_default = self
            .default_target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| sec.configured_target());
        // Rehydrate an exact redacted echo of this server's own configured default
        // target (for example, `StoreOpenResult.path` passed back by a store-hosted
        // plugin or a redacted `IMP_STORE_TARGET` carried by a worker over a shared
        // Unix socket). Foreign hosts/databases/schemas/scopes never inherit creds.
        let matches_redacted_default = !candidate.is_empty()
            && candidate != STORE_DEFAULT_ID
            && candidate.contains(REDACTED_URI_PASSWORD)
            && configured_default.is_some_and(|def_raw| {
                candidate == redact_store_uri(def_raw)
                    || self
                        .resolve_open_params(&StoreOpenParams {
                            target: STORE_DEFAULT_ID.to_string(),
                            config_path: params.config_path.clone(),
                            ..Default::default()
                        })
                        .is_ok_and(|def_cfg| candidate == def_cfg.redacted_url())
            });
        let trimmed = if candidate.is_empty()
            || candidate == STORE_DEFAULT_ID
            || matches_redacted_default
        {
            configured_default.ok_or_else(|| {
                "postgres store target must be non-empty (pass a postgres:// URL, set [store.postgres].target, or set IMP_POSTGRES_URL)"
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

        Ok(cfg)
    }

    /// Returns `true` when either a CLI/env `default_target` (with a `postgres://`/`postgresql://`
    /// scheme) or a configured `[store.postgres]` target in `self.config_path` is available to seed
    /// the server's `"default"` store. Fails closed if `self.config_path` has a malformed
    /// `[store.postgres]` section or a non-postgres target in `default_target`/`[store.postgres]`.
    fn resolve_default_config(&self) -> Result<Option<PostgresConfig>, String> {
        let sec = match self.config_path.as_deref() {
            Some(path) => PostgresStoreSection::load_from_path(path)?,
            None => PostgresStoreSection::default(),
        };
        let has_target = self
            .default_target
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
            || sec.configured_target().is_some();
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

#[derive(Clone, PartialEq, Eq, Hash)]
struct OpenerCacheKey {
    cfg: PostgresConfig,
    disable_protected_writes: bool,
}

type OpenerCache = Mutex<HashMap<OpenerCacheKey, (Weak<dyn StoreBackend>, Weak<StoreHooks>)>>;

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

fn default_backend_factory(listen_mux: Arc<ListenMux>) -> PostgresBackendFactory {
    Arc::new(move |cfg| {
        PostgresBackend::open_with_mux(cfg, Arc::clone(&listen_mux))
            .map(|b| Arc::new(b) as Arc<dyn StoreBackend>)
    })
}

fn backend_factory_for_options(
    opts: &PostgresStoreOptions,
    listen_mux: Arc<ListenMux>,
) -> PostgresBackendFactory {
    if !opts.oop_driver_fallback || crate::HAS_POSTGRES_CLIENT {
        return default_backend_factory(listen_mux);
    }
    let cfg_path = opts.config_path.clone();
    Arc::new(move |cfg| {
        let opener = RpcStoreOpener::from_config_path(cfg_path.as_deref())?;
        let kind = StoreBackendKind::Plugin(PLUGIN_NAME.to_string());
        if let Some((program, args)) = opener
            .resolve_plugin_cmd(&kind)
            .filter(|(p, _)| p.is_file())
        {
            let same_exe = std::env::current_exe()
                .ok()
                .and_then(|cur| std::fs::canonicalize(cur).ok())
                .is_some_and(|cur| std::fs::canonicalize(&program).ok().as_ref() == Some(&cur));
            if !same_exe {
                let drv = crate::oop_driver::OopPgDriver::new(program, args, cfg.clone())?;
                return PostgresBackend::from_driver_with_mux(
                    Arc::new(drv),
                    cfg,
                    Arc::clone(&listen_mux),
                )
                .map(|b| Arc::new(b) as Arc<dyn StoreBackend>);
            }
        }
        PostgresBackend::open_with_mux(cfg, Arc::clone(&listen_mux))
            .map(|b| Arc::new(b) as Arc<dyn StoreBackend>)
    })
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
#[derive(Clone)]
pub struct PostgresStoreOpener {
    opts: PostgresStoreOptions,
    factory: PostgresBackendFactory,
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
        let listen_mux = Arc::new(ListenMux::default());
        let factory = backend_factory_for_options(&opts, Arc::clone(&listen_mux));
        Self {
            opts,
            factory,
            cache: Arc::new(Mutex::new(HashMap::new())),
            listen_mux,
        }
    }

    /// Constructs an opener with a custom [`PostgresBackendFactory`] (used in hermetic RPC tests to
    /// inject a driver-backed `PostgresBackend` without external network sockets).
    pub fn with_factory(opts: PostgresStoreOptions, factory: PostgresBackendFactory) -> Self {
        Self {
            opts,
            factory,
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

    fn open_resolved(
        &self,
        cfg: PostgresConfig,
        disable_protected_writes: bool,
    ) -> Result<OpenedStore, RpcError> {
        // Never echo credentials back in `StoreOpenResult.path` or error payloads.
        let redacted = cfg.redacted_url();
        let store_key = cfg.canonical_target_key();
        let key = OpenerCacheKey {
            cfg: cfg.clone(),
            disable_protected_writes,
        };

        {
            let mut guard = lock_or_recover(&self.cache);
            guard.retain(|_, (wb, _)| wb.strong_count() > 0);
            if let Some((wb, wh)) = guard.get(&key) {
                if let Some(backend) = wb.upgrade() {
                    let hooks = if disable_protected_writes {
                        None
                    } else {
                        wh.upgrade()
                    };
                    return Ok(OpenedStore {
                        backend,
                        backend_name: STORE_BACKEND_POSTGRES.to_string(),
                        path: Some(redacted),
                        shared_hooks: hooks,
                    });
                }
            }
        }

        let backend = with_scoped_listen_mux(Arc::clone(&self.listen_mux), || (self.factory)(cfg))
            .map_err(|e| {
                RpcError::new(
                    RpcErrorCode::InternalError,
                    redact_uri_passwords_in_text(&e),
                )
            })?;

        let mut guard = lock_or_recover(&self.cache);
        guard.retain(|_, (wb, _)| wb.strong_count() > 0);
        if let Some((wb, wh)) = guard.get(&key) {
            if let Some(existing) = wb.upgrade() {
                let hooks = if disable_protected_writes {
                    None
                } else {
                    wh.upgrade()
                };
                return Ok(OpenedStore {
                    backend: existing,
                    backend_name: STORE_BACKEND_POSTGRES.to_string(),
                    path: Some(redacted),
                    shared_hooks: hooks,
                });
            }
        }

        let (shared_hooks, weak_hooks) = if disable_protected_writes {
            (None, Weak::new())
        } else {
            let hooks = StoreHooks::with_default_policy(
                store_key,
                Arc::clone(&backend),
                ProtectedWrites::default(),
            )
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
            let weak = Arc::downgrade(&hooks);
            (Some(hooks), weak)
        };
        guard.insert(key, (Arc::downgrade(&backend), weak_hooks));
        Ok(OpenedStore {
            backend,
            backend_name: STORE_BACKEND_POSTGRES.to_string(),
            path: Some(redacted),
            shared_hooks,
        })
    }
}

impl StoreServerOpener for PostgresStoreOpener {
    fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        let cfg = self.opts.resolve_open_params(params).map_err(|e| {
            RpcError::new(
                RpcErrorCode::InvalidParams,
                redact_uri_passwords_in_text(&e),
            )
        })?;
        let disable_pw = config_disables_protected_writes(self.opts.effective_config_path(params));
        self.open_resolved(cfg, disable_pw)
    }

    fn default_store(&self) -> Result<Option<(String, OpenedStore)>, RpcError> {
        let Some(cfg) = self.opts.resolve_default_config().map_err(|e| {
            RpcError::new(
                RpcErrorCode::InvalidParams,
                redact_uri_passwords_in_text(&e),
            )
        })?
        else {
            return Ok(None);
        };
        let disable_pw = config_disables_protected_writes(self.opts.config_path.as_deref());
        let opened = self.open_resolved(cfg, disable_pw)?;
        Ok(Some((STORE_DEFAULT_ID.to_string(), opened)))
    }
}

/// Runs the in-process `core::rpc` NDJSON `postgres_store` plugin over `(reader, writer)`.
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

/// Runs the in-process `core::rpc` NDJSON `postgres_store` plugin over `(reader, writer)` with an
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
    run_plugin_io_with_config_env_and_init(config_path, env, None, reader, writer).await
}

/// Variant of [`run_plugin_io_with_config_and_env`] attaching an authoritative [`StoreInitFn`]
/// invoked once on every opened hooked [`PostgresBackend`] store.
pub async fn run_plugin_io_with_config_env_and_init<R, W>(
    config_path: Option<&Path>,
    env: &BTreeMap<String, String>,
    store_initializer: Option<StoreInitFn>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let opts = PostgresStoreOptions::from_env_map(env)
        .with_config_path(config_path.map(Into::into))
        .with_store_initializer(store_initializer);
    run_io_postgres_store_server(
        Arc::new(PostgresStoreOpener::new(opts)),
        env,
        reader,
        writer,
    )
    .await
}

/// Runs the `postgres_store` `core::rpc` NDJSON server over `(reader, writer)` using a
/// pre-configured [`PostgresStoreOpener`] (honoring its [`PostgresStoreOptions::store_initializer`]).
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
    let init = opener.options().effective_store_initializer();
    run_io_store_server_with_env_and_init(
        PLUGIN_NAME,
        Some(PLUGIN_VERSION),
        opener,
        env,
        init,
        reader,
        writer,
    )
    .await
    .map_err(|e| redact_uri_passwords_in_text(&e))
}

/// Runs the out-of-process stdio `impromptu-postgres-store` `core::rpc` v1 plugin server.
pub async fn run_stdio_postgres_store_server() -> Result<(), String> {
    run_stdio_postgres_store_server_with_options(PostgresStoreOptions::from_process_env()).await
}

/// Runs the stdio `store` v1 plugin server with explicit [`PostgresStoreOptions`] (including any
/// configured [`StoreInitFn`]).
pub async fn run_stdio_postgres_store_server_with_options(
    opts: PostgresStoreOptions,
) -> Result<(), String> {
    let init = opts.effective_store_initializer();
    let opener = Arc::new(PostgresStoreOpener::new(opts));
    run_stdio_store_server_with_init(PLUGIN_NAME, Some(PLUGIN_VERSION), opener, init)
        .await
        .map_err(|e| redact_uri_passwords_in_text(&e))
}

/// Runs a shared Unix-domain-socket `store` v1 daemon backed by [`PostgresBackend`] (invoked by
/// `imp store --backend postgres --listen <sock>`), honoring [`PostgresStoreOptions::store_initializer`].
pub async fn run_unix_postgres_store_server_with_options(
    opts: PostgresStoreOptions,
    socket_path: &Path,
) -> Result<(), String> {
    let opts = opts.with_oop_driver_fallback(true);
    let init = opts.effective_store_initializer();
    let opener = Arc::new(PostgresStoreOpener::new(opts));
    run_unix_store_server_with_opts_and_init(
        PLUGIN_NAME,
        Some(PLUGIN_VERSION),
        opener,
        socket_path,
        UnixStoreServerOpts::default(),
        init,
    )
    .await
    .map_err(|e| redact_uri_passwords_in_text(&e))
}

/// Runs a shared Unix-domain-socket `store` v1 daemon backed by [`PostgresBackend`] (invoked by
/// `imp store --backend postgres` and automatic `ensure_store_daemon_for_target` startup).
pub async fn run_unix_postgres_store_server(
    socket_path: &Path,
    default_target: Option<&str>,
    default_scope: Option<&str>,
    opts: UnixStoreServerOpts,
) -> Result<(), String> {
    run_unix_postgres_store_server_with_init(socket_path, default_target, default_scope, opts, None)
        .await
}

/// Variant of [`run_unix_postgres_store_server`] attaching an authoritative [`StoreInitFn`].
pub async fn run_unix_postgres_store_server_with_init(
    socket_path: &Path,
    default_target: Option<&str>,
    default_scope: Option<&str>,
    opts: UnixStoreServerOpts,
    store_initializer: Option<StoreInitFn>,
) -> Result<(), String> {
    let mut pg_opts = PostgresStoreOptions::from_process_env()
        .with_store_initializer(store_initializer)
        .with_oop_driver_fallback(true);
    if let Some(t) = default_target.map(str::trim).filter(|s| !s.is_empty()) {
        pg_opts.default_target = Some(t.to_string());
    }
    if let Some(s) = default_scope.map(str::trim).filter(|s| !s.is_empty()) {
        pg_opts.default_scope = Some(s.to_string());
    }
    let init = pg_opts.effective_store_initializer();
    let opener = Arc::new(PostgresStoreOpener::new(pg_opts));
    run_unix_store_server_with_opts_and_init(
        PLUGIN_NAME,
        Some(PLUGIN_VERSION),
        opener,
        socket_path,
        opts,
        init,
    )
    .await
    .map_err(|e| redact_uri_passwords_in_text(&e))
}
