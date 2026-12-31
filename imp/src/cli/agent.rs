//! `imp agent` subcommands (`imp agent mcp` and `imp agent mcp config`).
//!
//! Thin CLI wiring over [`crate::builtins::agent_mcp`] and [`crate::agent_cli::AgentStorePool`].
//! Secrets are never accepted on `argv`: MCP bearer tokens are stored solely as SHA-256 digests in
//! an owner-only (`0600`) `mcp-agents.toml` registry (or read from `--token-env`), and upstream HTTP
//! Store tokens come from `--state-token-env`, `--state-token-file`, `IMP_STORE_TOKEN`,
//! `IMP_STORE_TOKEN_FILE`, or `[store.http]`.

use crate::agent_cli::{
    emit_agent_line, require_http_scope_token_if_scoped, resolve_endpoint_config, AgentArgs,
    AgentStorePool, AgentStorePoolConfig, AmbientCreds, EndpointResolveCtx, StoreEndpointConfig,
    PRIMARY_STORE_ID,
};
use crate::cli::setup::{resolve_config_file, SetupEnv};
use crate::cli::{style, EngineOpts, OutputFormat};
use crate::runtime::spawn_signal_shutdown;
use crate::store_server::{
    debug_env_var_name, read_non_empty_env, validate_env_var_name,
};
use clap::{Args, Subcommand};
use crate::builtins::agent_mcp::{
    format_mcp_endpoint_url, load_token_registry, mint_and_save_agent_entry,
    parse_token_sha256_hex, render_http_client_config, render_stdio_client_config,
    serve_external_mcp_stdio, validate_display_name, validate_external_agent_name,
    ExternalMcpAgent, ExternalMcpConfig, ExternalMcpServer, ExternalMcpStdioConfig,
    McpSessionMode, MintAgentEntryRequest, DEFAULT_EXTERNAL_MCP_BIND, DEFAULT_MCP_TOKENS_FILENAME,
    DEFAULT_SESSION_IDLE_TTL, MCP_HTTP_PATH,
};
use impromptu_postgres_store::validate_argv_url_no_password;
use impromptu_store::{
    is_remote_store_target, redact_store_url_secrets, redact_uri_passwords_in_text,
    resolve_store_url_from_env_lookup, StoreBackend, StoreConfig, STORE_ENV_URL,
    STORE_ENV_URL_FILE,
};
use impromptu_store_http::validate_http_base_url;
use serde_json::json;
use std::fmt;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const MCP_URL_SECRET_HINT: &str =
    "IMP_STORE_URL, IMP_STORE_URL_FILE, --state-url-file, or IMP_STORE_PASSWORD_FILE";

/// Subcommands under `imp agent`.
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum AgentSubcommand {
    /// Serve the external-agent MCP bridge (Streamable HTTP or stdio) or mint client config.
    Mcp(Box<AgentMcpArgs>),
}

/// Subcommands under `imp agent mcp`.
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum AgentMcpSubcommand {
    /// Mint a scoped per-agent MCP bearer token and print ready-to-paste client JSON config.
    Config(Box<AgentMcpConfigArgs>),
}

