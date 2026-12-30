//! Strict typed configuration, `SecretStore`-backed credential loading, URL
//! validation, and Slack token/ticket redaction for `packages/slack`.

use impromptu_core::config::try_load_config_section;
use impromptu_core::err_if;
use impromptu_core::plugin::PLUGIN_POLICY_KEYS;
use impromptu_core::redact::{
    REDACTED, ScopedSecretEnv, ZeroizingSecret, redact_secrets, register_secret_literal,
};
use impromptu_core::state::{canonical_agent_principal, validate_id};
use reqwest::Url;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;

pub const ENV_SLACK_BOT_TOKEN: &str = "SLACK_BOT_TOKEN";
pub const ENV_SLACK_APP_TOKEN: &str = "SLACK_APP_TOKEN";
pub const ENV_SLACK_SIGNING_SECRET: &str = "SLACK_SIGNING_SECRET";

pub const BOT_TOKEN_PREFIX: &str = "xoxb-";
pub const APP_TOKEN_PREFIX: &str = "xapp-";

pub const DEFAULT_API_BASE: &str = "https://slack.com/api";
pub const DEFAULT_TARGET_AGENT: &str = "agent:lead";
pub const DEFAULT_STORE_CHANNEL: &str = "main";
pub const DEFAULT_THINKING_STATUS: &str = "Thinking...";
pub const DEFAULT_ACK_REACTION: &str = "eyes";
pub const DEFAULT_SUGGESTED_PROMPTS_TITLE: &str = "What can I help you with?";
pub const DEFAULT_EVENTS_BIND_ADDR: &str = "127.0.0.1:8787";
pub const DEFAULT_EVENTS_PATH: &str = "/slack/events";
pub const DEFAULT_STORE_POLL_INTERVAL_MS: u64 = 500;
pub const DEFAULT_MAX_MESSAGE_CHARS: usize = 3000;
pub const DEFAULT_DEDUP_CAPACITY: usize = 4096;
pub const DEFAULT_RECONNECT_BASE_MS: u64 = 1000;
pub const DEFAULT_RECONNECT_MAX_MS: u64 = 30_000;
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 15;

pub const MAX_SUGGESTED_PROMPTS: usize = 4;
pub const MIN_STORE_POLL_INTERVAL_MS: u64 = 50;
pub const MAX_STORE_POLL_INTERVAL_MS: u64 = 60_000;
pub const MIN_MESSAGE_CHARS: usize = 200;
pub const MAX_MESSAGE_CHARS: usize = 4000;
pub const MIN_DEDUP_CAPACITY: usize = 16;
pub const MAX_DEDUP_CAPACITY: usize = 65_536;
pub const MIN_RECONNECT_MS: u64 = 10;
pub const MAX_RECONNECT_BASE_MS: u64 = 60_000;
pub const MAX_RECONNECT_MAX_MS: u64 = 300_000;
pub const MIN_REQUEST_TIMEOUT_SECS: u64 = 1;
pub const MAX_REQUEST_TIMEOUT_SECS: u64 = 120;

/// Inbound Slack event transport mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlackTransport {
    /// Outbound Socket Mode WebSocket (no public URL required).
    #[default]
    SocketMode,
    /// Inbound HMAC-SHA256-verified Events API HTTP webhook.
    EventsApi,
    /// Run both Socket Mode and the Events API webhook simultaneously.
    Both,
}

impl SlackTransport {
    pub const fn uses_socket_mode(self) -> bool {
        matches!(self, Self::SocketMode | Self::Both)
    }

    pub const fn uses_events_api(self) -> bool {
        matches!(self, Self::EventsApi | Self::Both)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SocketMode => "socket_mode",
            Self::EventsApi => "events_api",
            Self::Both => "both",
        }
    }
}

/// Starter prompt sent via `assistant.threads.setSuggestedPrompts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuggestedPrompt {
    pub title: String,
    pub message: String,
}

