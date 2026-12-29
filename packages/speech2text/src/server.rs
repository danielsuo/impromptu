//! Standalone HTTP Capability Server (`service:speech2text`) and
//! `service_descriptor` registration helpers for `packages/speech2text`.
//!
//! Keeps zero Store DB dependencies inside the speech server itself:
//! authentication is fail-closed via constant-time `Bearer` validation
//! loaded from `--auth-token-env` (or an injected [`BearerVerifier`]),
//! audio uploads are strictly bounded to [`MAX_AUDIO_BYTES`], and CORS is
//! strict Bearer-only over explicit `scheme://host[:port]` origins.

use crate::{
    normalize_audio_mime, run_stdio_plugin, validate_endpoint_url, OssTranscribeBackend,
    Speech2TextConfig, Speech2TextService, TranscribeError, ALLOWED_AUDIO_MIMES, MAX_AUDIO_BYTES,
    PLUGIN_VERSION,
};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::header::{
    self, ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_MAX_AGE, AUTHORIZATION, CACHE_CONTROL,
    CONTENT_LENGTH, CONTENT_TYPE, ORIGIN, VARY,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::redact::redact_secrets;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

pub const DEFAULT_SERVE_HOST: &str = "127.0.0.1";
pub const DEFAULT_SERVE_PORT: u16 = 7730;
pub const DEFAULT_SERVE_BIND: &str = "127.0.0.1:7730";

pub const SPEECH_SERVICE_ID: &str = "service:speech2text";
pub const SPEECH_SERVICE_SLUG: &str = "speech2text";
pub const SPEECH_SERVICE_CAPABILITY: &str = "speech.transcribe@1";
pub const SPEECH_SERVICE_DEFAULT_SCOPE: &str = "speech:transcribe";
pub const SERVICE_DESCRIPTOR_TAG: &str = "service_descriptor";

const MAX_ENV_VAR_NAME_LEN: usize = 128;
const MAX_BEARER_TOKEN_BYTES: usize = 4096;
const NOSNIFF_HEADER: &str = "x-content-type-options";

/// Visibility / exposure mode for a Store `service_descriptor` (`specs/service-topology.md` §6.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServiceExposure {
    #[default]
    ClientAccessible,
    AgentOnly,
}

impl ServiceExposure {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "client_accessible" => Ok(Self::ClientAccessible),
            "agent_only" => Ok(Self::AgentOnly),
            other => Err(format!(
                "invalid service exposure '{other}' (expected 'client_accessible' or 'agent_only')"
            )),
        }
    }
}

/// Auth mode declared in a Store `service_descriptor` (`specs/service-topology.md` §6.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServiceAuthMode {
    #[default]
    StoreTokenExchange,
    Bearer,
}

impl ServiceAuthMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "store_token_exchange" => Ok(Self::StoreTokenExchange),
            "bearer" => Ok(Self::Bearer),
            other => Err(format!(
                "invalid service auth_mode '{other}' (expected 'store_token_exchange' or 'bearer')"
            )),
        }
    }
}

/// Typed body of a `service_descriptor` Store node (`id = "service:speech2text"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ServiceDescriptor {
    pub slug: String,
    pub capability: String,
    pub protocol: String,
    pub endpoint_url: String,
    pub exposure: ServiceExposure,
    pub auth_mode: ServiceAuthMode,
    pub audience: String,
    #[serde(default)]
    pub required_scopes: Vec<String>,
    #[serde(default)]
    pub allowed_roles: Vec<String>,
    #[serde(default)]
    pub visibility_channels: Vec<String>,
    pub health_url: String,
    #[serde(default)]
    pub metadata: Value,
}

impl ServiceDescriptor {
    pub fn validate(&self) -> Result<(), String> {
        if self.slug.is_empty()
            || !self
                .slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        {
            return Err(format!(
                "service_descriptor slug '{}' must be non-empty ASCII [a-z0-9_-]",
                self.slug
            ));
        }
        if self.capability.trim().is_empty()
            || self.capability.chars().any(char::is_control)
        {
            return Err("service_descriptor capability must be non-empty".into());
        }
        let _ = validate_endpoint_url(&self.endpoint_url)?;
        let _ = validate_endpoint_url(&self.health_url)?;
        let expected_aud = format!("service:{}", self.slug);
        if self.audience != expected_aud {
            return Err(format!(
                "service_descriptor audience '{}' must match '{expected_aud}'",
                self.audience
            ));
        }
        if contains_secret_key(&self.metadata) {
            return Err("service_descriptor metadata must not contain secrets".into());
        }
        Ok(())
    }
}

