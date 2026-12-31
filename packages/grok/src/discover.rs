//! Grok (xAI) API catalog discovery (`GET /v1/models`) and curated fallback catalog.

use crate::contract::MODEL_PREFIX_SLASH;
use crate::wire::extract_error_message;
use crate::{
    build_headers, http_client, parse_retry_after_ms, read_body_bounded, redact_grok_with_secret,
    resolve_api_key_from_source, validate_grok_config, validate_model_name, versioned_base_url,
    GrokConfig, GrokError, GrokSecretSource, MAX_ERROR_BODY_BYTES,
};
use impromptu_core::redact::{ScopedSecretEnv, ZeroizingSecret};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::time::Duration;

const MAX_DISCOVERY_BODY_BYTES: usize = 512 * 1024;
const MAX_DISCOVERED_MODELS: usize = 256;
const DEFAULT_DISCOVERY_TIMEOUT_SECS: u64 = 30;

/// Built-in fallback Grok model slug used when neither `default_model` nor `model` is set.
pub const DEFAULT_GROK_MODEL: &str = "grok-4.7";

/// Curated public Grok (xAI) text model catalog `(bare_id, display_name, thinking_supported)`
/// verified against `https://docs.grok.com/developers/models` (2026-12-30).
pub const BUILTIN_GROK_MODELS: &[(&str, &str, bool)] = &[
    ("grok-4.7", "Grok 4.7", true),
    ("grok-4.6", "Grok 4.6", true),
    ("grok-4.5", "Grok 4.5", true),
    ("grok-4.3", "Grok 4.3", true),
    ("grok-4.20-reasoning", "Grok 4.20 Reasoning", true),
    ("grok-4.20-non-reasoning", "Grok 4.20 Non-Reasoning", false),
];

