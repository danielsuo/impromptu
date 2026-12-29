//! `imp store` subcommands (`imp store seed`) for declarative `policy:*`
//! bootstrap and validation without loading `AgentServices`, UI assets, or LLM
//! provider plugins.

use crate::cli::{EngineOpts, OutputFormat};
use crate::store_seed::{
    compose_policy_docs, seed_policy_docs_into_store, validate_seed_owner, SeedApplyOpts,
    SeedItemAction, StoreSeedReport, DEFAULT_SEED_PROFILE,
};
use crate::store_server::{
    effective_http_config_path, non_empty_trimmed, open_store_for_opts, read_non_empty_env,
    resolve_sqlite_http_target, validate_env_var_name, StoreArgs, StoreBackendDriver,
    StoreBackendRegistry, StoreServerCliOpts,
};
use clap::{Args, Subcommand};
use impromptu_postgres_store::validate_argv_url_no_password;
use impromptu_store::{
    human_caller, redact_store_uri, store_caller, Caller, Store, StoreServerAuth,
    DEFAULT_HUMAN_PRINCIPAL,
};
use impromptu_store_http::{BearerToken, HttpStoreBackend, HttpStoreClientConfig};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum StoreSubcommand {
    /// Idempotently seed declarative `policy:*` nodes into a pure Store database.
    Seed(Box<StoreSeedArgs>),
}

#[derive(Args, Clone, Default, PartialEq, Eq)]
pub struct StoreSeedArgs {
    /// Policy profile to seed (OSS `imp` ships `oss`; host-specific rules compose via --extra-policy-file).
    #[arg(long, default_value = DEFAULT_SEED_PROFILE)]
    pub profile: String,
    /// Optional JSON or TOML policy overlay file (`policy:*` map or `[{id, body}]`; repeatable).
    #[arg(long = "extra-policy-file", value_name = "PATH")]
    pub extra_policy_files: Vec<PathBuf>,
    /// Validate and compile all 8 `policy:*` documents and compute diff without mutating the Store.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Enable `multi_user` tenancy on the target Store when seeding.
    #[arg(long = "multi-user")]
    pub multi_user: bool,
    /// Optional `human:<id>` principal to ensure as an active `owner` in `store_members` (requires `--multi-user`; rejects `human:owner`).
    #[arg(long)]
    pub owner: Option<String>,
    /// Remote HTTP(S) `imp store --http` base URL to seed over HTTP instead of opening locally.
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Environment variable name holding the Bearer token for `--url` (requires owner scope).
    #[arg(long = "auth-token-env", value_name = "VAR")]
    pub auth_token_env: Option<String>,
    /// Store backend (`sqlite`, `memory`, `postgres`, or registered/OOP backend).
    #[arg(long)]
    pub backend: Option<String>,
    /// Backend connection URL without an embedded password (use env or `--database-url-file`).
    #[arg(long)]
    pub database_url: Option<String>,
    /// Path to a file containing the backend connection URL.
    #[arg(long = "database-url-file", value_name = "PATH")]
    pub database_url_file: Option<PathBuf>,
    /// Optional multi-tenant scope for scope-capable backends such as `postgres`.
    #[arg(long)]
    pub scope: Option<String>,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

impl fmt::Debug for StoreSeedArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreSeedArgs")
            .field("profile", &self.profile)
            .field("extra_policy_files", &self.extra_policy_files)
            .field("dry_run", &self.dry_run)
            .field("multi_user", &self.multi_user)
            .field("owner", &self.owner)
            .field("url", &self.url.as_deref().map(redact_store_uri))
            .field("auth_token_env", &self.auth_token_env.as_deref().map(crate::store_server::debug_env_var_name))
            .field("backend", &self.backend)
            .field("database_url", &self.database_url.as_deref().map(redact_store_uri))
            .field("database_url_file", &self.database_url_file)
            .field("scope", &self.scope)
            .field("json", &self.json)
            .finish()
    }
}