fn contains_secret_key(val: &Value) -> bool {
    match val {
        Value::Object(map) => map.iter().any(|(k, v)| {
            let low = k.to_ascii_lowercase();
            low.contains("secret")
                || low.contains("password")
                || low.contains("api_key")
                || low.contains("token")
                || contains_secret_key(v)
        }),
        Value::Array(items) => items.iter().any(contains_secret_key),
        _ => false,
    }
}

/// Builds a validated `service_descriptor` for `service:speech2text`.
pub fn speech2text_service_descriptor(
    base_url: &str,
    config: &Speech2TextConfig,
    exposure: ServiceExposure,
    auth_mode: ServiceAuthMode,
) -> Result<ServiceDescriptor, String> {
    let mut parsed = validate_endpoint_url(base_url)?;
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("service base_url must not include query string or fragment".into());
    }
    let protocol = match parsed.scheme() {
        "https" => "https-json",
        "http" => "http-json",
        other => return Err(format!("unsupported scheme '{other}'")),
    }
    .to_string();

    let raw_path = parsed.path().trim_end_matches('/').to_string();
    let base_prefix = raw_path.strip_suffix("/v1").unwrap_or(&raw_path).to_string();

    let endpoint_path = if base_prefix.is_empty() {
        "/v1".to_string()
    } else {
        format!("{base_prefix}/v1")
    };
    parsed.set_path(&endpoint_path);
    let endpoint_url = parsed.to_string();

    let health_path = if base_prefix.is_empty() {
        "/healthz".to_string()
    } else {
        format!("{base_prefix}/healthz")
    };
    parsed.set_path(&health_path);
    let health_url = parsed.to_string();

    let desc = ServiceDescriptor {
        slug: SPEECH_SERVICE_SLUG.to_string(),
        capability: SPEECH_SERVICE_CAPABILITY.to_string(),
        protocol,
        endpoint_url,
        exposure,
        auth_mode,
        audience: SPEECH_SERVICE_ID.to_string(),
        required_scopes: vec![SPEECH_SERVICE_DEFAULT_SCOPE.to_string()],
        allowed_roles: vec![
            "owner".to_string(),
            "admin".to_string(),
            "member".to_string(),
            "agent".to_string(),
        ],
        visibility_channels: Vec::new(),
        health_url,
        metadata: json!({
            "max_audio_bytes": MAX_AUDIO_BYTES,
            "max_duration_secs": config.max_duration_secs,
            "allowed_mime_types": ALLOWED_AUDIO_MIMES,
            "provider": config.provider.as_str(),
            "version": PLUGIN_VERSION,
        }),
    };
    desc.validate()?;
    Ok(desc)
}

/// Formats a Store `Node` JSON payload (`id = "service:speech2text"`,
/// `tags = ["service_descriptor"]`, zero secrets).
pub fn speech2text_service_descriptor_node(descriptor: &ServiceDescriptor) -> Result<Value, String> {
    descriptor.validate()?;
    let body = serde_json::to_value(descriptor)
        .map_err(|e| format!("failed to serialize service_descriptor: {e}"))?;
    Ok(json!({
        "id": format!("service:{}", descriptor.slug),
        "tags": [SERVICE_DESCRIPTOR_TAG],
        "body": body,
    }))
}

/// Formats a pure 6-primitive Store `PutNode` commit operation for registering
/// `service:speech2text` over `POST /api/v1/commit`.
pub fn speech2text_service_descriptor_commit_op(
    descriptor: &ServiceDescriptor,
) -> Result<Value, String> {
    descriptor.validate()?;
    let body = serde_json::to_value(descriptor)
        .map_err(|e| format!("failed to serialize service_descriptor: {e}"))?;
    Ok(json!({
        "PutNode": {
            "id": format!("service:{}", descriptor.slug),
            "tags": [SERVICE_DESCRIPTOR_TAG],
            "body": body,
        }
    }))
}

/// Constant-time byte slice comparison with `std::hint::black_box`.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    for idx in 0..max_len {
        let lhs = a.get(idx).copied().unwrap_or(0);
        let rhs = b.get(idx).copied().unwrap_or(0);
        diff |= usize::from(std::hint::black_box(lhs ^ rhs));
    }
    std::hint::black_box(diff) == 0
}

/// Pluggable Bearer token verifier (static env token or short-lived exchanged JWT/HMAC).
pub trait BearerVerifier: Send + Sync {
    fn verify(&self, token: &str) -> bool;
}

/// Constant-time static/rotated Bearer token verifier (redacted in `Debug`).
#[derive(Clone)]
pub struct StaticBearerVerifier {
    expected: String,
}

impl fmt::Debug for StaticBearerVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StaticBearerVerifier")
            .field("expected", &"[REDACTED]")
            .finish()
    }
}

