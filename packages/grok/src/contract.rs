//! Typed `core::rpc` contract, constants, and schemas for `packages/grok`.

use crate::{
    redact_grok_text, validate_grok_config, DiscoveredGrokModel, GrokConfig, GrokUsageEvent,
};
pub use impromptu_core::agent::models_wire::{
    CatalogDelta, CatalogHealthEvent, CatalogModelEntry,
};
use impromptu_core::agent::StreamChunk;
pub use impromptu_core::agent::{
    ModelCompleteParams, ModelCompleteResult, METHOD_MODEL_COMPLETE,
};
use impromptu_core::plugin::core_contract_methods;
pub use impromptu_core::plugin::{
    EmitMsg, EventHandleResult, EventParams, HelloParams, HelloReply, ShutdownParams,
    ToolCallParams, ToolCallResult, ToolsListParams, ToolsListResult, CORE_PLUGIN_RPC_VERSION,
    METHOD_CONFIG_RELOAD, METHOD_EVENT_EMIT, METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::redact::REDACTED;
use impromptu_core::rpc::find_contract_method;
pub use impromptu_core::rpc::{
    schema_for, CancelParams, MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

pub const GROK_NAME: &str = "grok";
pub const GROK_PLUGIN_VERSION: &str = "0.1.0";
pub const GROK_PLUGIN_TOML: &str = include_str!("../plugin.toml");
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

pub const MODEL_NAME_GROK: &str = "grok";
pub const SCHEME_GROK: &str = "grok";
pub const GROK_SCHEMES: &[&str] = &[SCHEME_GROK];

pub const MODEL_PREFIX_SLASH: &str = "grok/";
pub const MODEL_PREFIX_COLON: &str = "grok:";
pub const MODEL_PREFIX_API: &str = "models/";

pub const DEFAULT_GROK_BASE_URL: &str = "https://api.x.ai/v1";
pub const DEFAULT_GROK_SURFACE_HOST: &str = "api.x.ai";
pub const DEFAULT_GROK_TIER: &str = "standard";
pub const DEFAULT_API_KEY_ENV: &str = "XAI_API_KEY";
pub const API_KEY_PREFIX: &str = "xai-";

pub const TOOL_GROK_DISCOVER: &str = "grok_discover";
pub const TOOL_GROK_DISCOVER_DESC: &str = "List available models on the Grok (xAI) API.";
pub const GROK_TOOL_NAMES: &[&str] = &[TOOL_GROK_DISCOVER];

pub const EVENT_STORE_EVENT: &str = "store.event";
pub const EVENT_MODELS_REFRESH: &str = "models.refresh";
pub const EVENT_CATALOG_DELTA: &str = "catalog.delta";
pub const EVENT_GROK_DISCOVERED: &str = "grok.discovered";
pub const EVENT_GROK_USAGE: &str = "grok.usage";

pub const GROK_OBSERVED_EVENTS: &[&str] = &[EVENT_MODELS_REFRESH, EVENT_STORE_EVENT];
pub const GROK_EMITTED_EVENTS: &[&str] = &[
    EVENT_CATALOG_DELTA,
    EVENT_GROK_DISCOVERED,
    EVENT_GROK_USAGE,
];

pub const CAPABILITY_MODELS: &str = "models";
pub const CAPABILITY_TOOLS: &str = "tools";
pub const CAPABILITY_EVENTS_OBSERVE: &str = "events.observe";
pub const CAPABILITY_EVENTS_EMIT: &str = "events.emit";
pub const GROK_CAPABILITIES_ALLOW: &[&str] = &[
    CAPABILITY_MODELS,
    CAPABILITY_TOOLS,
    CAPABILITY_EVENTS_OBSERVE,
    CAPABILITY_EVENTS_EMIT,
];

pub const META_CATALOG_DELTA: &str = "catalog_delta";
pub const VALID_REASONING_EFFORTS: &[&str] = &["none", "low", "medium", "high", "xhigh"];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrokDiscoverArgs {
    /// When true (default), emit discovered catalog delta events for Store persistence.
    pub write_store: Option<bool>,
}

/// Typed `grok.discovered` emitted event payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GrokDiscoveredEventPayload {
    pub endpoint: String,
    pub models: Vec<DiscoveredGrokModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_delta: Option<CatalogDelta>,
    pub turn: bool,
}

/// Typed `grok.usage` emitted event payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GrokUsageEventPayload {
    pub event: GrokUsageEvent,
    pub turn: bool,
}

