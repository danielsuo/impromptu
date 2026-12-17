//! Decoupled [`TurnRetry`] (`"turn_retry"`) agent-scope policy `core::Plugin`: model retry
//! budget, structured transient `model.error` retry backoff, consecutive-error inter-turn
//! backoff, and duplicate `turn.error` cooldown suppression persisted in `state["turn.error_guard"]`.

use crate::{
    extract_turn_error_text, summarize_turn_error, TurnConfig, DEFAULT_ERROR_MAX_CHARS,
    DEFAULT_MAX_MODEL_RETRIES, TURN_DONE_EVENT, TURN_ERROR_EVENT, TURN_START_EVENT,
};
use impromptu_core::{state_get, Context, Func, Output, Plugin};
use impromptu_host::config::{try_load_config, try_load_config_section};
use impromptu_host::plugin::resolve_named_plugin_group;
use impromptu_host::{annotate_contract, OutputTurnExt, StepDecision};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const TURN_RETRY_NAME: &str = "turn_retry";
pub const TURN_ERROR_GUARD_KEY: &str = "turn.error_guard";

pub const DEFAULT_ERROR_COOLDOWN_MS: u64 = 5_000;
pub const DEFAULT_ERROR_BACKOFF_MS: u64 = 50;
pub const DEFAULT_MAX_ERROR_BACKOFF_MS: u64 = 2_000;
pub const DEFAULT_RETRY_BASE_DELAY_MS: u64 = 100;
pub const DEFAULT_RETRY_MAX_DELAY_MS: u64 = 5_000;

fn default_max_retries() -> u32 {
    DEFAULT_MAX_MODEL_RETRIES
}
fn default_cooldown_ms() -> u64 {
    DEFAULT_ERROR_COOLDOWN_MS
}
fn default_backoff_ms() -> u64 {
    DEFAULT_ERROR_BACKOFF_MS
}
fn default_max_backoff_ms() -> u64 {
    DEFAULT_MAX_ERROR_BACKOFF_MS
}
fn default_retry_base_delay_ms() -> u64 {
    DEFAULT_RETRY_BASE_DELAY_MS
}
fn default_retry_max_delay_ms() -> u64 {
    DEFAULT_RETRY_MAX_DELAY_MS
}
fn default_true() -> bool {
    true
}

pub(crate) fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Structured fields carried on `model.error` payloads by single-attempt model providers
/// (such as `Gemini`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredModelError {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
    #[serde(default)]
    pub retryable: bool,
}

impl StructuredModelError {
    /// Extracts structured metadata from a `[model_error ...]` prefix when emitted by a
    /// single-attempt provider (e.g. `Gemini`). Unstructured error strings leave `retryable=false`.
    pub fn parse_from_error(raw: &str) -> Self {
        let trimmed = raw.trim_start();
        let Some(rest) = trimmed.strip_prefix("[model_error ") else {
            return Self::default();
        };
        let Some((header, _)) = rest.split_once(']') else {
            return Self::default();
        };
        let mut out = Self::default();
        let mut explicit_retryable = None;
        for tok in header.split_whitespace() {
            let Some((k, v)) = tok.split_once('=') else {
                continue;
            };
            match k {
                "status" => out.status = v.parse::<u16>().ok(),
                "retry_after_ms" => out.retry_after_ms = v.parse::<u64>().ok(),
                "kind" | "error_kind" => out.error_kind = Some(v.to_string()),
                "retryable" => explicit_retryable = v.parse::<bool>().ok(),
                _ => {}
            }
        }
        let inferred = matches!(out.status, Some(429 | 500 | 502 | 503 | 504))
            || matches!(
                out.error_kind.as_deref(),
                Some("rate_limit" | "server_error" | "network" | "timeout" | "transient")
            );
        out.retryable = explicit_retryable.unwrap_or(inferred);
        out
    }

    pub fn format_prefix(&self) -> String {
        let mut parts = Vec::new();
        if let Some(code) = self.status {
            parts.push(format!("status={code}"));
        }
        if let Some(ref kind) = self.error_kind {
            parts.push(format!("error_kind={kind}"));
        }
        if let Some(ms) = self.retry_after_ms {
            parts.push(format!("retry_after_ms={ms}"));
        }
        parts.push(format!("retryable={}", self.retryable));
        format!("[model_error {}]", parts.join(" "))
    }
}

/// Persisted `state["turn.error_guard"]` owned solely by [`TurnRetry`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnErrorGuardState {
    pub consecutive_errors: u32,
    pub last_summary: Option<String>,
    pub last_emitted_ms: Option<u64>,
    pub backoff_until_ms: Option<u64>,
    pub suppressed: bool,
    pub model_attempts: u32,
    pub last_error_turn: Option<u64>,
}