impl StaticBearerVerifier {
    pub fn new(expected: impl Into<String>) -> Result<Self, String> {
        let token = validate_bearer_token(&expected.into())?;
        Ok(Self { expected: token })
    }
}

impl BearerVerifier for StaticBearerVerifier {
    fn verify(&self, token: &str) -> bool {
        constant_time_eq(token.as_bytes(), self.expected.as_bytes())
    }
}

fn validate_bearer_token(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_BEARER_TOKEN_BYTES
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!(
            "Bearer token must be 1..={MAX_BEARER_TOKEN_BYTES} non-whitespace ASCII/UTF-8 bytes without control characters"
        ));
    }
    Ok(trimmed.to_string())
}

/// Validates that `--auth-token-env` names an environment variable rather than a raw secret.
pub fn validate_env_var_name<'a>(flag: &str, raw: &'a str) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ENV_VAR_NAME_LEN {
        return Err(format!(
            "{flag} must name an environment variable (got invalid length); pass the variable name, not the raw token"
        ));
    }
    let mut bytes = trimmed.bytes();
    let Some(first) = bytes.next() else {
        return Err(format!("{flag} must name an environment variable"));
    };
    let valid_first = first.is_ascii_alphabetic() || first == b'_';
    let valid_rest = bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid_first || !valid_rest {
        return Err(format!(
            "{flag} must name an environment variable matching [A-Za-z_][A-Za-z0-9_]* (raw tokens in argv are rejected)"
        ));
    }
    Ok(trimmed)
}

/// Validates and normalizes an explicit CORS origin (`scheme://host[:port]`, no `*`).
pub fn validate_cors_origin(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "*"
        || trimmed.contains('*')
        || trimmed.bytes().any(|b| b.is_ascii_control())
    {
        return Err("CORS origin must be an explicit scheme://host[:port] (wildcards rejected)".into());
    }
    let url = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("invalid CORS origin '{trimmed}': {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "invalid CORS origin scheme '{}' (expected http or https)",
            url.scheme()
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("CORS origin must not embed credentials".into());
    }
    if url.query().is_some() || url.fragment().is_some() || !matches!(url.path(), "" | "/") {
        return Err(format!(
            "CORS origin '{trimmed}' must not include a path, query, or fragment"
        ));
    }
    let Some(host) = url.host_str() else {
        return Err(format!("CORS origin '{trimmed}' missing host"));
    };
    let origin = url.origin().ascii_serialization();
    if origin == "null" || host.is_empty() {
        return Err(format!("CORS origin '{trimmed}' is invalid"));
    }
    Ok(origin)
}

/// Validates a bind address (`host:port`), enforcing loopback unless `allow_remote` is true.
pub fn validate_bind_addr(raw: &str, allow_remote: bool) -> Result<SocketAddr, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("bind address must be non-empty host:port".into());
    }
    let addr = if let Ok(sa) = trimmed.parse::<SocketAddr>() {
        sa
    } else {
        let Some((host, port_str)) = trimmed.rsplit_once(':') else {
            return Err(format!("invalid bind address '{trimmed}' (expected host:port)"));
        };
        let port: u16 = port_str
            .parse()
            .map_err(|_| format!("invalid port in bind address '{trimmed}'"))?;
        let clean_host = host.trim_start_matches('[').trim_end_matches(']');
        if clean_host.eq_ignore_ascii_case("localhost") {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
        } else {
            let mut addrs = (clean_host, port)
                .to_socket_addrs()
                .map_err(|e| format!("failed to resolve bind address '{trimmed}': {e}"))?;
            addrs
                .next()
                .ok_or_else(|| format!("bind address '{trimmed}' resolved to no addresses"))?
        }
    };
    if !allow_remote && !addr.ip().is_loopback() && !is_loopback_host(&addr.ip().to_string()) {
        return Err(format!(
            "refusing non-loopback bind address '{addr}' without --allow-remote"
        ));
    }
    Ok(addr)
}

/// Configuration for the standalone `speech2text` HTTP Capability Server.
#[derive(Clone, PartialEq, Eq)]
pub struct Speech2TextServerConfig {
    pub bind_addr: String,
    pub allow_remote: bool,
    pub auth_token_env: Option<String>,
    pub cors_origins: Vec<String>,
    pub public_url: Option<String>,
}

impl Default for Speech2TextServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: DEFAULT_SERVE_BIND.to_string(),
            allow_remote: false,
            auth_token_env: None,
            cors_origins: Vec::new(),
            public_url: None,
        }
    }
}

impl fmt::Debug for Speech2TextServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Speech2TextServerConfig")
            .field("bind_addr", &self.bind_addr)
            .field("allow_remote", &self.allow_remote)
            .field("auth_token_env", &self.auth_token_env)
            .field("cors_origins", &self.cors_origins)
            .field("public_url", &self.public_url)
            .finish()
    }
}

