//! Owner-facing `imp state scope` CLI control plane over domain-free Store Scopes
//! (`scope_id`, `read`/`write`, monotonic `epoch`, and opaque
//! `policy:scope:<id>:<pkg>` JSON), supporting local SQLite (`--state`) and
//! remote `store_http` (`--url` + `--auth-token-env`).

use crate::cli::{EngineOpts, OutputFormat};
use crate::scope_binding::{
    nearest_scope_descriptor, principal_node_is_revoked, redact_scope_error,
    resolve_store_scope_secret, send_scope_http_json, validate_scope_http_url,
    validate_scope_ttl_ms, ScopeSecretLookup, DEFAULT_TURN_SCOPE_TTL_SECS,
};
use crate::store_server::{
    debug_env_var_name, effective_http_config_path, non_empty_trimmed, read_bounded_text_file,
    read_non_empty_env, resolve_sqlite_http_target, validate_env_var_name, StoreServerCliOpts,
};
use clap::{Args, Subcommand};
use impromptu_core::state::{
    is_actor_principal, is_human_principal, is_store_principal,
    resolve_store_members_caller_auth, validate_caller_principal, CommitPrivilege,
    CommitProvenance,
};
use impromptu_postgres_store::validate_argv_url_no_password;
use impromptu_store::policy::owned_agent_namespace_owner;
use impromptu_store::{
    is_memory_target, redact_store_uri, scope_policy_node_id, validate_scope_id, Caller,
    ScopeDescriptor, Store, StoreServerAuth, DEFAULT_HUMAN_PRINCIPAL, STORE_ADMIN_TOKEN_ENV,
};
use impromptu_store_http::{
    BearerToken, CreateScopeRequest, HttpStoreBackend, HttpStoreClientConfig,
    MintScopeTokenRequest, ScopeDescriptorResponse, ScopeTokenResponse, MAX_SCOPE_TOKEN_SCOPES,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zeroize::Zeroizing;

const MAX_POLICY_JSON_BYTES: usize = 1024 * 1024;
const SCOPE_TOKEN_TYPE: &str = "Bearer";

/// Top-level arguments for `imp state scope`.
///
/// Local SQLite targets use the global `--state <PATH>` flag attached by
/// [`crate::cli::augment_non_ui_global_store`]; remote targets use `--url` +
/// `--auth-token-env`. Secrets are never accepted directly in `argv`.
#[derive(Args, Clone, PartialEq, Eq)]
pub struct ScopeArgs {
    /// Remote HTTP(S) `imp state --http` base URL (mutually exclusive with `--state`).
    #[arg(long, global = true, value_name = "URL")]
    pub url: Option<String>,
    /// Environment variable name holding the Bearer token for `--url` (never pass a raw secret).
    #[arg(id = "scope_auth_token_env", long = "auth-token-env", global = true, value_name = "VAR")]
    pub auth_token_env: Option<String>,
    /// Opt-in flag allowing plaintext `http://` to non-loopback hosts with `--url`.
    #[arg(long = "allow-insecure-http", global = true)]
    pub allow_insecure_http: bool,
    #[command(subcommand)]
    pub command: ScopeSubcommand,
}

impl fmt::Debug for ScopeArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeArgs")
            .field("url", &self.url.as_deref().map(redact_store_uri))
            .field(
                "auth_token_env",
                &self.auth_token_env.as_deref().map(debug_env_var_name),
            )
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("command", &self.command)
            .finish()
    }
}

