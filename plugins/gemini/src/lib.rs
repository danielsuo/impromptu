//! Peer Gemini Developer API provider plugin (`plugins/gemini`, `[plugins.gemini]` / `[gemini]`):
//! `gemini/*` completions, SSE streaming, thought signatures, `gemini_discover` catalog/quota
//! discovery, reusable wire codecs, and standalone OOP `impromptu-gemini` server.

pub mod contract;
mod discover;
pub mod duration;
pub mod oop_bin;
pub mod plugin;
pub mod retry;
pub mod sanitize;
pub mod wire;

pub use contract::*;
pub use discover::{
    discover_gemini_models, discover_gemini_models_with_scoped_secrets, DiscoveredGeminiModel,
    GeminiDiscoveryReport,
};
pub use duration::{is_long_term_quota_exhausted, parse_go_duration, parse_quota_reset_delay};
pub use oop_bin::{
    build_gemini_plugin, build_gemini_plugin_with_runtime, run_gemini_plugin_io,
    run_gemini_plugin_io_with_runtime, run_gemini_plugin_io_with_scoped_secrets,
    run_gemini_plugin_stdio,
};
pub use plugin::{
    complete_gemini_rpc, discover_gemini_rpc, gemini_discover_tool_decl, gemini_model_decl,
    handle_gemini_refresh_event, usage_to_catalog_delta, GeminiRuntime,
};

/// Canonical manifest name of the `gemini` plugin bundle.
pub const PLUGIN_NAME: &str = "gemini";
pub use retry::{
    compute_retry_delay, parse_http_date_epoch_secs, parse_retry_after_duration_ms,
    parse_retry_after_ms, GeminiRetryConfig,
};
pub use sanitize::{
    canonical_provider_model_id, message_is_cross_model, models_share_signature_domain,
    sanitize_cross_model_message, SKIP_THOUGHT_SIGNATURE_VALIDATOR_B64,
};

use async_trait::async_trait;
use impromptu_core::child::ScopedSecretEnv;
use impromptu_core::config::{is_loopback_host, opt_trimmed, try_load_config};
use impromptu_core::plugin::resolve_named_plugin_group;
use impromptu_core::redact::{redact_secrets, register_secret_literal, ZeroizingSecret};
use impromptu_turn::{ChunkSink, JsonSchema, Message, Model, ModelReply, StreamChunk};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wire::{
    build_generate_payload, compute_usage_cost, extract_quota_hint, parse_unary_reply,
    GeminiStreamDecoder,
};

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GeminiModelPricing {
    #[schemars(range(min = 0.0))]
    pub input_per_1m: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.0))]
    pub cached_input_per_1m: Option<f64>,
    #[schemars(range(min = 0.0))]
    pub output_per_1m: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GeminiQuotaHint {
    pub bucket_key: String,
    pub bucket_id: String,
    pub surface: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_fraction: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity_unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_units_est: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_time_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_after_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ratelimit_headers: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct GeminiUsage {
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub tokens_thought: u64,
    pub tokens_cached: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GeminiUsageEvent {
    pub model_id: String,
    pub bare_model: String,
    pub surface: String,
    pub tier: String,
    pub ts_ms: i64,
    pub latency_ms: u64,
    pub http_status: u16,
    pub is_429: bool,
    pub usage: GeminiUsage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota: Option<GeminiQuotaHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub type GeminiStoreSink =
    Arc<dyn Fn(&[DiscoveredGeminiModel]) -> Result<usize, String> + Send + Sync>;
pub type GeminiUsageSink = Arc<
    dyn Fn(GeminiUsageEvent) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeminiError {
    InvalidConfig(String),
    InvalidModelSpec(String),
    MissingApiKey { env_var: String },
    InsecureTransport(String),
    HttpStatus { model: String, status: u16, body: String, retry_after_ms: Option<u64> },
    Transport { model: String, reason: String },
    InvalidFunctionCall { model: String, finish_reason: Option<String>, reason: String },
    InvalidResponse { model: String, reason: String },
}

impl GeminiError {
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::HttpStatus { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn retry_after_ms(&self) -> Option<u64> {
        match self {
            Self::HttpStatus { retry_after_ms, .. } => *retry_after_ms,
            _ => None,
        }
    }

    pub fn error_kind(&self) -> &'static str {
        match self {
            Self::HttpStatus { status: 429, .. } => "rate_limit",
            Self::HttpStatus { status, .. } if (500..=599).contains(status) => "server_error",
            Self::HttpStatus { .. } => "client_error",
            Self::Transport { .. } => "network",
            Self::InvalidFunctionCall { .. } => "invalid_function_call",
            Self::InvalidResponse { .. } => "invalid_response",
            Self::MissingApiKey { .. } => "missing_api_key",
            Self::InvalidConfig(_) | Self::InvalidModelSpec(_) => "invalid_config",
            Self::InsecureTransport(_) => "insecure_transport",
        }
    }

    pub fn is_retryable(&self) -> bool {
        matches!(self.error_kind(), "rate_limit" | "server_error" | "network")
    }

    pub fn is_content_safety_block(&self) -> bool {
        match self {
            Self::HttpStatus { status: 400, body, .. } => {
                impromptu_models::wire::is_content_safety_block_str(body)
            }
            Self::InvalidResponse { reason, .. } => {
                impromptu_models::wire::is_content_safety_block_str(reason)
            }
            _ => false,
        }
    }

    /// Structured `model.error` payload fields (`status`, `retry_after_ms`, `error_kind`,
    /// `retryable`, `error`) consumed by decoupled `QuotaGuard` / `TurnRetry` policy plugins.
    pub fn model_error_payload(&self) -> Value {
        let mut obj = json!({
            "error_kind": self.error_kind(),
            "retryable": self.is_retryable(),
            "error": redact_secrets(&self.to_string()),
        });
        if let Some(code) = self.status() {
            obj["status"] = json!(code);
        }
        if let Some(ms) = self.retry_after_ms() {
            obj["retry_after_ms"] = json!(ms);
        }
        obj
    }

    /// Formats a structured `[model_error ...]` header ahead of the redacted human-readable error
    /// so `Turn` populates `status`, `retry_after_ms`, `error_kind`, and `retryable` on `model.error`.
    pub fn to_model_error_string(&self) -> String {
        let mut attrs = Vec::new();
        if let Some(code) = self.status() {
            attrs.push(format!("status={code}"));
        }
        attrs.push(format!("error_kind={}", self.error_kind()));
        if let Some(ms) = self.retry_after_ms() {
            attrs.push(format!("retry_after_ms={ms}"));
        }
        attrs.push(format!("retryable={}", self.is_retryable()));
        format!("[model_error {}] {}", attrs.join(" "), redact_secrets(&self.to_string()))
    }
}

impl fmt::Display for GeminiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid gemini config: {msg}"),
            Self::InvalidModelSpec(spec) => write!(f, "invalid gemini model spec: {spec}"),
            Self::MissingApiKey { env_var } => {
                write!(f, "missing Gemini API key (env {env_var} or GOOGLE_API_KEY unset)")
            }
            Self::InsecureTransport(url) => {
                write!(f, "https required for non-loopback gemini base_url: {url}")
            }
            Self::HttpStatus { model, status, body, .. } => {
                write!(f, "gemini/{model} HTTP {status}: {body}")
            }
            Self::Transport { model, reason } => write!(f, "gemini/{model} transport: {reason}"),
            Self::InvalidFunctionCall { model, finish_reason, reason } => {
                let code = finish_reason.as_deref().unwrap_or("INVALID_FUNCTION_CALL");
                write!(f, "gemini/{model} invalid function call ({code}): {reason}")
            }
            Self::InvalidResponse { model, reason } => {
                write!(f, "gemini/{model} invalid response: {reason}")
            }
        }
    }
}