#[derive(Clone)]
struct ServerState {
    service: Speech2TextService,
    verifier: Arc<dyn BearerVerifier>,
    cors_origins: Arc<BTreeSet<String>>,
}

/// Builder for [`Speech2TextServer`].
pub struct Speech2TextServerBuilder {
    service: Speech2TextService,
    config: Speech2TextServerConfig,
    verifier: Option<Arc<dyn BearerVerifier>>,
    explicit_token: Option<String>,
}

impl fmt::Debug for Speech2TextServerBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Speech2TextServerBuilder")
            .field("config", &self.config)
            .field("has_verifier", &self.verifier.is_some())
            .field("has_explicit_token", &self.explicit_token.is_some())
            .finish()
    }
}

impl Speech2TextServerBuilder {
    pub fn config(mut self, config: Speech2TextServerConfig) -> Self {
        self.config = config;
        self
    }

    pub fn bind_addr(mut self, addr: impl Into<String>) -> Self {
        self.config.bind_addr = addr.into();
        self
    }

    pub fn allow_remote(mut self, allow: bool) -> Self {
        self.config.allow_remote = allow;
        self
    }

    pub fn auth_token_env(mut self, env_var: impl Into<String>) -> Self {
        self.config.auth_token_env = Some(env_var.into());
        self
    }

    pub fn auth_token(mut self, token: impl Into<String>) -> Self {
        self.explicit_token = Some(token.into());
        self
    }

    pub fn bearer_verifier(mut self, verifier: Arc<dyn BearerVerifier>) -> Self {
        self.verifier = Some(verifier);
        self
    }

    pub fn cors_origins<I, S>(mut self, origins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.config.cors_origins = origins.into_iter().map(Into::into).collect();
        self
    }

    pub fn public_url(mut self, url: impl Into<String>) -> Self {
        self.config.public_url = Some(url.into());
        self
    }

    pub fn build(self) -> Result<Speech2TextServer, String> {
        let bind_addr = validate_bind_addr(&self.config.bind_addr, self.config.allow_remote)?;
        let mut cors = BTreeSet::new();
        for origin in &self.config.cors_origins {
            cors.insert(validate_cors_origin(origin)?);
        }
        if let Some(ref pub_url) = self.config.public_url {
            let _ = validate_endpoint_url(pub_url)?;
        }

        let verifier: Arc<dyn BearerVerifier> = if let Some(v) = self.verifier {
            v
        } else if let Some(tok) = self.explicit_token {
            Arc::new(StaticBearerVerifier::new(tok)?)
        } else if let Some(ref raw_env) = self.config.auth_token_env {
            let var = validate_env_var_name("--auth-token-env", raw_env)?;
            let raw_val = std::env::var(var).map_err(|_| {
                format!("--auth-token-env variable '{var}' is unset or unreadable")
            })?;
            Arc::new(StaticBearerVerifier::new(raw_val)?)
        } else {
            return Err(
                "speech2text server requires fail-closed Bearer auth (--auth-token-env <VAR>)"
                    .into(),
            );
        };

        Ok(Speech2TextServer {
            state: ServerState {
                service: self.service,
                verifier,
                cors_origins: Arc::new(cors),
            },
            bind_addr,
            config: self.config,
        })
    }
}

/// Configured standalone HTTP Capability Server for `service:speech2text`.
#[derive(Clone)]
pub struct Speech2TextServer {
    state: ServerState,
    bind_addr: SocketAddr,
    config: Speech2TextServerConfig,
}

impl fmt::Debug for Speech2TextServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Speech2TextServer")
            .field("bind_addr", &self.bind_addr)
            .field("config", &self.config)
            .finish()
    }
}

impl Speech2TextServer {
    pub fn builder(service: Speech2TextService) -> Speech2TextServerBuilder {
        Speech2TextServerBuilder {
            service,
            config: Speech2TextServerConfig::default(),
            verifier: None,
            explicit_token: None,
        }
    }

    pub fn bind_addr(&self) -> SocketAddr {
        self.bind_addr
    }

    pub fn config(&self) -> &Speech2TextServerConfig {
        &self.config
    }

    pub fn router(&self) -> Router {
        let state = self.state.clone();
        let v1 = Router::new()
            .route("/transcribe/status", get(handle_v1_status))
            .route("/transcribe", post(handle_v1_transcribe))
            .layer(DefaultBodyLimit::max(MAX_AUDIO_BYTES + 1024))
            .layer(middleware::from_fn_with_state(state.clone(), auth_middleware));

        Router::new()
            .route("/healthz", get(handle_healthz))
            .route("/readyz", get(handle_readyz))
            .nest("/v1", v1)
            .layer(middleware::from_fn_with_state(state.clone(), cors_and_security_middleware))
            .with_state(state)
    }