impl TurnErrorGuardState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn record_error(&mut self, summary: &str, now_ms: u64, policy: &TurnRetry) -> (u32, bool) {
        self.consecutive_errors = self.consecutive_errors.saturating_add(1);
        let suppressed = self.last_summary.as_deref() == Some(summary)
            && self
                .last_emitted_ms
                .is_some_and(|t| now_ms.saturating_sub(t) < policy.error_cooldown_ms);
        if !suppressed {
            self.last_summary = Some(summary.to_string());
            self.last_emitted_ms = Some(now_ms);
        }
        self.suppressed = suppressed;
        let shift = self.consecutive_errors.saturating_sub(1).min(6);
        let backoff_ms = policy
            .error_backoff_ms
            .saturating_mul(1u64 << shift)
            .min(policy.max_error_backoff_ms);
        self.backoff_until_ms = (backoff_ms > 0).then(|| now_ms.saturating_add(backoff_ms));
        (self.consecutive_errors, suppressed)
    }

    pub fn from_value(v: Option<&Value>) -> Self {
        v.and_then(|val| serde_json::from_value(val.clone()).ok())
            .unwrap_or_default()
    }
}

/// Decoupled agent-scope retry, consecutive-error backoff, and duplicate `turn.error` cooldown
/// suppression policy `core::Plugin` (`"turn_retry"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TurnRetry {
    #[serde(default = "default_max_retries")]
    pub max_model_retries: u32,
    #[serde(default = "default_cooldown_ms")]
    pub error_cooldown_ms: u64,
    #[serde(default = "default_backoff_ms")]
    pub error_backoff_ms: u64,
    #[serde(default = "default_max_backoff_ms")]
    pub max_error_backoff_ms: u64,
    #[serde(default = "default_retry_base_delay_ms")]
    pub retry_base_delay_ms: u64,
    #[serde(default = "default_retry_max_delay_ms")]
    pub retry_max_delay_ms: u64,
    #[serde(default = "default_true")]
    pub auto_retry_transient: bool,
}

impl Default for TurnRetry {
    fn default() -> Self {
        Self {
            max_model_retries: DEFAULT_MAX_MODEL_RETRIES,
            error_cooldown_ms: DEFAULT_ERROR_COOLDOWN_MS,
            error_backoff_ms: DEFAULT_ERROR_BACKOFF_MS,
            max_error_backoff_ms: DEFAULT_MAX_ERROR_BACKOFF_MS,
            retry_base_delay_ms: DEFAULT_RETRY_BASE_DELAY_MS,
            retry_max_delay_ms: DEFAULT_RETRY_MAX_DELAY_MS,
            auto_retry_transient: true,
        }
    }
}

impl TurnRetry {
    pub fn new(max_model_retries: u32) -> Self {
        Self {
            max_model_retries,
            ..Self::default()
        }
    }

    pub fn from_config_value(val: &Value) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        let Some(obj) = val.as_object() else {
            return Err(format!(
                "invalid turn_retry config: expected object or null, got {val}"
            ));
        };
        let mut clean = obj.clone();
        clean.remove("enabled");
        serde_json::from_value(Value::Object(clean))
            .map_err(|e| format!("invalid turn_retry config: {e}"))
    }

    /// Loads `[plugins.turn_retry]` from `cfg_path` (default-enabled; honors `[turn].max_model_retries`
    /// when `turn_retry.max_model_retries` is not explicitly set). Returns `Ok(None)` when
    /// `[plugins.turn_retry] enabled = false`.
    pub fn from_config_path(cfg_path: Option<&Path>) -> Result<Option<Self>, String> {
        Self::from_config_path_for_role(cfg_path, None)
    }

    pub fn from_config_path_for_role(
        cfg_path: Option<&Path>,
        role: Option<&str>,
    ) -> Result<Option<Self>, String> {
        let root: Option<serde_json::Map<String, Value>> = match cfg_path {
            Some(p) if p.exists() => Some(try_load_config(p)?),
            _ => None,
        };
        let entry = resolve_named_plugin_group(
            root.as_ref(),
            "agent",
            TURN_RETRY_NAME,
            true,
            role,
            None,
        )?;
        if !entry.enabled {
            return Ok(None);
        }
        let explicit_retries = entry
            .config
            .as_object()
            .is_some_and(|m| m.contains_key("max_model_retries"));
        let mut out = Self::from_config_value(&entry.config)?;
        if !explicit_retries {
            if let Some(p) = cfg_path {
                let turn_cfg = try_load_config_section::<TurnConfig>(p, crate::contract::PLUGIN_NAME)?;
                out.max_model_retries = turn_cfg.max_model_retries;
            }
        }
        Ok(Some(out))
    }

    pub fn compute_retry_delay(&self, attempt: u32, retry_after_ms: Option<u64>) -> Duration {
        if let Some(ms) = retry_after_ms {
            return Duration::from_millis(ms.min(self.retry_max_delay_ms));
        }
        if self.retry_base_delay_ms == 0 || self.retry_max_delay_ms == 0 {
            return Duration::ZERO;
        }
        let shift = attempt.min(10);
        let exp = self
            .retry_base_delay_ms
            .saturating_mul(1u64 << shift)
            .min(self.retry_max_delay_ms);
        Duration::from_millis(exp)
    }

    pub fn register(self, ctx: &mut Context) {
        let _ = <Self as Plugin>::register(&self, ctx);
    }
}