/// CLI arguments for `imp agent mcp`.
#[derive(Args, Clone, Default, PartialEq, Eq)]
pub struct AgentMcpArgs {
    /// Serve bounded NDJSON MCP over stdin/stdout for a single agent (requires `--name`).
    #[arg(
        long,
        requires = "name",
        conflicts_with_all = ["bind", "allow_origins", "tokens_file", "token_env", "session_idle_ttl_secs"]
    )]
    pub stdio: bool,
    /// Streamable HTTP listen address (defaults to `127.0.0.1:7720`).
    #[arg(long, value_name = "ADDR")]
    pub bind: Option<String>,
    /// Agent identity (canonicalized to `agent:<name>`). Required for `--stdio` and `--token-env`;
    /// optional filter when serving from `--tokens-file`.
    #[arg(long, value_name = "ID")]
    pub name: Option<String>,
    /// Optional human-facing display name (for `--stdio` or `--name` + `--token-env`).
    #[arg(long = "display-name", value_name = "LABEL")]
    pub display_name: Option<String>,
    /// Store target (`http(s)://`, `postgres(ql)://`, `sqlite://`, local path, or `memory://`)
    /// without embedded credentials.
    #[arg(
        long,
        aliases = ["state-url", "store-url"],
        value_name = "URL",
        conflicts_with = "store_url_file"
    )]
    pub endpoint: Option<String>,
    /// Path to a regular file holding the Store target URL (keeps credentials out of `argv`).
    #[arg(long = "state-url-file", alias = "store-url-file", value_name = "PATH")]
    pub store_url_file: Option<PathBuf>,
    /// Path to a regular file holding the PostgreSQL Store password when omitted from the URL.
    #[arg(long = "state-password-file", alias = "store-password-file", value_name = "PATH")]
    pub store_password_file: Option<PathBuf>,
    /// Environment variable name holding the upstream HTTP Store Bearer token (single-agent mode).
    #[arg(long = "state-token-env", alias = "store-token-env", value_name = "VAR")]
    pub store_token_env: Option<String>,
    /// Optional pinned 32-hex-char `store_uid` for the target Store.
    #[arg(long = "state-uid", alias = "store-uid", value_name = "UID")]
    pub store_uid: Option<String>,
    /// Path to the owner-only (`0600`) external MCP agent token registry TOML file.
    #[arg(long = "tokens-file", value_name = "PATH", conflicts_with = "token_env")]
    pub tokens_file: Option<PathBuf>,
    /// Environment variable name holding a single agent's MCP Bearer token (never a raw secret).
    #[arg(long = "token-env", value_name = "VAR", requires = "name")]
    pub token_env: Option<String>,
    /// Repeatable exact `Origin` allowlist entry (`http(s)://host[:port]`; wildcards rejected).
    #[arg(long = "allow-origin", value_name = "ORIGIN")]
    pub allow_origins: Vec<String>,
    /// Pin sessions to each token's single `agent:<name>` actor (with isolated per-session
    /// inbox cursors) instead of spawning a dedicated actor per session UUID. Required for
    /// principal-bound upstream `http(s)://` State endpoints.
    #[arg(long = "static-agent")]
    pub static_agent: bool,
    /// Idle timeout in seconds before an inactive HTTP MCP session is reaped and marked
    /// offline (defaults to `1800`, i.e. 30 minutes).
    #[arg(
        long = "session-idle-ttl-secs",
        value_name = "SECS",
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub session_idle_ttl_secs: Option<u64>,
    /// Opt-in flag allowing plaintext `http://` to non-loopback upstream HTTP Store hosts.
    #[arg(long = "allow-insecure-http")]
    pub allow_insecure_http: bool,
    /// Opt-in flag allowing `sslmode=disable|prefer` on non-loopback TCP PostgreSQL hosts.
    #[arg(long = "allow-insecure-tls")]
    pub allow_insecure_tls: bool,
    /// Optional `imp agent mcp` subcommand (`config`).
    #[command(subcommand)]
    pub command: Option<AgentMcpSubcommand>,
}

impl fmt::Debug for AgentMcpArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentMcpArgs")
            .field("stdio", &self.stdio)
            .field("bind", &self.bind)
            .field("name", &self.name)
            .field("display_name", &self.display_name)
            .field(
                "endpoint",
                &self.endpoint.as_deref().map(redact_store_url_secrets),
            )
            .field("store_url_file", &self.store_url_file)
            .field("store_password_file", &self.store_password_file)
            .field(
                "store_token_env",
                &self.store_token_env.as_deref().map(debug_env_var_name),
            )
            .field("store_uid", &self.store_uid)
            .field("tokens_file", &self.tokens_file)
            .field(
                "token_env",
                &self.token_env.as_deref().map(debug_env_var_name),
            )
            .field("allow_origins", &self.allow_origins)
            .field("static_agent", &self.static_agent)
            .field("session_idle_ttl_secs", &self.session_idle_ttl_secs)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("command", &self.command)
            .finish()
    }
}