fn validate_seed_flags(
    seed: &StoreSeedArgs,
    parent: &StoreArgs,
    engine: &EngineOpts,
) -> Result<(), String> {
    if parent.listen.is_some()
        || parent.http.is_some()
        || parent.auth_token_env.is_some()
        || parent.auth_config.is_some()
        || !parent.cors_origins.is_empty()
    {
        return Err(
            "server flags (--listen, --http, --auth-token-env, --auth-config, --cors-origin) cannot be combined with 'imp store seed'"
                .into(),
        );
    }
    if let Some(ref raw_url) = seed.database_url {
        validate_argv_url_no_password("--database-url", raw_url, "IMP_POSTGRES_URL or IMP_DATABASE_URL")?;
    }
    if let Some(ref url) = seed.url {
        validate_argv_url_no_password("--url", url, "--auth-token-env")?;
        if seed.backend.is_some()
            || seed.database_url.is_some()
            || seed.database_url_file.is_some()
            || seed.scope.is_some()
            || engine.store.is_some()
        {
            return Err(
                "--url cannot be combined with --store, --backend, --database-url, --database-url-file, or --scope"
                    .into(),
            );
        }
    }
    if let Some(ref var) = seed.auth_token_env {
        if seed.url.is_none() {
            return Err("--auth-token-env on 'imp store seed' requires --url".into());
        }
        let _ = validate_env_var_name("--auth-token-env", var)?;
    }
    let _ = validate_seed_owner(seed.owner.as_deref(), seed.multi_user.then_some(true))?;
    Ok(())
}

fn format_report(report: &StoreSeedReport, as_json: bool) -> Result<String, String> {
    if as_json {
        return serde_json::to_string_pretty(report).map_err(|e| e.to_string());
    }
    let mut lines = Vec::new();
    let mode = if report.dry_run { "dry-run" } else { "applied" };
    lines.push(format!(
        "imp store seed ({mode}, profile={}): created={} updated={} unchanged={}",
        report.profile, report.created, report.updated, report.unchanged
    ));
    for item in &report.items {
        let act = match item.action {
            SeedItemAction::Create => "create",
            SeedItemAction::Update => "update",
            SeedItemAction::Unchanged => "unchanged",
        };
        lines.push(format!("  - {} [{}]", item.id, act));
    }
    if let Some(ref owner) = report.owner_seeded {
        lines.push(format!("  - owner: {owner}"));
    }
    Ok(lines.join("\n"))
}

