//! Peer Grok (xAI) API provider plugin (`packages/grok`, `[plugins.grok]` / `[grok]`):
//! OpenAI-compatible `grok/*` unary and SSE streaming completions, `grok_discover` catalog
//! discovery, and standalone/in-process `core::rpc` v1 server (`impromptu-grok`).

pub mod contract;
pub mod discover;
pub mod plugin;
pub mod wire;

pub use contract::{
    contract_method_spec, grok_config_schema, grok_host_methods, grok_plugin_methods, methods,
    GrokDiscoverArgs, GrokDiscoveredEventPayload, GrokGroupConfig, GrokUsageEventPayload,
    API_KEY_PREFIX, DEFAULT_API_KEY_ENV, DEFAULT_GROK_BASE_URL, DEFAULT_GROK_SURFACE_HOST,
    DEFAULT_GROK_TIER, EVENT_CATALOG_DELTA, EVENT_GROK_DISCOVERED, EVENT_GROK_USAGE, GROK_NAME,
    GROK_PLUGIN_TOML, GROK_PLUGIN_VERSION, GROK_SCHEMES, META_CATALOG_DELTA, MODEL_NAME_GROK,
    MODEL_PREFIX_API, MODEL_PREFIX_COLON, MODEL_PREFIX_SLASH, SCHEME_GROK, TOOL_GROK_DISCOVER,
    VALID_REASONING_EFFORTS,
};
pub use discover::{
    default_grok_catalog, discover_grok_models, discover_grok_models_with_scoped_secrets,
    parse_models_response, DiscoveredGrokModel, GrokDiscoveryReport, BUILTIN_GROK_MODELS,
    DEFAULT_GROK_MODEL,
};
pub use plugin::{
    build_grok_plugin, build_grok_plugin_with_runtime, complete_grok_rpc, discover_grok_rpc,
    discovery_catalog_delta, grok_discover_tool_decl, grok_model_decl, handle_grok_refresh_event,
    is_grok_model_spec, is_grok_refresh_trigger, run_grok_plugin_io,
    run_grok_plugin_io_with_runtime, run_grok_plugin_io_with_scoped_secrets,
    run_grok_plugin_stdio, usage_to_catalog_delta, GrokRuntime,
};

use crate::wire::{
    build_chat_request, extract_error_message, parse_chat_response, GrokRequestOpts,
    SseStreamDecoder,
};
use impromptu_core::agent::{
    ChunkSink, Message, Model, ModelReply, ReasoningEffort, StreamChunk,
};
use impromptu_core::pkg::runtime::{
    is_loopback_host, opt_trimmed, parse_config_str, ConfigFormat,
};
use impromptu_core::plugin::resolve_named_plugin_group;
use impromptu_core::redact::{
    redact_secrets, register_secret_literal, ScopedSecretEnv, ZeroizingSecret, REDACTED,
};
use impromptu_core::RefFut;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use reqwest::redirect::Policy;
use reqwest::Url;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

const DEFAULT_TIMEOUT_SECS: u64 = 120;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_MODEL_ID_LEN: usize = 128;
const MAX_COMPLETION_BODY_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
const MAX_RETRY_AFTER_MS: u64 = 86_400_000;
const MIN_XAI_TOKEN_BODY_LEN: usize = 12;
const GROK_SECRET_SLOT: &str = "packages/grok/XAI_API_KEY";

/// Scrubs `xai-`-prefixed API key tokens, registered literals, and standard secret patterns.
pub fn redact_grok_text(input: &str) -> String {
    redact_grok_with_secret(input, None)
}