impl AgentMcpArgs {
    fn has_serve_flags(&self) -> bool {
        self.stdio
            || self.bind.is_some()
            || self.name.is_some()
            || self.display_name.is_some()
            || self.endpoint.is_some()
            || self.store_url_file.is_some()
            || self.store_password_file.is_some()
            || self.store_token_env.is_some()
            || self.store_uid.is_some()
            || self.tokens_file.is_some()
            || self.token_env.is_some()
            || !self.allow_origins.is_empty()
            || self.static_agent
            || self.session_idle_ttl_secs.is_some()
            || self.allow_insecure_http
            || self.allow_insecure_tls
    }
}

/// CLI arguments for `imp agent mcp config`.
#[derive(Args, Clone, Default, PartialEq, Eq)]
pub struct AgentMcpConfigArgs {
    /// External agent identity (canonicalized to `agent:<name>`, e.g. `muse-personal`).
    #[arg(long, value_name = "ID")]
    pub name: String,
    /// Optional human-facing display name persisted to `spec.display_name`.
    #[arg(long = "display-name", value_name = "LABEL")]
    pub display_name: Option<String>,
    /// Public Streamable HTTP MCP URL to print (defaults to `http://<bind>/mcp`).
    #[arg(long, value_name = "URL", conflicts_with_all = ["bind", "stdio"])]
    pub url: Option<String>,
    /// Listen address used to derive the printed MCP URL (defaults to `127.0.0.1:7720`).
    #[arg(long, value_name = "ADDR", conflicts_with = "stdio")]
    pub bind: Option<String>,
    /// Path to the owner-only (`0600`) external MCP agent token registry TOML file.
    #[arg(long = "tokens-file", value_name = "PATH", conflicts_with = "stdio")]
    pub tokens_file: Option<PathBuf>,
    /// Replace an existing agent's bearer token digest with a freshly minted token.
    #[arg(long, conflicts_with = "stdio")]
    pub rotate: bool,
    /// Print a stdio MCP client JSON config instead of minting an HTTP bearer token.
    #[arg(long)]
    pub stdio: bool,
    /// Optional Store endpoint URL embedded in the printed `--stdio` client config.
    #[arg(long, aliases = ["state-url", "store-url"], value_name = "URL", requires = "stdio")]
    pub endpoint: Option<String>,
    /// Optional env var holding this agent's upstream HTTP Store Bearer token (never a raw secret).
    #[arg(
        long = "state-token-env",
        alias = "store-token-env",
        value_name = "VAR",
        conflicts_with = "store_token_file"
    )]
    pub store_token_env: Option<String>,
    /// Optional path to a file holding this agent's upstream HTTP Store Bearer token.
    #[arg(
        long = "state-token-file",
        alias = "store-token-file",
        value_name = "PATH",
        conflicts_with = "stdio"
    )]
    pub store_token_file: Option<PathBuf>,
}

impl fmt::Debug for AgentMcpConfigArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentMcpConfigArgs")
            .field("name", &self.name)
            .field("display_name", &self.display_name)
            .field("url", &self.url.as_deref().map(redact_store_url_secrets))
            .field("bind", &self.bind)
            .field("tokens_file", &self.tokens_file)
            .field("rotate", &self.rotate)
            .field("stdio", &self.stdio)
            .field(
                "endpoint",
                &self.endpoint.as_deref().map(redact_store_url_secrets),
            )
            .field(
                "store_token_env",
                &self.store_token_env.as_deref().map(debug_env_var_name),
            )
            .field("store_token_file", &self.store_token_file)
            .finish()
    }
}

/// Dispatches `imp agent <subcommand>`.
pub async fn run_agent_subcommand(
    sub: &AgentSubcommand,
    parent: &AgentArgs,
    engine: &EngineOpts,
) -> Result<(), String> {
    if parent.has_peer_flags() {
        return Err(
            "`imp agent` peer flags cannot be placed before a subcommand; pass flags after `imp agent mcp`"
                .into(),
        );
    }
    match sub {
        AgentSubcommand::Mcp(args) => run_agent_mcp(args, engine).await,
    }
}