/// Default starter prompts matching `packages/slack/manifest.yaml`.
pub fn default_suggested_prompts() -> Vec<SuggestedPrompt> {
    vec![
        SuggestedPrompt {
            title: "Summarize active work".to_string(),
            message: "What tasks and threads are currently active, and what needs my attention?"
                .to_string(),
        },
        SuggestedPrompt {
            title: "Investigate an issue".to_string(),
            message: "Help me debug an issue and trace its root cause.".to_string(),
        },
        SuggestedPrompt {
            title: "Kick off a task".to_string(),
            message: "Plan and start a new task, delegating to other agents if helpful."
                .to_string(),
        },
    ]
}

fn default_true() -> bool {
    true
}
fn default_api_base() -> String {
    DEFAULT_API_BASE.to_string()
}
fn default_target_agent() -> String {
    DEFAULT_TARGET_AGENT.to_string()
}
fn default_store_channel() -> String {
    DEFAULT_STORE_CHANNEL.to_string()
}
fn default_thinking_status() -> String {
    DEFAULT_THINKING_STATUS.to_string()
}
fn default_ack_reaction() -> String {
    DEFAULT_ACK_REACTION.to_string()
}
fn default_suggested_prompts_title() -> String {
    DEFAULT_SUGGESTED_PROMPTS_TITLE.to_string()
}
fn default_events_bind_addr() -> String {
    DEFAULT_EVENTS_BIND_ADDR.to_string()
}
fn default_events_path() -> String {
    DEFAULT_EVENTS_PATH.to_string()
}
fn default_store_poll_interval_ms() -> u64 {
    DEFAULT_STORE_POLL_INTERVAL_MS
}
fn default_max_message_chars() -> usize {
    DEFAULT_MAX_MESSAGE_CHARS
}
fn default_dedup_capacity() -> usize {
    DEFAULT_DEDUP_CAPACITY
}
fn default_reconnect_base_ms() -> u64 {
    DEFAULT_RECONNECT_BASE_MS
}
fn default_reconnect_max_ms() -> u64 {
    DEFAULT_RECONNECT_MAX_MS
}
fn default_request_timeout_secs() -> u64 {
    DEFAULT_REQUEST_TIMEOUT_SECS
}

/// Typed `[plugins.slack]` configuration.
///
/// Intentionally contains zero plaintext token/secret fields; `deny_unknown_fields`
/// rejects accidental `bot_token`, `app_token`, or `signing_secret` entries in
/// `config.toml` so credentials stay strictly in `SecretStore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SlackConfig {
    #[serde(default = "default_api_base")]
    pub api_base: String,
    #[serde(default)]
    pub transport: SlackTransport,
    #[serde(default = "default_target_agent")]
    pub target_agent: String,
    #[serde(default = "default_store_channel")]
    pub store_channel: String,
    #[serde(default)]
    pub allowed_channels: Vec<String>,
    #[serde(default)]
    pub allowed_users: Vec<String>,
    #[serde(default = "default_true")]
    pub block_external_users: bool,
    #[serde(default = "default_thinking_status")]
    pub thinking_status: String,
    #[serde(default = "default_ack_reaction")]
    pub ack_reaction: String,
    #[serde(default = "default_true")]
    pub auto_title: bool,
    #[serde(default = "default_suggested_prompts_title")]
    pub suggested_prompts_title: String,
    #[serde(default = "default_suggested_prompts")]
    pub suggested_prompts: Vec<SuggestedPrompt>,
    #[serde(default = "default_events_bind_addr")]
    pub events_bind_addr: String,
    #[serde(default = "default_events_path")]
    pub events_path: String,
    #[serde(default = "default_store_poll_interval_ms")]
    pub store_poll_interval_ms: u64,
    #[serde(default = "default_max_message_chars")]
    pub max_message_chars: usize,
    #[serde(default = "default_dedup_capacity")]
    pub dedup_capacity: usize,
    #[serde(default = "default_reconnect_base_ms")]
    pub reconnect_base_ms: u64,
    #[serde(default = "default_reconnect_max_ms")]
    pub reconnect_max_ms: u64,
    #[serde(default = "default_request_timeout_secs")]
    pub request_timeout_secs: u64,
}

