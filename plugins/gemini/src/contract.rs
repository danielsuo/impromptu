//! Typed `core::rpc` contract, constants, schemas, and [`MethodSpec`] catalog for
//! `impromptu_gemini` (`plugins/gemini/`).
//!
//! Honors `verifiers/doctor.sh` (`PluginBuilder` single-path runtime; no per-plugin `src/rpc.rs`).

use crate::{
    validate_gemini_config, DiscoveredGeminiModel, GeminiConfig, GeminiModelPricing,
    GeminiRetryConfig, GeminiUsageEvent,
};
use impromptu_host::config::redact_secrets;
pub use impromptu_host::plugin::{
    contract_method_spec, CatalogBucketEntry, CatalogDelta, CatalogModelEntry, CatalogUsageEvent,
    EmitMsg, EventHandleResult, EventParams, HelloParams, HelloReply, ModelCompleteParams,
    ModelCompleteResult, ShutdownParams, ToolCallParams, ToolCallResult, ToolsListParams,
    ToolsListResult, CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_EMIT, METHOD_EVENT_HANDLE,
    METHOD_EVENT_OBSERVE, METHOD_MODEL_COMPLETE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
pub use impromptu_host::rpc::{CancelParams, MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD};
use impromptu_host::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

pub const PLUGIN_NAME: &str = "gemini";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const GEMINI_PLUGIN_TOML: &str = include_str!("../plugin.toml");
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

pub const MODEL_NAME_GEMINI: &str = "gemini";
pub const SCHEME_GEMINI: &str = "gemini";
pub const GEMINI_SCHEMES: &[&str] = &[SCHEME_GEMINI];

pub const MODEL_PREFIX_SLASH: &str = "gemini/";
pub const MODEL_PREFIX_COLON: &str = "gemini:";
pub const MODEL_PREFIX_API: &str = "models/";
pub const MODEL_NORMALIZE_PREFIXES: &[&str] =
    &[MODEL_PREFIX_SLASH, MODEL_PREFIX_COLON, MODEL_PREFIX_API];

pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
pub const DEFAULT_GEMINI_SURFACE_HOST: &str = "generativelanguage.googleapis.com";
pub const DEFAULT_GEMINI_API_VERSION: &str = "v1beta";
pub const DEFAULT_GEMINI_TIER: &str = "standard";
pub const DEFAULT_API_KEY_ENV: &str = "GEMINI_API_KEY";
pub const FALLBACK_API_KEY_ENV: &str = "GOOGLE_API_KEY";

pub const TOOL_GEMINI_DISCOVER: &str = "gemini_discover";
pub const TOOL_GEMINI_DISCOVER_DESC: &str = "List generative models on the Gemini Developer API.";
pub const GEMINI_TOOL_NAMES: &[&str] = &[TOOL_GEMINI_DISCOVER];

pub const EVENT_STORE_EVENT: &str = "store.event";
pub const EVENT_MODELS_REFRESH: &str = "models.refresh";
pub const EVENT_CATALOG_DELTA: &str = "catalog.delta";
pub const EVENT_GEMINI_DISCOVERED: &str = "gemini.discovered";
pub const EVENT_GEMINI_USAGE: &str = "gemini.usage";

pub const GEMINI_OBSERVED_EVENTS: &[&str] = &[EVENT_STORE_EVENT, EVENT_MODELS_REFRESH];
pub const GEMINI_EMITTED_EVENTS: &[&str] = &[
    EVENT_CATALOG_DELTA,
    EVENT_GEMINI_DISCOVERED,
    EVENT_GEMINI_USAGE,
];

pub const CAPABILITY_MODELS: &str = "models";
pub const CAPABILITY_TOOLS: &str = "tools";
pub const CAPABILITY_EVENTS_OBSERVE: &str = "events.observe";
pub const CAPABILITY_EVENTS_EMIT: &str = "events.emit";
pub const GEMINI_CAPABILITIES_ALLOW: &[&str] = &[
    CAPABILITY_MODELS,
    CAPABILITY_TOOLS,
    CAPABILITY_EVENTS_OBSERVE,
    CAPABILITY_EVENTS_EMIT,
];

pub const META_CATALOG_DELTA: &str = "catalog_delta";
pub const USAGE_META_KEY: &str = "_plugin_usage";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GeminiDiscoverArgs {
    /// When true (default), persist discovered models into Store.
    pub write_store: Option<bool>,
}

/// Typed `gemini.discovered` emitted event payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GeminiDiscoveredEventPayload {
    pub endpoint: String,
    pub models: Vec<DiscoveredGeminiModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_delta: Option<CatalogDelta>,
    pub turn: bool,
}