impl std::error::Error for GeminiError {}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeminiConfig {
    pub default_model: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api_version: Option<String>,
    #[serde(skip_serializing)]
    pub api_key: Option<String>,
    pub api_key_env: Option<String>,
    pub allow_unauthenticated: bool,
    pub headers: BTreeMap<String, String>,
    pub timeout_secs: Option<u64>,
    pub stream: Option<bool>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    pub thinking_budget: Option<i32>,
    pub thinking_level: Option<String>,
    pub include_thoughts: Option<bool>,
    pub google_search: bool,
    pub url_context: bool,
    pub tier: Option<String>,
    pub pricing: BTreeMap<String, GeminiModelPricing>,
    pub retry: GeminiRetryConfig,
}

impl fmt::Debug for GeminiConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: BTreeMap<&String, &str> =
            self.headers.keys().map(|k| (k, "[REDACTED]")).collect();
        f.debug_struct("GeminiConfig")
            .field("default_model", &self.default_model)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("api_version", &self.api_version)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("api_key_env", &self.api_key_env)
            .field("allow_unauthenticated", &self.allow_unauthenticated)
            .field("headers", &redacted_headers)
            .field("timeout_secs", &self.timeout_secs)
            .field("stream", &self.stream)
            .field("max_tokens", &self.max_tokens)
            .field("temperature", &self.temperature)
            .field("thinking_budget", &self.thinking_budget)
            .field("thinking_level", &self.thinking_level)
            .field("include_thoughts", &self.include_thoughts)
            .field("google_search", &self.google_search)
            .field("url_context", &self.url_context)
            .field("tier", &self.tier)
            .field("pricing", &self.pricing)
            .field("retry", &self.retry)
            .finish()
    }
}

impl GeminiConfig {
    pub fn effective_default_model(&self) -> Option<String> {
        opt_trimmed(self.default_model.as_deref())
            .or_else(|| opt_trimmed(self.model.as_deref()))
            .map(|m| {
                if m.starts_with(MODEL_PREFIX_SLASH) || m.starts_with(MODEL_PREFIX_COLON) {
                    m
                } else {
                    format!("{MODEL_PREFIX_SLASH}{m}")
                }
            })
    }