/// Typed `[plugins.grok]` group configuration payload delivered via `group_configs["grok"]`.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GrokGroupConfig {
    /// Default Grok model ID (bare or `grok/` prefixed).
    #[schemars(length(min = 1))]
    pub default_model: Option<String>,
    /// Optional alias for `default_model`.
    #[schemars(length(min = 1))]
    pub model: Option<String>,
    /// Base URL for the Grok (xAI) API (`https://...` or loopback `http://...`).
    #[schemars(length(min = 1))]
    pub base_url: Option<String>,
    /// Optional explicit API key (prefer `XAI_API_KEY` in vault/env; redacted in debug/serde).
    #[serde(skip_serializing)]
    #[schemars(length(min = 1))]
    pub api_key: Option<String>,
    /// Environment variable name holding the xAI API key.
    #[schemars(length(min = 1))]
    pub api_key_env: Option<String>,
    /// Allow requests without an API key against a local loopback proxy.
    pub allow_unauthenticated: Option<bool>,
    /// Extra HTTP headers attached to Grok API requests (redacted in debug/serde).
    #[serde(skip_serializing)]
    pub headers: BTreeMap<String, String>,
    /// Request timeout in seconds (`1..=3600`).
    #[schemars(range(min = 1, max = 3600))]
    pub timeout_secs: Option<u64>,
    /// Enable SSE streaming by default when `true` / `None`.
    pub stream: Option<bool>,
    /// Maximum completion tokens per request (`>= 1`, sent as `max_completion_tokens`).
    #[schemars(range(min = 1))]
    pub max_tokens: Option<u32>,
    /// Sampling temperature (`0.0..=2.0`).
    #[schemars(range(min = 0.0, max = 2.0))]
    pub temperature: Option<f64>,
    /// Optional reasoning effort override (`none`, `low`, `medium`, `high`, or `xhigh`).
    #[schemars(length(min = 1))]
    pub reasoning_effort: Option<String>,
    /// Usage tier label (e.g. `standard`).
    #[schemars(length(min = 1))]
    pub tier: Option<String>,
}

impl fmt::Debug for GrokGroupConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: BTreeMap<&String, &str> =
            self.headers.keys().map(|k| (k, REDACTED)).collect();
        f.debug_struct("GrokGroupConfig")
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

impl GrokGroupConfig {
    /// Parses `[plugins.grok]` group configuration, defaulting `Value::Null` to
    /// [`GrokGroupConfig::default`] and failing closed on malformed, unknown, or out-of-bounds
    /// values.
    pub fn from_group_value(value: &Value) -> Result<Self, String> {
        if value.is_null() {
            return Ok(Self::default());
        }
        if !value.is_object() {
            return Err("invalid [plugins.grok] config: expected JSON object or null".into());
        }
        let cfg: Self = serde_json::from_value(value.clone()).map_err(|e| {
            format!("invalid [plugins.grok] config: {}", redact_grok_text(&e.to_string()))
        })?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validates all overlay-local schema bounds and invariants.
    ///
    /// When `allow_unauthenticated = Some(true)` is set without `base_url` in the overlay,
    /// loopback enforcement runs after merging onto the base [`GrokConfig`].
    pub fn validate(&self) -> Result<(), String> {
        let mut probe = GrokConfig::default();
        self.apply_to(&mut probe);
        if self.allow_unauthenticated == Some(true) && self.base_url.is_none() {
            probe.allow_unauthenticated = false;
        }
        validate_grok_config(&probe).map_err(|e| {
            format!("invalid [plugins.grok] config: {}", redact_grok_text(&e.to_string()))
        })
    }

    /// Applies populated overlay fields onto `target`.
    pub fn apply_to(&self, target: &mut GrokConfig) {
        if let Some(v) = &self.default_model {
            target.default_model = Some(v.clone());
        }
        if let Some(v) = &self.model {
            target.model = Some(v.clone());
        }
        if let Some(v) = &self.base_url {
            target.base_url = Some(v.clone());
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
        if let Some(v) = &self.reasoning_effort {
            target.reasoning_effort = Some(v.clone());
        }
        if let Some(v) = &self.tier {
            target.tier = Some(v.clone());
        }
    }
}

/// Returns the JSON Schema for [`GrokGroupConfig`].
pub fn grok_config_schema() -> Value {
    schema_for::<GrokGroupConfig>()
}

/// Looks up a canonical [`MethodSpec`] across the core plugin lifecycle catalog and
/// `model/complete`.
pub fn contract_method_spec(method: &str) -> Option<MethodSpec> {
    if method == METHOD_MODEL_COMPLETE {
        return Some(MethodSpec::stream::<ModelCompleteParams, StreamChunk, ModelCompleteResult>(
            METHOD_MODEL_COMPLETE,
        ));
    }
    let core = core_contract_methods();
    find_contract_method(&core, method).cloned()
}

/// Returns the [`MethodSpec`] catalog served by `impromptu-grok`.
pub fn grok_plugin_methods() -> Vec<MethodSpec> {
    [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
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

/// Returns the host-bound [`MethodSpec`] catalog invoked by `impromptu-grok`.
pub fn grok_host_methods() -> Vec<MethodSpec> {
    [METHOD_EVENT_EMIT]
        .into_iter()
        .map(|m| {
            contract_method_spec(m)
                .unwrap_or_else(|| panic!("missing contract method spec: {m}"))
        })
        .collect()
}

/// Returns the deduplicated [`MethodSpec`] contract catalog for `impromptu-grok`.
pub fn methods() -> Vec<MethodSpec> {
    let mut out = grok_plugin_methods();
    for spec in grok_host_methods() {
        if !out.iter().any(|existing| existing.method == spec.method) {
            out.push(spec);
        }
    }
    out
}
