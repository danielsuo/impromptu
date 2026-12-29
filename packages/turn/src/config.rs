//! Turn configuration, error summarization, and `turn` plugin-state event reducer.

use crate::contract;
use crate::TurnState;
use impromptu_core::pkg::runtime::{
    lookup_config_value, parse_config_str, parse_toml_str, ConfigFormat,
};
use impromptu_core::{state_get, StateFn};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn default_config_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::config_dir)
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("impromptu/config.toml")
}

pub(crate) fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit
        .map(Path::to_path_buf)
        .or_else(|| Some(default_config_path()).filter(|p| p.exists()))
}

pub(crate) fn try_load_config<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let fmt = ConfigFormat::from_path(path);
    if fmt.is_json() {
        let val = parse_config_str(Some(fmt.as_str()), &raw)
            .map_err(|e| format!("invalid JSON5 in {}: {e}", path.display()))?;
        serde_json::from_value(val)
            .map_err(|e| format!("invalid JSON5 in {}: {e}", path.display()))
    } else {
        parse_toml_str(&raw).map_err(|e| format!("invalid TOML in {}: {e}", path.display()))
    }
}

pub(crate) fn try_load_config_section<T: DeserializeOwned + Default>(
    path: &Path,
    key: &str,
) -> Result<T, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let fmt = ConfigFormat::from_path(path);
    let root = parse_config_str(Some(fmt.as_str()), &raw).map_err(|e| {
        let label = if fmt.is_json() { "JSON5" } else { "TOML" };
        format!("invalid {label} in {}: {e}", path.display())
    })?;
    match lookup_config_value(&root, key) {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
}

pub const DEFAULT_MAX_MODEL_RETRIES: u32 = 2;
/// Default hard ceiling on model steps within a single turn (`0` disables).
pub const DEFAULT_MAX_STEPS_PER_TURN: u32 = 200;
/// Default hard ceiling on compaction rewrites within a single turn (`0` disables).
pub const DEFAULT_MAX_COMPACTIONS_PER_TURN: u32 = 3;
/// Default hard ceiling on consecutive identical tool-call batches within a single turn (`0` disables).
pub const DEFAULT_MAX_IDENTICAL_TOOL_STEPS: u32 = 4;
/// Default total wall-clock deadline in seconds for a single model response attempt (`0` disables).
pub const DEFAULT_MODEL_TIMEOUT_SECS: u64 = 300;
/// Default idle-chunk deadline in seconds for a single streaming model response (`0` disables).
pub const DEFAULT_MODEL_STREAM_IDLE_TIMEOUT_SECS: u64 = 120;
/// Hard safety ceiling on consecutive explicit `StepDecision::Retry` loops within a single step.
pub const MAX_STEP_DECISION_RETRIES: u32 = 32;
pub const DEFAULT_ERROR_MAX_CHARS: usize = 512;
/// Default IANA timezone used by the store-free `now: <UTC> (<tz>)` envelope stamp.
pub const DEFAULT_TIMEZONE: &str = "UTC";
/// Maximum accepted length (bytes/ASCII chars) of an IANA timezone name.
pub const MAX_TIMEZONE_CHARS: usize = 64;
pub const TURN_STATE_KEY: &str = "turn";
pub const TURN_CONFIG_KEY: &str = "turn.config";
pub const TURN_START_EVENT: &str = "turn.start";
pub const TURN_DONE_EVENT: &str = "turn.done";
pub const TURN_ERROR_EVENT: &str = "turn.error";

fn default_max_model_retries() -> u32 {
    DEFAULT_MAX_MODEL_RETRIES
}
fn default_max_steps_per_turn() -> u32 {
    DEFAULT_MAX_STEPS_PER_TURN
}
fn default_max_compactions_per_turn() -> u32 {
    DEFAULT_MAX_COMPACTIONS_PER_TURN
}
fn default_max_identical_tool_steps() -> u32 {
    DEFAULT_MAX_IDENTICAL_TOOL_STEPS
}
fn default_model_timeout_secs() -> u64 {
    DEFAULT_MODEL_TIMEOUT_SECS
}
fn default_model_stream_idle_timeout_secs() -> u64 {
    DEFAULT_MODEL_STREAM_IDLE_TIMEOUT_SECS
}
fn default_timezone() -> String {
    DEFAULT_TIMEZONE.to_string()
}