/// Like [`redact_grok_text`], also stripping an explicit `secret` literal when non-empty.
pub fn redact_grok_with_secret(input: &str, secret: Option<&str>) -> String {
    let mut text = match secret.filter(|s| !s.is_empty()) {
        Some(s) if input.contains(s) => input.replace(s, REDACTED),
        _ => input.to_string(),
    };
    text = redact_secrets(&text);
    redact_xai_prefixed_tokens(&text)
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_xai_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn redact_xai_prefixed_tokens(input: &str) -> String {
    if !input.contains(API_KEY_PREFIX) {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let at_boundary = i == 0 || !is_ident_byte(bytes[i - 1]);
        if at_boundary && input[i..].starts_with(API_KEY_PREFIX) {
            let body_start = i + API_KEY_PREFIX.len();
            let mut j = body_start;
            while j < bytes.len() && is_xai_token_byte(bytes[j]) {
                j += 1;
            }
            if j - body_start >= MIN_XAI_TOKEN_BODY_LEN {
                out.push_str(REDACTED);
                i = j;
                continue;
            }
        }
        let ch = input[i..].chars().next().expect("valid UTF-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Configuration for the Grok (xAI) provider (`[grok]` / `[plugins.grok]`).
#[derive(Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GrokConfig {
    pub default_model: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    #[serde(skip_serializing)]
    pub api_key: Option<String>,
    pub api_key_env: Option<String>,
    pub allow_unauthenticated: bool,
    #[serde(skip_serializing)]
    pub headers: BTreeMap<String, String>,
    pub timeout_secs: Option<u64>,
    pub stream: Option<bool>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    pub reasoning_effort: Option<String>,
    pub tier: Option<String>,
}

impl fmt::Debug for GrokConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: BTreeMap<&String, &str> =
            self.headers.keys().map(|k| (k, REDACTED)).collect();
        f.debug_struct("GrokConfig")
            .field("default_model", &self.default_model)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| REDACTED))
            .field("api_key_env", &self.api_key_env)
            .field("allow_unauthenticated", &self.allow_unauthenticated)
            .field("headers", &redacted_headers)
            .field("timeout_secs", &self.timeout_secs)
            .field("stream", &self.stream)
            .field("max_tokens", &self.max_tokens)
            .field("temperature", &self.temperature)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("tier", &self.tier)
            .finish()
    }
}

impl GrokConfig {
    /// Returns the configured default model slug, falling back to [`DEFAULT_GROK_MODEL`].
    pub fn resolved_default_model(&self) -> String {
        opt_trimmed(self.default_model.as_deref())
            .or_else(|| opt_trimmed(self.model.as_deref()))
            .unwrap_or_else(|| DEFAULT_GROK_MODEL.to_string())
    }
}

/// Errors produced by Grok configuration, discovery, and completion calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrokError {
    InvalidConfig(String),
    InvalidModelSpec(String),
    MissingApiKey { env_var: String },
    InsecureTransport(String),
    HttpStatus {
        model: String,
        status: u16,
        message: String,
        retry_after_ms: Option<u64>,
    },
    Transport {
        model: String,
        reason: String,
    },
    InvalidResponse {
        model: String,
        reason: String,
    },
}

impl fmt::Display for GrokError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "grok config error: {}", redact_grok_text(msg)),
            Self::InvalidModelSpec(spec) => {
                write!(f, "invalid grok model '{}'", redact_grok_text(spec))
            }
            Self::MissingApiKey { env_var } => write!(
                f,
                "grok requires {env_var}; save it with `imp secret set {env_var} --pkg grok` or set {env_var} in the environment"
            ),
            Self::InsecureTransport(url) => write!(
                f,
                "grok base_url '{}' must use https:// (http:// is allowed only for loopback hosts)",
                redact_grok_text(url)
            ),
            Self::HttpStatus { model, status, message, retry_after_ms } => {
                let clean = redact_grok_text(message);
                let label = match *status {
                    300..=399 => "redirect blocked",
                    401 => "authentication failed (check XAI_API_KEY)",
                    403 => "access denied (check XAI_API_KEY permissions)",
                    429 => "rate limited",
                    _ => "request failed",
                };
                write!(f, "grok ({model}) {label} [HTTP {status}]")?;
                if !clean.is_empty() && clean != label {
                    write!(f, ": {clean}")?;
                }
                if let Some(ms) = retry_after_ms {
                    write!(f, " (retry after {ms} ms)")?;
                }
                Ok(())
            }
            Self::Transport { model, reason } => {
                write!(f, "grok ({model}) transport error: {}", redact_grok_text(reason))
            }
            Self::InvalidResponse { model, reason } => {
                write!(f, "grok ({model}) invalid response: {}", redact_grok_text(reason))
            }
        }
    }
}

impl std::error::Error for GrokError {}

/// Usage and health record emitted for each Grok completion attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GrokUsageEvent {
    pub model_id: String,
    pub bare_model: String,
    pub tier: String,
    pub surface: String,
    pub ts_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub is_429: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_out: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_thought: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_cached: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    pub ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
}

pub(crate) fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub(crate) fn try_load_config<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let fmt = ConfigFormat::from_path(path);
    let val = parse_config_str(Some(fmt.as_str()), &raw)
        .map_err(|e| format!("{}: {}", path.display(), redact_grok_text(&e)))?;
    let kind = if fmt.is_json() { "JSON5" } else { "TOML" };
    serde_json::from_value(val).map_err(|e| {
        format!("invalid {kind} in {}: {}", path.display(), redact_grok_text(&e.to_string()))
    })
}