    pub async fn bind_listener(&self) -> io::Result<TcpListener> {
        TcpListener::bind(self.bind_addr).await
    }

    pub fn spawn(self, listener: TcpListener) -> io::Result<Speech2TextServerHandle> {
        let local_addr = listener.local_addr()?;
        let (tx, mut rx) = watch::channel(false);
        let app = self.router();
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.wait_for(|v| *v).await;
                })
                .await
        });
        Ok(Speech2TextServerHandle {
            local_addr,
            shutdown_tx: tx,
            task,
        })
    }

    pub async fn serve_until_ctrl_c(self, listener: TcpListener) -> io::Result<()> {
        let app = self.router();
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await
    }
}

/// Running handle for a spawned [`Speech2TextServer`].
pub struct Speech2TextServerHandle {
    local_addr: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
    task: JoinHandle<io::Result<()>>,
}

impl Speech2TextServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.local_addr)
    }

    pub fn v1_url(&self) -> String {
        format!("http://{}/v1", self.local_addr)
    }

    pub async fn shutdown(self) -> io::Result<()> {
        let _ = self.shutdown_tx.send(true);
        match self.task.await {
            Ok(res) => res,
            Err(e) => Err(io::Error::other(format!("speech2text server task failed: {e}"))),
        }
    }
}

fn json_no_store(status: StatusCode, body: Value) -> Response {
    let mut resp = (status, Json(body)).into_response();
    let headers = resp.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::HeaderName::from_static(NOSNIFF_HEADER),
        HeaderValue::from_static("nosniff"),
    );
    resp
}

fn err_response(status: StatusCode, msg: impl Into<String>) -> Response {
    json_no_store(status, json!({ "error": redact_secrets(&msg.into()) }))
}

fn has_query_token(query: Option<&str>) -> bool {
    let Some(q) = query else {
        return false;
    };
    q.split('&').any(|pair| {
        let key = pair.split_once('=').map_or(pair, |(k, _)| k);
        key.eq_ignore_ascii_case("token")
            || key.eq_ignore_ascii_case("access_token")
            || key.eq_ignore_ascii_case("auth_token")
    })
}

fn extract_bearer_token(headers: &HeaderMap) -> Result<&str, &'static str> {
    let mut auth_vals = headers.get_all(AUTHORIZATION).iter();
    let Some(first) = auth_vals.next() else {
        return Err("authentication required");
    };
    if auth_vals.next().is_some() {
        return Err("multiple Authorization headers");
    }
    let raw = first
        .to_str()
        .map_err(|_| "malformed Authorization header")?
        .trim();
    let Some((scheme, rest)) = raw.split_once(' ') else {
        return Err("malformed Authorization header");
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err("unsupported Authorization scheme");
    }
    let token = rest.trim();
    if token.is_empty() || token.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("malformed Bearer token");
    }
    Ok(token)
}

async fn auth_middleware(State(state): State<ServerState>, req: Request, next: Next) -> Response {
    if has_query_token(req.uri().query()) {
        return err_response(
            StatusCode::UNAUTHORIZED,
            "credentials in URL query strings are not accepted",
        );
    }
    let token = match extract_bearer_token(req.headers()) {
        Ok(t) => t,
        Err(msg) => return err_response(StatusCode::UNAUTHORIZED, msg),
    };
    if !state.verifier.verify(token) {
        return err_response(StatusCode::UNAUTHORIZED, "invalid Bearer token");
    }
    next.run(req).await
}

fn parse_single_origin(headers: &HeaderMap) -> Result<Option<&str>, ()> {
    let mut vals = headers.get_all(ORIGIN).iter();
    let Some(first) = vals.next() else {
        return Ok(None);
    };
    if vals.next().is_some() {
        return Err(());
    }
    first.to_str().map(|s| Some(s.trim())).map_err(|_| ())
}