    fn merge_fallback(&mut self, fb: Self) {
        if self.default_model.is_none() {
            self.default_model = fb.default_model;
        }
        if self.model.is_none() {
            self.model = fb.model;
        }
        if self.base_url.is_none() {
            self.base_url = fb.base_url;
        }
        if self.api_version.is_none() {
            self.api_version = fb.api_version;
        }
        if self.api_key.is_none() {
            self.api_key = fb.api_key;
        }
        if self.api_key_env.is_none() {
            self.api_key_env = fb.api_key_env;
        }
        if !self.allow_unauthenticated {
            self.allow_unauthenticated = fb.allow_unauthenticated;
        }
        for (k, v) in fb.headers {
            self.headers.entry(k).or_insert(v);
        }
        if self.timeout_secs.is_none() {
            self.timeout_secs = fb.timeout_secs;
        }
        if self.stream.is_none() {
            self.stream = fb.stream;
        }
        if self.max_tokens.is_none() {
            self.max_tokens = fb.max_tokens;
        }
        if self.temperature.is_none() {
            self.temperature = fb.temperature;
        }
        if self.thinking_budget.is_none() {
            self.thinking_budget = fb.thinking_budget;
        }
        if self.thinking_level.is_none() {
            self.thinking_level = fb.thinking_level;
        }
        if self.include_thoughts.is_none() {
            self.include_thoughts = fb.include_thoughts;
        }
        self.google_search = self.google_search || fb.google_search;
        self.url_context = self.url_context || fb.url_context;
        if self.tier.is_none() {
            self.tier = fb.tier;
        }
        for (k, v) in fb.pricing {
            self.pricing.entry(k).or_insert(v);
        }
        if self.retry == GeminiRetryConfig::default() {
            self.retry = fb.retry;
        }
    }
}

pub fn surface_host(cfg: &GeminiConfig) -> String {
    opt_trimmed(cfg.base_url.as_deref())
        .and_then(|u| Url::parse(&u).ok())
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| DEFAULT_GEMINI_SURFACE_HOST.into())
}

pub fn effective_tier(cfg: &GeminiConfig) -> String {
    opt_trimmed(cfg.tier.as_deref()).unwrap_or_else(|| DEFAULT_GEMINI_TIER.into())
}

pub(crate) fn current_epoch_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Loads base [`GeminiConfig`] from `[gemini]` and `[models.gemini]` in a parsed config root
/// (strict validation; zero silent `.unwrap_or_default()`), before overlaying `[plugins.gemini]`.
pub fn load_gemini_base_config_from_root(
    root: &serde_json::Map<String, Value>,
    source: Option<&Path>,
) -> Result<GeminiConfig, String> {
    let fmt_ctx = |sec: &str, err: String| match source {
        Some(p) => format!("invalid {sec} in {}: {err}", p.display()),
        None => format!("invalid {sec}: {err}"),
    };
    let mut cfg = match root.get(GEMINI_NAME) {
        Some(v) if !v.is_null() => serde_json::from_value::<GeminiConfig>(v.clone())
            .map_err(|e| fmt_ctx("[gemini]", e.to_string()))?,
        _ => GeminiConfig::default(),
    };
    if let Some(mg) = root
        .get("models")
        .and_then(Value::as_object)
        .and_then(|m| m.get(MODEL_NAME_GEMINI))
        .filter(|v| !v.is_null())
    {
        let fb: GeminiConfig = serde_json::from_value(mg.clone())
            .map_err(|e| fmt_ctx("[models.gemini]", e.to_string()))?;
        cfg.merge_fallback(fb);
    }
    validate_gemini_config(&cfg).map_err(|e| e.to_string())?;
    Ok(cfg)
}

/// Loads effective [`GeminiConfig`] with precedence `[plugins.gemini]` > `[gemini]` > `[models.gemini]`.
pub fn load_gemini_config_from_root(
    root: &serde_json::Map<String, Value>,
    source: Option<&Path>,
    role: Option<&str>,
) -> Result<GeminiConfig, String> {
    let mut cfg = load_gemini_base_config_from_root(root, source)?;
    let entry = resolve_named_plugin_group(Some(root), "agent", GEMINI_NAME, true, role, None)?;
    if !entry.config.is_null() {
        let overlay = GeminiGroupConfig::from_group_value(&entry.config)?;
        overlay.apply_to(&mut cfg);
        validate_gemini_config(&cfg).map_err(|e| e.to_string())?;
    }
    Ok(cfg)
}

pub fn load_gemini_config_from_path(path: Option<&Path>) -> Result<GeminiConfig, String> {
    let Some(p) = path.filter(|p| p.exists()) else {
        return Ok(GeminiConfig::default());
    };
    let root = try_load_config(p)?;
    load_gemini_config_from_root(&root, Some(p), None)
}

pub(crate) fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(reqwest::Client::new)
}

fn has_ctl_chars(s: &str) -> bool {
    s.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0'))
}