/// Subcommands for `imp state scope`.
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum ScopeSubcommand {
    /// Create a new Scope descriptor (`policy:scope:<id>`) at `epoch = 1`.
    Create {
        /// Canonical scope ID (`/`-delimited lowercase `[a-z0-9._-]`, no `:`).
        id: String,
        /// Optional canonical `human:<id>` owner (defaults to `--principal` / authenticated owner).
        #[arg(long, value_name = "PRINCIPAL")]
        owner: Option<String>,
    },
    /// Show an existing Scope descriptor (`scope_id`, `epoch`, `owner`).
    Show {
        /// Canonical scope ID.
        id: String,
    },
    /// Atomically increment a Scope's monotonic `epoch`, revoking prior-epoch `ScopeToken`s.
    #[command(name = "bump-epoch")]
    BumpEpoch {
        /// Canonical scope ID.
        id: String,
    },
    /// Mint an HMAC-signed `ScopeToken` pinned to live per-Scope epochs.
    Mint(ScopeMintArgs),
    /// Write an opaque owner-protected package policy JSON node at `policy:scope:<id>:<pkg>`.
    #[command(name = "set-policy")]
    SetPolicy {
        /// Canonical scope ID.
        id: String,
        /// Package policy key (e.g. `shell`, `github`).
        pkg: String,
        /// Opaque JSON payload or `@<path>` pointing to a JSON file.
        #[arg(long = "policy", value_name = "JSON_OR_@FILE")]
        policy_json: String,
    },
    /// Read an opaque package policy JSON node at `policy:scope:<id>:<pkg>`.
    #[command(name = "get-policy")]
    GetPolicy {
        /// Canonical scope ID.
        id: String,
        /// Package policy key.
        pkg: String,
    },
}

/// Arguments for `imp state scope mint`.
#[derive(Args, Clone, PartialEq, Eq)]
pub struct ScopeMintArgs {
    /// Canonical actor principal (`agent:<id>` or `human:<id>`).
    #[arg(long, value_name = "ACTOR")]
    pub actor: String,
    /// Comma-separated canonical `read_scopes` (e.g. `proj-a,shared`).
    #[arg(long, value_name = "SCOPES", value_delimiter = ',')]
    pub read: Vec<String>,
    /// Comma-separated canonical `write_scopes` (e.g. `proj-a`).
    #[arg(long, value_name = "SCOPES", value_delimiter = ',')]
    pub write: Vec<String>,
    /// Token lifetime in seconds (`1..=86400`).
    #[arg(long = "ttl-secs", default_value_t = DEFAULT_TURN_SCOPE_TTL_SECS, value_name = "N")]
    pub ttl_secs: u64,
    /// Optional env var holding the 64-hex-char signing secret for local `--state` minting.
    #[arg(
        long = "secret-env",
        value_name = "VAR",
        conflicts_with = "secret_file"
    )]
    pub secret_env: Option<String>,
    /// Optional path to a 64-hex-char signing secret file for local `--state` minting.
    #[arg(
        long = "secret-file",
        value_name = "PATH",
        conflicts_with = "secret_env"
    )]
    pub secret_file: Option<PathBuf>,
}

impl fmt::Debug for ScopeMintArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeMintArgs")
            .field("actor", &self.actor)
            .field("read", &self.read)
            .field("write", &self.write)
            .field("ttl_secs", &self.ttl_secs)
            .field(
                "secret_env",
                &self.secret_env.as_deref().map(debug_env_var_name),
            )
            .field("secret_file", &self.secret_file)
            .finish()
    }
}

fn wants_json(fmt: OutputFormat) -> bool {
    matches!(fmt, OutputFormat::Json | OutputFormat::Jsonl)
}

fn parse_scope_list(raw: &[String]) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    for item in raw {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let clean = validate_scope_id(trimmed).map_err(|e| e.to_string())?;
        out.insert(clean.to_string());
    }
    Ok(out)
}

fn parse_policy_json_arg(raw: &str) -> Result<Value, String> {
    if let Some(path_str) = raw.strip_prefix('@') {
        let path_trimmed = path_str.trim();
        if path_trimmed.is_empty() {
            return Err("--policy @<file> requires a non-empty file path".into());
        }
        let text = read_bounded_text_file(
            "--policy",
            Path::new(path_trimmed),
            MAX_POLICY_JSON_BYTES as u64,
        )?;
        serde_json::from_str::<Value>(&text)
            .map_err(|e| format!("invalid policy JSON in '{path_trimmed}': {e}"))
    } else {
        if raw.len() > MAX_POLICY_JSON_BYTES {
            return Err(format!(
                "--policy payload exceeds {MAX_POLICY_JSON_BYTES} bytes"
            ));
        }
        serde_json::from_str::<Value>(raw).map_err(|e| format!("invalid policy JSON: {e}"))
    }
}