impl Default for SlackConfig {
    fn default() -> Self {
        Self {
            api_base: default_api_base(),
            transport: SlackTransport::default(),
            target_agent: default_target_agent(),
            store_channel: default_store_channel(),
            allowed_channels: Vec::new(),
            allowed_users: Vec::new(),
            block_external_users: true,
            thinking_status: default_thinking_status(),
            ack_reaction: default_ack_reaction(),
            auto_title: true,
            suggested_prompts_title: default_suggested_prompts_title(),
            suggested_prompts: default_suggested_prompts(),
            events_bind_addr: default_events_bind_addr(),
            events_path: default_events_path(),
            store_poll_interval_ms: DEFAULT_STORE_POLL_INTERVAL_MS,
            max_message_chars: DEFAULT_MAX_MESSAGE_CHARS,
            dedup_capacity: DEFAULT_DEDUP_CAPACITY,
            reconnect_base_ms: DEFAULT_RECONNECT_BASE_MS,
            reconnect_max_ms: DEFAULT_RECONNECT_MAX_MS,
            request_timeout_secs: DEFAULT_REQUEST_TIMEOUT_SECS,
        }
    }
}

impl SlackConfig {
    /// Parses `[plugins.slack]` from a JSON value after stripping host-managed
    /// [`PLUGIN_POLICY_KEYS`].
    pub fn from_value(raw: &Value) -> Result<Self, String> {
        if raw.is_null() {
            return Ok(Self::default());
        }
        let mut cleaned = raw.clone();
        if let Some(obj) = cleaned.as_object_mut() {
            for k in PLUGIN_POLICY_KEYS {
                obj.remove(*k);
            }
            for forbidden in [
                "bot_token",
                "app_token",
                "signing_secret",
                "slack_bot_token",
                "slack_app_token",
                "slack_signing_secret",
            ] {
                if obj.contains_key(forbidden) {
                    return Err(format!(
                        "invalid [plugins.slack]: plaintext secret key '{forbidden}' is forbidden; \
                         store credentials via `imp secret set <KEY> --pkg slack`"
                    ));
                }
            }
        }
        let cfg: Self = serde_json::from_value(cleaned)
            .map_err(|e| format!("invalid [plugins.slack]: {}", redact_slack_text(&e.to_string())))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Loads `[plugins.slack]` from `cfg_path` (if present), overridden by a
    /// `hello_cfg` from `plugin/hello` or `config/reload` that carries at least
    /// one non-[`PLUGIN_POLICY_KEYS`] field (so policy-only objects like
    /// `{"enabled": true}` never reset file-configured allowlists to defaults).
    pub fn load_merged(cfg_path: Option<&Path>, hello_cfg: Option<&Value>) -> Result<Self, String> {
        let mut cfg = match cfg_path {
            Some(path) if path.exists() => {
                let raw = try_load_config_section::<Value>(path, "plugins.slack")
                    .map_err(|e| redact_slack_text(&e))?;
                Self::from_value(&raw)?
            }
            _ => Self::default(),
        };
        if let Some(val) = hello_cfg {
            if has_non_policy_config(val) {
                cfg = Self::from_value(val)?;
            }
        }
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validates all fields fail-closed.
    pub fn validate(&self) -> Result<(), String> {
        let _ = validate_api_base(&self.api_base)?;
        validate_target_agent(&self.target_agent)?;
        validate_store_channel(&self.store_channel)?;

        for ch in &self.allowed_channels {
            err_if(
                !is_valid_slack_id(ch),
                format!("invalid [plugins.slack].allowed_channels entry '{ch}': expected non-empty ASCII alphanumeric Slack ID"),
            )?;
        }
        for user in &self.allowed_users {
            err_if(
                !is_valid_slack_id(user),
                format!("invalid [plugins.slack].allowed_users entry '{user}': expected non-empty ASCII alphanumeric Slack ID"),
            )?;
        }
        if !self.ack_reaction.is_empty() {
            err_if(
                !self
                    .ack_reaction
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+')),
                format!(
                    "invalid [plugins.slack].ack_reaction '{}': expected emoji name without colons (or empty to disable)",
                    self.ack_reaction
                ),
            )?;
        }
        err_if(
            self.suggested_prompts.len() > MAX_SUGGESTED_PROMPTS,
            format!(
                "invalid [plugins.slack].suggested_prompts: Slack allows at most {MAX_SUGGESTED_PROMPTS} prompts (got {})",
                self.suggested_prompts.len()
            ),
        )?;
        for (idx, p) in self.suggested_prompts.iter().enumerate() {
            err_if(
                p.title.trim().is_empty() || p.message.trim().is_empty(),
                format!("invalid [plugins.slack].suggested_prompts[{idx}]: title and message must be non-empty"),
            )?;
        }
        self.events_bind_addr.parse::<SocketAddr>().map_err(|e| {
            format!(
                "invalid [plugins.slack].events_bind_addr '{}': {e}",
                self.events_bind_addr
            )
        })?;
        err_if(
            !self.events_path.starts_with('/')
                || self.events_path.bytes().any(|b| {
                    b <= 0x20
                        || b == 0x7f
                        || matches!(b, b'?' | b'#' | b'{' | b'}' | b':' | b'*')
                }),
            format!(
                "invalid [plugins.slack].events_path '{}': must start with '/' and omit query, fragment, whitespace, and route-template characters ({{, }}, :, *)",
                self.events_path
            ),
        )?;
        err_if(
            !(MIN_STORE_POLL_INTERVAL_MS..=MAX_STORE_POLL_INTERVAL_MS)
                .contains(&self.store_poll_interval_ms),
            format!("invalid [plugins.slack].store_poll_interval_ms: expected {MIN_STORE_POLL_INTERVAL_MS}..={MAX_STORE_POLL_INTERVAL_MS}"),
        )?;
        err_if(
            !(MIN_MESSAGE_CHARS..=MAX_MESSAGE_CHARS).contains(&self.max_message_chars),
            format!("invalid [plugins.slack].max_message_chars: expected {MIN_MESSAGE_CHARS}..={MAX_MESSAGE_CHARS}"),
        )?;
        err_if(
            !(MIN_DEDUP_CAPACITY..=MAX_DEDUP_CAPACITY).contains(&self.dedup_capacity),
            format!("invalid [plugins.slack].dedup_capacity: expected {MIN_DEDUP_CAPACITY}..={MAX_DEDUP_CAPACITY}"),
        )?;
        err_if(
            !(MIN_RECONNECT_MS..=MAX_RECONNECT_BASE_MS).contains(&self.reconnect_base_ms),
            format!("invalid [plugins.slack].reconnect_base_ms: expected {MIN_RECONNECT_MS}..={MAX_RECONNECT_BASE_MS}"),
        )?;
        err_if(
            !(MIN_RECONNECT_MS..=MAX_RECONNECT_MAX_MS).contains(&self.reconnect_max_ms),
            format!("invalid [plugins.slack].reconnect_max_ms: expected {MIN_RECONNECT_MS}..={MAX_RECONNECT_MAX_MS}"),
        )?;
        err_if(
            self.reconnect_max_ms < self.reconnect_base_ms,
            format!(
                "invalid [plugins.slack]: reconnect_max_ms ({}) must be >= reconnect_base_ms ({})",
                self.reconnect_max_ms, self.reconnect_base_ms
            ),
        )?;
        err_if(
            !(MIN_REQUEST_TIMEOUT_SECS..=MAX_REQUEST_TIMEOUT_SECS)
                .contains(&self.request_timeout_secs),
            format!("invalid [plugins.slack].request_timeout_secs: expected {MIN_REQUEST_TIMEOUT_SECS}..={MAX_REQUEST_TIMEOUT_SECS}"),
        )?;
        Ok(())
    }

    /// Returns `true` when `channel_id` passes `allowed_channels` (empty allows all).
    pub fn is_channel_allowed(&self, channel_id: &str) -> bool {
        self.allowed_channels.is_empty() || self.allowed_channels.iter().any(|c| c == channel_id)
    }

    /// Returns `true` when `user_id` passes `allowed_users` (empty allows all).
    pub fn is_user_allowed(&self, user_id: &str) -> bool {
        self.allowed_users.is_empty() || self.allowed_users.iter().any(|u| u == user_id)
    }
}

/// Returns `true` when `val` carries at least one non-[`PLUGIN_POLICY_KEYS`]
/// field (or is a non-null, non-object value that `from_value` must reject).
pub(crate) fn has_non_policy_config(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Object(map) => map.keys().any(|k| !PLUGIN_POLICY_KEYS.contains(&k.as_str())),
        _ => true,
    }
}

fn validate_target_agent(raw: &str) -> Result<(), String> {
    let t = raw.trim();
    err_if(
        t.is_empty() || t != raw,
        "invalid [plugins.slack].target_agent: must be trimmed and non-empty",
    )?;
    if let Some(role) = t.strip_prefix("role:") {
        let clean = validate_id("target_agent role", role)?;
        err_if(
            clean.contains(':'),
            format!("invalid [plugins.slack].target_agent '{raw}': role name must not contain ':'"),
        )?;
        return Ok(());
    }
    err_if(
        !t.starts_with("agent:"),
        format!("invalid [plugins.slack].target_agent '{raw}': expected 'agent:<id>' or 'role:<id>'"),
    )?;
    let _ = canonical_agent_principal(t)?;
    Ok(())
}

fn validate_store_channel(raw: &str) -> Result<(), String> {
    let t = raw.trim();
    err_if(
        t.is_empty()
            || t != raw
            || t.len() > 64
            || !t
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')),
        format!("invalid [plugins.slack].store_channel '{raw}': expected lowercase [a-z0-9_-] without 'channel:' prefix"),
    )?;
    Ok(())
}

/// Returns `true` for a Slack workspace/channel/user identifier (e.g. `T...`, `C...`, `D...`, `U...`).
pub fn is_valid_slack_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_loopback_host(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.eq_ignore_ascii_case("localhost") {
        return true;
    }
    bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Validates a Slack Web API base URL. Requires `https://` for non-loopback
/// hosts and rejects userinfo, query strings, and fragments.
pub fn validate_api_base(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let url = Url::parse(trimmed)
        .map_err(|e| format!("invalid Slack api_base: {}", redact_slack_text(&e.to_string())))?;
    err_if(
        !url.username().is_empty() || url.password().is_some(),
        "invalid Slack api_base: embedded credentials are forbidden",
    )?;
    err_if(
        url.query().is_some() || url.fragment().is_some(),
        "invalid Slack api_base: query strings and fragments are forbidden",
    )?;
    err_if(url.host_str().is_none(), "invalid Slack api_base: missing host")?;
    match url.scheme() {
        "https" => {}
        "http" if is_loopback_host(&url) => {}
        other => {
            return Err(format!(
                "invalid Slack api_base scheme '{other}': https:// is required for non-loopback hosts"
            ));
        }
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

/// Validates a Socket Mode WebSocket URL returned by `apps.connections.open`.
/// Requires `wss://` for non-loopback hosts; permits `ws://` only on loopback.
pub fn validate_ws_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|e| {
        format!(
            "invalid Slack Socket Mode URL: {}",
            redact_slack_text(&e.to_string())
        )
    })?;
    err_if(
        !url.username().is_empty() || url.password().is_some(),
        "invalid Slack Socket Mode URL: embedded credentials are forbidden",
    )?;
    err_if(
        url.fragment().is_some(),
        "invalid Slack Socket Mode URL: fragments are forbidden",
    )?;
    err_if(
        url.host_str().is_none(),
        "invalid Slack Socket Mode URL: missing host",
    )?;
    match url.scheme() {
        "wss" => Ok(url),
        "ws" if is_loopback_host(&url) => Ok(url),
        other => Err(format!(
            "invalid Slack Socket Mode URL scheme '{other}': wss:// is required for non-loopback hosts"
        )),
    }
}

/// Zeroizing Slack credentials loaded from `SecretStore` (`ScopedSecretEnv`)
/// or scrubbed child process environment (for standalone OOP execution).
#[derive(Clone, Default)]
pub struct SlackCredentials {
    bot_token: Option<ZeroizingSecret>,
    app_token: Option<ZeroizingSecret>,
    signing_secret: Option<ZeroizingSecret>,
}

impl fmt::Debug for SlackCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlackCredentials")
            .field("bot_token", &self.bot_token.as_ref().map(|_| REDACTED))
            .field("app_token", &self.app_token.as_ref().map(|_| REDACTED))
            .field(
                "signing_secret",
                &self.signing_secret.as_ref().map(|_| REDACTED),
            )
            .finish()
    }
}