async fn cors_and_security_middleware(
    State(state): State<ServerState>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let parsed_origin = match parse_single_origin(req.headers()) {
        Ok(Some(raw)) => match validate_cors_origin(raw) {
            Ok(norm) => Some(norm),
            Err(_) => {
                if method == Method::OPTIONS {
                    return err_response(StatusCode::FORBIDDEN, "invalid Origin header");
                }
                None
            }
        },
        Ok(None) => None,
        Err(()) => {
            return err_response(StatusCode::FORBIDDEN, "duplicate Origin header");
        }
    };

    let allowed_origin = parsed_origin
        .as_deref()
        .filter(|orig| state.cors_origins.contains(*orig))
        .map(str::to_string);

    if method == Method::OPTIONS {
        let Some(origin) = allowed_origin else {
            return err_response(StatusCode::FORBIDDEN, "origin not allowed");
        };
        let mut resp = StatusCode::NO_CONTENT.into_response();
        let headers = resp.headers_mut();
        if let Ok(hv) = HeaderValue::from_str(&origin) {
            headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, hv);
        }
        headers.insert(
            ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, OPTIONS"),
        );
        headers.insert(
            ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("authorization, content-type"),
        );
        headers.insert(ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
        headers.insert(VARY, HeaderValue::from_static("Origin"));
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(
            header::HeaderName::from_static(NOSNIFF_HEADER),
            HeaderValue::from_static("nosniff"),
        );
        return resp;
    }

    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    if !headers.contains_key(CACHE_CONTROL) {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    if !headers.contains_key(header::HeaderName::from_static(NOSNIFF_HEADER)) {
        headers.insert(
            header::HeaderName::from_static(NOSNIFF_HEADER),
            HeaderValue::from_static("nosniff"),
        );
    }
    if let Some(origin) = allowed_origin {
        if let Ok(hv) = HeaderValue::from_str(&origin) {
            headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, hv);
            headers.insert(VARY, HeaderValue::from_static("Origin"));
        }
    }
    resp
}

async fn handle_healthz() -> Response {
    json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "service": SPEECH_SERVICE_SLUG,
            "version": PLUGIN_VERSION,
        }),
    )
}

async fn handle_readyz(State(state): State<ServerState>) -> Response {
    let st = state.service.status().await;
    let code = if st.enabled {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    json_no_store(
        code,
        json!({
            "ok": st.enabled,
            "ready": st.enabled,
            "provider": st.provider,
            "model": st.model,
            "max_bytes": st.max_bytes,
            "max_duration_secs": st.max_duration_secs,
        }),
    )
}

async fn handle_v1_status(State(state): State<ServerState>) -> Response {
    let st = state.service.status().await;
    match serde_json::to_value(&st) {
        Ok(val) => json_no_store(StatusCode::OK, val),
        Err(e) => err_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to serialize status: {e}"),
        ),
    }
}

async fn handle_v1_transcribe(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Some(cl) = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
    {
        if cl > MAX_AUDIO_BYTES {
            return err_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("audio payload {cl} bytes exceeds {MAX_AUDIO_BYTES} byte limit"),
            );
        }
    }

    let content_type = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
    if let Err(err) = normalize_audio_mime(content_type) {
        return err_response(StatusCode::UNSUPPORTED_MEDIA_TYPE, err.to_string());
    }

    let bytes = match axum::body::to_bytes(body, MAX_AUDIO_BYTES).await {
        Ok(b) => b,
        Err(err) => {
            let msg = err.to_string();
            if msg.contains("length limit") {
                return err_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("audio payload exceeds {MAX_AUDIO_BYTES} byte limit"),
                );
            }
            return err_response(StatusCode::BAD_REQUEST, format!("invalid audio body: {msg}"));
        }
    };

    match state
        .service
        .transcribe(content_type, bytes.to_vec())
        .await
    {
        Ok(resp) => match serde_json::to_value(&resp) {
            Ok(val) => json_no_store(StatusCode::OK, val),
            Err(e) => err_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to serialize transcript: {e}"),
            ),
        },
        Err(err) => {
            let status = match err {
                TranscribeError::Disabled | TranscribeError::NotConfigured(_) => {
                    StatusCode::SERVICE_UNAVAILABLE
                }
                TranscribeError::BadRequest(_) => StatusCode::BAD_REQUEST,
                TranscribeError::PayloadTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
                TranscribeError::UnsupportedMediaType(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
                TranscribeError::RateLimited(_) => StatusCode::TOO_MANY_REQUESTS,
                TranscribeError::Upstream(_) => StatusCode::BAD_GATEWAY,
            };
            err_response(status, err.to_string())
        }
    }
}

/// Parsed CLI command for `impromptu-speech2text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Speech2TextCliCommand {
    Help,
    Stdio {
        config_path: Option<PathBuf>,
    },
    Serve {
        config_path: Option<PathBuf>,
        server: Speech2TextServerConfig,
        print_descriptor: bool,
    },
    Descriptor {
        config_path: Option<PathBuf>,
        public_url: String,
        exposure: ServiceExposure,
        auth_mode: ServiceAuthMode,
    },
}

pub fn cli_usage() -> &'static str {
    "Usage:
  impromptu-speech2text [--config <PATH>]
  impromptu-speech2text serve --auth-token-env <VAR> [OPTIONS]
  impromptu-speech2text descriptor [OPTIONS]