pub(crate) fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(|| {
        let p = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(dirs::config_dir)
            .unwrap_or_else(|| PathBuf::from(".config"))
            .join("impromptu/config.toml");
        p.exists().then_some(p)
    })
}

/// Loads base [`GrokConfig`] from `[grok]` in a parsed config root before overlaying
/// `[plugins.grok]`.
pub fn load_grok_base_config_from_root(
    root: &serde_json::Map<String, Value>,
    source: Option<&Path>,
) -> Result<GrokConfig, String> {
    let cfg = match root.get(GROK_NAME) {
        Some(v) if !v.is_null() => serde_json::from_value::<GrokConfig>(v.clone()).map_err(|e| {
            let err = redact_grok_text(&e.to_string());
            match source {
                Some(p) => format!("invalid [grok] in {}: {err}", p.display()),
                None => format!("invalid [grok]: {err}"),
            }
        })?,
        _ => GrokConfig::default(),
    };
    validate_grok_config(&cfg).map_err(|e| e.to_string())?;
    Ok(cfg)
}

/// Loads effective [`GrokConfig`] with precedence `[plugins.grok]` > `[grok]`.
pub fn load_grok_config_from_root(
    root: &serde_json::Map<String, Value>,
    source: Option<&Path>,
    role: Option<&str>,
) -> Result<GrokConfig, String> {
    let mut cfg = load_grok_base_config_from_root(root, source)?;
    let entry = resolve_named_plugin_group(Some(root), "agent", GROK_NAME, true, role, None)?;
    if !entry.config.is_null() {
        let overlay = GrokGroupConfig::from_group_value(&entry.config)?;
        overlay.apply_to(&mut cfg);
        validate_grok_config(&cfg).map_err(|e| e.to_string())?;
    }
    Ok(cfg)
}

pub fn load_grok_config_from_path(path: Option<&Path>) -> Result<GrokConfig, String> {
    let Some(p) = path.filter(|p| p.exists()) else {
        return Ok(GrokConfig::default());
    };
    let root = try_load_config(p)?;
    load_grok_config_from_root(&root, Some(p), None)
}

pub(crate) fn http_client() -> Result<&'static reqwest::Client, GrokError> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .redirect(Policy::none())
                .connect_timeout(CONNECT_TIMEOUT)
                .build()
                .map_err(|e| redact_grok_text(&e.to_string()))
        })
        .as_ref()
        .map_err(|e| GrokError::Transport {
            model: "http".into(),
            reason: format!("failed to initialize HTTP client: {e}"),
        })
}

/// Strips optional `models/` and case-insensitive `grok/` or `grok:` prefixes from `raw`.
pub fn normalize_model_id(raw: &str) -> String {
    let mut rest = raw.trim();
    rest = rest.strip_prefix(MODEL_PREFIX_API).unwrap_or(rest);
    if rest.len() >= MODEL_PREFIX_SLASH.len()
        && rest.is_char_boundary(MODEL_PREFIX_SLASH.len())
        && (rest[..MODEL_PREFIX_SLASH.len()].eq_ignore_ascii_case(MODEL_PREFIX_SLASH)
            || rest[..MODEL_PREFIX_COLON.len()].eq_ignore_ascii_case(MODEL_PREFIX_COLON))
    {
        rest = &rest[MODEL_PREFIX_SLASH.len()..];
    }
    rest = rest.strip_prefix(MODEL_PREFIX_API).unwrap_or(rest);
    rest.to_string()
}

/// Validates and normalizes a Grok model identifier into its bare upstream slug.
pub fn validate_model_name(raw: &str) -> Result<String, GrokError> {
    if raw.chars().any(char::is_control) {
        return Err(GrokError::InvalidModelSpec(redact_grok_text(raw)));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_MODEL_ID_LEN {
        return Err(GrokError::InvalidModelSpec(redact_grok_text(trimmed)));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'@' | b'-'))
    {
        return Err(GrokError::InvalidModelSpec(redact_grok_text(trimmed)));
    }
    let bare = normalize_model_id(trimmed);
    if bare.is_empty()
        || bare.len().saturating_add(MODEL_PREFIX_SLASH.len()) > MAX_MODEL_ID_LEN
        || bare.starts_with('/')
        || bare.ends_with('/')
        || bare.contains("//")
        || bare.starts_with('-')
        || bare.split('/').any(|seg| matches!(seg, "." | ".."))
    {
        return Err(GrokError::InvalidModelSpec(redact_grok_text(trimmed)));
    }
    Ok(bare)
}