impl SlackCredentials {
    /// Constructs credentials directly (registering non-empty values for
    /// exact-literal runtime redaction).
    pub fn new(
        bot_token: Option<&str>,
        app_token: Option<&str>,
        signing_secret: Option<&str>,
    ) -> Self {
        Self {
            bot_token: wrap_secret("slack:bot_token", bot_token),
            app_token: wrap_secret("slack:app_token", app_token),
            signing_secret: wrap_secret("slack:signing_secret", signing_secret),
        }
    }

    /// Resolves Slack credentials with `ScopedSecretEnv` (from `SecretStore`)
    /// taking strict precedence over `env`.
    pub fn from_scoped_and_env(
        scoped: &[ScopedSecretEnv],
        env: &BTreeMap<String, String>,
    ) -> Self {
        let lookup = |name: &str| -> Option<&str> {
            if let Some(s) = scoped.iter().find(|s| s.env_var() == name) {
                let v = s.expose_secret().trim();
                if !v.is_empty() {
                    return Some(v);
                }
            }
            env.get(name).map(|v| v.trim()).filter(|v| !v.is_empty())
        };
        Self::new(
            lookup(ENV_SLACK_BOT_TOKEN),
            lookup(ENV_SLACK_APP_TOKEN),
            lookup(ENV_SLACK_SIGNING_SECRET),
        )
    }

