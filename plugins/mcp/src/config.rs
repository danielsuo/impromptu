//! Typed `[plugins.mcp]` configuration parsing, identifier validation, and TLS/env guards.

use impromptu_core::redact::redact_secrets;
use impromptu_turn::plugin::DoorClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use url::Url;

pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 32 * 1024;
pub const MIN_MAX_OUTPUT_BYTES: usize = 256;
pub const MAX_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const DEFAULT_MAX_INLINE_IMAGES: usize = 4;
pub const MAX_MAX_INLINE_IMAGES: usize = 16;
pub const DEFAULT_MAX_INLINE_IMAGE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_MAX_INLINE_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_MAX_INLINE_IMAGE_TOTAL_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_MAX_INLINE_IMAGE_TOTAL_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 30_000;
/// Bounded transport frame cap sized to carry up to `MAX_MAX_INLINE_IMAGE_TOTAL_BYTES`
/// base64-encoded (~10.7 MiB) plus text and JSON/SSE framing while rejecting huge frames.
pub const MAX_RPC_FRAME_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_MAX_SUBSCRIPTIONS_PER_SERVER: usize = 256;
pub const MAX_SUBSCRIPTIONS_PER_SERVER: usize = 4096;
pub const MAX_RESOURCE_URI_BYTES: usize = 4096;
pub const DEFAULT_RECONNECT_MAX_RETRIES: u32 = 5;
pub const MAX_RECONNECT_RETRIES: u32 = 20;
pub const DEFAULT_RECONNECT_BASE_DELAY_MS: u64 = 200;
pub const DEFAULT_RECONNECT_MAX_DELAY_MS: u64 = 10_000;
pub const MAX_RECONNECT_DELAY_CAP_MS: u64 = 120_000;
pub const DEFAULT_RECONNECT_JITTER_PCT: u8 = 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct McpReconnectConfig {
    pub enabled: bool,
    #[schemars(range(min = 0, max = 20))]
    pub max_retries: u32,
    #[schemars(range(min = 10, max = 60_000))]
    pub base_delay_ms: u64,
    #[schemars(range(min = 10, max = 120_000))]
    pub max_delay_ms: u64,
    #[schemars(range(min = 0, max = 50))]
    pub jitter_pct: u8,
}

impl Default for McpReconnectConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_retries: DEFAULT_RECONNECT_MAX_RETRIES,
            base_delay_ms: DEFAULT_RECONNECT_BASE_DELAY_MS,
            max_delay_ms: DEFAULT_RECONNECT_MAX_DELAY_MS,
            jitter_pct: DEFAULT_RECONNECT_JITTER_PCT,
        }
    }
}

impl McpReconnectConfig {
    pub fn clamped(&self) -> Self {
        let base_delay_ms = self.base_delay_ms.clamp(10, 60_000);
        let max_delay_ms = self
            .max_delay_ms
            .clamp(base_delay_ms, MAX_RECONNECT_DELAY_CAP_MS);
        Self {
            enabled: self.enabled,
            max_retries: self.max_retries.min(MAX_RECONNECT_RETRIES),
            base_delay_ms,
            max_delay_ms,
            jitter_pct: self.jitter_pct.min(50),
        }
    }
}

/// Computes a bounded exponential backoff delay (`base * 2^attempt` capped at `max_delay_ms`)
/// with symmetric deterministic jitter (`[-jitter_pct%, +jitter_pct%]`).
pub fn compute_backoff_delay_ms(
    attempt: u32,
    policy: &McpReconnectConfig,
    jitter_seed: u64,
) -> u64 {
    let p = policy.clamped();
    let shift = attempt.min(16);
    let exp = p
        .base_delay_ms
        .saturating_mul(1u64 << shift)
        .min(p.max_delay_ms);
    let span = exp.saturating_mul(u64::from(p.jitter_pct)) / 100;
    if span == 0 {
        return exp.max(1);
    }
    let range = span.saturating_mul(2).saturating_add(1);
    let offset = jitter_seed % range;
    let adjusted = exp.saturating_add(offset).saturating_sub(span);
    adjusted.clamp(1, p.max_delay_ms)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpTransportKind {
    Stdio,
    Http,
}

/// Per-call bounds for attaching validated MCP raster images as inline media parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpInlineImageLimits {
    pub max_images: usize,
    pub max_image_bytes: usize,
    pub max_total_bytes: usize,
}

impl McpInlineImageLimits {
    /// Disables inline image decoding and attachment (text-only formatting).
    pub const DISABLED: Self = Self {
        max_images: 0,
        max_image_bytes: 0,
        max_total_bytes: 0,
    };

    /// Clamps each cap independently to its hard upper bound so tighter caller caps always win.
    pub fn clamped(self) -> Self {
        Self {
            max_images: self.max_images.min(MAX_MAX_INLINE_IMAGES),
            max_image_bytes: self.max_image_bytes.min(MAX_MAX_INLINE_IMAGE_BYTES),
            max_total_bytes: self.max_total_bytes.min(MAX_MAX_INLINE_IMAGE_TOTAL_BYTES),
        }
    }
}