/// Validates an IANA timezone identifier (e.g. `UTC`, `America/Los_Angeles`, `Etc/GMT+5`),
/// rejecting empty strings, overlong names, absolute paths, and `.` / `..` traversal segments.
pub fn validate_timezone(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TIMEZONE_CHARS {
        return Err(format!(
            "invalid timezone {raw:?}: expected 1..={MAX_TIMEZONE_CHARS} ASCII characters"
        ));
    }
    if trimmed.starts_with('/') || trimmed.ends_with('/') {
        return Err(format!("invalid timezone {raw:?}: must be a relative IANA zone name"));
    }
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!("invalid timezone {raw:?}: invalid path segment {seg:?}"));
        }
        if !seg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-')) {
            return Err(format!("invalid timezone {raw:?}: unsupported character in {seg:?}"));
        }
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TurnConfig {
    #[serde(default = "default_max_model_retries")]
    pub max_model_retries: u32,
    #[serde(default = "default_max_steps_per_turn")]
    pub max_steps_per_turn: u32,
    #[serde(default = "default_max_compactions_per_turn")]
    pub max_compactions_per_turn: u32,
    #[serde(default = "default_max_identical_tool_steps")]
    pub max_identical_tool_steps: u32,
    #[serde(default = "default_model_timeout_secs")]
    pub model_timeout_secs: u64,
    #[serde(default = "default_model_stream_idle_timeout_secs")]
    pub model_stream_idle_timeout_secs: u64,
    #[serde(default = "default_timezone")]
    pub timezone: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<crate::ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_job: Option<crate::TokenJob>,
}