pub(crate) fn normalize_model_id(raw: &str) -> String {
    let mut s = raw.trim();
    for pfx in MODEL_NORMALIZE_PREFIXES {
        if let Some(rest) = s.strip_prefix(pfx) {
            s = rest;
        }
    }
    s.trim().to_string()
}

pub(crate) fn versioned_base_url(cfg: &GeminiConfig) -> String {
    let base = opt_trimmed(cfg.base_url.as_deref())
        .unwrap_or_else(|| DEFAULT_GEMINI_BASE_URL.into())
        .trim_end_matches('/')
        .to_string();
    let ver = opt_trimmed(cfg.api_version.as_deref())
        .unwrap_or_else(|| DEFAULT_GEMINI_API_VERSION.into());
    if base.ends_with(&format!("/{ver}"))
        || base.ends_with("/v1beta")
        || base.ends_with("/v1")
        || base.ends_with("/v1alpha")
    {
        base
    } else {
        format!("{base}/{ver}")
    }
}

fn check_non_empty_opt(name: &str, val: Option<&str>) -> Result<(), GeminiError> {
    if val.is_some_and(|s| s.trim().is_empty()) {
        return Err(GeminiError::InvalidConfig(format!("{name} must not be empty")));
    }
    Ok(())
}

pub fn validate_gemini_config(cfg: &GeminiConfig) -> Result<(), GeminiError> {
    check_non_empty_opt("default_model", cfg.default_model.as_deref())?;
    check_non_empty_opt("model", cfg.model.as_deref())?;
    check_non_empty_opt("api_key", cfg.api_key.as_deref())?;
    check_non_empty_opt("api_key_env", cfg.api_key_env.as_deref())?;
    check_non_empty_opt("thinking_level", cfg.thinking_level.as_deref())?;
    check_non_empty_opt("tier", cfg.tier.as_deref())?;
    if cfg.timeout_secs == Some(0) {
        return Err(GeminiError::InvalidConfig("timeout_secs must be >= 1".into()));
    }
    if cfg.max_tokens == Some(0) {
        return Err(GeminiError::InvalidConfig("max_tokens must be >= 1".into()));
    }
    if let Some(raw) = cfg.base_url.as_deref() {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(GeminiError::InvalidConfig("base_url must not be empty".into()));
        }
        let parsed = Url::parse(trimmed).map_err(|_| {
            GeminiError::InvalidConfig(format!("invalid base_url '{}'", redact_secrets(raw)))
        })?;
        let host = parsed.host_str().unwrap_or("");
        if !matches!(parsed.scheme(), "http" | "https")
            || host.is_empty()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(GeminiError::InvalidConfig(format!(
                "invalid base_url '{}'",
                redact_secrets(raw)
            )));
        }
        if parsed.scheme() == "http" && !is_loopback_host(host) {
            return Err(GeminiError::InsecureTransport(redact_secrets(trimmed)));
        }
    }
    if let Some(ver) = cfg.api_version.as_deref().map(str::trim) {
        if ver.is_empty()
            || !ver.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(GeminiError::InvalidConfig(format!("invalid api_version '{ver}'")));
        }
    }
    for (k, v) in &cfg.headers {
        if k.is_empty()
            || !k.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || has_ctl_chars(v)
        {
            return Err(GeminiError::InvalidConfig(format!("invalid header '{k}'")));
        }
    }
    if cfg.temperature.is_some_and(|t| !t.is_finite() || t < 0.0) {
        return Err(GeminiError::InvalidConfig("temperature must be finite and >= 0".into()));
    }
    for (prefix, rate) in &cfg.pricing {
        if prefix.trim().is_empty() {
            return Err(GeminiError::InvalidConfig(
                "pricing model prefix must not be empty".into(),
            ));
        }
        if !rate.input_per_1m.is_finite()
            || rate.input_per_1m < 0.0
            || !rate.output_per_1m.is_finite()
            || rate.output_per_1m < 0.0
            || rate.cached_input_per_1m.is_some_and(|c| !c.is_finite() || c < 0.0)
        {
            return Err(GeminiError::InvalidConfig(format!(
                "pricing rates for '{prefix}' must be finite and >= 0"
            )));
        }
    }
    if !cfg.retry.jitter_ratio.is_finite() || !(0.0..=1.0).contains(&cfg.retry.jitter_ratio) {
        return Err(GeminiError::InvalidConfig(
            "retry.jitter_ratio must be finite and within [0.0, 1.0]".into(),
        ));
    }
    Ok(())
}

/// Controls how Gemini API requests resolve API keys when `cfg.api_key` is unset.
#[derive(Clone, Default)]
pub(crate) enum GeminiSecretSource {
    /// Standalone / OOP child process: consult process `GEMINI_API_KEY` (and `GOOGLE_API_KEY`).
    #[default]
    AmbientEnv,
    /// In-process host launch: consult authoritative `SecretStore`-resolved [`ScopedSecretEnv`]
    /// bindings (never unscrubbed host `std::env`, matching post-scrub OOP behavior 1:1).
    Scoped(std::sync::Arc<[ScopedSecretEnv]>),
}