fn validate_remote_url(raw_url: &str, allow_insecure_http: bool) -> Result<String, String> {
    validate_argv_url_no_password("--url", raw_url, "--auth-token-env")?;
    validate_scope_http_url(raw_url, allow_insecure_http, &[])
        .map_err(|e| format!("invalid --url: {e}"))
}

fn validate_scope_flags(args: &ScopeArgs, engine: &EngineOpts) -> Result<(), String> {
    if args.url.is_some() {
        if engine.store.is_some() || !engine.stores.is_empty() {
            return Err("--url cannot be combined with --state or --states".into());
        }
        if let ScopeSubcommand::Mint(ref mint) = args.command {
            if mint.secret_env.is_some() || mint.secret_file.is_some() {
                return Err(
                    "--secret-env and --secret-file apply only to local --state minting (not --url)"
                        .into(),
                );
            }
        }
    } else {
        if args.auth_token_env.is_some() {
            return Err("--auth-token-env on 'imp state scope' requires --url".into());
        }
        if args.allow_insecure_http {
            return Err("--allow-insecure-http on 'imp state scope' requires --url".into());
        }
    }
    if let Some(ref var) = args.auth_token_env {
        let _ = validate_env_var_name("--auth-token-env", var)?;
    }
    if let ScopeSubcommand::Mint(ref mint) = args.command {
        if let Some(ref var) = mint.secret_env {
            let _ = validate_env_var_name("--secret-env", var)?;
        }
    }
    Ok(())
}

fn format_descriptor(desc: &ScopeDescriptor, as_json: bool) -> Result<String, String> {
    if as_json {
        super::style::format_json(&ScopeDescriptorResponse {
            ok: true,
            scope: desc.clone(),
        })
    } else {
        Ok(format!(
            "scope={} epoch={} owner={}",
            desc.scope_id, desc.epoch, desc.owner
        ))
    }
}

fn format_token_response(resp: &ScopeTokenResponse, as_json: bool) -> Result<String, String> {
    if as_json {
        super::style::format_json(resp)
    } else {
        Ok(resp.token.clone())
    }
}

fn format_policy_output(
    scope_id: &str,
    pkg: &str,
    node_id: &str,
    version: u64,
    body: &Value,
    as_json: bool,
) -> Result<String, String> {
    if as_json {
        super::style::format_json(&json!({
            "ok": true,
            "id": node_id,
            "scope_id": scope_id,
            "package": pkg,
            "version": version,
            "policy": body,
        }))
    } else {
        super::style::format_json(body)
    }
}

fn local_human_caller(engine: &EngineOpts) -> Result<Caller, String> {
    let raw = non_empty_trimmed(engine.principal.as_deref()).unwrap_or(DEFAULT_HUMAN_PRINCIPAL);
    if !is_human_principal(raw) {
        return Err(format!(
            "permission denied: 'imp state scope' caller must be a canonical 'human:<id>' principal (got '{raw}')"
        ));
    }
    Ok(Caller::raw(raw.to_string()))
}

fn resolve_local_sqlite_target(engine: &EngineOpts) -> Result<(String, Option<PathBuf>), String> {
    let cfg_path = effective_http_config_path(engine.config.as_deref())?;
    let cli_opts = StoreServerCliOpts {
        listen: None,
        http: None,
        backend: Some("sqlite"),
        database_url: None,
        database_url_file: None,
        scope: None,
        store_path: engine.store.as_deref(),
        config_path: engine.config.as_deref(),
        principal: engine.principal.as_deref(),
        auth_token_env: None,
        auth_config: None,
        cors_origins: &[],
        output_format: engine.output_format,
    };
    let target = resolve_sqlite_http_target(&cli_opts, cfg_path.as_deref())?;
    Ok((target, cfg_path))
}