    pub fn bot_token(&self) -> Option<&str> {
        self.bot_token.as_ref().map(ZeroizingSecret::as_str)
    }

    pub fn app_token(&self) -> Option<&str> {
        self.app_token.as_ref().map(ZeroizingSecret::as_str)
    }

    pub fn signing_secret(&self) -> Option<&str> {
        self.signing_secret.as_ref().map(ZeroizingSecret::as_str)
    }

    pub fn has_bot_token(&self) -> bool {
        self.bot_token.is_some()
    }

    pub fn has_app_token(&self) -> bool {
        self.app_token.is_some()
    }

    pub fn has_signing_secret(&self) -> bool {
        self.signing_secret.is_some()
    }

    /// Validates that the bot token is present and well-formed (`xoxb-...`).
    pub fn require_bot_token(&self) -> Result<&str, String> {
        let tok = self.bot_token().ok_or_else(|| {
            format!(
                "missing {ENV_SLACK_BOT_TOKEN}; run `imp secret set {ENV_SLACK_BOT_TOKEN} --pkg slack`"
            )
        })?;
        validate_token_shape(ENV_SLACK_BOT_TOKEN, tok, BOT_TOKEN_PREFIX)?;
        Ok(tok)
    }

    /// Validates that the Socket Mode app token is present and well-formed (`xapp-...`).
    pub fn require_app_token(&self) -> Result<&str, String> {
        let tok = self.app_token().ok_or_else(|| {
            format!(
                "missing {ENV_SLACK_APP_TOKEN}; run `imp secret set {ENV_SLACK_APP_TOKEN} --pkg slack`"
            )
        })?;
        validate_token_shape(ENV_SLACK_APP_TOKEN, tok, APP_TOKEN_PREFIX)?;
        Ok(tok)
    }