/// Returns the curated built-in fallback Grok model catalog before live discovery runs.
pub fn default_grok_catalog() -> Vec<DiscoveredGrokModel> {
    BUILTIN_GROK_MODELS
        .iter()
        .map(|&(bare_id, display_name, thinking_supported)| DiscoveredGrokModel {
            id: format!("{MODEL_PREFIX_SLASH}{bare_id}"),
            bare_id: bare_id.to_string(),
            display_name: display_name.to_string(),
            owned_by: Some("xai".to_string()),
            context_length: None,
            thinking_supported: Some(thinking_supported),
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiscoveredGrokModel {
    pub id: String,
    pub bare_id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_supported: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GrokDiscoveryReport {
    pub endpoint: String,
    pub models: Vec<DiscoveredGrokModel>,
}

fn builtin_thinking(bare_id: &str) -> Option<bool> {
    BUILTIN_GROK_MODELS
        .iter()
        .find(|(id, _, _)| *id == bare_id)
        .map(|&(_, _, thinking)| thinking)
}

fn parse_catalog_item(entry: &Value) -> Option<DiscoveredGrokModel> {
    let raw_id = entry.get("id").and_then(Value::as_str)?;
    let bare = validate_model_name(raw_id).ok()?;
    let display_name = entry
        .get("display_name")
        .or_else(|| entry.get("displayName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(|s| redact_grok_with_secret(s, None))
        .unwrap_or_else(|| bare.clone());
    let owned_by = entry
        .get("owned_by")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let context_length = entry
        .get("context_length")
        .and_then(Value::as_i64)
        .filter(|&n| n > 0);
    let thinking_supported = entry
        .pointer("/capabilities/reasoning")
        .and_then(Value::as_bool)
        .or_else(|| builtin_thinking(&bare));
    Some(DiscoveredGrokModel {
        id: format!("{MODEL_PREFIX_SLASH}{bare}"),
        bare_id: bare,
        display_name,
        owned_by,
        context_length,
        thinking_supported,
    })
}

/// Parses an OpenAI-compatible `GET /v1/models` JSON payload (`{"data": [{"id": "..."}]}`).
pub fn parse_models_response(body: &Value) -> Result<Vec<DiscoveredGrokModel>, GrokError> {
    let items = body.get("data").and_then(Value::as_array).ok_or_else(|| {
        GrokError::InvalidResponse {
            model: "models.list".into(),
            reason: "catalog JSON missing 'data' array".into(),
        }
    })?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        if out.len() >= MAX_DISCOVERED_MODELS {
            break;
        }
        let Some(model) = parse_catalog_item(item) else {
            continue;
        };
        if seen.insert(model.id.clone()) {
            out.push(model);
        }
    }
    Ok(out)
}

/// Discovers models via `GET {base_url}/models` using ambient environment credentials.
pub async fn discover_grok_models(cfg: &GrokConfig) -> Result<GrokDiscoveryReport, GrokError> {
    discover_grok_models_from_source(cfg, &GrokSecretSource::AmbientEnv).await
}

/// Like [`discover_grok_models`], resolving `XAI_API_KEY` exclusively from authoritative
/// `SecretStore` [`ScopedSecretEnv`] bindings when `cfg.api_key` is unset.
pub async fn discover_grok_models_with_scoped_secrets(
    cfg: &GrokConfig,
    scoped_secrets: &[ScopedSecretEnv],
) -> Result<GrokDiscoveryReport, GrokError> {
    let source = GrokSecretSource::scoped(scoped_secrets.to_vec());
    discover_grok_models_from_source(cfg, &source).await
}

pub(crate) async fn discover_grok_models_from_source(
    cfg: &GrokConfig,
    source: &GrokSecretSource,
) -> Result<GrokDiscoveryReport, GrokError> {
    validate_grok_config(cfg)?;
    let key = resolve_api_key_from_source(cfg, source)?;
    let secret_ref = key.as_ref().map(ZeroizingSecret::as_str);
    let headers = build_headers(cfg, secret_ref, "application/json")?;
    let endpoint = versioned_base_url(cfg);
    let catalog_url = reqwest::Url::parse(&format!("{endpoint}/models")).map_err(|e| {
        GrokError::InvalidConfig(format!(
            "invalid catalog URL '{}': {}",
            redact_grok_with_secret(&endpoint, secret_ref),
            redact_grok_with_secret(&e.to_string(), secret_ref),
        ))
    })?;
    let timeout = Duration::from_secs(
        cfg.timeout_secs
            .unwrap_or(DEFAULT_DISCOVERY_TIMEOUT_SECS)
            .clamp(1, 3600),
    );
    let client = http_client()?;
    let resp = client
        .get(catalog_url)
        .headers(headers)
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| GrokError::Transport {
            model: "models.list".into(),
            reason: redact_grok_with_secret(&e.to_string(), secret_ref),
        })?;
    let status = resp.status().as_u16();
    if (300..400).contains(&status) {
        return Err(GrokError::HttpStatus {
            model: "models.list".into(),
            status,
            message: "redirect blocked".into(),
            retry_after_ms: None,
        });
    }
    if !(200..300).contains(&status) {
        let retry_after_ms = parse_retry_after_ms(resp.headers());
        let raw = read_body_bounded(resp, MAX_ERROR_BODY_BYTES, "models.list", secret_ref)
            .await
            .unwrap_or_default();
        return Err(GrokError::HttpStatus {
            model: "models.list".into(),
            status,
            message: extract_error_message(&raw, secret_ref),
            retry_after_ms,
        });
    }
    let body = read_body_bounded(resp, MAX_DISCOVERY_BODY_BYTES, "models.list", secret_ref).await?;
    let val: Value = serde_json::from_str(&body).map_err(|e| GrokError::InvalidResponse {
        model: "models.list".into(),
        reason: redact_grok_with_secret(&format!("invalid catalog JSON: {e}"), secret_ref),
    })?;
    let models = parse_models_response(&val)?;
    Ok(GrokDiscoveryReport { endpoint, models })
}
