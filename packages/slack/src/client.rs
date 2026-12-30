//! Slack Web API client backed by `reqwest` (no redirects, redacted errors,
//! bounded `429 Retry-After` backoff).

use crate::config::{
    SlackCredentials, SuggestedPrompt, redact_slack_text, validate_api_base, validate_ws_url,
};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, RETRY_AFTER};
use reqwest::{Client, StatusCode, redirect};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt;
use std::time::Duration;

const MAX_RATE_LIMIT_RETRIES: usize = 2;
const MAX_RETRY_AFTER: Duration = Duration::from_secs(10);
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(1);
const MAX_ERROR_BODY_CHARS: usize = 256;

/// Authenticated Slack bot identity returned by `auth.test`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthIdentity {
    pub team_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
}

/// Receipt returned by `chat.postMessage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostedMessage {
    pub channel: String,
    pub ts: String,
}

/// Redacted Slack Web API error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlackApiError {
    MissingCredential(String),
    Api { method: String, code: String },
    Http { method: String, status: u16, detail: String },
    RateLimited { method: String, retry_after_secs: u64 },
    Transport { method: String, detail: String },
    InvalidResponse { method: String, detail: String },
}

impl SlackApiError {
    pub fn api_code(&self) -> Option<&str> {
        match self {
            Self::Api { code, .. } => Some(code.as_str()),
            _ => None,
        }
    }

    /// Returns `true` when the error is a permanent auth rejection rather than a transient fault.
    pub fn is_auth_error(&self) -> bool {
        match self {
            Self::MissingCredential(_) => true,
            Self::Http { status, .. } => matches!(*status, 401 | 403),
            Self::Api { code, .. } => matches!(
                code.as_str(),
                "invalid_auth"
                    | "not_authed"
                    | "token_revoked"
                    | "token_expired"
                    | "account_inactive"
                    | "missing_scope"
                    | "not_allowed_token_type"
            ),
            _ => false,
        }
    }

    /// Returns `true` for permanent per-channel or per-message `chat.postMessage`
    /// rejections that must not head-of-line block replies to other Slack threads.
    pub fn is_permanent_post_error(&self) -> bool {
        matches!(
            self.api_code(),
            Some(
                "channel_not_found"
                    | "not_in_channel"
                    | "is_archived"
                    | "msg_too_long"
                    | "no_text"
                    | "restricted_action"
                    | "restricted_action_read_only_channel"
                    | "restricted_action_thread_only_channel"
                    | "restricted_action_non_threadable_channel"
                    | "restricted_action_thread_locked"
                    | "ekm_access_denied"
                    | "cannot_reply_to_message"
                    | "thread_not_found"
                    | "cannot_dm_bot"
                    | "user_not_found"
            )
        )
    }
}

impl fmt::Display for SlackApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCredential(msg) => f.write_str(&redact_slack_text(msg)),
            Self::Api { method, code } => {
                write!(f, "slack {method} failed: {}", redact_slack_text(code))
            }
            Self::Http {
                method,
                status,
                detail,
            } => write!(
                f,
                "slack {method} HTTP {status}: {}",
                redact_slack_text(detail)
            ),
            Self::RateLimited {
                method,
                retry_after_secs,
            } => write!(
                f,
                "slack {method} rate limited (retry after {retry_after_secs}s)"
            ),
            Self::Transport { method, detail } => write!(
                f,
                "slack {method} transport error: {}",
                redact_slack_text(detail)
            ),
            Self::InvalidResponse { method, detail } => write!(
                f,
                "slack {method} invalid response: {}",
                redact_slack_text(detail)
            ),
        }
    }
}

impl std::error::Error for SlackApiError {}

/// Thin `reqwest`-backed Slack Web API client.
#[derive(Clone)]
pub struct SlackClient {
    api_base: String,
    http: Client,
    credentials: SlackCredentials,
    timeout: Duration,
}