    /// Validates that the Events API signing secret is present and contains no whitespace.
    pub fn require_signing_secret(&self) -> Result<&str, String> {
        let sec = self.signing_secret().ok_or_else(|| {
            format!(
                "missing {ENV_SLACK_SIGNING_SECRET}; run `imp secret set {ENV_SLACK_SIGNING_SECRET} --pkg slack`"
            )
        })?;
        err_if(
            sec.bytes().any(|b| b <= 0x20 || b == 0x7f),
            format!("invalid {ENV_SLACK_SIGNING_SECRET}: must not contain whitespace or control characters"),
        )?;
        Ok(sec)
    }

    /// Validates all credentials required by `transport`.
    pub fn validate_for_transport(&self, transport: SlackTransport) -> Result<(), String> {
        let _ = self.require_bot_token()?;
        if transport.uses_socket_mode() {
            let _ = self.require_app_token()?;
        }
        if transport.uses_events_api() {
            let _ = self.require_signing_secret()?;
        }
        Ok(())
    }
}

fn wrap_secret(slot: &str, raw: Option<&str>) -> Option<ZeroizingSecret> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let _ = register_secret_literal(slot, trimmed);
    Some(ZeroizingSecret::new(trimmed))
}

fn validate_token_shape(name: &str, token: &str, prefix: &str) -> Result<(), String> {
    err_if(
        !token.starts_with(prefix) || token.len() <= prefix.len(),
        format!("invalid {name}: expected token starting with '{prefix}'"),
    )?;
    err_if(
        token.bytes().any(|b| b <= 0x20 || b == 0x7f),
        format!("invalid {name}: must not contain whitespace or control characters"),
    )?;
    Ok(())
}