fn sqlite_fs_path(target: &str) -> Option<&Path> {
    let trimmed = target.trim();
    if is_memory_target(trimmed) {
        return None;
    }
    let stripped = trimmed.strip_prefix("sqlite://").unwrap_or(trimmed);
    Some(Path::new(stripped))
}

async fn open_local_store(
    target: &str,
    cfg_path: Option<PathBuf>,
    read_only: bool,
    must_exist: bool,
) -> Result<Store, String> {
    if must_exist {
        if let Some(p) = sqlite_fs_path(target) {
            if !p.exists() {
                return Err(format!("store database '{}' does not exist", p.display()));
            }
        }
    }
    let is_fresh = !read_only
        && !must_exist
        && sqlite_fs_path(target).is_none_or(|p| !p.exists());
    let bootstrap_owner = if is_fresh {
        crate::store_server::fresh_local_solo_bootstrap_owner(cfg_path.as_deref())?
    } else {
        None
    };
    let server_auth = StoreServerAuth::from_env()
        .with_config_path(cfg_path)
        .with_plugin_roots(Vec::new());
    let store =
        crate::builtins::open_sqlite_http_store(target.to_string(), read_only, server_auth).await?;
    if let Some(owner) = bootstrap_owner {
        let st = store.clone();
        tokio::task::spawn_blocking(move || {
            if !st.backend().is_remote_rpc()
                && !impromptu_store::backend::store_members_is_populated(st.backend().as_ref())?
            {
                st.seed_owner(&owner)?;
            }
            Ok::<_, String>(())
        })
        .await
        .map_err(|e| format!("solo owner bootstrap task failed: {e}"))??;
    }
    Ok(store)
}

fn validate_local_mint_authority(
    store: &Store,
    caller_id: &str,
    actor: &str,
    read_scopes: &BTreeSet<String>,
    write_scopes: &BTreeSet<String>,
) -> Result<(), String> {
    if !is_human_principal(caller_id) {
        return Err(format!(
            "permission denied: scope mint caller must be canonical 'human:<id>' (got '{caller_id}')"
        ));
    }
    if actor != actor.trim() || is_store_principal(actor) || !is_actor_principal(actor) {
        return Err(format!(
            "--actor must be canonical 'human:<id>' or 'agent:<id>' (got '{actor}')"
        ));
    }
    if read_scopes.len().saturating_add(write_scopes.len()) > MAX_SCOPE_TOKEN_SCOPES {
        return Err(format!(
            "combined --read and --write scopes exceed maximum {MAX_SCOPE_TOKEN_SCOPES}"
        ));
    }
    let backend = store.backend().as_ref();
    let caller_node = store.node_get(caller_id)?.filter(|n| !n.deleted);
    if caller_node.as_ref().is_some_and(principal_node_is_revoked) {
        return Err(format!(
            "permission denied: revoked caller '{caller_id}' cannot mint scope tokens"
        ));
    }
    validate_caller_principal("actor", actor)?;
    if actor.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        let rostered_default = actor == DEFAULT_HUMAN_PRINCIPAL
            && resolve_store_members_caller_auth(backend, DEFAULT_HUMAN_PRINCIPAL)?.is_some_and(
                |a| {
                    a.provenance
                        .is_some_and(|p| p != CommitProvenance::UntrustedData)
                },
            );
        if !rostered_default {
            return Err(format!(
                "permission denied: unrostered default principal '{DEFAULT_HUMAN_PRINCIPAL}' is not permitted for actor"
            ));
        }
    }
    if is_human_principal(actor) && actor != caller_id {
        return Err(
            "permission denied: cannot mint scope token for another human principal".into(),
        );
    }
    if !is_human_principal(actor)
        && owned_agent_namespace_owner(actor)
            .as_deref()
            .is_some_and(|ns| ns != caller_id)
    {
        return Err(
            "permission denied: cannot mint scope token for another owner's agent namespace".into(),
        );
    }
    let member_auth = resolve_store_members_caller_auth(backend, caller_id)?;
    if let Some(ref a) = member_auth {
        if a.provenance == Some(CommitProvenance::UntrustedData) {
            return Err(format!(
                "permission denied: caller '{caller_id}' is not an active store member"
            ));
        }
    }
    let is_store_owner = match member_auth {
        Some(a) => a.privilege == CommitPrivilege::Owner,
        None => {
            !caller_id.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                && caller_node
                    .as_ref()
                    .is_some_and(|n| n.has_tag("role:owner") && !principal_node_is_revoked(n))
        }
    };
    if !is_store_owner {
        return Err(format!(
            "permission denied: caller '{caller_id}' must be an active store owner to mint root scope tokens"
        ));
    }
    for scope in read_scopes.iter().chain(write_scopes.iter()) {
        if let Some(desc) = nearest_scope_descriptor(backend, scope)? {
            if desc.owner != caller_id {
                return Err(format!(
                    "permission denied: caller '{caller_id}' is not the owner of scope '{scope}'"
                ));
            }
        }
    }
    Ok(())
}