Modes:
  (default)             Run core::rpc v1 NDJSON plugin over stdio
  serve                 Run standalone HTTP Capability Server (service:speech2text)
  descriptor            Print service:speech2text Store node JSON to stdout

Serve options:
  --config <PATH>       Optional config file path
  --bind <HOST>         Bind host (default 127.0.0.1)
  --port <PORT>         Bind port (default 7730)
  --http <ADDR:PORT>    Socket address (mutually exclusive with --bind/--port)
  --auth-token-env VAR  Env var holding Bearer token (required; raw secrets rejected)
  --cors-origin ORIGIN  Allowed Bearer-only CORS origin (repeatable)
  --allow-remote        Allow non-loopback bind address
  --public-url URL      Advertised base URL for --print-descriptor
  --print-descriptor    Print service:speech2text Store node JSON to stdout on bind

Descriptor options:
  --config <PATH>       Optional config file path
  --public-url URL      Advertised base URL (default http://127.0.0.1:7730)
  --exposure MODE       client_accessible (default) or agent_only
  --auth-mode MODE      store_token_exchange (default) or bearer"
}

fn take_flag_value<I: Iterator<Item = String>>(flag: &str, iter: &mut I) -> Result<String, String> {
    iter.next()
        .ok_or_else(|| format!("{flag} requires a value"))
}

/// Parses CLI arguments for `impromptu-speech2text` without accepting raw secrets on `argv`.
pub fn parse_cli_args<I>(args: I) -> Result<Speech2TextCliCommand, String>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let _bin = iter.next();
    let Some(first) = iter.next() else {
        return Ok(Speech2TextCliCommand::Stdio { config_path: None });
    };
    if first == "-h" || first == "--help" {
        return Ok(Speech2TextCliCommand::Help);
    }

    match first.as_str() {
        "serve" => {
            let mut config_path: Option<PathBuf> = None;
            let mut bind_host: Option<String> = None;
            let mut bind_port: Option<u16> = None;
            let mut http_addr: Option<String> = None;
            let mut auth_token_env: Option<String> = None;
            let mut cors_origins: Vec<String> = Vec::new();
            let mut allow_remote = false;
            let mut public_url: Option<String> = None;
            let mut print_descriptor = false;

            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Speech2TextCliCommand::Help),
                    "--config" => {
                        config_path = Some(PathBuf::from(take_flag_value("--config", &mut iter)?));
                    }
                    "--bind" => {
                        bind_host = Some(take_flag_value("--bind", &mut iter)?);
                    }
                    "--port" => {
                        let raw = take_flag_value("--port", &mut iter)?;
                        let p: u16 = raw
                            .parse()
                            .map_err(|_| format!("invalid --port '{raw}'"))?;
                        bind_port = Some(p);
                    }
                    "--http" => {
                        http_addr = Some(take_flag_value("--http", &mut iter)?);
                    }
                    "--auth-token-env" => {
                        let raw = take_flag_value("--auth-token-env", &mut iter)?;
                        let valid = validate_env_var_name("--auth-token-env", &raw)?;
                        auth_token_env = Some(valid.to_string());
                    }
                    "--auth-token" | "--token" => {
                        return Err(format!(
                            "{arg} is rejected (never pass raw secrets in argv); use --auth-token-env <VAR>"
                        ));
                    }
                    "--cors-origin" => {
                        cors_origins.push(take_flag_value("--cors-origin", &mut iter)?);
                    }
                    "--allow-remote" => {
                        allow_remote = true;
                    }
                    "--public-url" => {
                        public_url = Some(take_flag_value("--public-url", &mut iter)?);
                    }
                    "--print-descriptor" => {
                        print_descriptor = true;
                    }
                    other => {
                        return Err(format!("unknown option '{other}' for 'serve'"));
                    }
                }
            }

            if http_addr.is_some() && (bind_host.is_some() || bind_port.is_some()) {
                return Err("--http is mutually exclusive with --bind/--port".into());
            }
            let bind_addr = match http_addr {
                Some(addr) => addr,
                None => {
                    let host = bind_host.unwrap_or_else(|| DEFAULT_SERVE_HOST.to_string());
                    let port = bind_port.unwrap_or(DEFAULT_SERVE_PORT);
                    if host.contains(':') && !host.starts_with('[') {
                        format!("[{host}]:{port}")
                    } else {
                        format!("{host}:{port}")
                    }
                }
            };
            let _ = validate_bind_addr(&bind_addr, allow_remote)?;
            if auth_token_env.is_none() {
                return Err("serve requires --auth-token-env <VAR>".into());
            }
            if let Some(ref url) = public_url {
                let _ = validate_endpoint_url(url)?;
            }
            for orig in &cors_origins {
                let _ = validate_cors_origin(orig)?;
            }

            Ok(Speech2TextCliCommand::Serve {
                config_path,
                server: Speech2TextServerConfig {
                    bind_addr,
                    allow_remote,
                    auth_token_env,
                    cors_origins,
                    public_url,
                },
                print_descriptor,
            })
        }
        "descriptor" => {
            let mut config_path: Option<PathBuf> = None;
            let mut public_url = format!("http://{DEFAULT_SERVE_BIND}");
            let mut exposure = ServiceExposure::ClientAccessible;
            let mut auth_mode = ServiceAuthMode::StoreTokenExchange;

            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Speech2TextCliCommand::Help),
                    "--config" => {
                        config_path = Some(PathBuf::from(take_flag_value("--config", &mut iter)?));
                    }
                    "--public-url" | "--url" => {
                        public_url = take_flag_value(&arg, &mut iter)?;
                    }
                    "--exposure" => {
                        let raw = take_flag_value("--exposure", &mut iter)?;
                        exposure = ServiceExposure::parse(&raw)?;
                    }
                    "--auth-mode" => {
                        let raw = take_flag_value("--auth-mode", &mut iter)?;
                        auth_mode = ServiceAuthMode::parse(&raw)?;
                    }
                    other => {
                        return Err(format!("unknown option '{other}' for 'descriptor'"));
                    }
                }
            }
            let _ = validate_endpoint_url(&public_url)?;
            Ok(Speech2TextCliCommand::Descriptor {
                config_path,
                public_url,
                exposure,
                auth_mode,
            })
        }
        "--config" => {
            let cfg = PathBuf::from(take_flag_value("--config", &mut iter)?);
            if let Some(extra) = iter.next() {
                return Err(format!("unexpected argument '{extra}' in stdio mode"));
            }
            Ok(Speech2TextCliCommand::Stdio {
                config_path: Some(cfg),
            })
        }
        other => {
            if let Some(rest) = other.strip_prefix("--config=").filter(|s| !s.is_empty()) {
                if let Some(extra) = iter.next() {
                    return Err(format!("unexpected argument '{extra}' in stdio mode"));
                }
                return Ok(Speech2TextCliCommand::Stdio {
                    config_path: Some(PathBuf::from(rest)),
                });
            }
            Err(format!("unknown command or option '{other}'"))
        }
    }
}