pub(crate) fn versioned_base_url(cfg: &GrokConfig) -> String {
    let base = opt_trimmed(cfg.base_url.as_deref())
        .unwrap_or_else(|| DEFAULT_GROK_BASE_URL.into())
        .trim_end_matches('/')
        .to_string();
    if base.ends_with("/v1") {
        base
    } else {
        format!("{base}/v1")
    }
}

fn check_non_empty_opt(name: &str, val: Option<&str>) -> Result<(), GrokError> {
    if val.is_some_and(|s| s.trim().is_empty()) {
        return Err(GrokError::InvalidConfig(format!("{name} must not be empty")));
    }
    Ok(())
}

pub fn validate_grok_config(cfg: &GrokConfig) -> Result<(), GrokError> {
    check_non_empty_opt("default_model", cfg.default_model.as_deref())?;
    check_non_empty_opt("model", cfg.model.as_deref())?;
    check_non_empty_opt("api_key", cfg.api_key.as_deref())?;
    check_non_empty_opt("api_key_env", cfg.api_key_env.as_deref())?;
    check_non_empty_opt("reasoning_effort", cfg.reasoning_effort.as_deref())?;
    check_non_empty_opt("tier", cfg.tier.as_deref())?;
    if let Some(ref m) = cfg.default_model {
        validate_model_name(m)?;
    }
    if let Some(ref m) = cfg.model {
        validate_model_name(m)?;
    }
    if cfg.timeout_secs.is_some_and(|v| !(1..=3600).contains(&v)) {
        return Err(GrokError::InvalidConfig("timeout_secs must be in 1..=3600".into()));
    }
    if cfg.max_tokens == Some(0) {
        return Err(GrokError::InvalidConfig("max_tokens must be >= 1".into()));
    }
    if cfg.temperature.is_some_and(|t| !t.is_finite() || !(0.0..=2.0).contains(&t)) {
        return Err(GrokError::InvalidConfig("temperature must be in 0.0..=2.0".into()));
    }
    if let Some(ref eff) = cfg.reasoning_effort {
        let low = eff.trim().to_ascii_lowercase();
        if !VALID_REASONING_EFFORTS.contains(&low.as_str()) {
            return Err(GrokError::InvalidConfig(format!(
                "invalid reasoning_effort '{}'; expected one of {}",
                redact_grok_text(eff),
                VALID_REASONING_EFFORTS.join(", ")
            )));
        }
    }
    let mut base_is_loopback = false;
    if let Some(raw) = cfg.base_url.as_deref() {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(GrokError::InvalidConfig("base_url must not be empty".into()));
        }
        let parsed = Url::parse(trimmed).map_err(|_| {
            GrokError::InvalidConfig(format!("invalid base_url '{}'", redact_grok_text(raw)))
        })?;
        let host = parsed.host_str().unwrap_or("");
        if !matches!(parsed.scheme(), "http" | "https")
            || host.is_empty()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(GrokError::InvalidConfig(format!(
                "invalid base_url '{}'",
                redact_grok_text(raw)
            )));
        }
        base_is_loopback = is_loopback_host(host);
        if parsed.scheme() == "http" && !base_is_loopback {
            return Err(GrokError::InsecureTransport(redact_grok_text(trimmed)));
        }
    }
    if cfg.allow_unauthenticated && !base_is_loopback {
        return Err(GrokError::InvalidConfig(
            "allow_unauthenticated requires a loopback base_url".into(),
        ));
    }
    for (k, v) in &cfg.headers {
        if k.is_empty()
            || !k.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || v.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0'))
        {
            return Err(GrokError::InvalidConfig(format!("invalid header '{k}'")));
        }
    }
    Ok(())
}

/// Controls how Grok API requests resolve `XAI_API_KEY` when `cfg.api_key` is unset.
#[derive(Clone, Default)]
pub(crate) enum GrokSecretSource {
    /// Standalone / OOP child process: consult process environment.
    #[default]
    AmbientEnv,
    /// In-process host launch: consult authoritative `SecretStore`-resolved [`ScopedSecretEnv`]
    /// bindings (never unscrubbed host `std::env`, matching post-scrub OOP behavior 1:1).
    Scoped(Arc<[ScopedSecretEnv]>),
}