async fn run_local_scope(cmd: &ScopeSubcommand, engine: &EngineOpts) -> Result<String, String> {
    let (target, cfg_path) = resolve_local_sqlite_target(engine)?;
    match cmd {
        ScopeSubcommand::Create { id, owner } => {
            let scope_id = validate_scope_id(id.trim())
                .map_err(|e| e.to_string())?
                .to_string();
            let caller = local_human_caller(engine)?;
            let owner_id = non_empty_trimmed(owner.as_deref())
                .unwrap_or(caller.principal.as_str())
                .to_string();
            if !is_human_principal(&owner_id) {
                return Err(format!(
                    "--owner must be a canonical 'human:<id>' principal (got '{owner_id}')"
                ));
            }
            let store = open_local_store(&target, cfg_path, false, false).await?;
            let desc = tokio::task::spawn_blocking(move || {
                store.create_scope(&caller, &scope_id, &owner_id)
            })
            .await
            .map_err(|e| format!("scope create task failed: {e}"))?
            .map_err(|e| e.to_string())?;
            format_descriptor(&desc, wants_json(engine.output_format))
        }
        ScopeSubcommand::Show { id } => {
            let scope_id = validate_scope_id(id.trim())
                .map_err(|e| e.to_string())?
                .to_string();
            let store = open_local_store(&target, cfg_path, true, true).await?;
            let sid = scope_id.clone();
            let desc = tokio::task::spawn_blocking(move || store.get_scope(&sid))
                .await
                .map_err(|e| format!("scope show task failed: {e}"))?
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("scope '{scope_id}' not found"))?;
            format_descriptor(&desc, wants_json(engine.output_format))
        }
        ScopeSubcommand::BumpEpoch { id } => {
            let scope_id = validate_scope_id(id.trim())
                .map_err(|e| e.to_string())?
                .to_string();
            let caller = local_human_caller(engine)?;
            let store = open_local_store(&target, cfg_path, false, true).await?;
            let desc =
                tokio::task::spawn_blocking(move || store.bump_scope_epoch(&caller, &scope_id))
                    .await
                    .map_err(|e| format!("scope bump-epoch task failed: {e}"))?
                    .map_err(|e| e.to_string())?;
            format_descriptor(&desc, wants_json(engine.output_format))
        }
        ScopeSubcommand::Mint(mint) => {
            let read_scopes = parse_scope_list(&mint.read)?;
            let write_scopes = parse_scope_list(&mint.write)?;
            let ttl_ms = validate_scope_ttl_ms(mint.ttl_secs)?;
            let caller = local_human_caller(engine)?;
            let actor = mint.actor.trim().to_string();
            let secret = resolve_store_scope_secret(ScopeSecretLookup {
                store_path: sqlite_fs_path(&target),
                store_socket: None,
                secret_env: mint.secret_env.as_deref(),
                secret_file: mint.secret_file.as_deref(),
            })?
            .ok_or_else(|| {
                format!(
                    "no signing secret found for local 'imp state scope mint'; set {STORE_ADMIN_TOKEN_ENV}, pass --secret-env <VAR> or --secret-file <PATH>, or provide a 0600 .token sidecar"
                )
            })?;
            let sec_hex = secret.hex_zeroized();
            let store = open_local_store(&target, cfg_path, true, true)
                .await
                .map_err(|e| redact_scope_error(&e, &[sec_hex.as_str()]))?;
            let token = tokio::task::spawn_blocking(move || -> Result<_, String> {
                validate_local_mint_authority(
                    &store,
                    &caller.principal,
                    &actor,
                    &read_scopes,
                    &write_scopes,
                )?;
                let expires_at_ms = store
                    .now_ms()
                    .checked_add(ttl_ms)
                    .ok_or_else(|| "scope token expiry overflow".to_string())?;
                store
                    .mint_scope_token(
                        secret.as_bytes(),
                        &actor,
                        read_scopes,
                        write_scopes,
                        expires_at_ms,
                    )
                    .map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| {
                redact_scope_error(&format!("scope mint task failed: {e}"), &[sec_hex.as_str()])
            })?
            .map_err(|e| redact_scope_error(&e, &[sec_hex.as_str()]))?;
            let resp = ScopeTokenResponse {
                ok: true,
                token: token.as_str().to_string(),
                token_type: SCOPE_TOKEN_TYPE.to_string(),
                store_uid: token.store_uid().to_string(),
                token_id: token.token_id().to_string(),
                actor: token.actor().to_string(),
                read_scopes: token.read_scopes().clone(),
                write_scopes: token.write_scopes().clone(),
                epochs: token.epochs().clone(),
                expires_at_ms: token.expires_at_ms(),
            };
            format_token_response(&resp, wants_json(engine.output_format))
        }
        ScopeSubcommand::SetPolicy {
            id,
            pkg,
            policy_json,
        } => {
            let scope_id = id.trim().to_string();
            let key = pkg.trim().to_string();
            let nid = scope_policy_node_id(&scope_id, &key).map_err(|e| e.to_string())?;
            let body = parse_policy_json_arg(policy_json)?;
            let caller = local_human_caller(engine)?;
            let store = open_local_store(&target, cfg_path, false, false).await?;
            let (sid, k) = (scope_id.clone(), key.clone());
            let node = tokio::task::spawn_blocking(move || {
                store.put_scope_policy(&caller, &sid, &k, body)
            })
            .await
            .map_err(|e| format!("scope set-policy task failed: {e}"))?
            .map_err(|e| e.to_string())?;
            let as_json = wants_json(engine.output_format);
            if as_json {
                format_policy_output(&scope_id, &key, &nid, node.version, &node.body, true)
            } else {
                Ok(format!("policy={nid} version={}", node.version))
            }
        }
        ScopeSubcommand::GetPolicy { id, pkg } => {
            let scope_id = id.trim().to_string();
            let key = pkg.trim().to_string();
            let nid = scope_policy_node_id(&scope_id, &key).map_err(|e| e.to_string())?;
            let store = open_local_store(&target, cfg_path, true, true).await?;
            let (sid, k) = (scope_id.clone(), key.clone());
            let node = tokio::task::spawn_blocking(move || store.get_scope_policy(&sid, &k))
                .await
                .map_err(|e| format!("scope get-policy task failed: {e}"))??
                .ok_or_else(|| format!("scope policy '{nid}' not found"))?;
            format_policy_output(
                &scope_id,
                &key,
                &nid,
                node.version,
                &node.body,
                wants_json(engine.output_format),
            )
        }
    }
}