/// Redacts Slack tokens (`xoxe.xoxb-`, `xoxe.xoxp-`, `xoxe-`, `xoxb-`, `xoxp-`,
/// `xoxa-`, `xoxr-`, `xoxs-`, `xapp-`), signed Socket Mode `ticket=`/`token=`
/// query parameters, and any secret registered in [`impromptu_core::redact`].
pub fn redact_slack_text(input: &str) -> String {
    let first = redact_secrets(input);
    let second = scrub_slack_prefixes(&first);
    // `redact_secrets` already scrubs inner `xoxb-`/`xoxp-` tokens, which can
    // leave a bare `xoxe.` prefix from rotating `xoxe.xoxb-`/`xoxe.xoxp-` tokens.
    let third = second.replace(&format!("xoxe.{REDACTED}"), REDACTED);
    scrub_query_params(&third)
}

fn scrub_slack_prefixes(input: &str) -> String {
    const PREFIXES: &[&str] = &[
        "xoxe.xoxb-",
        "xoxe.xoxp-",
        "xoxe-",
        "xapp-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "xoxs-",
    ];
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let rest = &input[i..];
        let mut matched = false;
        for &pfx in PREFIXES {
            if rest.starts_with(pfx) {
                let start = i + pfx.len();
                let mut end = start;
                while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'-')
                {
                    end += 1;
                }
                // Keep bare documentation placeholders like "xapp-..." intact while
                // scrubbing short and full token bodies alike.
                if end - start >= 4 {
                    out.push_str(REDACTED);
                    i = end;
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            let ch = rest.chars().next().expect("non-empty UTF-8 slice");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn scrub_query_params(input: &str) -> String {
    const KEYS: &[&str] = &["ticket=", "token="];
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let rest = &input[i..];
        let at_param_boundary = i > 0 && matches!(bytes[i - 1], b'?' | b'&');
        let mut matched = false;
        if at_param_boundary {
            for &key in KEYS {
                if rest.len() >= key.len()
                    && rest.as_bytes()[..key.len()].eq_ignore_ascii_case(key.as_bytes())
                {
                    out.push_str(&input[i..i + key.len()]);
                    out.push_str(REDACTED);
                    let mut end = i + key.len();
                    while end < bytes.len()
                        && !matches!(bytes[end], b'&' | b'#' | b'"' | b'\'' | b'>' | b')')
                        && !bytes[end].is_ascii_whitespace()
                    {
                        end += 1;
                    }
                    i = end;
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            let ch = rest.chars().next().expect("non-empty UTF-8 slice");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}