impl GrokSecretSource {
    pub(crate) fn scoped(scoped_secrets: Vec<ScopedSecretEnv>) -> Self {
        let filtered: Vec<ScopedSecretEnv> = scoped_secrets
            .into_iter()
            .filter(|s| s.env_var() == DEFAULT_API_KEY_ENV)
            .collect();
        Self::Scoped(Arc::from(filtered))
    }
}

pub(crate) fn resolve_api_key_from_source(
    cfg: &GrokConfig,
    source: &GrokSecretSource,
) -> Result<Option<ZeroizingSecret>, GrokError> {
    if let Some(k) = opt_trimmed(cfg.api_key.as_deref()) {
        register_secret_literal(GROK_SECRET_SLOT, &k);
        return Ok(Some(ZeroizingSecret::new(k)));
    }
    let primary_env =
        opt_trimmed(cfg.api_key_env.as_deref()).unwrap_or_else(|| DEFAULT_API_KEY_ENV.into());
    match source {
        GrokSecretSource::Scoped(scoped_secrets) => {
            if let Some(entry) = scoped_secrets.iter().rev().find(|s| s.env_var() == primary_env) {
                let trimmed = entry.expose_secret().trim();
                if !trimmed.is_empty() {
                    register_secret_literal(entry.slot(), trimmed);
                    return Ok(Some(ZeroizingSecret::new(trimmed)));
                }
            }
        }
        GrokSecretSource::AmbientEnv => {
            if let Ok(mut raw) = std::env::var(&primary_env) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    register_secret_literal(GROK_SECRET_SLOT, trimmed);
                    let secret = ZeroizingSecret::new(trimmed);
                    raw.clear();
                    return Ok(Some(secret));
                }
                raw.clear();
            }
        }
    }
    if cfg.allow_unauthenticated {
        Ok(None)
    } else {
        Err(GrokError::MissingApiKey { env_var: primary_env })
    }
}

pub(crate) fn build_headers(
    cfg: &GrokConfig,
    api_key: Option<&str>,
    accept: &'static str,
) -> Result<HeaderMap, GrokError> {
    let mut hm = HeaderMap::new();
    hm.insert(ACCEPT, HeaderValue::from_static(accept));
    for (k, v) in &cfg.headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|e| GrokError::InvalidConfig(format!("header '{k}': {e}")))?;
        let mut val = HeaderValue::from_str(v)
            .map_err(|e| GrokError::InvalidConfig(format!("header '{k}': {e}")))?;
        val.set_sensitive(true);
        hm.insert(name, val);
    }
    if let Some(secret) = api_key {
        if secret.is_empty() || !secret.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
            return Err(GrokError::InvalidConfig(
                "XAI_API_KEY contains invalid header characters".into(),
            ));
        }
        let bearer = ZeroizingSecret::new(format!("Bearer {secret}"));
        let mut val = HeaderValue::from_str(bearer.as_str())
            .map_err(|_| GrokError::InvalidConfig("XAI_API_KEY contains invalid header bytes".into()))?;
        val.set_sensitive(true);
        hm.insert(AUTHORIZATION, val);
    }
    Ok(hm)
}

/// Parses `retry-after-ms` or numeric `retry-after` (seconds) response headers, clamped to 24h.
pub fn parse_retry_after_ms(headers: &HeaderMap) -> Option<u64> {
    if let Some(ms) = headers
        .get("retry-after-ms")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        return Some(ms.min(MAX_RETRY_AFTER_MS));
    }
    let raw = headers.get("retry-after")?.to_str().ok()?.trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(secs.saturating_mul(1_000).min(MAX_RETRY_AFTER_MS));
    }
    let secs = raw.parse::<f64>().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    Some(((secs * 1_000.0).ceil() as u64).min(MAX_RETRY_AFTER_MS))
}

pub(crate) async fn read_body_bounded(
    mut resp: reqwest::Response,
    max_bytes: usize,
    model: &str,
    secret: Option<&str>,
) -> Result<String, GrokError> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| GrokError::Transport {
        model: model.to_string(),
        reason: redact_grok_with_secret(&e.to_string(), secret),
    })? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(GrokError::InvalidResponse {
                model: model.to_string(),
                reason: format!("response body exceeded {max_bytes} byte limit"),
            });
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|e| GrokError::InvalidResponse {
        model: model.to_string(),
        reason: format!("invalid UTF-8 in response body: {e}"),
    })
}

fn surface_host(endpoint: &str) -> String {
    Url::parse(endpoint)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| DEFAULT_GROK_SURFACE_HOST.to_string())
}