async fn connect_remote_store(base_url: &str, raw_token: &str) -> Result<(Store, String), String> {
    let bearer = BearerToken::new(raw_token)
        .map_err(|e| redact_scope_error(&format!("invalid token: {e}"), &[raw_token]))?;
    let cfg = HttpStoreClientConfig::new(base_url.to_string(), bearer);
    let (backend, principal) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let be = HttpStoreBackend::connect(cfg).map_err(|e| e.to_string())?;
        let auth = be.auth_status().map_err(|e| e.to_string())?;
        Ok((be, auth.principal.as_str().to_string()))
    })
    .await
    .map_err(|e| redact_scope_error(&format!("HTTP connect task failed: {e}"), &[raw_token]))?
    .map_err(|e| {
        redact_scope_error(
            &format!("failed to connect to remote store: {e}"),
            &[raw_token],
        )
    })?;
    Ok((Store::from_backend_unhooked(Arc::new(backend)), principal))
}

async fn run_remote_scope(
    base_url: &str,
    raw_token: &Zeroizing<String>,
    cmd: &ScopeSubcommand,
    engine: &EngineOpts,
) -> Result<String, String> {
    let tok = raw_token.as_str();
    match cmd {
        ScopeSubcommand::Create { id, owner } => {
            let scope_id = validate_scope_id(id.trim())
                .map_err(|e| e.to_string())?
                .to_string();
            let owner_opt = non_empty_trimmed(owner.as_deref()).map(str::to_string);
            if let Some(ref o) = owner_opt {
                if !is_human_principal(o) {
                    return Err(format!(
                        "--owner must be a canonical 'human:<id>' principal (got '{o}')"
                    ));
                }
            }
            let payload = serde_json::to_value(CreateScopeRequest {
                scope_id,
                owner: owner_opt,
            })
            .map_err(|e| e.to_string())?;
            let resp: ScopeDescriptorResponse = send_scope_http_json(
                base_url,
                reqwest::Method::POST,
                &["api", "v1", "scopes"],
                tok,
                None,
                Some(&payload),
                &[],
            )
            .await?;
            format_descriptor(&resp.scope, wants_json(engine.output_format))
        }
        ScopeSubcommand::Show { id } => {
            let scope_id = validate_scope_id(id.trim()).map_err(|e| e.to_string())?;
            let resp: ScopeDescriptorResponse = send_scope_http_json(
                base_url,
                reqwest::Method::GET,
                &["api", "v1", "scopes", scope_id],
                tok,
                None,
                None,
                &[],
            )
            .await?;
            format_descriptor(&resp.scope, wants_json(engine.output_format))
        }
        ScopeSubcommand::BumpEpoch { id } => {
            let scope_id = validate_scope_id(id.trim()).map_err(|e| e.to_string())?;
            let resp: ScopeDescriptorResponse = send_scope_http_json(
                base_url,
                reqwest::Method::POST,
                &["api", "v1", "scopes", scope_id, "epoch"],
                tok,
                None,
                None,
                &[],
            )
            .await?;
            format_descriptor(&resp.scope, wants_json(engine.output_format))
        }
        ScopeSubcommand::Mint(mint) => {
            let read_scopes = parse_scope_list(&mint.read)?;
            let write_scopes = parse_scope_list(&mint.write)?;
            if read_scopes.len().saturating_add(write_scopes.len()) > MAX_SCOPE_TOKEN_SCOPES {
                return Err(format!(
                    "combined --read and --write scopes exceed maximum {MAX_SCOPE_TOKEN_SCOPES}"
                ));
            }
            let ttl_ms = validate_scope_ttl_ms(mint.ttl_secs)?;
            let actor = mint.actor.trim().to_string();
            if is_store_principal(&actor) || !is_actor_principal(&actor) {
                return Err(format!(
                    "--actor must be canonical 'human:<id>' or 'agent:<id>' (got '{actor}')"
                ));
            }
            let now_ms = impromptu_core::state::epoch_now_ms();
            let expires_at_ms = now_ms
                .checked_add(ttl_ms)
                .ok_or_else(|| "scope token expiry overflow".to_string())?;
            let payload = serde_json::to_value(MintScopeTokenRequest {
                actor,
                read_scopes,
                write_scopes,
                expires_at_ms,
            })
            .map_err(|e| e.to_string())?;
            let resp: ScopeTokenResponse = send_scope_http_json(
                base_url,
                reqwest::Method::POST,
                &["api", "v1", "scope-tokens"],
                tok,
                None,
                Some(&payload),
                &[],
            )
            .await?;
            format_token_response(&resp, wants_json(engine.output_format))
        }
        ScopeSubcommand::SetPolicy {
            id,
            pkg,
            policy_json,
        } => {
            let scope_id = id.trim().to_string();
            let key = pkg.trim().to_string();
            let nid = scope_policy_node_id(&scope_id, &key).map_err(|e| e.to_string())?;
            let body = parse_policy_json_arg(policy_json)?;
            let (store, auth_principal) = connect_remote_store(base_url, tok).await?;
            let principal = non_empty_trimmed(engine.principal.as_deref())
                .unwrap_or(auth_principal.as_str())
                .to_string();
            let caller = Caller::raw(principal);
            let (sid, k) = (scope_id.clone(), key.clone());
            let node = tokio::task::spawn_blocking(move || {
                store.put_scope_policy(&caller, &sid, &k, body)
            })
            .await
            .map_err(|e| format!("scope set-policy task failed: {e}"))?
            .map_err(|e| e.to_string())?;
            let as_json = wants_json(engine.output_format);
            if as_json {
                format_policy_output(&scope_id, &key, &nid, node.version, &node.body, true)
            } else {
                Ok(format!("policy={nid} version={}", node.version))
            }
        }
        ScopeSubcommand::GetPolicy { id, pkg } => {
            let scope_id = id.trim().to_string();
            let key = pkg.trim().to_string();
            let nid = scope_policy_node_id(&scope_id, &key).map_err(|e| e.to_string())?;
            let (store, _) = connect_remote_store(base_url, tok).await?;
            let (sid, k) = (scope_id.clone(), key.clone());
            let node = tokio::task::spawn_blocking(move || store.get_scope_policy(&sid, &k))
                .await
                .map_err(|e| format!("scope get-policy task failed: {e}"))??
                .ok_or_else(|| format!("scope policy '{nid}' not found"))?;
            format_policy_output(
                &scope_id,
                &key,
                &nid,
                node.version,
                &node.body,
                wants_json(engine.output_format),
            )
        }
    }
}