impl Default for McpInlineImageLimits {
    fn default() -> Self {
        Self {
            max_images: DEFAULT_MAX_INLINE_IMAGES,
            max_image_bytes: DEFAULT_MAX_INLINE_IMAGE_BYTES,
            max_total_bytes: DEFAULT_MAX_INLINE_IMAGE_TOTAL_BYTES,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct McpConfig {
    pub servers: BTreeMap<String, McpServerConfig>,
    #[schemars(range(min = 256, max = 1_048_576))]
    pub max_output_bytes: usize,
    #[schemars(range(min = 0, max = 16))]
    pub max_inline_images: usize,
    #[schemars(range(min = 0, max = 8_388_608))]
    pub max_inline_image_bytes: usize,
    #[schemars(range(min = 0, max = 8_388_608))]
    pub max_inline_image_total_bytes: usize,
    #[schemars(range(min = 100))]
    pub connect_timeout_ms: u64,
    #[schemars(range(min = 100))]
    pub default_timeout_ms: u64,
    pub connect_on_hello: bool,
    #[schemars(range(min = 1, max = 4096))]
    pub max_subscriptions_per_server: usize,
    pub reconnect: McpReconnectConfig,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            servers: BTreeMap::new(),
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_inline_images: DEFAULT_MAX_INLINE_IMAGES,
            max_inline_image_bytes: DEFAULT_MAX_INLINE_IMAGE_BYTES,
            max_inline_image_total_bytes: DEFAULT_MAX_INLINE_IMAGE_TOTAL_BYTES,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            default_timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS,
            connect_on_hello: true,
            max_subscriptions_per_server: DEFAULT_MAX_SUBSCRIPTIONS_PER_SERVER,
            reconnect: McpReconnectConfig::default(),
        }
    }
}

impl McpConfig {
    pub fn from_plugin_value(value: &Value) -> Result<Self, String> {
        if value.is_null() {
            return Ok(Self::default());
        }
        let mut cfg: Self = serde_json::from_value(value.clone()).map_err(|e| {
            format!(
                "invalid [plugins.mcp] config: {}",
                redact_secrets(&e.to_string())
            )
        })?;
        cfg.max_output_bytes = cfg
            .max_output_bytes
            .clamp(MIN_MAX_OUTPUT_BYTES, MAX_MAX_OUTPUT_BYTES);
        let img = cfg.inline_image_limits();
        cfg.max_inline_images = img.max_images;
        cfg.max_inline_image_bytes = img.max_image_bytes;
        cfg.max_inline_image_total_bytes = img.max_total_bytes;
        cfg.connect_timeout_ms = cfg.connect_timeout_ms.max(100);
        cfg.default_timeout_ms = cfg.default_timeout_ms.max(100);
        cfg.max_subscriptions_per_server = cfg
            .max_subscriptions_per_server
            .clamp(1, MAX_SUBSCRIPTIONS_PER_SERVER);
        cfg.reconnect = cfg.reconnect.clamped();
        for name in cfg.servers.keys() {
            validate_server_name(name)?;
        }
        Ok(cfg)
    }

    pub fn inline_image_limits(&self) -> McpInlineImageLimits {
        McpInlineImageLimits {
            max_images: self.max_inline_images,
            max_image_bytes: self.max_inline_image_bytes,
            max_total_bytes: self.max_inline_image_total_bytes,
        }
        .clamped()
    }

    pub fn effective_max_output_bytes(&self, srv: &McpServerConfig) -> usize {
        srv.max_output_bytes
            .unwrap_or(self.max_output_bytes)
            .clamp(MIN_MAX_OUTPUT_BYTES, MAX_MAX_OUTPUT_BYTES)
    }

    pub fn effective_connect_timeout_ms(&self, srv: &McpServerConfig) -> u64 {
        srv.startup_timeout_ms
            .unwrap_or(self.connect_timeout_ms)
            .max(100)
    }

    pub fn effective_request_timeout_ms(&self, srv: &McpServerConfig) -> u64 {
        srv.timeout_ms.unwrap_or(self.default_timeout_ms).max(100)
    }

    pub fn effective_max_subscriptions(&self, srv: &McpServerConfig) -> usize {
        srv.max_subscriptions
            .unwrap_or(self.max_subscriptions_per_server)
            .clamp(1, MAX_SUBSCRIPTIONS_PER_SERVER)
    }