/// Direct-API Grok (xAI) [`Model`] client backed by `reqwest`.
#[derive(Clone)]
pub struct GrokModel {
    cfg: GrokConfig,
    secret_source: GrokSecretSource,
}

impl GrokModel {
    pub fn new(cfg: GrokConfig) -> Result<Self, GrokError> {
        validate_grok_config(&cfg)?;
        Ok(Self { cfg, secret_source: GrokSecretSource::AmbientEnv })
    }

    pub fn with_scoped_secrets(mut self, scoped_secrets: Vec<ScopedSecretEnv>) -> Self {
        self.secret_source = GrokSecretSource::scoped(scoped_secrets);
        self
    }

    pub(crate) fn with_secret_source(mut self, secret_source: GrokSecretSource) -> Self {
        self.secret_source = secret_source;
        self
    }

    pub async fn complete_model_with_effort(
        &self,
        model_spec: &str,
        messages: &[Message],
        tools: &[Value],
        effort: Option<ReasoningEffort>,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, GrokError> {
        self.complete_model_with_usage(model_spec, messages, tools, effort, on_chunk)
            .await
            .0
    }

    pub(crate) async fn complete_model_with_usage(
        &self,
        model_spec: &str,
        messages: &[Message],
        tools: &[Value],
        effort: Option<ReasoningEffort>,
        mut on_chunk: ChunkSink<'_>,
    ) -> (Result<ModelReply, GrokError>, Option<GrokUsageEvent>) {
        let bare = match validate_model_name(model_spec) {
            Ok(b) => b,
            Err(e) => return (Err(e), None),
        };
        let key = match resolve_api_key_from_source(&self.cfg, &self.secret_source) {
            Ok(k) => k,
            Err(e) => return (Err(e), None),
        };
        let secret_ref = key.as_ref().map(ZeroizingSecret::as_str);
        let stream = self.cfg.stream.unwrap_or(true);
        let opts = GrokRequestOpts {
            stream,
            max_tokens: self.cfg.max_tokens,
            temperature: self.cfg.temperature,
            configured_effort: self.cfg.reasoning_effort.clone(),
            request_effort: effort,
        };
        let payload = match build_chat_request(&bare, messages, tools, &opts) {
            Ok(p) => p,
            Err(e) => return (Err(e), None),
        };
        let accept = if stream { "text/event-stream, application/json" } else { "application/json" };
        let headers = match build_headers(&self.cfg, secret_ref, accept) {
            Ok(h) => h,
            Err(e) => return (Err(e), None),
        };
        let endpoint = versioned_base_url(&self.cfg);
        let url = match Url::parse(&format!("{endpoint}/chat/completions")) {
            Ok(u) => u,
            Err(e) => {
                return (
                    Err(GrokError::InvalidConfig(format!(
                        "invalid completions URL '{}': {}",
                        redact_grok_with_secret(&endpoint, secret_ref),
                        redact_grok_with_secret(&e.to_string(), secret_ref),
                    ))),
                    None,
                );
            }
        };
        let client = match http_client() {
            Ok(c) => c,
            Err(e) => return (Err(e), None),
        };
        let timeout =
            Duration::from_secs(self.cfg.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).clamp(1, 3600));
        let started = Instant::now();
        let req_fut = execute_completion(
            client,
            url,
            headers,
            payload,
            CompletionCtx { bare: &bare, stream, secret: secret_ref, started },
            &mut on_chunk,
        );
        let outcome = match tokio::time::timeout(timeout, req_fut).await {
            Ok(res) => res,
            Err(_) => Err(GrokError::Transport {
                model: bare.clone(),
                reason: format!("request timed out after {}s", timeout.as_secs()),
            }),
        };
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let tier = opt_trimmed(self.cfg.tier.as_deref())
            .unwrap_or_else(|| DEFAULT_GROK_TIER.to_string());
        let surface = surface_host(&endpoint);
        let model_id = format!("{MODEL_PREFIX_SLASH}{bare}");
        let ts_ms = current_epoch_ms();

        match outcome {
            Ok((status, mut reply)) => {
                reply.ms = elapsed_ms;
                let ev = GrokUsageEvent {
                    model_id,
                    bare_model: bare,
                    tier,
                    surface,
                    ts_ms,
                    http_status: Some(status),
                    is_429: false,
                    retry_after_ms: None,
                    error: None,
                    tokens_in: reply.meta.get("tokens_in").and_then(Value::as_u64),
                    tokens_out: reply.meta.get("tokens_out").and_then(Value::as_u64),
                    tokens_thought: reply.meta.get("tokens_thought").and_then(Value::as_u64),
                    tokens_cached: reply.meta.get("tokens_cached").and_then(Value::as_u64),
                    cost_usd: reply.meta.get("cost_usd").and_then(Value::as_f64),
                    ms: elapsed_ms,
                    ttft_ms: reply.ttft_ms,
                };
                (Ok(reply), Some(ev))
            }
            Err(err) => {
                let (http_status, retry_after_ms) = match &err {
                    GrokError::HttpStatus { status, retry_after_ms, .. } => {
                        (Some(*status), *retry_after_ms)
                    }
                    _ => (None, None),
                };
                let ev = GrokUsageEvent {
                    model_id,
                    bare_model: bare,
                    tier,
                    surface,
                    ts_ms,
                    http_status,
                    is_429: http_status == Some(429),
                    retry_after_ms,
                    error: Some(redact_grok_with_secret(&err.to_string(), secret_ref)),
                    tokens_in: None,
                    tokens_out: None,
                    tokens_thought: None,
                    tokens_cached: None,
                    cost_usd: None,
                    ms: elapsed_ms,
                    ttft_ms: None,
                };
                (Err(err), Some(ev))
            }
        }
    }
}