fn resolve_tokens_file(env: &SetupEnv, explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        return Ok(env.absolutize(p));
    }
    Ok(env
        .config_base_dir()?
        .join("impromptu")
        .join(DEFAULT_MCP_TOKENS_FILENAME))
}

fn parse_bind_addr(raw: Option<&str>) -> Result<SocketAddr, String> {
    let s = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_EXTERNAL_MCP_BIND);
    s.parse::<SocketAddr>()
        .map_err(|e| format!("invalid --bind address '{s}' (expected <ip>:<port>): {e}"))
}

fn resolve_public_mcp_url(args: &AgentMcpConfigArgs) -> Result<String, String> {
    if let Some(raw) = args.url.as_deref() {
        validate_argv_url_no_password("--url", raw, "Authorization: Bearer header")?;
        let norm = validate_http_base_url(raw)
            .map_err(|e| format!("invalid --url: {}", redact_uri_passwords_in_text(&e)))?;
        if norm.ends_with(MCP_HTTP_PATH) {
            return Ok(norm);
        }
        return Ok(format!("{}{MCP_HTTP_PATH}", norm.trim_end_matches('/')));
    }
    let addr = parse_bind_addr(args.bind.as_deref())?;
    Ok(format_mcp_endpoint_url(addr))
}

fn run_agent_mcp_config(args: &AgentMcpConfigArgs, engine: &EngineOpts) -> Result<(), String> {
    let name = validate_external_agent_name(&args.name)?;
    let principal = format!("agent:{name}");
    let store_token_env = args
        .store_token_env
        .as_deref()
        .map(|v| validate_env_var_name("--state-token-env", v).map(str::to_string))
        .transpose()?;
    let as_json = matches!(engine.output_format, OutputFormat::Json | OutputFormat::Jsonl);

    if args.stdio {
        if let Some(ref ep) = args.endpoint {
            if is_remote_store_target(ep) || ep.contains("://") {
                validate_argv_url_no_password("--endpoint", ep, MCP_URL_SECRET_HINT)?;
            }
        }
        let client_config = render_stdio_client_config(
            &name,
            args.endpoint.as_deref(),
            store_token_env.as_deref(),
        );
        if as_json {
            return style::print_json(&json!({
                "transport": "stdio",
                "agent": principal,
                "name": name,
                "client_config": client_config,
            }));
        }
        let pretty = serde_json::to_string_pretty(&client_config)
            .map_err(|e| format!("serialize MCP client config: {e}"))?;
        println!("Agent: {principal}");
        println!("Transport: stdio");
        println!("\nClient JSON config:\n{pretty}");
        let _ = std::io::stdout().flush();
        return Ok(());
    }

    let env = SetupEnv::from_process()?;
    let tokens_file = resolve_tokens_file(&env, args.tokens_file.as_deref())?;
    let url = resolve_public_mcp_url(args)?;
    let store_token_file = args.store_token_file.as_deref().map(|p| env.absolutize(p));
    let minted = mint_and_save_agent_entry(
        &tokens_file,
        MintAgentEntryRequest {
            name: name.clone(),
            display_name: args.display_name.clone(),
            store_token_env,
            store_token_file,
            rotate: args.rotate,
        },
    )?;
    let client_config = render_http_client_config(&url, minted.token.as_str());
    if as_json {
        return style::print_json(&json!({
            "transport": "streamable-http",
            "agent": principal,
            "name": minted.entry.name,
            "display_name": minted.entry.effective_display_name(),
            "url": url,
            "bearer_token": minted.token.as_str(),
            "tokens_file": tokens_file.display().to_string(),
            "rotated": minted.rotated,
            "client_config": client_config,
        }));
    }
    let pretty = serde_json::to_string_pretty(&client_config)
        .map_err(|e| format!("serialize MCP client config: {e}"))?;
    let action = if minted.rotated { "rotated" } else { "minted" };
    println!("Agent: {principal} ({action})");
    println!("Display name: {}", minted.entry.effective_display_name());
    println!("URL: {url}");
    println!("Bearer token (shown once): {}", minted.token.as_str());
    println!("Tokens file: {}", tokens_file.display());
    println!("\nClient JSON config:\n{pretty}");
    println!(
        "\nStart (or restart) the server with: imp agent mcp --tokens-file {}",
        tokens_file.display()
    );
    let _ = std::io::stdout().flush();
    Ok(())
}