impl fmt::Debug for SlackClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlackClient")
            .field("api_base", &self.api_base)
            .field("credentials", &self.credentials)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl SlackClient {
    pub fn new(
        api_base: &str,
        credentials: SlackCredentials,
        timeout: Duration,
    ) -> Result<Self, String> {
        let normalized = validate_api_base(api_base)?;
        let http = Client::builder()
            .timeout(timeout)
            .connect_timeout(timeout)
            // Never follow redirects while carrying a Slack Bearer token.
            .redirect(redirect::Policy::none())
            .user_agent("impromptu-slack/0.1")
            .build()
            .map_err(|e| format!("failed to build Slack HTTP client: {e}"))?;
        Ok(Self {
            api_base: normalized,
            http,
            credentials,
            timeout,
        })
    }

    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn credentials(&self) -> &SlackCredentials {
        &self.credentials
    }

    /// Calls `POST auth.test` using `SLACK_BOT_TOKEN` and verifies `ok == true`.
    pub async fn auth_test(&self) -> Result<AuthIdentity, SlackApiError> {
        let token = self
            .credentials
            .require_bot_token()
            .map_err(SlackApiError::MissingCredential)?;
        let val = self.post_json("auth.test", token, &json!({})).await?;
        let user_id = required_str(&val, "auth.test", "user_id")?;
        let team_id = required_str(&val, "auth.test", "team_id")?;
        Ok(AuthIdentity {
            team_id,
            team: optional_str(&val, "team"),
            user_id,
            user: optional_str(&val, "user"),
            bot_id: optional_str(&val, "bot_id"),
        })
    }

    /// Calls `POST apps.connections.open` using `SLACK_APP_TOKEN` and validates
    /// the returned Socket Mode WebSocket URL (`wss://` or loopback `ws://`).
    pub async fn open_socket_connection(&self) -> Result<String, SlackApiError> {
        let token = self
            .credentials
            .require_app_token()
            .map_err(SlackApiError::MissingCredential)?;
        let val = self
            .post_json("apps.connections.open", token, &json!({}))
            .await?;
        let raw_url = required_str(&val, "apps.connections.open", "url")?;
        let parsed = validate_ws_url(&raw_url).map_err(|detail| SlackApiError::InvalidResponse {
            method: "apps.connections.open".to_string(),
            detail,
        })?;
        Ok(parsed.into())
    }

    /// Posts a `mrkdwn` message via `POST chat.postMessage`.
    pub async fn post_message(
        &self,
        channel: &str,
        thread_ts: Option<&str>,
        text: &str,
    ) -> Result<PostedMessage, SlackApiError> {
        let token = self
            .credentials
            .require_bot_token()
            .map_err(SlackApiError::MissingCredential)?;
        let mut body = json!({
            "channel": channel,
            "text": text,
            "mrkdwn": true,
            "unfurl_links": false,
            "unfurl_media": false,
        });
        if let Some(ts) = thread_ts.filter(|s| !s.is_empty()) {
            body["thread_ts"] = Value::String(ts.to_string());
        }
        let val = self.post_json("chat.postMessage", token, &body).await?;
        let ts = required_str(&val, "chat.postMessage", "ts")?;
        let out_channel = optional_str(&val, "channel").unwrap_or_else(|| channel.to_string());
        Ok(PostedMessage {
            channel: out_channel,
            ts,
        })
    }

    /// Sets or clears (with `status = ""`) the live status indicator on an
    /// assistant/DM thread via `POST assistant.threads.setStatus`.
    pub async fn set_assistant_status(
        &self,
        channel_id: &str,
        thread_ts: &str,
        status: &str,
    ) -> Result<(), SlackApiError> {
        let token = self
            .credentials
            .require_bot_token()
            .map_err(SlackApiError::MissingCredential)?;
        let body = json!({
            "channel_id": channel_id,
            "thread_ts": thread_ts,
            "status": status,
        });
        let _ = self
            .post_json("assistant.threads.setStatus", token, &body)
            .await?;
        Ok(())
    }

    /// Sends starter prompts via `POST assistant.threads.setSuggestedPrompts`.
    pub async fn set_suggested_prompts(
        &self,
        channel_id: &str,
        thread_ts: &str,
        title: Option<&str>,
        prompts: &[SuggestedPrompt],
    ) -> Result<(), SlackApiError> {
        if prompts.is_empty() {
            return Ok(());
        }
        let token = self
            .credentials
            .require_bot_token()
            .map_err(SlackApiError::MissingCredential)?;
        let mut body = json!({
            "channel_id": channel_id,
            "thread_ts": thread_ts,
            "prompts": prompts,
        });
        if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
            body["title"] = Value::String(t.to_string());
        }
        let _ = self
            .post_json("assistant.threads.setSuggestedPrompts", token, &body)
            .await?;
        Ok(())
    }

    /// Sets a thread title via `POST assistant.threads.setTitle`.
    pub async fn set_assistant_title(
        &self,
        channel_id: &str,
        thread_ts: &str,
        title: &str,
    ) -> Result<(), SlackApiError> {
        let token = self
            .credentials
            .require_bot_token()
            .map_err(SlackApiError::MissingCredential)?;
        let body = json!({
            "channel_id": channel_id,
            "thread_ts": thread_ts,
            "title": title,
        });
        let _ = self
            .post_json("assistant.threads.setTitle", token, &body)
            .await?;
        Ok(())
    }

    /// Adds a reaction emoji (without colons) via `POST reactions.add`.
    pub async fn add_reaction(
        &self,
        channel: &str,
        timestamp: &str,
        name: &str,
    ) -> Result<(), SlackApiError> {
        let token = self
            .credentials
            .require_bot_token()
            .map_err(SlackApiError::MissingCredential)?;
        let body = json!({
            "channel": channel,
            "timestamp": timestamp,
            "name": name,
        });
        match self.post_json("reactions.add", token, &body).await {
            Ok(_) => Ok(()),
            Err(err) if err.api_code() == Some("already_reacted") => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Removes a reaction emoji (without colons) via `POST reactions.remove`.
    pub async fn remove_reaction(
        &self,
        channel: &str,
        timestamp: &str,
        name: &str,
    ) -> Result<(), SlackApiError> {
        let token = self
            .credentials
            .require_bot_token()
            .map_err(SlackApiError::MissingCredential)?;
        let body = json!({
            "channel": channel,
            "timestamp": timestamp,
            "name": name,
        });
        match self.post_json("reactions.remove", token, &body).await {
            Ok(_) => Ok(()),
            Err(err) if err.api_code() == Some("no_reaction") => Ok(()),
            Err(err) => Err(err),
        }
    }

    async fn post_json(
        &self,
        method: &str,
        token: &str,
        body: &Value,
    ) -> Result<Value, SlackApiError> {
        let url = format!("{}/{method}", self.api_base);
        let mut auth_header = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
            SlackApiError::MissingCredential(format!(
                "invalid authorization header characters for {method}"
            ))
        })?;
        auth_header.set_sensitive(true);

        for attempt in 0..=MAX_RATE_LIMIT_RETRIES {
            let resp = self
                .http
                .post(&url)
                .header(AUTHORIZATION, auth_header.clone())
                .header(CONTENT_TYPE, "application/json; charset=utf-8")
                .json(body)
                .send()
                .await
                .map_err(|e| SlackApiError::Transport {
                    method: method.to_string(),
                    detail: redact_slack_text(&e.to_string()),
                })?;

            let status = resp.status();
            if status.is_redirection() {
                return Err(SlackApiError::Http {
                    method: method.to_string(),
                    status: status.as_u16(),
                    detail: "redirect blocked to protect Slack credentials".to_string(),
                });
            }
            if status == StatusCode::TOO_MANY_REQUESTS {
                let retry_after = parse_retry_after(resp.headers().get(RETRY_AFTER));
                if attempt < MAX_RATE_LIMIT_RETRIES {
                    tokio::time::sleep(retry_after.min(MAX_RETRY_AFTER)).await;
                    continue;
                }
                return Err(SlackApiError::RateLimited {
                    method: method.to_string(),
                    retry_after_secs: retry_after.as_secs().max(1),
                });
            }

            let raw_text = resp.text().await.map_err(|e| SlackApiError::Transport {
                method: method.to_string(),
                detail: redact_slack_text(&e.to_string()),
            })?;
            if !status.is_success() {
                return Err(SlackApiError::Http {
                    method: method.to_string(),
                    status: status.as_u16(),
                    detail: truncate_redacted(&raw_text),
                });
            }

            let parsed: Value =
                serde_json::from_str(&raw_text).map_err(|e| SlackApiError::InvalidResponse {
                    method: method.to_string(),
                    detail: redact_slack_text(&e.to_string()),
                })?;
            match parsed.get("ok").and_then(Value::as_bool) {
                Some(true) => return Ok(parsed),
                Some(false) => {
                    let code = optional_str(&parsed, "error")
                        .unwrap_or_else(|| "unknown_error".to_string());
                    return Err(SlackApiError::Api {
                        method: method.to_string(),
                        code: redact_slack_text(&code),
                    });
                }
                None => {
                    return Err(SlackApiError::InvalidResponse {
                        method: method.to_string(),
                        detail: "missing boolean 'ok' field".to_string(),
                    });
                }
            }
        }
        Err(SlackApiError::RateLimited {
            method: method.to_string(),
            retry_after_secs: DEFAULT_RETRY_AFTER.as_secs(),
        })
    }
}

fn parse_retry_after(header: Option<&HeaderValue>) -> Duration {
    header
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_RETRY_AFTER)
}

fn required_str(val: &Value, method: &str, key: &str) -> Result<String, SlackApiError> {
    optional_str(val, key).ok_or_else(|| SlackApiError::InvalidResponse {
        method: method.to_string(),
        detail: format!("missing non-empty '{key}' field"),
    })
}

fn optional_str(val: &Value, key: &str) -> Option<String> {
    val.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn truncate_redacted(raw: &str) -> String {
    let clean = redact_slack_text(raw);
    if clean.chars().count() <= MAX_ERROR_BODY_CHARS {
        return clean;
    }
    let mut out: String = clean.chars().take(MAX_ERROR_BODY_CHARS).collect();
    out.push('…');
    out
}