impl Plugin for TurnRetry {
    fn name(&self) -> &str {
        TURN_RETRY_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        use impromptu_host::ContextTurnExt;
        ctx.extensions.insert(self.clone());
        if let Some(mut obj) = ctx
            .plugin_state_get(crate::TURN_STATE_KEY)
            .and_then(|v| v.as_object().cloned())
        {
            obj.insert("max_model_retries".into(), json!(self.max_model_retries));
            ctx.plugin_state_insert(crate::TURN_STATE_KEY, Value::Object(obj));
        }
        let policy = self.clone();
        let func = annotate_contract(
            Func::on(
                "turn_retry.policy",
                [
                    TURN_START_EVENT,
                    "model.error",
                    TURN_DONE_EVENT,
                    TURN_ERROR_EVENT,
                ],
                move |inp, state| {
                    let policy = policy.clone();
                    async move {
                        let raw = state_get(&state, TURN_ERROR_GUARD_KEY).await?;
                        let mut guard = TurnErrorGuardState::from_value(raw.as_ref());
                        match inp.kind() {
                            TURN_START_EVENT => {
                                guard.model_attempts = 0;
                                guard.suppressed = false;
                                Ok(Output::default().with_plugin_state(
                                    TURN_ERROR_GUARD_KEY,
                                    &json!(guard),
                                ))
                            }
                            "model.error" => {
                                guard.model_attempts = guard.model_attempts.saturating_add(1);
                                let attempt = inp.payload()["attempt"]
                                    .as_u64()
                                    .map(|n| n as u32)
                                    .unwrap_or_else(|| guard.model_attempts.saturating_sub(1));
                                let retryable =
                                    inp.payload()["retryable"].as_bool().unwrap_or(false);
                                let should_retry = policy.auto_retry_transient
                                    && retryable
                                    && attempt < policy.max_model_retries;
                                let mut out = Output::default().with_plugin_state(
                                    TURN_ERROR_GUARD_KEY,
                                    &json!(guard),
                                );
                                if should_retry {
                                    let retry_after = inp.payload()["retry_after_ms"].as_u64();
                                    let delay = policy.compute_retry_delay(attempt, retry_after);
                                    let after_ms = (!delay.is_zero())
                                        .then(|| u64::try_from(delay.as_millis()).unwrap_or(u64::MAX));
                                    out = out.with_decision(StepDecision::retry(after_ms));
                                }
                                Ok(out)
                            }
                            TURN_DONE_EVENT => {
                                match inp.payload()["status"].as_str().unwrap_or("") {
                                    "completed" | "ok" => {
                                        guard.reset();
                                        Ok(Output::default().with_plugin_state(
                                            TURN_ERROR_GUARD_KEY,
                                            &json!(guard),
                                        ))
                                    }
                                    "error" => {
                                        let summary = summarize_turn_error(
                                            extract_turn_error_text(inp.payload()),
                                            DEFAULT_ERROR_MAX_CHARS,
                                        );
                                        guard.record_error(&summary, now_epoch_ms(), &policy);
                                        Ok(Output::default().with_plugin_state(
                                            TURN_ERROR_GUARD_KEY,
                                            &json!(guard),
                                        ))
                                    }
                                    _ => Ok(Output::default()),
                                }
                            }
                            TURN_ERROR_EVENT => {
                                if let Some(turn) = inp.payload()["turn"].as_u64() {
                                    guard.last_error_turn = Some(turn);
                                    return Ok(Output::default().with_plugin_state(
                                        TURN_ERROR_GUARD_KEY,
                                        &json!(guard),
                                    ));
                                }
                                Ok(Output::default())
                            }
                            _ => Ok(Output::default()),
                        }
                    }
                },
            ),
            "TurnRetry exponential backoff and consecutive turn error hint policy",
            &[],
            &[TURN_ERROR_GUARD_KEY],
            &[TURN_ERROR_GUARD_KEY],
            &[crate::contract::PLUGIN_NAME],
        )
        .with_meta_field("scope", json!("agent"));
        ctx.func(func);
        Ok(())
    }
}