/// Executes the `impromptu-speech2text` CLI command from an argument iterator.
pub async fn run_cli_from_args<I>(args: I) -> Result<(), String>
where
    I: IntoIterator<Item = String>,
{
    match parse_cli_args(args)? {
        Speech2TextCliCommand::Help => {
            println!("{}", cli_usage());
            Ok(())
        }
        Speech2TextCliCommand::Stdio { config_path } => {
            run_stdio_plugin(config_path.as_deref()).await
        }
        Speech2TextCliCommand::Descriptor {
            config_path,
            public_url,
            exposure,
            auth_mode,
        } => {
            let cfg = Speech2TextConfig::load_from_path(config_path.as_deref())?;
            let desc = speech2text_service_descriptor(&public_url, &cfg, exposure, auth_mode)?;
            let node = speech2text_service_descriptor_node(&desc)?;
            let pretty = serde_json::to_string_pretty(&node)
                .map_err(|e| format!("failed to format descriptor JSON: {e}"))?;
            println!("{pretty}");
            Ok(())
        }
        Speech2TextCliCommand::Serve {
            config_path,
            server,
            print_descriptor,
        } => {
            let cfg = Speech2TextConfig::load_from_path(config_path.as_deref())?;
            let public_url = server.public_url.clone();
            let svc = Speech2TextService::new(cfg.clone(), Arc::new(OssTranscribeBackend));
            let http = Speech2TextServer::builder(svc).config(server).build()?;
            let listener = http
                .bind_listener()
                .await
                .map_err(|e| format!("failed to bind {}: {e}", http.bind_addr()))?;
            let bound = listener
                .local_addr()
                .map_err(|e| format!("failed to read bound address: {e}"))?;
            if print_descriptor {
                let advertised = public_url.unwrap_or_else(|| format!("http://{bound}"));
                let desc = speech2text_service_descriptor(
                    &advertised,
                    &cfg,
                    ServiceExposure::ClientAccessible,
                    ServiceAuthMode::StoreTokenExchange,
                )?;
                let node = speech2text_service_descriptor_node(&desc)?;
                let json_line = serde_json::to_string(&node)
                    .map_err(|e| format!("failed to serialize descriptor: {e}"))?;
                println!("{json_line}");
            }
            eprintln!("[speech2text] listening on http://{bound}");
            http.serve_until_ctrl_c(listener)
                .await
                .map_err(|e| format!("server error: {e}"))
        }
    }
}