struct ResolvedTarget {
    url: Option<String>,
    url_file: Option<PathBuf>,
    scope: Option<String>,
    flag: &'static str,
    from_argv: bool,
    config_path: Option<PathBuf>,
}

fn resolve_store_target(
    args: &AgentMcpArgs,
    engine: &EngineOpts,
    env: &SetupEnv,
) -> Result<ResolvedTarget, String> {
    if let Some(raw) = args.endpoint.as_deref() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("--endpoint must not be empty".into());
        }
        if is_remote_store_target(trimmed) || trimmed.contains("://") {
            validate_argv_url_no_password("--endpoint", trimmed, MCP_URL_SECRET_HINT)?;
        }
        return Ok(ResolvedTarget {
            url: Some(trimmed.to_string()),
            url_file: None,
            scope: None,
            flag: "--endpoint",
            from_argv: true,
            config_path: engine.config.clone(),
        });
    }
    if let Some(ref file) = args.store_url_file {
        return Ok(ResolvedTarget {
            url: None,
            url_file: Some(file.clone()),
            scope: None,
            flag: "--state-url-file",
            from_argv: false,
            config_path: engine.config.clone(),
        });
    }
    if let Some(ref sp) = engine.store {
        let trimmed = sp.to_string_lossy().trim().to_string();
        if trimmed.is_empty() {
            return Err("--state must not be empty".into());
        }
        return Ok(ResolvedTarget {
            url: Some(trimmed),
            url_file: None,
            scope: None,
            flag: "--state",
            from_argv: true,
            config_path: engine.config.clone(),
        });
    }
    if let Some(env_url) = resolve_store_url_from_env_lookup(|k| std::env::var(k).ok())? {
        return Ok(ResolvedTarget {
            url: Some(env_url.as_str().to_string()),
            url_file: None,
            scope: None,
            flag: STORE_ENV_URL,
            from_argv: false,
            config_path: engine.config.clone(),
        });
    }
    let cfg_path = if let Some(ref explicit) = engine.config {
        if !explicit.is_file() {
            return Err(format!("--config '{}' does not exist", explicit.display()));
        }
        Some(explicit.clone())
    } else {
        resolve_config_file(env, None).ok().filter(|p| p.is_file())
    };
    if let Some(cfg_path) = cfg_path {
        let sc = StoreConfig::load_from_path(Some(&cfg_path))?;
        let resolved = sc.resolve_primary_target(None)?;
        let target = resolved.target.ok_or_else(|| {
            format!(
                "imp agent mcp requires --endpoint <URL>, --state-url-file <PATH>, {STORE_ENV_URL}, {STORE_ENV_URL_FILE}, or a configured [store] target in '{}'",
                cfg_path.display()
            )
        })?;
        return Ok(ResolvedTarget {
            url: Some(target),
            url_file: None,
            scope: resolved.scope,
            flag: "[store]",
            from_argv: false,
            config_path: Some(cfg_path),
        });
    }
    Err(format!(
        "imp agent mcp requires --endpoint <URL>, --state-url-file <PATH>, {STORE_ENV_URL}, {STORE_ENV_URL_FILE}, or --config <PATH> with [store]"
    ))
}

struct AgentStoreCreds<'a> {
    agent_name: &'a str,
    token_env: Option<&'a str>,
    token_file: Option<&'a Path>,
    ambient_creds: AmbientCreds,
}