struct CompletionCtx<'a> {
    bare: &'a str,
    stream: bool,
    secret: Option<&'a str>,
    started: Instant,
}

async fn execute_completion(
    client: &reqwest::Client,
    url: Url,
    headers: HeaderMap,
    payload: Value,
    ctx: CompletionCtx<'_>,
    on_chunk: &mut ChunkSink<'_>,
) -> Result<(u16, ModelReply), GrokError> {
    let mut resp = client
        .post(url)
        .headers(headers)
        .json(&payload)
        .send()
        .await
        .map_err(|e| GrokError::Transport {
            model: ctx.bare.to_string(),
            reason: redact_grok_with_secret(&e.to_string(), ctx.secret),
        })?;
    let status = resp.status().as_u16();
    if (300..400).contains(&status) {
        return Err(GrokError::HttpStatus {
            model: ctx.bare.to_string(),
            status,
            message: "redirect blocked".into(),
            retry_after_ms: None,
        });
    }
    if !(200..300).contains(&status) {
        let retry_after_ms = parse_retry_after_ms(resp.headers());
        let raw = read_body_bounded(resp, MAX_ERROR_BODY_BYTES, ctx.bare, ctx.secret)
            .await
            .unwrap_or_default();
        return Err(GrokError::HttpStatus {
            model: ctx.bare.to_string(),
            status,
            message: extract_error_message(&raw, ctx.secret),
            retry_after_ms,
        });
    }
    let is_json = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.trim().to_ascii_lowercase().starts_with("application/json"));
    if ctx.stream && !is_json {
        let mut decoder = SseStreamDecoder::new(ctx.bare, ctx.secret, ctx.started);
        while let Some(chunk) = resp.chunk().await.map_err(|e| GrokError::Transport {
            model: ctx.bare.to_string(),
            reason: redact_grok_with_secret(&e.to_string(), ctx.secret),
        })? {
            decoder.feed_bytes(&chunk, on_chunk)?;
        }
        let reply = decoder.finish(on_chunk)?;
        return Ok((status, reply));
    }
    let body = read_body_bounded(resp, MAX_COMPLETION_BODY_BYTES, ctx.bare, ctx.secret).await?;
    let reply = parse_chat_response(ctx.bare, &body, ctx.secret)?;
    if !reply.thought.is_empty() {
        on_chunk(StreamChunk::Thought(reply.thought.clone()));
    }
    if !reply.text.is_empty() {
        on_chunk(StreamChunk::Text(reply.text.clone()));
    }
    Ok((status, reply))
}

impl Model for GrokModel {
    fn model_id(&self) -> Option<String> {
        validate_model_name(&self.cfg.resolved_default_model())
            .ok()
            .map(|bare| format!("{MODEL_PREFIX_SLASH}{bare}"))
    }