/// Typed `gemini.usage` emitted event payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GeminiUsageEventPayload {
    pub event: GeminiUsageEvent,
    pub turn: bool,
}

/// Typed plugin configuration payload received via `HelloParams::config`.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GeminiPluginConfig {
    /// Default Gemini model ID (bare or `gemini/` prefixed).
    #[schemars(length(min = 1))]
    pub default_model: Option<String>,
    /// Legacy alias for `default_model`.
    #[schemars(length(min = 1))]
    pub model: Option<String>,
    /// Base URL for the Gemini Developer API (`https://...` or loopback `http://...`).
    #[schemars(length(min = 1))]
    pub base_url: Option<String>,
    /// API version path segment (e.g. `v1beta`).
    #[schemars(length(min = 1))]
    pub api_version: Option<String>,
    /// Optional explicit API key (prefer `api_key_env`; redacted in debug/serialization).
    #[serde(skip_serializing)]
    #[schemars(length(min = 1))]
    pub api_key: Option<String>,
    /// Environment variable name holding the Gemini API key.
    #[schemars(length(min = 1))]
    pub api_key_env: Option<String>,
    /// Allow requests without an API key (e.g. against a local mock/proxy).
    pub allow_unauthenticated: Option<bool>,
    /// Extra HTTP headers attached to Gemini API requests.
    pub headers: BTreeMap<String, String>,
    /// Request timeout in seconds (`>= 1`).
    #[schemars(range(min = 1))]
    pub timeout_secs: Option<u64>,
    /// Enable SSE streaming by default when `true` / `None`.
    pub stream: Option<bool>,
    /// Maximum output tokens per generation (`>= 1`).
    #[schemars(range(min = 1))]
    pub max_tokens: Option<u32>,
    /// Sampling temperature (`>= 0.0`).
    #[schemars(range(min = 0.0))]
    pub temperature: Option<f64>,
    /// Explicit thinking token budget (`0` disables, `-1` dynamic).
    pub thinking_budget: Option<i32>,
    /// Thinking level (`MINIMAL`, `LOW`, `MEDIUM`, `HIGH`).
    #[schemars(length(min = 1))]
    pub thinking_level: Option<String>,
    /// Include thought summaries in streamed/unary replies.
    pub include_thoughts: Option<bool>,
    /// Enable built-in `googleSearch` grounding tool.
    pub google_search: Option<bool>,
    /// Enable built-in `urlContext` grounding tool.
    pub url_context: Option<bool>,
    /// Usage/pricing tier label (e.g. `standard`, `paid`, `free`).
    #[schemars(length(min = 1))]
    pub tier: Option<String>,
    /// Per-model pricing overrides keyed by bare model prefix.
    pub pricing: BTreeMap<String, GeminiModelPricing>,
    /// Retry/backoff configuration.
    pub retry: Option<GeminiRetryConfig>,
}

impl fmt::Debug for GeminiPluginConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: BTreeMap<&String, &str> =
            self.headers.keys().map(|k| (k, "[REDACTED]")).collect();
        f.debug_struct("GeminiPluginConfig")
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