fn build_pool_config(
    target: &ResolvedTarget,
    args: &AgentMcpArgs,
    engine: &EngineOpts,
    creds: AgentStoreCreds<'_>,
) -> Result<AgentStorePoolConfig, String> {
    let ep = StoreEndpointConfig {
        url: target.url.clone(),
        url_file: target.url_file.clone(),
        token_env: creds.token_env.map(str::to_string),
        token_file: creds.token_file.map(Path::to_path_buf),
        password_file: args.store_password_file.clone(),
        scope: target.scope.clone(),
        scope_token_env: engine.scope_token_env.clone(),
        store_uid: args.store_uid.clone(),
        ..Default::default()
    };
    let (primary, primary_scoped) = resolve_endpoint_config(
        PRIMARY_STORE_ID.to_string(),
        &ep,
        &EndpointResolveCtx {
            flag: target.flag,
            token_flag: "--state-token-env",
            scope_token_flag: "--scope-token-env",
            from_argv: target.from_argv,
            ambient_creds: creds.ambient_creds,
            allow_insecure_http: args.allow_insecure_http,
            allow_insecure_tls: args.allow_insecure_tls,
            config_path: target.config_path.as_deref(),
        },
    )?;
    require_http_scope_token_if_scoped(
        PRIMARY_STORE_ID,
        engine.scope_id.as_deref(),
        primary_scoped,
    )?;
    Ok(AgentStorePoolConfig {
        agent_name: Some(creds.agent_name.to_string()),
        role: None,
        allow_insecure_http: args.allow_insecure_http,
        allow_insecure_tls: args.allow_insecure_tls,
        primary,
        secondary: Vec::new(),
    })
}

async fn connect_store_backend(
    pool_cfg: AgentStorePoolConfig,
) -> Result<(Arc<dyn StoreBackend>, String), String> {
    let pool = tokio::task::spawn_blocking(move || AgentStorePool::connect(pool_cfg))
        .await
        .map_err(|e| format!("agent mcp connect task failed: {e}"))??;
    let primary = pool.primary();
    let backend = primary.store().as_hooked_backend();
    let redacted = primary.base_url().to_string();
    Ok((backend, redacted))
}

enum PendingMcpSecret {
    Digest([u8; 32]),
    Plaintext(impromptu_core::redact::ZeroizingSecret),
}

struct PendingAgentSpec {
    name: String,
    display_name: String,
    secret: PendingMcpSecret,
    store_token_env: Option<String>,
    store_token_file: Option<PathBuf>,
}

fn load_pending_http_agents(
    args: &AgentMcpArgs,
    env: &SetupEnv,
) -> Result<Vec<PendingAgentSpec>, String> {
    if let Some(ref raw_var) = args.token_env {
        let var = validate_env_var_name("--token-env", raw_var)?;
        let raw_name = args
            .name
            .as_deref()
            .ok_or_else(|| "--token-env requires --name <ID>".to_string())?;
        let name = validate_external_agent_name(raw_name)?;
        let display_name = validate_display_name(args.display_name.as_deref(), &name)?;
        let secret = read_non_empty_env(var).ok_or_else(|| {
            format!("MCP token environment variable '{var}' is missing or empty")
        })?;
        return Ok(vec![PendingAgentSpec {
            name,
            display_name,
            secret: PendingMcpSecret::Plaintext(impromptu_core::redact::ZeroizingSecret::new(
                secret.as_str(),
            )),
            store_token_env: None,
            store_token_file: None,
        }]);
    }

    let tokens_file = resolve_tokens_file(env, args.tokens_file.as_deref())?;
    if std::fs::symlink_metadata(&tokens_file)
        .err()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return Err(format!(
            "no external MCP agent tokens found at '{}'; run `imp agent mcp config --name <id>` first (or pass --tokens-file / --name + --token-env)",
            tokens_file.display()
        ));
    }
    let reg = load_token_registry(&tokens_file)?;
    let filter_name = args
        .name
        .as_deref()
        .map(validate_external_agent_name)
        .transpose()?;
    if args.display_name.is_some() && filter_name.is_none() {
        return Err("--display-name requires --name when serving from a tokens file".into());
    }
    let mut out = Vec::new();
    for entry in reg.agents {
        if filter_name.as_deref().is_some_and(|f| f != entry.name) {
            continue;
        }
        let digest = parse_token_sha256_hex(&entry.token_sha256)?;
        let display_name = if args.display_name.is_some() {
            validate_display_name(args.display_name.as_deref(), &entry.name)?
        } else {
            entry.effective_display_name().to_string()
        };
        out.push(PendingAgentSpec {
            name: entry.name,
            display_name,
            secret: PendingMcpSecret::Digest(digest),
            store_token_env: entry.store_token_env,
            store_token_file: entry.store_token_file,
        });
    }
    if out.is_empty() {
        return match filter_name {
            Some(name) => Err(format!(
                "external MCP agent 'agent:{name}' is not registered in '{}'; run `imp agent mcp config --name {name}`",
                tokens_file.display()
            )),
            None => Err(format!(
                "no external MCP agent tokens configured in '{}'; run `imp agent mcp config --name <id>` first",
                tokens_file.display()
            )),
        };
    }
    Ok(out)
}