impl Default for TurnConfig {
    fn default() -> Self {
        Self {
            max_model_retries: DEFAULT_MAX_MODEL_RETRIES,
            max_steps_per_turn: DEFAULT_MAX_STEPS_PER_TURN,
            max_compactions_per_turn: DEFAULT_MAX_COMPACTIONS_PER_TURN,
            max_identical_tool_steps: DEFAULT_MAX_IDENTICAL_TOOL_STEPS,
            model_timeout_secs: DEFAULT_MODEL_TIMEOUT_SECS,
            model_stream_idle_timeout_secs: DEFAULT_MODEL_STREAM_IDLE_TIMEOUT_SECS,
            timezone: default_timezone(),
            effort: None,
            token_job: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct TurnConfigOverlay {
    max_model_retries: Option<u32>,
    max_steps_per_turn: Option<u32>,
    max_compactions_per_turn: Option<u32>,
    max_identical_tool_steps: Option<u32>,
    model_timeout_secs: Option<u64>,
    model_stream_idle_timeout_secs: Option<u64>,
    timezone: Option<String>,
    effort: Option<crate::ReasoningEffort>,
    token_job: Option<crate::TokenJob>,
}

impl TurnConfig {
    /// Returns the configured per-attempt total and idle-chunk streaming deadlines.
    pub const fn stream_deadline(&self) -> crate::StreamDeadline {
        crate::StreamDeadline::from_secs(
            self.model_timeout_secs,
            self.model_stream_idle_timeout_secs,
        )
    }

    /// Decodes a `plugin/hello` `config` JSON value (`Value::Null` yields [`TurnConfig::default()`];
    /// non-object or malformed values fail closed with a descriptive error).
    pub fn from_plugin_value(val: &Value) -> Result<Self, String> {
        match val {
            Value::Null => Ok(Self::default()),
            Value::Object(_) => {
                let mut cfg: Self = serde_json::from_value(val.clone())
                    .map_err(|e| format!("invalid turn plugin config: {e}"))?;
                cfg.timezone = validate_timezone(&cfg.timezone)
                    .map_err(|e| format!("invalid turn plugin config: {e}"))?;
                Ok(cfg)
            }
            other => {
                Err(format!("invalid turn plugin config: expected object or null, got {other}"))
            }
        }
    }

    /// Precedence: defaults < `[turn]` TOML < `state["turn.config"]`.
    pub fn effective_for_config_val(&self, raw: Option<&Value>) -> Result<Self, String> {
        let mut out = self.clone();
        if let Some(raw) = raw {
            let ov: TurnConfigOverlay = serde_json::from_value(raw.clone())
                .map_err(|e| format!("invalid plugin_state[\"{TURN_CONFIG_KEY}\"]: {e}"))?;
            if let Some(r) = ov.max_model_retries {
                out.max_model_retries = r;
            }
            if let Some(s) = ov.max_steps_per_turn {
                out.max_steps_per_turn = s;
            }
            if let Some(c) = ov.max_compactions_per_turn {
                out.max_compactions_per_turn = c;
            }
            if let Some(i) = ov.max_identical_tool_steps {
                out.max_identical_tool_steps = i;
            }
            if let Some(t) = ov.model_timeout_secs {
                out.model_timeout_secs = t;
            }
            if let Some(idle) = ov.model_stream_idle_timeout_secs {
                out.model_stream_idle_timeout_secs = idle;
            }
            if let Some(tz) = ov.timezone {
                out.timezone = validate_timezone(&tz)
                    .map_err(|e| format!("invalid plugin_state[\"{TURN_CONFIG_KEY}\"]: {e}"))?;
            }
            if let Some(ef) = ov.effort {
                out.effort = Some(ef);
            }
            if let Some(tj) = ov.token_job {
                out.token_job = Some(tj);
            }
        }
        out.timezone = validate_timezone(&out.timezone)?;
        Ok(out)
    }

    /// Applies host-trusted monotonic ceilings (`trusted["effort"]` ceiling and
    /// `trusted["token_job"]` fallback) onto an already-merged [`TurnConfig`].
    pub fn with_trusted_bounds(
        mut self,
        trusted: &std::collections::BTreeMap<String, Value>,
    ) -> Result<Self, String> {
        if let Some(val) = trusted.get("effort").filter(|v| !v.is_null()) {
            let raw = val
                .as_str()
                .ok_or_else(|| "invalid trusted['effort']: expected string".to_string())?;
            let ceil = crate::ReasoningEffort::parse(raw)?;
            self.effort = Some(self.effort.map_or(ceil, |cur| cur.min(ceil)));
        }
        if let Some(val) = trusted.get("token_job").filter(|v| !v.is_null()) {
            let raw = val
                .as_str()
                .ok_or_else(|| "invalid trusted['token_job']: expected string".to_string())?;
            let tj = crate::TokenJob::parse(raw)?;
            if self.token_job.is_none() {
                self.token_job = Some(tj);
            }
        }
        Ok(self)
    }

    /// Precedence: defaults < `[turn]` TOML < `plugin_state["turn.config"]`.
    pub fn effective_for_state(&self, st: &TurnState) -> Result<Self, String> {
        self.effective_for_config_val(st.plugin_state.get(TURN_CONFIG_KEY))
    }

    /// Resolve effective [`TurnConfig`] asynchronously from `Option<StateFn>` (with optional
    /// fallback to a [`TurnState`] snapshot when `state_get` returns `None`).
    pub async fn effective_for_state_fn(&self, state: &Option<StateFn>) -> Result<Self, String> {
        self.effective_for_state_fn_or(state, None).await
    }

    pub async fn effective_for_state_fn_or(
        &self,
        state: &Option<StateFn>,
        fallback: Option<&TurnState>,
    ) -> Result<Self, String> {
        let val = state_get(state, TURN_CONFIG_KEY).await?;
        let chosen =
            val.as_ref().or_else(|| fallback.and_then(|s| s.plugin_state.get(TURN_CONFIG_KEY)));
        self.effective_for_config_val(chosen)
    }
}

/// Collapse whitespace and truncate an error string at a UTF-8 char boundary in `O(max_chars)`
/// so terminal error signals carry bounded context without allocating unbounded tokens.
pub fn summarize_turn_error(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut len = 0usize;
    let limit = max_chars.saturating_add(1);
    for word in raw.split_whitespace() {
        if !out.is_empty() {
            if len >= limit {
                break;
            }
            out.push(' ');
            len += 1;
        }
        for ch in word.chars() {
            if len >= limit {
                break;
            }
            out.push(ch);
            len += 1;
        }
        if len >= limit {
            break;
        }
    }
    if len <= max_chars {
        return out;
    }
    let keep = max_chars.saturating_sub(3);
    let mut truncated: String = out.chars().take(keep).collect();
    if max_chars >= 3 {
        truncated.push_str("...");
    }
    truncated
}

pub(crate) fn extract_turn_error_text(payload: &Value) -> &str {
    ["error", "final_text", "reply", "reason"]
        .into_iter()
        .filter_map(|k| payload[k].as_str().map(str::trim).filter(|s| !s.is_empty()))
        .next()
        .unwrap_or("unknown turn error")
}

pub(crate) struct TurnErrorInfo<'a> {
    pub turn: u64,
    pub step: u64,
    pub steps: u64,
    pub summary: &'a str,
    pub consecutive_errors: u32,
    pub suppressed: bool,
    pub source: &'a str,
    pub trigger_kind: &'a str,
}

pub(crate) fn build_turn_error_payload(info: TurnErrorInfo<'_>) -> Value {
    let dto = contract::TurnErrorPayload {
        turn: info.turn,
        step: info.step,
        steps: info.steps,
        status: "error".into(),
        error: info.summary.to_string(),
        consecutive_errors: info.consecutive_errors,
        suppressed: info.suppressed,
        source: info.source.to_string(),
        trigger_kind: info.trigger_kind.to_string(),
    };
    serde_json::to_value(dto).expect("TurnErrorPayload serializes cleanly")
}

pub(crate) fn apply_turn_event_obj(
    turn_obj: &mut serde_json::Map<String, Value>,
    kind: &str,
    payload: &Value,
    max_model_retries: u32,
    state_turns: Option<u64>,
) -> bool {
    turn_obj.insert("max_model_retries".into(), json!(max_model_retries));
    match kind {
        TURN_START_EVENT => {
            turn_obj.insert("active_turn".into(), payload["turn"].clone());
            turn_obj.insert("status".into(), json!("running"));
            turn_obj.remove("park_reason");
            turn_obj.remove("waiting_on");
            if let Some(src) = payload.get("source") {
                turn_obj.insert("source".into(), src.clone());
            }
            if let Some(tk) = payload.get("trigger_kind") {
                turn_obj.insert("trigger_kind".into(), tk.clone());
            }
        }
        contract::TURN_STEER_EVENT => {
            turn_obj.insert("steered".into(), json!(true));
            if let Some(txt) = payload.get("text") {
                turn_obj.insert("last_steer".into(), txt.clone());
            }
        }
        contract::TURN_PARKED_EVENT => {
            turn_obj.insert("status".into(), json!("parked"));
            if let Some(reason) = payload["reason"].as_str().filter(|s| !s.is_empty()) {
                turn_obj.insert("park_reason".into(), json!(reason));
            } else {
                turn_obj.remove("park_reason");
            }
            if let Some(wo) = payload.get("wake_on").filter(|v| v.is_array()) {
                turn_obj.insert("waiting_on".into(), wo.clone());
            } else {
                turn_obj.remove("waiting_on");
            }
        }
        contract::TURN_RESUMED_EVENT => {
            turn_obj.insert("status".into(), json!("running"));
            turn_obj.remove("park_reason");
            turn_obj.remove("waiting_on");
        }
        TURN_DONE_EVENT => {
            turn_obj.insert("active_turn".into(), Value::Null);
            turn_obj.remove("park_reason");
            turn_obj.remove("waiting_on");
            let prev = turn_obj.get("turns_completed").and_then(|v| v.as_u64()).unwrap_or(0);
            let completed = state_turns.map_or(prev + 1, |t| t.max(prev + 1));
            turn_obj.insert("turns_completed".into(), json!(completed));
            turn_obj.insert("last_status".into(), payload["status"].clone());
            turn_obj.insert("last_steps".into(), payload["steps"].clone());
            let done_status = payload["status"].as_str().unwrap_or("");
            match done_status {
                "error" => {
                    let prev_errs =
                        turn_obj.get("consecutive_errors").and_then(|v| v.as_u64()).unwrap_or(0);
                    turn_obj.insert("status".into(), json!("error"));
                    turn_obj
                        .insert("consecutive_errors".into(), json!(prev_errs.saturating_add(1)));
                    let summary = summarize_turn_error(
                        extract_turn_error_text(payload),
                        DEFAULT_ERROR_MAX_CHARS,
                    );
                    turn_obj.insert("last_error".into(), json!(summary));
                    if let Some(sup) = payload.get("suppressed").and_then(|v| v.as_bool()) {
                        turn_obj.insert("last_error_suppressed".into(), json!(sup));
                    }
                }
                "denied" => {
                    turn_obj.insert("status".into(), json!("denied"));
                    let summary = summarize_turn_error(
                        extract_turn_error_text(payload),
                        DEFAULT_ERROR_MAX_CHARS,
                    );
                    turn_obj.insert("last_error".into(), json!(summary));
                }
                "preempted" => {
                    turn_obj.insert("status".into(), json!("preempted"));
                }
                _ => {
                    turn_obj.insert("status".into(), json!("idle"));
                    turn_obj.insert("consecutive_errors".into(), json!(0));
                    turn_obj.remove("last_error");
                    turn_obj.remove("last_error_suppressed");
                }
            }
        }
        _ => return false,
    }
    true
}
