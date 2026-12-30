//! Gemini Developer API catalog discovery (`GET /{ver}/models`).

use super::{
    build_headers, http_client, normalize_model_id, resolve_api_key_from_source,
    validate_gemini_config, versioned_base_url, GeminiConfig, GeminiError, GeminiSecretSource,
    MODEL_PREFIX_SLASH,
};
use impromptu_core::redact::{redact_secrets, ScopedSecretEnv, ZeroizingSecret};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

const MAX_CATALOG_PAGES: usize = 20;

/// Built-in fallback Gemini model slug used when neither `default_model` nor `model` is set.
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-2.5-flash";

/// Built-in public Gemini model catalog `(bare_id, display_name, thinking_supported)` used as a
/// baseline before live `GET /{version}/models` discovery runs.
pub const BUILTIN_GEMINI_MODELS: &[(&str, &str, bool)] = &[
    ("gemini-2.5-flash", "Gemini 2.5 Flash", true),
    ("gemini-2.5-pro", "Gemini 2.5 Pro", true),
    ("gemini-2.5-flash-lite", "Gemini 2.5 Flash-Lite", true),
];

/// Returns the built-in fallback Gemini model catalog for setups without live discovery yet.
pub fn default_gemini_catalog() -> Vec<DiscoveredGeminiModel> {
    BUILTIN_GEMINI_MODELS
        .iter()
        .map(|&(bare_id, display_name, thinking_supported)| DiscoveredGeminiModel {
            id: format!("{MODEL_PREFIX_SLASH}{bare_id}"),
            bare_id: bare_id.to_string(),
            display_name: display_name.to_string(),
            description: None,
            input_token_limit: None,
            output_token_limit: None,
            supported_methods: vec!["generateContent".to_string()],
            thinking_supported,
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DiscoveredGeminiModel {
    pub id: String,
    pub bare_id: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_token_limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_token_limit: Option<i64>,
    pub supported_methods: Vec<String>,
    pub thinking_supported: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GeminiDiscoveryReport {
    pub endpoint: String,
    pub models: Vec<DiscoveredGeminiModel>,
}

fn parse_catalog_item(entry: &Value) -> Option<DiscoveredGeminiModel> {
    let raw_name = entry.get("name").and_then(Value::as_str)?;
    let bare = normalize_model_id(raw_name);
    if bare.is_empty() {
        return None;
    }
    let methods: Vec<String> = entry
        .get("supportedGenerationMethods")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if !methods.iter().any(|m| m == "generateContent") {
        return None;
    }
    let display_name = entry
        .get("displayName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&bare)
        .to_string();
    let description = entry
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let thinking_supported = entry
        .get("thinking")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(DiscoveredGeminiModel {
        id: format!("{MODEL_PREFIX_SLASH}{bare}"),
        bare_id: bare,
        display_name,
        description,
        input_token_limit: entry.get("inputTokenLimit").and_then(Value::as_i64),
        output_token_limit: entry.get("outputTokenLimit").and_then(Value::as_i64),
        supported_methods: methods,
        thinking_supported,
    })
}

/// Discover generative models via `GET /{version}/models`.
pub async fn discover_gemini_models(
    cfg: &GeminiConfig,
) -> Result<GeminiDiscoveryReport, GeminiError> {
    discover_gemini_models_from_source(cfg, &GeminiSecretSource::AmbientEnv).await
}

/// Like [`discover_gemini_models`], resolving API keys exclusively from authoritative
/// `SecretStore` [`ScopedSecretEnv`] bindings when `cfg.api_key` is unset.
pub async fn discover_gemini_models_with_scoped_secrets(
    cfg: &GeminiConfig,
    scoped_secrets: &[ScopedSecretEnv],
) -> Result<GeminiDiscoveryReport, GeminiError> {
    let source = GeminiSecretSource::scoped(scoped_secrets.to_vec());
    discover_gemini_models_from_source(cfg, &source).await
}

pub(crate) async fn discover_gemini_models_from_source(
    cfg: &GeminiConfig,
    source: &GeminiSecretSource,
) -> Result<GeminiDiscoveryReport, GeminiError> {
    validate_gemini_config(cfg)?;
    let key = resolve_api_key_from_source(cfg, source)?;
    let headers = build_headers(cfg, key.as_ref().map(ZeroizingSecret::as_str))?;
    drop(key);
    let endpoint = versioned_base_url(cfg);
    let timeout = Duration::from_secs(cfg.timeout_secs.unwrap_or(30).max(1));

    let mut page_token: Option<String> = None;
    let mut models = Vec::new();
    for _ in 0..MAX_CATALOG_PAGES {
        let mut catalog_url = reqwest::Url::parse(&format!("{endpoint}/models")).map_err(|e| {
            GeminiError::InvalidConfig(format!("invalid catalog URL '{endpoint}': {e}"))
        })?;
        {
            let mut pairs = catalog_url.query_pairs_mut();
            pairs.append_pair("pageSize", "100");
            if let Some(tok) = page_token.as_deref() {
                pairs.append_pair("pageToken", tok);
            }
        }
        let resp = http_client()
            .get(catalog_url)
            .headers(headers.clone())
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| GeminiError::Transport {
                model: "models.list".into(),
                reason: redact_secrets(&e.to_string()),
            })?;
        let status = resp.status().as_u16();
        let resp_headers = resp.headers().clone();
        let body = resp.text().await.map_err(|e| GeminiError::Transport {
            model: "models.list".into(),
            reason: redact_secrets(&e.to_string()),
        })?;
        if !(200..300).contains(&status) {
            let retry_after_ms = super::parse_retry_after_ms(
                &resp_headers,
                Some(&body),
                super::retry::current_epoch_secs(),
            );
            return Err(GeminiError::HttpStatus {
                model: "models.list".into(),
                status,
                body: redact_secrets(&body),
                retry_after_ms,
            });
        }
        let val: Value = serde_json::from_str(&body).map_err(|e| GeminiError::InvalidResponse {
            model: "models.list".into(),
            reason: format!("invalid catalog JSON: {e}"),
        })?;
        if let Some(items) = val.get("models").and_then(Value::as_array) {
            models.extend(items.iter().filter_map(parse_catalog_item));
        }
        page_token = val
            .get("nextPageToken")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if page_token.is_none() {
            break;
        }
    }

    Ok(GeminiDiscoveryReport { endpoint, models })
}