fn require_static_agent_for_http(
    is_http: bool,
    session_mode: McpSessionMode,
    agent_name: &str,
) -> Result<(), String> {
    if is_http && session_mode == McpSessionMode::Dynamic {
        return Err(format!(
            "upstream HTTP State token for 'agent:{agent_name}' is bound to a single principal \
             and cannot spawn dynamic per-session agent actors; pass --static-agent to pin \
             sessions to 'agent:{agent_name}' (with isolated per-session inbox cursors), or \
             connect to a direct State target (sqlite://, postgres://, or local path)"
        ));
    }
    Ok(())
}

/// Dispatches `imp mcp` and `imp agent mcp`.
pub async fn run_agent_mcp(args: &AgentMcpArgs, engine: &EngineOpts) -> Result<(), String> {
    if let Some(ref sub) = args.command {
        if args.has_serve_flags() {
            return Err(
                "`imp agent mcp` serve flags cannot be placed before `config`; pass flags after `imp agent mcp config`"
                    .into(),
            );
        }
        return match sub {
            AgentMcpSubcommand::Config(cfg) => run_agent_mcp_config(cfg, engine),
        };
    }

    if let Some(ref raw_var) = args.store_token_env {
        let _ = validate_env_var_name("--state-token-env", raw_var)?;
    }
    let session_mode = if args.static_agent {
        McpSessionMode::Static
    } else {
        McpSessionMode::Dynamic
    };
    let env = SetupEnv::from_process()?;
    let target = resolve_store_target(args, engine, &env)?;

    if args.stdio {
        let raw_name = args
            .name
            .as_deref()
            .ok_or_else(|| "`imp agent mcp --stdio` requires --name <ID>".to_string())?;
        let name = validate_external_agent_name(raw_name)?;
        let display_name = validate_display_name(args.display_name.as_deref(), &name)?;
        let pool_cfg = build_pool_config(
            &target,
            args,
            engine,
            AgentStoreCreds {
                agent_name: &name,
                token_env: args.store_token_env.as_deref(),
                token_file: None,
                ambient_creds: AmbientCreds::All,
            },
        )?;
        require_static_agent_for_http(pool_cfg.primary.target.is_http(), session_mode, &name)?;
        let (backend, _) = connect_store_backend(pool_cfg).await?;
        let mut stdio_cfg = ExternalMcpStdioConfig::new(name, backend);
        stdio_cfg.display_name = Some(display_name);
        stdio_cfg.session_mode = session_mode;
        let shutdown = CancellationToken::new();
        let sig_task = spawn_signal_shutdown(&shutdown);
        let res = serve_external_mcp_stdio(stdio_cfg, shutdown.clone()).await;
        shutdown.cancel();
        sig_task.abort();
        return res;
    }

    let bind_addr = parse_bind_addr(args.bind.as_deref())?;
    let pending = load_pending_http_agents(args, &env)?;
    let single_agent = pending.len() == 1;
    if !single_agent && args.store_token_env.is_some() {
        return Err(
            "--state-token-env applies only to a single agent; configure per-agent --state-token-env or --state-token-file via `imp agent mcp config --name <id>`"
                .into(),
        );
    }
    if !single_agent && engine.scope_token_env.is_some() {
        return Err(
            "--scope-token-env applies only to a single agent; configure per-agent credentials via `imp agent mcp config --name <id>`"
                .into(),
        );
    }

    let mut agents = Vec::with_capacity(pending.len());
    let mut shared_direct: Option<(Arc<dyn StoreBackend>, String)> = None;
    let mut store_label = String::new();
    for spec in pending {
        let (backend, redacted) = if let Some(ref shared) = shared_direct {
            if spec.store_token_env.is_some() || spec.store_token_file.is_some() {
                return Err(format!(
                    "agent '{}' specifies HTTP Store token credentials, but target Store is not http(s)://",
                    spec.name
                ));
            }
            shared.clone()
        } else {
            let tok_env = spec
                .store_token_env
                .as_deref()
                .or_else(|| single_agent.then_some(args.store_token_env.as_deref()).flatten());
            let pool_cfg = build_pool_config(
                &target,
                args,
                engine,
                AgentStoreCreds {
                    agent_name: &spec.name,
                    token_env: tok_env,
                    token_file: spec.store_token_file.as_deref(),
                    ambient_creds: if single_agent {
                        AmbientCreds::All
                    } else {
                        AmbientCreds::PostgresOnly
                    },
                },
            )
            .map_err(|e| {
                if !single_agent && tok_env.is_none() && spec.store_token_file.is_none() {
                    format!(
                        "agent '{}': {e} (for multi-agent HTTP Stores, configure per-agent --state-token-env or --state-token-file via `imp agent mcp config --name {}`)",
                        spec.name, spec.name
                    )
                } else {
                    format!("agent '{}': {e}", spec.name)
                }
            })?;
            let is_http = pool_cfg.primary.target.is_http();
            require_static_agent_for_http(is_http, session_mode, &spec.name)?;
            let connected = connect_store_backend(pool_cfg)
                .await
                .map_err(|e| format!("agent '{}': {e}", spec.name))?;
            if !is_http {
                shared_direct = Some(connected.clone());
            }
            connected
        };
        if store_label.is_empty() {
            store_label = redacted;
        }
        let agent = match spec.secret {
            PendingMcpSecret::Digest(d) => {
                ExternalMcpAgent::from_token_digest(&spec.name, Some(&spec.display_name), d, backend)?
            }
            PendingMcpSecret::Plaintext(tok) => ExternalMcpAgent::from_plaintext_token(
                &spec.name,
                Some(&spec.display_name),
                tok.as_str(),
                backend,
            )?,
        };
        agents.push(agent);
    }

    let session_idle_ttl = args
        .session_idle_ttl_secs
        .map_or(DEFAULT_SESSION_IDLE_TTL, Duration::from_secs);
    let server = ExternalMcpServer::bind(ExternalMcpConfig {
        bind_addr,
        agents,
        allowed_origins: args.allow_origins.clone(),
        session_mode,
        session_idle_ttl,
        ..Default::default()
    })
    .await?;
    let desc = server.descriptor().clone();
    emit_agent_line(
        engine.output_format,
        &json!({
            "event": "mcp.listening",
            "transport": "streamable-http",
            "listen_addr": desc.listen_addr.to_string(),
            "url": desc.endpoint_url,
            "store": store_label,
            "session_mode": desc.session_mode.as_str(),
            "agents": desc.agents,
        }),
        &format!(
            "imp mcp listening on {} (store: {store_label}, session_mode: {}, agents: {})",
            desc.endpoint_url,
            desc.session_mode.as_str(),
            desc.agents.join(", ")
        ),
    );

    let shutdown = CancellationToken::new();
    let sig_task = spawn_signal_shutdown(&shutdown);
    shutdown.cancelled().await;
    sig_task.abort();
    server.shutdown().await;
    Ok(())
}