/// Executes `imp state scope` and returns the formatted stdout string (with secrets
/// and `st1.*` tokens scrubbed from any returned error).
pub async fn execute_scope_command(
    args: &ScopeArgs,
    engine: &EngineOpts,
) -> Result<String, String> {
    validate_scope_flags(args, engine).map_err(|e| redact_scope_error(&e, &[]))?;
    if let Some(ref raw_url) = args.url {
        let base_url = validate_remote_url(raw_url, args.allow_insecure_http)
            .map_err(|e| redact_scope_error(&e, &[]))?;
        let raw_var = args.auth_token_env.as_deref().ok_or_else(|| {
            "--url requires --auth-token-env <VAR> for authenticated scope operations".to_string()
        })?;
        let var = validate_env_var_name("--auth-token-env", raw_var)?;
        let token = read_non_empty_env(var)
            .ok_or_else(|| format!("--auth-token-env variable '{var}' is unset or empty"))?;
        run_remote_scope(&base_url, &token, &args.command, engine)
            .await
            .map_err(|e| redact_scope_error(&e, &[token.as_str()]))
    } else {
        let admin_env = read_non_empty_env(STORE_ADMIN_TOKEN_ENV);
        run_local_scope(&args.command, engine).await.map_err(|e| {
            let secrets: Vec<&str> = admin_env
                .as_deref()
                .map(String::as_str)
                .into_iter()
                .collect();
            redact_scope_error(&e, &secrets)
        })
    }
}

/// Executes `imp state scope` and prints its output to stdout.
pub async fn run_scope_command(args: &ScopeArgs, engine: &EngineOpts) -> Result<(), String> {
    let out = execute_scope_command(args, engine).await?;
    println!("{out}");
    Ok(())
}