pub async fn run_store_seed_command(
    seed: &StoreSeedArgs,
    parent: &StoreArgs,
    engine: &EngineOpts,
) -> Result<(), String> {
    validate_seed_flags(seed, parent, engine)?;
    let docs = compose_policy_docs(&seed.profile, &seed.extra_policy_files)?;

    let apply_opts = SeedApplyOpts {
        profile: seed.profile.trim().to_ascii_lowercase(),
        dry_run: seed.dry_run,
        multi_user: seed.multi_user.then_some(true),
        owner: seed.owner.clone(),
    };

    let report = if let Some(ref raw_url) = seed.url {
        let url = raw_url.trim().to_string();
        let token = match seed.auth_token_env.as_deref() {
            Some(raw_var) => {
                let var = validate_env_var_name("--auth-token-env", raw_var)?;
                let secret = read_non_empty_env(var)
                    .ok_or_else(|| format!("--auth-token-env variable '{var}' is unset or empty"))?;
                BearerToken::new(secret.as_str()).map_err(|e| format!("invalid token: {e}"))?
            }
            None => {
                return Err("--url requires --auth-token-env <VAR> for authenticated seeding".into());
            }
        };
        let cfg = HttpStoreClientConfig::new(url, token);
        let backend = tokio::task::spawn_blocking(move || HttpStoreBackend::connect(cfg))
            .await
            .map_err(|e| format!("HTTP connect task failed: {e}"))?
            .map_err(|e| format!("failed to connect to remote store: {e}"))?;
        let principal = non_empty_trimmed(engine.principal.as_deref())
            .or_else(|| non_empty_trimmed(seed.owner.as_deref()))
            .unwrap_or(DEFAULT_HUMAN_PRINCIPAL);
        let store = Store::from_backend_unhooked(Arc::new(backend));
        let caller = Caller::new(principal);
        tokio::task::spawn_blocking(move || {
            seed_policy_docs_into_store(&store, &caller, &docs, &apply_opts)
        })
        .await
        .map_err(|e| format!("policy seed task failed: {e}"))??
    } else {
        let inferred_backend = if seed.backend.is_none() && parent.backend.is_none() {
            engine.store.as_deref().and_then(|p| {
                let raw = p.to_string_lossy();
                let trimmed = raw.trim();
                if impromptu_store::is_memory_target(trimmed) {
                    Some("memory")
                } else if impromptu_postgres_store::is_postgres_url(trimmed) {
                    Some("postgres")
                } else {
                    None
                }
            })
        } else {
            None
        };
        let backend_ref = seed.backend.as_deref().or(parent.backend.as_deref()).or(inferred_backend);
        let db_url_ref = seed.database_url.as_deref().or(parent.database_url.as_deref());
        let db_file_ref = seed.database_url_file.as_deref().or(parent.database_url_file.as_deref());
        let scope_ref = seed.scope.as_deref().or(parent.scope.as_deref());
        let cli_opts = StoreServerCliOpts {
            listen: None,
            http: None,
            backend: backend_ref,
            database_url: db_url_ref,
            database_url_file: db_file_ref,
            scope: scope_ref,
            store_path: engine.store.as_deref(),
            config_path: engine.config.as_deref(),
            principal: engine.principal.as_deref(),
            auth_token_env: None,
            auth_config: None,
            cors_origins: &[],
            output_format: engine.output_format,
        };
        let cfg_path = effective_http_config_path(cli_opts.config_path)?;
        let registry = StoreBackendRegistry::with_defaults();
        match registry.resolve(&cli_opts) {
            Ok(resolved) => {
                let mut server_auth = StoreServerAuth::from_env()
                    .with_config_path(cfg_path.clone())
                    .with_plugin_roots(Vec::new());
                if seed.multi_user && !seed.dry_run {
                    server_auth = server_auth.with_multi_user(true);
                }
                if matches!(
                    resolved,
                    crate::store_server::ResolvedStoreBackend::Registered(ref e)
                        if matches!(e.driver, StoreBackendDriver::Sqlite)
                ) {
                    match resolve_sqlite_http_target(&cli_opts, cfg_path.as_deref()) {
                        Ok(target)
                            if seed.dry_run
                                && !impromptu_store::is_memory_target(&target)
                                && !std::path::Path::new(&target).exists() =>
                        {
                            // Never create a new SQLite file on disk during `--dry-run`.
                            let mem = impromptu_store::in_memory_store();
                            let caller = store_caller();
                            tokio::task::spawn_blocking(move || {
                                seed_policy_docs_into_store(&mem, &caller, &docs, &apply_opts)
                            })
                            .await
                            .map_err(|e| format!("policy seed task failed: {e}"))??
                        }
                        Ok(target) => {
                            crate::builtins::seed_sqlite_store(
                                target,
                                server_auth,
                                docs,
                                apply_opts,
                            )
                            .await?
                        }
                        Err(_err) if seed.dry_run && engine.store.is_none() && db_url_ref.is_none() && db_file_ref.is_none() => {
                            let mem = impromptu_store::in_memory_store();
                            let caller = store_caller();
                            tokio::task::spawn_blocking(move || {
                                seed_policy_docs_into_store(&mem, &caller, &docs, &apply_opts)
                            })
                            .await
                            .map_err(|e| format!("policy seed task failed: {e}"))??
                        }
                        Err(err) => return Err(err),
                    }
                } else {
                    let (store, caller) = match open_store_for_opts(&resolved, &cli_opts, cfg_path.as_deref(), &server_auth, false).await {
                        Ok(st) => {
                            let caller = if st.hooks().is_some() {
                                store_caller()
                            } else if let Some(p) = non_empty_trimmed(engine.principal.as_deref())
                                .or_else(|| non_empty_trimmed(seed.owner.as_deref()))
                            {
                                Caller::new(p)
                            } else {
                                human_caller()
                            };
                            (st, caller)
                        }
                        Err(_err) if seed.dry_run && engine.store.is_none() && db_url_ref.is_none() && db_file_ref.is_none() => {
                            let mem = impromptu_store::in_memory_store();
                            (mem, store_caller())
                        }
                        Err(err) => return Err(err),
                    };
                    tokio::task::spawn_blocking(move || {
                        seed_policy_docs_into_store(&store, &caller, &docs, &apply_opts)
                    })
                    .await
                    .map_err(|e| format!("policy seed task failed: {e}"))??
                }
            }
            Err(err) => return Err(err),
        }
    };

    let as_json = seed.json || matches!(engine.output_format, OutputFormat::Json | OutputFormat::Jsonl);
    println!("{}", format_report(&report, as_json)?);
    Ok(())
}