impl GeminiSecretSource {
    pub(crate) fn scoped(scoped_secrets: Vec<ScopedSecretEnv>) -> Self {
        Self::Scoped(filter_declared_gemini_secrets(scoped_secrets))
    }

    pub(crate) fn is_scoped(&self) -> bool {
        matches!(self, Self::Scoped(_))
    }
}

fn filter_declared_gemini_secrets(
    scoped_secrets: Vec<ScopedSecretEnv>,
) -> std::sync::Arc<[ScopedSecretEnv]> {
    let filtered: Vec<ScopedSecretEnv> = scoped_secrets
        .into_iter()
        .filter(|s| s.env_var() == DEFAULT_API_KEY_ENV)
        .collect();
    std::sync::Arc::from(filtered)
}

pub(crate) fn resolve_api_key_from_source(
    cfg: &GeminiConfig,
    source: &GeminiSecretSource,
) -> Result<Option<ZeroizingSecret>, GeminiError> {
    if let Some(k) = opt_trimmed(cfg.api_key.as_deref()) {
        return Ok(Some(ZeroizingSecret::new(k)));
    }
    let primary_env =
        opt_trimmed(cfg.api_key_env.as_deref()).unwrap_or_else(|| DEFAULT_API_KEY_ENV.into());
    match source {
        GeminiSecretSource::Scoped(scoped_secrets) => {
            if let Some(entry) =
                scoped_secrets.iter().rev().find(|s| s.env_var() == primary_env)
            {
                let trimmed = entry.expose_secret().trim();
                if !trimmed.is_empty() {
                    register_secret_literal(entry.slot(), trimmed);
                    return Ok(Some(ZeroizingSecret::new(trimmed)));
                }
            }
        }
        GeminiSecretSource::AmbientEnv => {
            if let Ok(mut raw) = std::env::var(&primary_env) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    let secret = ZeroizingSecret::new(trimmed);
                    raw.clear();
                    return Ok(Some(secret));
                }
                raw.clear();
            }
            if primary_env == DEFAULT_API_KEY_ENV {
                if let Ok(mut raw) = std::env::var(FALLBACK_API_KEY_ENV) {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() {
                        let secret = ZeroizingSecret::new(trimmed);
                        raw.clear();
                        return Ok(Some(secret));
                    }
                    raw.clear();
                }
            }
        }
    }
    if cfg.allow_unauthenticated {
        Ok(None)
    } else {
        Err(GeminiError::MissingApiKey { env_var: primary_env })
    }
}

pub(crate) fn build_headers(
    cfg: &GeminiConfig,
    api_key: Option<&str>,
) -> Result<HeaderMap, GeminiError> {
    let mut hm = HeaderMap::new();
    hm.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    for (k, v) in &cfg.headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|e| GeminiError::InvalidConfig(format!("header '{k}': {e}")))?;
        let val = HeaderValue::from_str(v)
            .map_err(|e| GeminiError::InvalidConfig(format!("header '{k}': {e}")))?;
        hm.insert(name, val);
    }
    if let Some(secret) = api_key {
        let mut val = HeaderValue::from_str(secret)
            .map_err(|e| GeminiError::InvalidConfig(format!("api_key header: {e}")))?;
        val.set_sensitive(true);
        hm.insert(HeaderName::from_static("x-goog-api-key"), val);
    }
    Ok(hm)
}

pub(crate) fn validate_model_name(raw: &str) -> Result<String, GeminiError> {
    let bare = normalize_model_id(raw);
    if bare.is_empty()
        || bare.len() > 256
        || bare.starts_with('/')
        || bare.contains("..")
        || bare.contains(['?', '#', '&', '\\'])
        || bare.bytes().any(|b| b <= b' ')
    {
        return Err(GeminiError::InvalidModelSpec(raw.into()));
    }
    Ok(bare)
}

#[derive(Clone)]
pub struct GeminiModel {
    cfg: GeminiConfig,
    usage_sink: Option<GeminiUsageSink>,
    secret_source: GeminiSecretSource,
}

impl fmt::Debug for GeminiModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiModel")
            .field("cfg", &self.cfg)
            .field("scoped_secrets", &self.secret_source.is_scoped())
            .finish()
    }
}

impl GeminiModel {
    pub fn new(cfg: GeminiConfig) -> Result<Self, GeminiError> {
        validate_gemini_config(&cfg)?;
        Ok(Self { cfg, usage_sink: None, secret_source: GeminiSecretSource::AmbientEnv })
    }

    pub fn with_usage_sink(mut self, sink: GeminiUsageSink) -> Self {
        self.usage_sink = Some(sink);
        self
    }

    /// Attaches authoritative `SecretStore` [`ScopedSecretEnv`] bindings (`GEMINI_API_KEY`),
    /// resolving API keys exclusively from `scoped_secrets` when `cfg.api_key` is unset.
    pub fn with_scoped_secrets(mut self, scoped_secrets: Vec<ScopedSecretEnv>) -> Self {
        self.secret_source = GeminiSecretSource::scoped(scoped_secrets);
        self
    }