impl GeminiPluginConfig {
    /// Parses `HelloParams::config`, defaulting `Value::Null` to [`GeminiPluginConfig::default`]
    /// and failing closed on malformed, unknown, or out-of-bounds configuration values.
    pub fn from_plugin_value(value: &Value) -> Result<Self, String> {
        if value.is_null() {
            return Ok(Self::default());
        }
        if !value.is_object() {
            return Err("invalid [plugins.gemini] config: expected JSON object or null".into());
        }
        let cfg: Self = serde_json::from_value(value.clone())
            .map_err(|e| format!("invalid [plugins.gemini] config: {}", redact_secrets(&e.to_string())))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validates all schema bounds and runtime invariants on this overlay.
    pub fn validate(&self) -> Result<(), String> {
        let mut candidate = GeminiConfig::default();
        self.apply_to(&mut candidate);
        validate_gemini_config(&candidate).map_err(|e| redact_secrets(&e.to_string()))
    }

    /// Applies non-null fields from this `HelloParams::config` overlay onto `target`.
    pub fn apply_to(&self, target: &mut GeminiConfig) {
        if let Some(v) = &self.default_model {
            target.default_model = Some(v.clone());
        }
        if let Some(v) = &self.model {
            target.model = Some(v.clone());
        }
        if let Some(v) = &self.base_url {
            target.base_url = Some(v.clone());
        }
        if let Some(v) = &self.api_version {
            target.api_version = Some(v.clone());
        }
        if let Some(v) = &self.api_key {
            target.api_key = Some(v.clone());
        }
        if let Some(v) = &self.api_key_env {
            target.api_key_env = Some(v.clone());
        }
        if let Some(v) = self.allow_unauthenticated {
            target.allow_unauthenticated = v;
        }
        for (k, v) in &self.headers {
            target.headers.insert(k.clone(), v.clone());
        }
        if let Some(v) = self.timeout_secs {
            target.timeout_secs = Some(v);
        }
        if let Some(v) = self.stream {
            target.stream = Some(v);
        }
        if let Some(v) = self.max_tokens {
            target.max_tokens = Some(v);
        }
        if let Some(v) = self.temperature {
            target.temperature = Some(v);
        }
        if let Some(v) = self.thinking_budget {
            target.thinking_budget = Some(v);
        }
        if let Some(v) = &self.thinking_level {
            target.thinking_level = Some(v.clone());
        }
        if let Some(v) = self.include_thoughts {
            target.include_thoughts = Some(v);
        }
        if let Some(v) = self.google_search {
            target.google_search = v;
        }
        if let Some(v) = self.url_context {
            target.url_context = v;
        }
        if let Some(v) = &self.tier {
            target.tier = Some(v.clone());
        }
        for (k, v) in &self.pricing {
            target.pricing.insert(k.clone(), *v);
        }
        if let Some(v) = &self.retry {
            target.retry = v.clone();
        }
    }
}

/// Returns the JSON Schema for [`GeminiPluginConfig`] advertised via `plugin/hello` (`config_schema`).
pub fn config_schema() -> Value {
    schema_for::<GeminiPluginConfig>()
}

/// Returns the collected [`MethodSpec`] catalog exposed by `impromptu-gemini` over `core::rpc`.
pub fn gemini_plugin_methods() -> Vec<MethodSpec> {
    [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        METHOD_MODEL_COMPLETE,
        METHOD_EVENT_HANDLE,
        METHOD_EVENT_OBSERVE,
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
    ]
    .into_iter()
    .map(|m| {
        contract_method_spec(m)
            .unwrap_or_else(|| panic!("missing contract method spec: {m}"))
    })
    .collect()
}

/// Returns the host-bound [`MethodSpec`] catalog invoked by `impromptu-gemini`.
pub fn gemini_host_methods() -> Vec<MethodSpec> {
    [METHOD_EVENT_EMIT]
        .into_iter()
        .map(|m| {
            contract_method_spec(m)
                .unwrap_or_else(|| panic!("missing contract method spec: {m}"))
        })
        .collect()
}

/// Returns the deduplicated [`MethodSpec`] contract catalog for `impromptu-gemini`.
pub fn methods() -> Vec<MethodSpec> {
    let mut out = gemini_plugin_methods();
    for spec in gemini_host_methods() {
        if !out.iter().any(|existing| existing.method == spec.method) {
            out.push(spec);
        }
    }
    out
}