    fn complete<'a>(
        &'a self,
        msgs: &'a [Message],
        tools: &'a [Value],
        sink: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        self.complete_with_effort(msgs, tools, None, CancellationToken::new(), sink)
    }

    fn complete_cancellable<'a>(
        &'a self,
        msgs: &'a [Message],
        tools: &'a [Value],
        cancel: CancellationToken,
        sink: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        self.complete_with_effort(msgs, tools, None, cancel, sink)
    }

    fn complete_with_effort<'a>(
        &'a self,
        msgs: &'a [Message],
        tools: &'a [Value],
        effort: Option<ReasoningEffort>,
        cancel: CancellationToken,
        sink: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("cancelled".to_string());
            }
            let model = self.cfg.resolved_default_model();
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err("cancelled".to_string()),
                res = self.complete_model_with_effort(&model, msgs, tools, effort, sink) => {
                    res.map_err(|e| redact_grok_text(&e.to_string()))
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_scrubs_xai_tokens_and_literals_without_touching_hint() {
        let tok = format!("{}{}", "xai-", "fake0123456789abcdef");
        let msg = format!("bad key {tok}; hint xai-...; prefix foo_xai-0123456789abcdef");
        let out = redact_grok_text(&msg);
        assert!(!out.contains(&tok), "{out}");
        assert!(out.contains("hint xai-..."), "{out}");
        assert!(out.contains("foo_xai-0123456789abcdef"), "{out}");

        let short = "short-key";
        let out2 = redact_grok_with_secret("echo short-key here", Some(short));
        assert_eq!(out2, format!("echo {REDACTED} here"));
    }

    #[test]
    fn validate_model_name_normalizes_and_rejects_bad_ids() {
        assert_eq!(validate_model_name("grok-4.7").unwrap(), "grok-4.7");
        assert_eq!(validate_model_name("grok/grok-4.7").unwrap(), "grok-4.7");
        assert_eq!(validate_model_name("GROK:grok-4.6").unwrap(), "grok-4.6");
        assert_eq!(validate_model_name("models/grok-4.3").unwrap(), "grok-4.3");
        assert_eq!(validate_model_name("grok/models/grok-4.5").unwrap(), "grok-4.5");
        for bad in [
            "",
            "   ",
            "grok/",
            "grok:",
            "-flag",
            "grok/-flag",
            ".",
            "..",
            "grok/..",
            "grok/../../v1/other",
            "a//b",
            "a/",
            "/a",
            "grok-4?x=1",
            "grok-4\n",
        ] {
            assert!(validate_model_name(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn validate_config_enforces_https_and_loopback_unauth() {
        assert!(validate_grok_config(&GrokConfig::default()).is_ok());
        assert_eq!(versioned_base_url(&GrokConfig::default()), "https://api.x.ai/v1");
        assert_eq!(
            versioned_base_url(&GrokConfig {
                base_url: Some("https://api.grok.com/".into()),
                ..Default::default()
            }),
            "https://api.grok.com/v1"
        );
        assert!(matches!(
            validate_grok_config(&GrokConfig {
                base_url: Some("http://api.x.ai/v1".into()),
                ..Default::default()
            }),
            Err(GrokError::InsecureTransport(_))
        ));
        for bad_url in [
            "https://user:pass@api.x.ai/v1",
            "https://api.x.ai/v1?foo=1",
            "https://api.x.ai/v1#frag",
            "ftp://api.x.ai/v1",
            "",
        ] {
            assert!(
                validate_grok_config(&GrokConfig {
                    base_url: Some(bad_url.into()),
                    ..Default::default()
                })
                .is_err(),
                "expected error for {bad_url}"
            );
        }
        assert!(validate_grok_config(&GrokConfig {
            allow_unauthenticated: true,
            ..Default::default()
        })
        .is_err());
        assert!(validate_grok_config(&GrokConfig {
            base_url: Some("http://127.0.0.1:8080".into()),
            allow_unauthenticated: true,
            ..Default::default()
        })
        .is_ok());
        assert!(validate_grok_config(&GrokConfig {
            reasoning_effort: Some("turbo".into()),
            ..Default::default()
        })
        .is_err());
        assert!(validate_grok_config(&GrokConfig {
            reasoning_effort: Some("xhigh".into()),
            ..Default::default()
        })
        .is_ok());
    }

    #[test]
    fn parse_retry_after_handles_ms_seconds_float_and_clamp() {
        let mut hm = HeaderMap::new();
        hm.insert("retry-after", HeaderValue::from_static("3"));
        assert_eq!(parse_retry_after_ms(&hm), Some(3_000));
        hm.insert("retry-after", HeaderValue::from_static("1.25"));
        assert_eq!(parse_retry_after_ms(&hm), Some(1_250));
        hm.insert("retry-after", HeaderValue::from_static("999999"));
        assert_eq!(parse_retry_after_ms(&hm), Some(MAX_RETRY_AFTER_MS));
        hm.insert("retry-after-ms", HeaderValue::from_static("450"));
        assert_eq!(parse_retry_after_ms(&hm), Some(450));
    }
}