    pub(crate) fn with_secret_source(mut self, secret_source: GeminiSecretSource) -> Self {
        self.secret_source = secret_source;
        self
    }

    async fn emit_usage(
        &self,
        bare: &str,
        status: u16,
        resp_headers: &HeaderMap,
        err_body: Option<&str>,
        reply: Option<&mut ModelReply>,
        latency_ms: u64,
    ) {
        let surface = surface_host(&self.cfg);
        let tier = effective_tier(&self.cfg);
        let now = current_epoch_ms();
        let quota = extract_quota_hint(status, resp_headers, err_body, &surface, &tier, now);
        let usage = match reply {
            Some(r) => {
                let mut u: GeminiUsage =
                    serde_json::from_value(Value::Object(r.meta.clone())).unwrap_or_default();
                compute_usage_cost(&self.cfg, bare, &mut u);
                if let Some(c) = u.cost_usd.filter(|c| c.is_finite() && *c >= 0.0) {
                    r.meta.insert("cost_usd".into(), json!(c));
                }
                u
            }
            None => GeminiUsage::default(),
        };
        let Some(sink) = &self.usage_sink else { return };
        let ev = GeminiUsageEvent {
            model_id: format!("{MODEL_PREFIX_SLASH}{bare}"),
            bare_model: bare.into(),
            surface,
            tier,
            ts_ms: now,
            latency_ms,
            http_status: status,
            is_429: status == 429,
            usage,
            quota,
            error: err_body.map(redact_secrets),
        };
        let _ = sink(ev).await;
    }

    pub async fn complete_model(
        &self,
        model_id: &str,
        msgs: &[Message],
        tools: &[Value],
        sink: ChunkSink<'_>,
    ) -> Result<ModelReply, GeminiError> {
        self.complete_model_with_effort(model_id, msgs, tools, None, sink).await
    }