    pub fn effective_reconnect(&self, srv: &McpServerConfig) -> McpReconnectConfig {
        srv.reconnect
            .as_ref()
            .unwrap_or(&self.reconnect)
            .clamped()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct McpServerConfig {
    pub enabled: bool,
    pub transport: Option<McpTransportKind>,
    pub command: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub clear_env: bool,
    pub url: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub allow_insecure_http: bool,
    #[schemars(range(min = 100))]
    pub startup_timeout_ms: Option<u64>,
    #[schemars(range(min = 100))]
    pub timeout_ms: Option<u64>,
    #[schemars(range(min = 256, max = 1_048_576))]
    pub max_output_bytes: Option<usize>,
    pub default_door: Option<DoorClass>,
    #[schemars(range(min = 1, max = 4096))]
    pub max_subscriptions: Option<usize>,
    pub reconnect: Option<McpReconnectConfig>,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            transport: None,
            command: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            clear_env: false,
            url: None,
            headers: BTreeMap::new(),
            allow_insecure_http: false,
            startup_timeout_ms: None,
            timeout_ms: None,
            max_output_bytes: None,
            default_door: None,
            max_subscriptions: None,
            reconnect: None,
        }
    }
}

impl McpServerConfig {
    pub fn resolve_transport(&self, server_name: &str) -> Result<McpTransportKind, String> {
        let kind = match self.transport {
            Some(k) => k,
            None if !self.command.is_empty() && self.url.is_none() => McpTransportKind::Stdio,
            None if self.url.as_deref().is_some_and(|u| !u.trim().is_empty())
                && self.command.is_empty() =>
            {
                McpTransportKind::Http
            }
            None if !self.command.is_empty() && self.url.is_some() => {
                return Err(format!(
                    "mcp server '{server_name}' sets both `command` and `url`; specify `transport`"
                ));
            }
            None => {
                return Err(format!(
                    "mcp server '{server_name}' must configure `command` (stdio) or `url` (http)"
                ));
            }
        };
        match kind {
            McpTransportKind::Stdio => {
                if self.command.first().is_none_or(|c| c.trim().is_empty()) {
                    return Err(format!(
                        "mcp server '{server_name}' stdio transport requires a non-empty `command`"
                    ));
                }
            }
            McpTransportKind::Http => {
                let raw = self
                    .url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        format!("mcp server '{server_name}' http transport requires `url`")
                    })?;
                validate_http_url(server_name, raw, self.allow_insecure_http)?;
            }
        }
        Ok(kind)
    }
}

pub fn validate_http_url(
    server_name: &str,
    raw_url: &str,
    allow_insecure_http: bool,
) -> Result<Url, String> {
    let parsed = Url::parse(raw_url.trim()).map_err(|e| {
        format!(
            "mcp server '{server_name}' invalid URL: {}",
            redact_secrets(&e.to_string())
        )
    })?;
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" => {
            let host_clean = parsed
                .host_str()
                .map(|h| h.trim_matches(|c| c == '[' || c == ']'));
            let is_loopback = host_clean.is_some_and(|h| {
                h.eq_ignore_ascii_case("localhost")
                    || h.parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            });
            if is_loopback || allow_insecure_http {
                Ok(parsed)
            } else {
                Err(format!(
                    "mcp server '{server_name}' rejects non-loopback http:// URL (set allow_insecure_http = true to override)"
                ))
            }
        }
        other => Err(format!(
            "mcp server '{server_name}' unsupported URL scheme '{other}' (expected https or http)"
        )),
    }
}

pub fn expand_env_ref(raw: &str) -> Result<String, String> {
    if let Some(var) = raw.strip_prefix("env:") {
        let key = var.trim();
        if key.is_empty() {
            return Err("empty `env:` reference".into());
        }
        std::env::var(key)
            .map_err(|_| format!("referenced environment variable '{key}' is not set"))
    } else {
        Ok(raw.to_string())
    }
}

pub fn validate_server_name(name: &str) -> Result<(), String> {
    let t = name.trim();
    if t.is_empty()
        || !t
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(format!(
            "invalid MCP server name '{name}' (must match [A-Za-z0-9_-]+)"
        ));
    }
    Ok(())
}

pub fn validate_tool_name(name: &str) -> Result<(), String> {
    let t = name.trim();
    if t.is_empty()
        || !t
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!(
            "invalid MCP tool name '{name}' (must match [A-Za-z0-9_.-]+)"
        ));
    }
    Ok(())
}

pub fn namespaced_tool_name(server: &str, tool: &str) -> String {
    format!("mcp.{server}.{tool}")
}

pub fn validate_resource_uri(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("MCP resource URI must not be empty".into());
    }
    if trimmed.len() > MAX_RESOURCE_URI_BYTES {
        return Err(format!(
            "MCP resource URI exceeds {MAX_RESOURCE_URI_BYTES} byte limit"
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err("MCP resource URI must not contain control characters".into());
    }
    let valid_scheme = Url::parse(trimmed).is_ok()
        || trimmed.split_once(':').is_some_and(|(scheme, rest)| {
            !scheme.is_empty()
                && !rest.is_empty()
                && scheme.as_bytes()[0].is_ascii_alphabetic()
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        });
    if !valid_scheme {
        return Err(format!(
            "invalid MCP resource URI '{}'",
            redact_secrets(trimmed)
        ));
    }
    Ok(trimmed.to_string())
}