    pub async fn complete_model_with_effort(
        &self,
        model_id: &str,
        msgs: &[Message],
        tools: &[Value],
        effort: Option<impromptu_turn::ReasoningEffort>,
        sink: ChunkSink<'_>,
    ) -> Result<ModelReply, GeminiError> {
        let bare = validate_model_name(model_id)?;
        let mut eff_cfg = self.cfg.clone();
        if let Some(ef) = effort {
            apply_effort_to_gemini_config(&mut eff_cfg, &bare, ef);
        }
        let key = resolve_api_key_from_source(&eff_cfg, &self.secret_source)?;
        let headers = build_headers(&eff_cfg, key.as_ref().map(ZeroizingSecret::as_str))?;
        drop(key);
        let stream = eff_cfg.stream.unwrap_or(true);
        let base = versioned_base_url(&eff_cfg);
        let url = if stream {
            format!("{base}/models/{bare}:streamGenerateContent?alt=sse")
        } else {
            format!("{base}/models/{bare}:generateContent")
        };
        let timeout = Duration::from_secs(eff_cfg.timeout_secs.unwrap_or(120).max(1));
        let t0 = Instant::now();
        let deadline = t0 + timeout;
        let max_retries = eff_cfg.retry.max_retries;
        let mut active_msgs: Option<Vec<Message>> = None;
        let mut safety_retries = 0u32;

        for attempt in 0..=max_retries {
            let cur_msgs = active_msgs.as_deref().unwrap_or(msgs);
            let payload =
                serde_json::to_vec(&build_generate_payload(&eff_cfg, &bare, cur_msgs, tools))
                    .map_err(|e| GeminiError::InvalidConfig(format!("encode request: {e}")))?;
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(GeminiError::Transport {
                    model: bare.clone(),
                    reason: format!("timed out after {}s", timeout.as_secs()),
                });
            };
            let mut emitted_visible = false;
            let mut attempt_sink = |chunk: StreamChunk| {
                if matches!(chunk, StreamChunk::Text(_)) {
                    emitted_visible = true;
                }
                sink(chunk);
            };
            let res = self
                .complete_once(&bare, &url, &headers, payload, remaining, &mut attempt_sink)
                .await;

            match res {
                Ok(reply) => return Ok(reply),
                Err(err) => {
                    if attempt >= max_retries || emitted_visible {
                        return Err(err);
                    }
                    match &err {
                        GeminiError::InvalidFunctionCall { finish_reason, reason, .. }
                            if self.cfg.retry.retry_invalid_function_call =>
                        {
                            let mut next_msgs = active_msgs.take().unwrap_or_else(|| msgs.to_vec());
                            next_msgs.push(retry::build_invalid_function_call_correction(
                                finish_reason.as_deref(),
                                reason,
                            ));
                            active_msgs = Some(next_msgs);
                        }
                        GeminiError::HttpStatus { status, retry_after_ms, .. }
                            if *status == 429 || (500..=599).contains(status) =>
                        {
                            let Some(delay) = compute_retry_delay(
                                attempt,
                                *retry_after_ms,
                                &self.cfg.retry,
                                retry::current_jitter_seed(attempt),
                            ) else {
                                return Err(err);
                            };
                            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                                return Err(err);
                            };
                            if delay > rem {
                                return Err(err);
                            }
                            if !delay.is_zero() {
                                tokio::time::sleep(delay).await;
                            }
                        }
                        _ if err.is_content_safety_block() && safety_retries < 1 => {
                            safety_retries += 1;
                            let delay =
                                Duration::from_millis(self.cfg.retry.base_delay_ms.min(250));
                            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                                return Err(err);
                            };
                            if delay > rem {
                                return Err(err);
                            }
                            if !delay.is_zero() {
                                tokio::time::sleep(delay).await;
                            }
                        }
                        GeminiError::Transport { .. } => {
                            let Some(delay) = compute_retry_delay(
                                attempt,
                                None,
                                &self.cfg.retry,
                                retry::current_jitter_seed(attempt),
                            ) else {
                                return Err(err);
                            };
                            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                                return Err(err);
                            };
                            if delay > rem {
                                return Err(err);
                            }
                            if !delay.is_zero() {
                                tokio::time::sleep(delay).await;
                            }
                        }
                        _ => return Err(err),
                    }
                }
            }
        }
        unreachable!()
    }

    async fn complete_once(
        &self,
        bare: &str,
        url: &str,
        headers: &HeaderMap,
        payload: Vec<u8>,
        timeout: Duration,
        mut sink: ChunkSink<'_>,
    ) -> Result<ModelReply, GeminiError> {
        let t0 = Instant::now();
        let fut = async {
            let mut resp = http_client()
                .post(url)
                .headers(headers.clone())
                .timeout(timeout)
                .body(payload)
                .send()
                .await
                .map_err(|e| GeminiError::Transport {
                    model: bare.to_string(),
                    reason: redact_secrets(&e.to_string()),
                })?;
            let status = resp.status().as_u16();
            let resp_headers = resp.headers().clone();
            let is_sse = (200..300).contains(&status)
                && resp_headers
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));
            let mut dec = GeminiStreamDecoder::new(bare, t0);
            let mut buf = Vec::new();
            let mut total_bytes: usize = 0;
            while let Some(chunk) = resp.chunk().await.map_err(|e| GeminiError::Transport {
                model: bare.to_string(),
                reason: redact_secrets(&e.to_string()),
            })? {
                total_bytes = total_bytes.saturating_add(chunk.len());
                if total_bytes > MAX_RESPONSE_BYTES {
                    return Err(GeminiError::Transport {
                        model: bare.to_string(),
                        reason: "HTTP response exceeded 16 MiB limit".into(),
                    });
                }
                buf.extend_from_slice(&chunk);
                if is_sse {
                    wire::drain_sse_bytes(&mut buf, |line| dec.feed_line(line, &mut sink))?;
                }
            }
            if is_sse {
                wire::drain_sse_tail(&mut buf, |line| dec.feed_line(line, &mut sink))?;
                let mut reply = dec.finish(&mut sink)?;
                let ms = t0.elapsed().as_millis() as u64;
                reply.ms = ms;
                self.emit_usage(bare, status, &resp_headers, None, Some(&mut reply), ms).await;
                return Ok(reply);
            }
            let text = String::from_utf8_lossy(&buf);
            if !(200..300).contains(&status) {
                let elapsed = t0.elapsed().as_millis() as u64;
                if status == 429 || self.usage_sink.is_some() {
                    self.emit_usage(bare, status, &resp_headers, Some(&text), None, elapsed).await;
                }
                let retry_after_ms =
                    parse_retry_after_ms(&resp_headers, Some(&text), retry::current_epoch_secs());
                return Err(GeminiError::HttpStatus {
                    model: bare.to_string(),
                    status,
                    body: redact_secrets(&text),
                    retry_after_ms,
                });
            }
            let mut reply = parse_unary_reply(&text, bare)?;
            if !reply.thought.is_empty() {
                sink(StreamChunk::Thought(reply.thought.clone()));
            }
            if !reply.text.is_empty() {
                sink(StreamChunk::Text(reply.text.clone()));
            }
            let ms = t0.elapsed().as_millis() as u64;
            reply.ms = ms;
            self.emit_usage(bare, status, &resp_headers, None, Some(&mut reply), ms).await;
            Ok(reply)
        };

        tokio::time::timeout(timeout, fut).await.map_err(|_| GeminiError::Transport {
            model: bare.to_string(),
            reason: format!("timed out after {}s", timeout.as_secs()),
        })?
    }
}

/// Applies an optional per-call [`impromptu_turn::ReasoningEffort`] onto `cfg` using model-aware
/// Gemini thinking controls:
/// - `gemini-2.0-*` / `gemini-1.*`: non-thinking models (no-op).
/// - `gemini-2.5-*`: sets `thinking_budget` (`1024` / `4096` / `16384`) and clears `thinking_level`.
/// - `gemini-3*` and newer thinking models: sets `thinking_level` (`LOW` / `MEDIUM` / `HIGH`) and
///   clears `thinking_budget`.
pub(crate) fn apply_effort_to_gemini_config(
    cfg: &mut GeminiConfig,
    bare_model: &str,
    effort: impromptu_turn::ReasoningEffort,
) {
    let m = bare_model.trim().to_ascii_lowercase();
    let m = m.strip_prefix("gemini:").or_else(|| m.strip_prefix("gemini/")).unwrap_or(m.as_str());
    let m = m.strip_prefix("models/").unwrap_or(m);
    if m.starts_with("gemini-2.0-") || m.starts_with("gemini-1.") {
        return;
    }
    if m.starts_with("gemini-2.5-") {
        cfg.thinking_level = None;
        cfg.thinking_budget = Some(match effort {
            impromptu_turn::ReasoningEffort::Low => 1024,
            impromptu_turn::ReasoningEffort::Medium => 4096,
            impromptu_turn::ReasoningEffort::High => 16384,
        });
        return;
    }
    cfg.thinking_budget = None;
    cfg.thinking_level = Some(match effort {
        impromptu_turn::ReasoningEffort::Low => "LOW".into(),
        impromptu_turn::ReasoningEffort::Medium => "MEDIUM".into(),
        impromptu_turn::ReasoningEffort::High => "HIGH".into(),
    });
}

#[async_trait]
impl Model for GeminiModel {
    fn model_id(&self) -> Option<String> {
        self.cfg
            .effective_default_model()
            .and_then(|m| canonical_provider_model_id("gemini", None, &m))
    }

    async fn complete(
        &self,
        msgs: &[Message],
        tools: &[Value],
        sink: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        self.complete_with_effort(
            msgs,
            tools,
            None,
            tokio_util::sync::CancellationToken::new(),
            sink,
        )
        .await
    }

    async fn complete_cancellable(
        &self,
        msgs: &[Message],
        tools: &[Value],
        cancel: tokio_util::sync::CancellationToken,
        sink: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        self.complete_with_effort(msgs, tools, None, cancel, sink).await
    }

    async fn complete_with_effort(
        &self,
        msgs: &[Message],
        tools: &[Value],
        effort: Option<impromptu_turn::ReasoningEffort>,
        cancel: tokio_util::sync::CancellationToken,
        sink: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        let model = self
            .cfg
            .effective_default_model()
            .ok_or_else(|| "gemini default_model not configured".to_string())?;
        tokio::select! {
            _ = cancel.cancelled() => Err("cancelled".to_string()),
            res = self.complete_model_with_effort(&model, msgs, tools, effort, sink) => {
                res.map_err(|e| e.to_model_error_string())
            }
        }
    }
}

/// Pure single-attempt Gemini HTTP/SSE + discovery capability `core::Plugin` (`"gemini"`).
///
/// Packaged as the independently toggleable `gemini` group inside `plugins/models`; inline
/// retry/backoff and 429/503 cooldown failover remain decoupled into `TurnRetry` and `QuotaGuard`.
#[derive(Debug, Clone, Default)]
pub struct Gemini {
    pub config: GeminiConfig,
    pub discover_tool: bool,
}

impl Gemini {
    pub fn new(config: GeminiConfig) -> Self {
        Self { config, discover_tool: true }
    }

    pub fn with_discover_tool(mut self, enabled: bool) -> Self {
        self.discover_tool = enabled;
        self
    }

    pub fn register(&self, ctx: &mut impromptu_core::Context) -> Result<(), String> {
        use impromptu_core::annotate_contract;
        use impromptu_turn::{ContextToolExt, FuncToolExt};
        let model = GeminiModel::new(self.config.clone()).map_err(|e| e.to_string())?;
        impromptu_turn::ContextTurnExt::set_model(ctx, std::sync::Arc::new(model));
        if self.discover_tool {
            let cfg = self.config.clone();
            let schema = json!({
                "name": contract::TOOL_GEMINI_DISCOVER,
                "description": "List generative models on the Gemini Developer API.",
                "parameters": impromptu_turn::schema_for::<contract::GeminiDiscoverArgs>(),
            });
            let tool = annotate_contract(
                impromptu_core::Func::tool(schema, move |_inp| {
                    let cfg = cfg.clone();
                    async move {
                        let report =
                            discover_gemini_models(&cfg).await.map_err(|e| e.to_string())?;
                        Ok(impromptu_core::Output { value: json!(report), ..Default::default() })
                    }
                }),
                "agent",
                &[],
                &[],
                &[],
                &[],
            );
            ctx.tool(tool);
        }
        Ok(())
    }
}

impl impromptu_core::Plugin for Gemini {
    fn name(&self) -> &str {
        contract::GEMINI_NAME
    }

    fn register(&self, ctx: &mut impromptu_core::Context) -> Result<(), String> {
        Gemini::register(self, ctx)
    }
}
