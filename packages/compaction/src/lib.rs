//! Standalone non-native [`CompactionRuntime`] plugin supporting proactive (`step.start` /
//! `step.done`) and reactive (`model.error` retry) 2-tier compaction over `core::rpc`.

pub mod commands;
pub mod contract;
pub mod rpc {
    //! Canonical `context/compact` RPC contract types and `MethodSpec` helpers.
    pub use crate::contract::{
        compaction_host_methods, compaction_plugin_methods, methods, CompactParams, CompactResult,
        METHOD_CONTEXT_COMPACT,
    };
}
pub mod runtime;
pub mod strategies;

pub use commands::{
    compact_with_focus, context_breakdown, ContextBreakdown, ContextParams, RoleContextStats,
};
pub use contract::{
    CompactionEventResult, StatePatch, TurnState, MAX_CHECKPOINT_SUMMARY_BYTES,
    MAX_COMPACTED_HEAD_BYTES,
};
pub use runtime::{
    plugin_builder, run_plugin_io, run_stdio_plugin, BackgroundJobStatus, BranchProgressState,
    CompactionRuntime,
};
pub use strategies::{
    align_cut_backward, benchmark_compaction_strategies, capture_prefix_snapshot,
    compact_slice_with_strategy, compact_slice_with_strategy_and_pinned, default_benchmark_cases,
    summarize_prefix_snapshot, tool_pairing_is_valid, CompactionBenchmarkCase,
    CompactionBenchmarkReport, CompactionCheckpointPayload, CompactionStrategy, PrefixSnapshot,
    PrefixSnapshotRequest, StrategyAverageMetrics, StrategyBenchmarkMetrics,
};

pub(crate) use impromptu_core::redact::redact_secrets;
use impromptu_core::pkg::runtime::{match_role_entry, opt_trimmed, parse_config_str, ConfigFormat};
use impromptu_core::redact::redact_json;
use crate::contract::TurnState as State;
use impromptu_core::agent::Message;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{hash_map::DefaultHasher, BTreeMap, BTreeSet};
use std::fs::{create_dir_all, File, OpenOptions};
use std::hash::Hasher;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn load_config_json(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), &raw).map_err(|err| {
        for prefix in ["invalid TOML: ", "invalid JSON5: "] {
            if let Some(rest) = err.strip_prefix(prefix) {
                let kind = prefix.trim_end_matches(": ");
                return format!("{kind} in {}: {rest}", path.display());
            }
        }
        if err == "config root must be a table/object" {
            return format!("config root in {} must be a table/object", path.display());
        }
        format!("{}: {err}", path.display())
    })
}

pub const DEFAULT_COMPACT_TOKENS: usize = 512_000;
pub const DEFAULT_BACKGROUND_THRESHOLD_RATIO: f64 = 0.70;
pub const DEFAULT_BLOCKING_THRESHOLD_RATIO: f64 = 0.88;
pub const MIN_BACKGROUND_THRESHOLD_RATIO: f64 = 0.10;
pub const MAX_BACKGROUND_THRESHOLD_RATIO: f64 = 0.95;
pub const COMPACTION_STATE_KEY: &str = "compaction";
pub const COMPACTION_CONFIG_KEY: &str = "compaction.config";
pub const COMPACTION_LAST_KEY: &str = "compaction.last";
pub const COMPACTION_ROTATION_KEY: &str = "compaction.rotation";
pub const COMPACTION_DONE_EVENT: &str = contract::EVENT_COMPACTION_DONE;
pub const COMPACTION_LIMIT_REACHED_EVENT: &str = contract::EVENT_COMPACTION_LIMIT_REACHED;
pub(crate) const DEFAULT_MODEL_KEY: &str = "default";
const MAX_LEARNED_MODEL_CAPS: usize = 32;
const MARKER: &str = "[Compacted history]";
pub const CTX_ERRS: &[&str] = &[
    "exceeds the maximum number of tokens",
    "prompt is too long",
    "context_length_exceeded",
    "maximum context length",
    "request payload size exceeds",
    "too many tokens",
];

pub fn is_context_overflow_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    CTX_ERRS.iter().any(|p| lower.contains(p))
}

fn default_background_threshold_ratio() -> f64 {
    DEFAULT_BACKGROUND_THRESHOLD_RATIO
}

fn default_blocking_threshold_ratio() -> f64 {
    DEFAULT_BLOCKING_THRESHOLD_RATIO
}

fn is_default_background_threshold_ratio(v: &f64) -> bool {
    (*v - DEFAULT_BACKGROUND_THRESHOLD_RATIO).abs() <= f64::EPSILON
}

fn is_default_blocking_threshold_ratio(v: &f64) -> bool {
    (*v - DEFAULT_BLOCKING_THRESHOLD_RATIO).abs() <= f64::EPSILON
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TwoTierThresholds {
    pub background_tokens: u32,
    pub blocking_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CompactionConfig {
    pub model: Option<String>,
    #[schemars(range(min = 1))]
    pub threshold_tokens: Option<usize>,
    #[serde(
        default = "default_background_threshold_ratio",
        skip_serializing_if = "is_default_background_threshold_ratio"
    )]
    #[schemars(range(min = 0.10, max = 0.95))]
    pub background_threshold_ratio: f64,
    #[serde(
        default = "default_blocking_threshold_ratio",
        skip_serializing_if = "is_default_blocking_threshold_ratio"
    )]
    #[schemars(range(min = 0.11, max = 1.0))]
    pub blocking_threshold_ratio: f64,
    /// Per-role threshold overrides (`role -> tokens`, each `>= 1`), typically set under
    /// `[plugins.compaction.role_thresholds]`. Overrides global `threshold_tokens` for the
    /// agent's trusted `role` while explicit CLI `--context-tokens` wins.
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, std::num::NonZeroUsize>")]
    pub role_thresholds: BTreeMap<String, usize>,
    #[schemars(range(min = 1))]
    pub compaction_limit: Option<usize>,
    pub strategy: CompactionStrategy,
    pub local_history_path: Option<PathBuf>,
    pub write_segments: bool,
    pub directive_tools: Vec<String>,
    pub directive_skip_substrings: Vec<String>,
    pub spawn_depth: u64,
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            model: None,
            threshold_tokens: None,
            background_threshold_ratio: DEFAULT_BACKGROUND_THRESHOLD_RATIO,
            blocking_threshold_ratio: DEFAULT_BLOCKING_THRESHOLD_RATIO,
            role_thresholds: BTreeMap::new(),
            compaction_limit: None,
            strategy: CompactionStrategy::default(),
            local_history_path: None,
            write_segments: false,
            directive_tools: Vec::new(),
            directive_skip_substrings: Vec::new(),
            spawn_depth: 0,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct CompactionConfigOverlay {
    model: Option<String>,
    threshold_tokens: Option<usize>,
    background_threshold_ratio: Option<f64>,
    blocking_threshold_ratio: Option<f64>,
    role_thresholds: Option<BTreeMap<String, usize>>,
    compaction_limit: Option<usize>,
    strategy: Option<CompactionStrategy>,
    local_history_path: Option<PathBuf>,
    write_segments: Option<bool>,
    directive_tools: Option<Vec<String>>,
    directive_skip_substrings: Option<Vec<String>>,
    spawn_depth: Option<u64>,
}

fn validate_role_thresholds(map: &BTreeMap<String, usize>) -> Result<(), String> {
    let mut seen_ci = BTreeSet::new();
    for (role, &tokens) in map {
        let trimmed = role.trim();
        if trimmed.is_empty() || trimmed != role {
            return Err(format!(
                "invalid compaction plugin config: role_thresholds key {role:?} must be non-empty and trimmed"
            ));
        }
        if tokens == 0 {
            return Err(format!(
                "invalid compaction plugin config: role_thresholds.{trimmed} must be >= 1"
            ));
        }
        if !seen_ci.insert(trimmed.to_ascii_lowercase()) {
            return Err(format!(
                "invalid compaction plugin config: duplicate role_thresholds entry for '{trimmed}'"
            ));
        }
    }
    Ok(())
}

impl CompactionConfig {
    pub fn validate_ratios(&self) -> Result<(), String> {
        if !self.background_threshold_ratio.is_finite()
            || !(MIN_BACKGROUND_THRESHOLD_RATIO..=MAX_BACKGROUND_THRESHOLD_RATIO)
                .contains(&self.background_threshold_ratio)
        {
            return Err(format!(
                "invalid compaction plugin config: background_threshold_ratio ({}) must be in {MIN_BACKGROUND_THRESHOLD_RATIO}..={MAX_BACKGROUND_THRESHOLD_RATIO}",
                self.background_threshold_ratio
            ));
        }
        if !self.blocking_threshold_ratio.is_finite()
            || !(MIN_BACKGROUND_THRESHOLD_RATIO..=1.0).contains(&self.blocking_threshold_ratio)
        {
            return Err(format!(
                "invalid compaction plugin config: blocking_threshold_ratio ({}) must be in {MIN_BACKGROUND_THRESHOLD_RATIO}..=1.0",
                self.blocking_threshold_ratio
            ));
        }
        if self.background_threshold_ratio >= self.blocking_threshold_ratio {
            return Err(format!(
                "invalid compaction plugin config: background_threshold_ratio ({}) must be strictly < blocking_threshold_ratio ({})",
                self.background_threshold_ratio, self.blocking_threshold_ratio
            ));
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.threshold_tokens == Some(0) {
            return Err(
                "invalid compaction plugin config: threshold_tokens must be >= 1".into(),
            );
        }
        if self.compaction_limit == Some(0) {
            return Err(
                "invalid compaction plugin config: compaction_limit must be >= 1".into(),
            );
        }
        self.validate_ratios()?;
        validate_role_thresholds(&self.role_thresholds)
    }

    /// Resolves the two-tier (`background_tokens`, `blocking_tokens`) compaction thresholds from
    /// `effective_blocking_tokens` and optional `context_window`.
    pub fn resolve_two_tier_thresholds(
        &self,
        effective_blocking_tokens: u32,
        context_window: Option<u64>,
    ) -> TwoTierThresholds {
        let blocking_tokens = if self.threshold_tokens.is_none() {
            if let Some(w) = context_window.filter(|&w| w > 0) {
                ((w as f64 * self.blocking_threshold_ratio).floor() as u64)
                    .clamp(1, u32::MAX as u64) as u32
            } else {
                effective_blocking_tokens
            }
        } else {
            effective_blocking_tokens
        };
        if blocking_tokens <= 1 {
            return TwoTierThresholds {
                background_tokens: blocking_tokens,
                blocking_tokens,
            };
        }
        let background_tokens = if self.threshold_tokens.is_none() {
            if let Some(w) = context_window.filter(|&w| w > 0) {
                ((w as f64 * self.background_threshold_ratio).floor() as u64)
                    .clamp(1, u64::from(blocking_tokens - 1)) as u32
            } else {
                let ratio = self.background_threshold_ratio / self.blocking_threshold_ratio;
                ((f64::from(blocking_tokens) * ratio).floor() as u32)
                    .clamp(1, blocking_tokens - 1)
            }
        } else {
            let ratio = self.background_threshold_ratio / self.blocking_threshold_ratio;
            ((f64::from(blocking_tokens) * ratio).floor() as u32)
                .clamp(1, blocking_tokens - 1)
        };
        TwoTierThresholds {
            background_tokens,
            blocking_tokens,
        }
    }

    /// Decodes a `plugin/hello` `config` JSON value (`Value::Null` yields
    /// [`CompactionConfig::default()`]; non-object, unknown keys, `Some(0)` positive-bounded
    /// fields, or malformed values fail closed).
    pub fn from_plugin_value(val: &Value) -> Result<Self, String> {
        match val {
            Value::Null => Ok(Self::default()),
            Value::Object(_) => {
                let cfg: Self = serde_json::from_value(val.clone())
                    .map_err(|e| format!("invalid compaction plugin config: {e}"))?;
                cfg.validate()?;
                Ok(cfg)
            }
            other => Err(format!(
                "invalid compaction plugin config: expected object or null, got {other}"
            )),
        }
    }

    /// Loads `[compaction]` overlaid with `[plugins.compaction]` (including
    /// `[plugins.compaction.role_thresholds]`) from `cfg_path`, failing closed on malformed fields.
    pub fn load_from_config_path(cfg_path: &Path) -> Result<Self, String> {
        let root_val = load_config_json(cfg_path)?;
        let root = root_val.as_object();
        for (label, section) in [
            ("[compaction]", root.and_then(|r| r.get(contract::PLUGIN_NAME))),
            (
                "[plugins.compaction]",
                root.and_then(|r| r.get("plugins"))
                    .and_then(Value::as_object)
                    .and_then(|p| p.get(contract::PLUGIN_NAME)),
            ),
        ] {
            if let Some(sec) = section {
                let obj = sec
                    .as_object()
                    .ok_or_else(|| format!("invalid {label}: expected table"))?;
                if obj.get("enabled").is_some_and(|v| !v.is_boolean()) {
                    return Err(format!("invalid {label}: `enabled` must be a boolean"));
                }
            }
        }
        let mut merged = root
            .and_then(|r| r.get(contract::PLUGIN_NAME))
            .cloned()
            .unwrap_or(Value::Null);
        impromptu_core::plugin::merge_scoped_plugin_config_stripping_enabled(
            &mut merged,
            root,
            "agent",
            contract::PLUGIN_NAME,
            None,
            None,
        );
        Self::from_plugin_value(&merged)
            .map_err(|e| format!("invalid [{}]: {e}", contract::PLUGIN_NAME))
    }

    fn role_threshold(&self, trusted_role: Option<&str>) -> Option<usize> {
        match_role_entry(&self.role_thresholds, trusted_role).copied()
    }

    /// Precedence: defaults < `[compaction]`/`[plugins.compaction]` `threshold_tokens`
    /// < `role_thresholds[trusted_role]` < `model_hint` (explicit CLI `--context-tokens`)
    /// < `compaction.config`.
    pub fn effective_for_state(&self, st: &State) -> Result<Self, String> {
        self.effective_for_state_with_role(st, None)
    }

    /// Like [`Self::effective_for_state`], resolving `role_thresholds` for `trusted_role`
    /// (delivered from trusted host handshake/wiring, never from untrusted turn payloads).
    pub fn effective_for_state_with_role(
        &self,
        st: &State,
        trusted_role: Option<&str>,
    ) -> Result<Self, String> {
        let mut out = self.clone();
        let ov = match st.plugin_state.get(COMPACTION_CONFIG_KEY) {
            Some(raw) => Some(
                serde_json::from_value::<CompactionConfigOverlay>(raw.clone()).map_err(|e| {
                    format!("invalid plugin_state[\"{COMPACTION_CONFIG_KEY}\"]: {e}")
                })?,
            ),
            None => None,
        };
        if let Some(rt) = ov.as_ref().and_then(|o| o.role_thresholds.as_ref()) {
            validate_role_thresholds(rt)?;
            out.role_thresholds = rt.clone();
        } else if !out.role_thresholds.is_empty() {
            validate_role_thresholds(&out.role_thresholds)?;
        }
        if let Some(role_toks) = out.role_threshold(trusted_role) {
            out.threshold_tokens = Some(role_toks);
        }
        if let Some(hint) = st.plugin_state.get("model_hint") {
            if let Some(m) = opt_trimmed(hint["model"].as_str()) {
                out.model = Some(m);
            }
            if let Some(toks) = hint["context_tokens"].as_u64() {
                out.threshold_tokens = Some(toks as usize);
            }
        }
        if let Some(ov) = ov {
            if ov.model.is_some() {
                out.model = ov.model;
            }
            if ov.threshold_tokens.is_some() {
                out.threshold_tokens = ov.threshold_tokens;
            }
            if let Some(bg) = ov.background_threshold_ratio {
                out.background_threshold_ratio = bg;
            }
            if let Some(blk) = ov.blocking_threshold_ratio {
                out.blocking_threshold_ratio = blk;
            }
            if ov.compaction_limit.is_some() {
                out.compaction_limit = ov.compaction_limit;
            }
            if let Some(strat) = ov.strategy {
                out.strategy = strat;
            }
            if ov.local_history_path.is_some() {
                out.local_history_path = ov.local_history_path;
            }
            if let Some(ws) = ov.write_segments {
                out.write_segments = ws;
            }
            if let Some(dt) = ov.directive_tools {
                out.directive_tools = dt;
            }
            if let Some(ds) = ov.directive_skip_substrings {
                out.directive_skip_substrings = ds;
            }
            if let Some(sd) = ov.spawn_depth {
                out.spawn_depth = sd;
            }
        }
        if out.spawn_depth == 0 {
            out.spawn_depth = st
                .plugin_state
                .get("compaction.spawn_depth")
                .and_then(Value::as_u64)
                .or_else(|| {
                    std::env::var("IMP_SPAWN_DEPTH")
                        .ok()
                        .and_then(|s| s.trim().parse::<u64>().ok())
                })
                .unwrap_or(0);
        }
        out.validate_ratios()?;
        Ok(out)
    }
}

fn json_string_field_len(key_len: usize, val: &str) -> usize {
    // `,` + `"<key>":` + JSON-encoded string value (including quotes).
    let encoded = serde_json::to_vec(val).map_or(val.len() + 2, |v| v.len());
    key_len + 4 + encoded
}

/// Estimates prompt-contributing serialized bytes for `msgs`.
///
/// Excludes opaque `signature` blobs (never tokenized as prompt text) and unsigned `thought`
/// traces (local reasoning only; providers that replay thinking blocks attach a message-level
/// `signature`). For messages without `signature` or `thought`, this equals `serde_json::to_vec`.
pub(crate) fn msgs_bytes(msgs: &[Message]) -> usize {
    msgs.iter()
        .filter_map(|m| {
            let raw = serde_json::to_vec(m).ok()?.len();
            let sig_bytes = m
                .signature
                .as_deref()
                .map_or(0, |s| json_string_field_len("signature".len(), s))
                + m.calls
                    .iter()
                    .filter_map(|c| c.signature.as_deref())
                    .map(|s| json_string_field_len("signature".len(), s))
                    .sum::<usize>();
            let thought_bytes = if m.signature.is_none() && !m.thought.is_empty() {
                json_string_field_len("thought".len(), &m.thought)
            } else {
                0
            };
            Some(raw.saturating_sub(sig_bytes.saturating_add(thought_bytes)))
        })
        .sum()
}

/// In-memory provider `tokens_in` anchor captured during `state = "meta"` `step.done` callbacks
/// (kept out of [`contract::CompactionPluginState`] to preserve its `deny_unknown_fields` wire
/// schema across rollbacks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MetaAnchor {
    pub tokens: u64,
    pub message_count: usize,
    pub approx_bytes: usize,
    pub compaction_count: usize,
    pub turns: u64,
    pub model: String,
}
fn msgs_hash(sys: &str, msgs: &[Message]) -> u64 {
    let mut h = DefaultHasher::new();
    serde_json::to_vec(&(sys, msgs)).into_iter().for_each(|v| h.write(&v));
    h.finish()
}
pub(crate) fn tok(b: usize) -> u32 {
    (b / 4).min(u32::MAX as usize) as u32
}
pub(crate) fn clip(s: &str, max: usize) -> &str {
    &s[..s.floor_char_boundary(max)]
}
pub(crate) fn sys_text(sys_msgs: &[Message], fallback_sys: &str) -> String {
    if sys_msgs.is_empty() {
        return fallback_sys.trim().to_string();
    }
    sys_msgs
        .iter()
        .filter_map(|m| (!m.content.trim().is_empty()).then_some(&*m.content))
        .collect::<Vec<_>>()
        .join("\n")
}
pub(crate) fn fixed_floor_bytes(sys: &str, tools: &[Value]) -> usize {
    sys.len() + serde_json::to_string(tools).map_or(0, |s| s.len().saturating_sub(2))
}
pub(crate) fn fixed_floor_tokens(sys: &str, tools: &[Value]) -> u32 {
    tok(fixed_floor_bytes(sys, tools))
}
pub(crate) fn threshold_for(cfg: &CompactionConfig, sys: &str, tools: &[Value]) -> u32 {
    let fl = fixed_floor_tokens(sys, tools);
    let c = cfg.threshold_tokens.unwrap_or(DEFAULT_COMPACT_TOKENS).min(u32::MAX as usize) as u32;
    if c == 0 || fl == 0 {
        c
    } else {
        c.max(fl.saturating_add(c.min(20_000)))
    }
}
pub(crate) fn resolve_model_key(
    cfg: &CompactionConfig,
    payload: &Value,
    meta_model: Option<&str>,
    hook: &HookState,
) -> String {
    opt_trimmed(payload.get("model").and_then(Value::as_str))
        .or_else(|| opt_trimmed(cfg.model.as_deref()))
        .or_else(|| opt_trimmed(meta_model))
        .or_else(|| opt_trimmed(hook.last_model.as_deref()))
        .unwrap_or_else(|| DEFAULT_MODEL_KEY.to_string())
}

/// Scales a model's `context_window` (`0.55 × window`) into a safe proactive compaction ceiling so
/// smaller-context models never exceed their context window on the `512_000` default threshold.
pub(crate) fn context_window_cap_tokens(window: u64) -> Option<u32> {
    if window == 0 {
        return None;
    }
    Some(((u128::from(window) * 11) / 20).clamp(1, u128::from(u32::MAX)) as u32)
}

pub(crate) fn resolve_model_context_window(
    st: &State,
    payload: &Value,
    model_key: &str,
) -> Option<u64> {
    if let Some(w) = payload
        .get("context_window")
        .and_then(Value::as_u64)
        .filter(|&w| w > 0)
    {
        return Some(w);
    }
    if let Some(w) = st
        .plugin_state
        .get("model_hint")
        .and_then(|h| h.get("context_window"))
        .and_then(Value::as_u64)
        .filter(|&w| w > 0)
    {
        return Some(w);
    }
    st.plugin_state.get("models.active").and_then(|active| {
        let active_model = opt_trimmed(active.get("model").and_then(Value::as_str));
        let matches = model_key == DEFAULT_MODEL_KEY
            || active_model.as_deref() == Some(model_key)
            || active_model.is_none();
        if !matches {
            return None;
        }
        active.get("context_tokens").and_then(Value::as_u64).filter(|&w| w > 0)
    })
}

pub(crate) fn clamp_threshold_for_model_and_window(
    base_t: u32,
    floor_tok: u32,
    hook: &HookState,
    model_key: &str,
    context_window: Option<u64>,
) -> u32 {
    if base_t == 0 {
        return 0;
    }
    let learned_cap = hook.learned_model_caps.get(model_key).copied().filter(|&c| c > 0);
    let window_cap = context_window.and_then(context_window_cap_tokens);
    let cap = match (learned_cap, window_cap) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return base_t,
    };
    let effective_cap = if floor_tok > 0 && cap <= floor_tok {
        floor_tok.saturating_add(32)
    } else {
        cap
    };
    base_t.min(effective_cap)
}

fn resolve_pinned_prefix(hook: &HookState, sys: &str, ns: &[Message], base_t: u32) -> usize {
    if hook.compaction_count == 0 {
        return 0;
    }
    let Some((l, h)) = hook.prefix_anchor else {
        return 0;
    };
    if l <= 1 || l > ns.len() || msgs_hash(sys, &ns[..l]) != h {
        return 0;
    }
    let prefix_tok = tok(sys.len() + msgs_bytes(&ns[..l]));
    if base_t > 0 && prefix_tok < (base_t / 5).max(1) {
        return 0;
    }
    l
}

fn parse_leading_u32(s: &str) -> Option<u32> {
    let trimmed = s.trim_start_matches([' ', ':', '(']);
    let mut digits = String::new();
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if ch == ',' && !digits.is_empty() {
            continue;
        } else {
            break;
        }
    }
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u32>().ok().filter(|&n| n >= 64)
}

fn parse_trailing_u32(s: &str) -> Option<u32> {
    let trimmed = s.trim_end_matches([' ', '(']);
    let start = trimmed
        .rfind(|ch: char| !ch.is_ascii_digit() && ch != ',')
        .map_or(0, |i| i + 1);
    let digits: String = trimmed[start..].chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u32>().ok().filter(|&n| n >= 64)
}

/// Extracts `(optional_observed_tokens, max_limit_tokens)` from standard provider overflow errors
/// (e.g. `"210000 tokens > 200000 maximum"`, `"maximum context length is 128000 tokens"`,
/// `"input token count (1050000) exceeds the maximum number of tokens allowed (1048576)"`).
fn parse_overflow_limit_tokens(err: &str) -> Option<(Option<u32>, u32)> {
    let lower = err.to_ascii_lowercase();
    if let Some((lhs, rhs)) = lower.split_once("tokens >") {
        if let Some(limit) = parse_leading_u32(rhs) {
            if rhs.contains("max") {
                return Some((parse_trailing_u32(lhs), limit));
            }
        }
    }
    if let Some((_, rhs)) = lower.split_once("maximum context length is") {
        if let Some(limit) = parse_leading_u32(rhs) {
            let obs = lower
                .split_once("resulted in")
                .and_then(|(_, r)| parse_leading_u32(r));
            return Some((obs, limit));
        }
    }
    if let Some((lhs, rhs)) = lower.split_once("exceeds the maximum number of tokens") {
        let after = rhs.trim_start();
        let after = after.strip_prefix("allowed").unwrap_or(after);
        if let Some(limit) = parse_leading_u32(after) {
            let obs = lhs.trim_end().strip_suffix(')').and_then(parse_trailing_u32);
            return Some((obs, limit));
        }
    }
    None
}

pub(crate) fn compute_learned_model_cap(err: &str, eff_tok: u32, floor_tok: u32) -> u32 {
    let observed_cap = ((u64::from(eff_tok) * 4) / 5)
        .min(u64::from(eff_tok.saturating_sub(1)))
        .max(1) as u32;
    let mut cap = if let Some((obs_opt, limit)) = parse_overflow_limit_tokens(err) {
        let est_limit = match obs_opt.filter(|&obs| obs > limit) {
            Some(obs) => ((u64::from(eff_tok) * u64::from(limit)) / u64::from(obs))
                .min(u64::from(limit))
                .max(1) as u32,
            None => limit,
        };
        let limit_cap = ((u64::from(est_limit) * 17) / 20).max(1) as u32;
        observed_cap.min(limit_cap)
    } else {
        observed_cap
    };
    if floor_tok > 0 {
        let min_viable = floor_tok.saturating_add((floor_tok / 8).max(32));
        if cap < min_viable && eff_tok > min_viable {
            cap = min_viable;
        } else if cap <= floor_tok && eff_tok > floor_tok {
            cap = floor_tok
                .saturating_add((eff_tok - floor_tok) / 2)
                .max(floor_tok.saturating_add(1))
                .min(eff_tok.saturating_sub(1))
                .max(1);
        }
    }
    cap.max(1)
}

fn record_learned_model_cap(hook: &mut HookState, model_key: &str, cap: u32) {
    if let Some(existing) = hook.learned_model_caps.get_mut(model_key) {
        *existing = (*existing).min(cap.max(1));
        return;
    }
    while hook.learned_model_caps.len() >= MAX_LEARNED_MODEL_CAPS {
        let Some(evict) = hook.learned_model_caps.keys().next().cloned() else {
            break;
        };
        hook.learned_model_caps.remove(&evict);
    }
    hook.learned_model_caps.insert(model_key.to_string(), cap.max(1));
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArchivedSegmentRef {
    pub path: PathBuf,
    pub line: usize,
    pub ts: u64,
    pub messages: usize,
}

fn count_existing_lines(f: &mut File) -> std::io::Result<(usize, bool)> {
    f.seek(SeekFrom::Start(0))?;
    let mut buf = [0u8; 8192];
    let mut newlines = 0usize;
    let mut last_byte = None;
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                newlines =
                    newlines.saturating_add(buf[..n].iter().filter(|&&b| b == b'\n').count());
                last_byte = Some(buf[n - 1]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let needs_leading_nl = last_byte.is_some_and(|b| b != b'\n');
    Ok((newlines, needs_leading_nl))
}

fn archive_segment(
    cfg: &CompactionConfig,
    sys_len: usize,
    seg: &[Message],
    turns_after: usize,
    emerg: bool,
    spawn_depth: u64,
) -> Option<ArchivedSegmentRef> {
    let p = cfg.local_history_path.as_ref()?;
    let ext = if spawn_depth > 0 {
        format!("d{spawn_depth}.segments.jsonl")
    } else {
        "segments.jsonl".into()
    };
    let sp = p.with_extension(ext);
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (rsn, mdl) = (
        if emerg { "400_compact" } else { "proactive" },
        cfg.model.as_deref().unwrap_or("default"),
    );
    let row = redact_json(
        &json!({"ts": ts, "reason": rsn, "model": mdl, "sys_bytes": sys_len, "turns_after": turns_after, "messages": seg}),
    );
    let mut row_bytes = serde_json::to_vec(&row).ok()?;
    row_bytes.push(b'\n');
    if let Some(parent) = sp.parent().filter(|d| !d.as_os_str().is_empty()) {
        create_dir_all(parent).ok()?;
    }
    let mut f = OpenOptions::new().read(true).create(true).append(true).open(&sp).ok()?;
    let (newlines, needs_leading_nl) = count_existing_lines(&mut f).ok()?;
    if needs_leading_nl {
        row_bytes.insert(0, b'\n');
    }
    f.write_all(&row_bytes).ok()?;
    f.flush().ok()?;
    let line = newlines.saturating_add(1).saturating_add(usize::from(needs_leading_nl));
    Some(ArchivedSegmentRef { path: sp, line, ts, messages: seg.len() })
}

pub fn compact_slice(
    sys_len: usize,
    msgs: &[Message],
    eff_tok: u32,
    thresh: u32,
    emerg: bool,
    cfg: &CompactionConfig,
) -> (Vec<Message>, u32, u32) {
    let (out, freed, after, _) =
        compact_slice_with_strategy(sys_len, msgs, eff_tok, thresh, emerg, cfg, 0);
    (out, freed, after)
}

pub(crate) struct FocusCompactReq<'a> {
    pub sys_len: usize,
    pub msgs: &'a [Message],
    pub eff_tok: u32,
    pub thresh: u32,
    pub emerg: bool,
    pub cfg: &'a CompactionConfig,
    pub focus: Option<&'a str>,
    pub pinned_prefix: usize,
}

pub(crate) fn compact_slice_with_focus_and_pinned(
    req: FocusCompactReq<'_>,
) -> (Vec<Message>, Vec<Message>, u32, u32, usize) {
    let FocusCompactReq {
        sys_len,
        msgs,
        eff_tok,
        thresh,
        emerg,
        cfg,
        focus,
        pinned_prefix,
    } = req;
    let pctx = strategies::PrefixTryCtx {
        sys_len,
        msgs,
        eff_tok,
        thresh,
        emerg,
        cfg,
        focus,
    };
    strategies::compact_prefix_preserving_with_focus(&pctx, pinned_prefix)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactionDoneSignal {
    pub compaction_count: usize,
    pub freed_tokens: u32,
    pub est_tokens_after: u32,
    pub messages_before: usize,
    pub messages_after: usize,
    pub reason: String,
    pub strategy: CompactionStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RotationSignal {
    pub compaction_count: usize,
    pub compaction_limit: usize,
    pub reason: String,
    pub est_tokens_after: u32,
}

pub(crate) type HookState = contract::CompactionPluginState;

impl HookState {
    pub(crate) fn from_state(st: &State) -> Self {
        let Some(v) = st.plugin_state.get(COMPACTION_STATE_KEY) else {
            return Self::default();
        };
        let anchor = v["anchor"].as_array().and_then(|a| {
            Some((a.first()?.as_u64()?, a.get(1)?.as_u64()? as usize, a.get(2)?.as_u64()?))
        });
        let prefix_anchor = v["prefix_anchor"]
            .as_array()
            .and_then(|a| Some((a.first()?.as_u64()? as usize, a.get(1)?.as_u64()?)));
        let learned_model_caps = v["learned_model_caps"]
            .as_object()
            .map(|obj| {
                obj.iter()
                    .filter_map(|(k, val)| {
                        let key = opt_trimmed(Some(k.as_str()))?;
                        let cap = val.as_u64()?.min(u32::MAX as u64) as u32;
                        (cap > 0).then_some((key, cap))
                    })
                    .take(MAX_LEARNED_MODEL_CAPS)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            anchor,
            prefix_anchor,
            cooldown: v["cooldown"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32,
            awaiting_reply: v["awaiting_reply"].as_bool().unwrap_or(false),
            last_thresh: v["last_thresh"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32,
            compaction_count: v["compaction_count"].as_u64().unwrap_or(0) as usize,
            limit_reached: v["limit_reached"].as_bool().unwrap_or(false),
            emitted_done_count: v["emitted_done_count"].as_u64().unwrap_or(0) as usize,
            emitted_limit_count: v["emitted_limit_count"].as_u64().unwrap_or(0) as usize,
            last_model: opt_trimmed(v["last_model"].as_str()),
            learned_model_caps,
        }
    }
    pub(crate) fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("CompactionPluginState serializes cleanly")
    }
}
pub(crate) fn bump(cd: &mut u32, floor: u32, thresh: u32) {
    *cd = (*cd).max(floor.saturating_add((thresh / 10).clamp(16, 32_768)));
}
pub(crate) fn state_patch_out(
    st: &State,
    prev: &HookState,
    next: &HookState,
    replace_messages: Option<Vec<Message>>,
    done: Option<CompactionDoneSignal>,
    rotation: Option<RotationSignal>,
) -> Option<StatePatch> {
    let state_changed = next != prev
        || (*next != HookState::default() && !st.plugin_state.contains_key(COMPACTION_STATE_KEY));
    if replace_messages.is_none() && !state_changed && done.is_none() && rotation.is_none() {
        return None;
    }
    let mut plugin_state_patch = BTreeMap::new();
    if state_changed {
        plugin_state_patch.insert(COMPACTION_STATE_KEY.into(), next.to_value());
    }
    if let Some(sig) = done.filter(|d| d.freed_tokens > 0) {
        plugin_state_patch.insert(COMPACTION_LAST_KEY.into(), json!(sig));
    }
    if let Some(sig) = rotation {
        plugin_state_patch.insert(COMPACTION_ROTATION_KEY.into(), json!(sig));
    }
    Some(StatePatch { replace_messages, plugin_state_patch, ..Default::default() })
}

pub(crate) struct CompactionOutcome<'a> {
    pub reason: &'a str,
    pub freed_tokens: u32,
    pub est_tokens_after: u32,
    pub messages_before: usize,
    pub messages_after: usize,
    pub model: Option<String>,
}

pub(crate) fn record_compaction_outcome(
    hook: &mut HookState,
    cfg: &CompactionConfig,
    out: CompactionOutcome<'_>,
) -> (Option<CompactionDoneSignal>, Option<RotationSignal>) {
    hook.compaction_count = hook.compaction_count.saturating_add(1);
    let done = if out.freed_tokens > 0 {
        Some(CompactionDoneSignal {
            compaction_count: hook.compaction_count,
            freed_tokens: out.freed_tokens,
            est_tokens_after: out.est_tokens_after,
            messages_before: out.messages_before,
            messages_after: out.messages_after,
            reason: out.reason.to_string(),
            strategy: cfg.strategy,
            model: out.model.filter(|m| m != DEFAULT_MODEL_KEY),
        })
    } else {
        // Explicit `compaction.done` contract: emit strictly when `freed_tokens > 0`.
        hook.emitted_done_count = hook.compaction_count;
        None
    };
    let rotation = cfg
        .compaction_limit
        .filter(|&l| l > 0 && hook.compaction_count >= l)
        .map(|limit| {
            hook.limit_reached = true;
            RotationSignal {
                compaction_count: hook.compaction_count,
                compaction_limit: limit,
                reason: out.reason.to_string(),
                est_tokens_after: out.est_tokens_after,
            }
        });
    (done, rotation)
}

pub fn handle_step_start(
    base_cfg: &CompactionConfig,
    payload: &Value,
    st: &State,
) -> Result<Option<StatePatch>, String> {
    handle_step_start_for_role(base_cfg, payload, st, None)
}

pub fn handle_step_start_for_role(
    base_cfg: &CompactionConfig,
    payload: &Value,
    st: &State,
    trusted_role: Option<&str>,
) -> Result<Option<StatePatch>, String> {
    handle_step_start_with_meta_anchor(base_cfg, payload, st, trusted_role, None)
}

pub(crate) fn handle_step_start_with_meta_anchor(
    base_cfg: &CompactionConfig,
    payload: &Value,
    st: &State,
    trusted_role: Option<&str>,
    meta_anchor: Option<&MetaAnchor>,
) -> Result<Option<StatePatch>, String> {
    let cfg = base_cfg.effective_for_state_with_role(st, trusted_role)?;
    let prev = HookState::from_state(st);
    let mut hook = prev.clone();
    let sys_n = st.messages.iter().take_while(|m| m.role == "system").count();
    let sys = sys_text(&st.messages[..sys_n], &st.system_prompt);
    let ns = &st.messages[sys_n..];
    let model_key = resolve_model_key(&cfg, payload, None, &hook);
    if model_key != DEFAULT_MODEL_KEY {
        hook.last_model = Some(model_key.clone());
    }
    let floor_bytes = fixed_floor_bytes(&sys, &st.tool_specs);
    let floor_tok = tok(floor_bytes);
    let context_window = resolve_model_context_window(st, payload, &model_key);
    let base_t = clamp_threshold_for_model_and_window(
        threshold_for(&cfg, &sys, &st.tool_specs),
        floor_tok,
        &hook,
        &model_key,
        context_window,
    );
    hook.last_thresh = base_t;
    if ns.is_empty() {
        (hook.cooldown, hook.anchor, hook.prefix_anchor, hook.awaiting_reply) =
            (0, None, None, false);
        return Ok(state_patch_out(st, &prev, &hook, None, None, None));
    }
    let anc = hook.anchor.filter(|&(_, l, d)| l <= ns.len() && msgs_hash(&sys, &ns[..l]) == d);
    let eff_tok = if let Some((ti, l, _)) = anc {
        (ti.min(u32::MAX as u64) as u32).saturating_add(tok(msgs_bytes(&ns[l..])))
    } else if let Some(ma) = meta_anchor.filter(|a| {
        a.compaction_count == hook.compaction_count
            && a.model == model_key
            && a.message_count > 0
            && a.message_count <= st.messages.len()
            && st.turns >= a.turns
    }) {
        hook.anchor = None;
        (ma.tokens.min(u32::MAX as u64) as u32)
            .saturating_add(tok(msgs_bytes(&st.messages[ma.message_count..])))
    } else {
        hook.anchor = None;
        let b = floor_bytes + msgs_bytes(ns);
        tok(b).max(u32::from(b > 0))
    };
    let ceiling_t = strategies::proactive_ceiling_tokens(base_t);
    if base_t == 0 || eff_tok <= base_t.max(hook.cooldown) {
        if base_t == 0 || eff_tok <= ceiling_t {
            hook.cooldown = 0;
        }
        return Ok(state_patch_out(st, &prev, &hook, None, None, None));
    }
    hook.cooldown = 0;
    let pinned_prefix = resolve_pinned_prefix(&hook, &sys, ns, base_t);
    let (mut after, dropped, mut freed, mut new_est, used_pinned) =
        compact_slice_with_focus_and_pinned(FocusCompactReq {
            sys_len: floor_bytes,
            msgs: ns,
            eff_tok,
            thresh: base_t,
            emerg: false,
            cfg: &cfg,
            focus: None,
            pinned_prefix,
        });
    if freed == 0 {
        bump(&mut hook.cooldown, eff_tok, base_t);
        return Ok(state_patch_out(st, &prev, &hook, None, None, None));
    }
    let depth = payload.get("spawn_depth").and_then(Value::as_u64).unwrap_or(cfg.spawn_depth);
    if cfg.write_segments {
        if let Some(seg) = archive_segment(&cfg, sys.len(), ns, after.len(), false, depth) {
            if let Some(cap) = eff_tok.saturating_sub(new_est).min(freed).checked_sub(1) {
                let added_tok = tok(strategies::attach_archive_pointer(
                    &mut after,
                    &strategies::ArchiveAttach {
                        before: ns,
                        used_pinned,
                        had_dropped: !dropped.is_empty(),
                        segment: &seg,
                        max_added_tokens: Some(cap),
                    },
                ));
                new_est = new_est.saturating_add(added_tok);
                freed = freed.saturating_sub(added_tok);
            }
        }
    }
    let (rep_freed, pre_len) = (eff_tok.saturating_sub(new_est).max(freed), ns.len());
    let low_headroom = new_est > ceiling_t;
    let nibble = after.len() >= pre_len && rep_freed < eff_tok / 20 && new_est > base_t;
    (hook.anchor, hook.awaiting_reply) = (None, true);
    hook.prefix_anchor = (used_pinned > 0 && used_pinned <= after.len())
        .then(|| (used_pinned, msgs_hash(&sys, &after[..used_pinned])));
    if new_est > base_t || nibble {
        bump(&mut hook.cooldown, eff_tok.max(new_est), base_t);
    } else if low_headroom {
        bump(&mut hook.cooldown, base_t.max(new_est), base_t);
    }
    eprintln!(
        "[compact] freed ~{rep_freed} tokens (proactive: {pre_len} -> {} msgs, est ~{new_est} tokens, strategy={})",
        after.len(),
        cfg.strategy.as_str()
    );
    let (done, rotation) = record_compaction_outcome(
        &mut hook,
        &cfg,
        CompactionOutcome {
            reason: "proactive",
            freed_tokens: rep_freed,
            est_tokens_after: new_est,
            messages_before: pre_len,
            messages_after: after.len(),
            model: Some(model_key),
        },
    );
    let replaced = [&st.messages[..sys_n], &after].concat();
    Ok(state_patch_out(st, &prev, &hook, Some(replaced), done, rotation))
}

pub fn handle_step_done(payload: &Value, st: &State) -> Option<StatePatch> {
    if payload.get("error").is_some_and(|v| !v.is_null()) {
        return None;
    }
    let prev = HookState::from_state(st);
    let mut hook = prev.clone();
    if let Some(m) = opt_trimmed(
        payload
            .get("model")
            .or_else(|| payload.pointer("/reply/meta/model"))
            .and_then(Value::as_str),
    ) {
        hook.last_model = Some(m);
    }
    let sys_n = st.messages.iter().take_while(|m| m.role == "system").count();
    let sys = sys_text(&st.messages[..sys_n], &st.system_prompt);
    let ns = &st.messages[sys_n..];
    // `core` appends the assistant's `ModelReply` before dispatching `step.done`.
    let out_len = ns.len().saturating_sub(1);
    let tokens_in = payload
        .get("tokens_in")
        .or_else(|| payload.pointer("/reply/tokens_in"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let ti = tokens_in.min(u32::MAX as u64) as u32;
    let t = hook.last_thresh;
    if std::mem::take(&mut hook.awaiting_reply)
        && t > 0
        && ti > strategies::proactive_ceiling_tokens(t)
    {
        bump(&mut hook.cooldown, ti.max(t), t);
    }
    if tokens_in > 0 && out_len > 0 {
        hook.anchor = Some((tokens_in, out_len, msgs_hash(&sys, &ns[..out_len])));
    }
    let prefix_valid = hook
        .prefix_anchor
        .is_some_and(|(l, h)| l <= ns.len() && msgs_hash(&sys, &ns[..l]) == h);
    if !prefix_valid {
        // After the first compaction, only compaction itself should establish a pinned prefix;
        // re-locking a 4-msg prefix here would pin a tiny slice (often including a marker at 0).
        if hook.compaction_count == 0 && out_len >= 2 {
            let plen = align_cut_backward(ns, out_len.min(4));
            hook.prefix_anchor = (plen > 0).then(|| (plen, msgs_hash(&sys, &ns[..plen])));
        } else {
            hook.prefix_anchor = None;
        }
    }
    state_patch_out(st, &prev, &hook, None, None, None)
}

pub fn handle_model_error(
    base_cfg: &CompactionConfig,
    payload: &Value,
    st: &State,
) -> Result<(Option<StatePatch>, bool), String> {
    handle_model_error_for_role(base_cfg, payload, st, None)
}

pub fn handle_model_error_for_role(
    base_cfg: &CompactionConfig,
    payload: &Value,
    st: &State,
    trusted_role: Option<&str>,
) -> Result<(Option<StatePatch>, bool), String> {
    let err = payload.get("error").and_then(Value::as_str).unwrap_or("");
    if !is_context_overflow_error(err) {
        return Ok((None, false));
    }
    let cfg = base_cfg.effective_for_state_with_role(st, trusted_role)?;
    let prev = HookState::from_state(st);
    let mut hook = prev.clone();
    let sys_n = st.messages.iter().take_while(|m| m.role == "system").count();
    let sys = sys_text(&st.messages[..sys_n], &st.system_prompt);
    let ns = &st.messages[sys_n..];
    if ns.is_empty() {
        return Ok((None, false));
    }
    let floor_bytes = fixed_floor_bytes(&sys, &st.tool_specs);
    let floor_tok = tok(floor_bytes);
    let b = floor_bytes + msgs_bytes(ns);
    let byte_tok = tok(b).max(u32::from(b > 0));
    let eff_tok = hook
        .anchor
        .filter(|&(_, l, d)| l <= ns.len() && msgs_hash(&sys, &ns[..l]) == d)
        .map_or(byte_tok, |(ti, l, _)| {
            (ti.min(u32::MAX as u64) as u32)
                .saturating_add(tok(msgs_bytes(&ns[l..])))
                .max(byte_tok)
        });
    let model_key = resolve_model_key(&cfg, payload, None, &hook);
    if model_key != DEFAULT_MODEL_KEY {
        hook.last_model = Some(model_key.clone());
    }
    let learned_cap = compute_learned_model_cap(err, eff_tok, floor_tok);
    record_learned_model_cap(&mut hook, &model_key, learned_cap);
    let context_window = resolve_model_context_window(st, payload, &model_key);
    let clamped_t = clamp_threshold_for_model_and_window(
        threshold_for(&cfg, &sys, &st.tool_specs),
        floor_tok,
        &hook,
        &model_key,
        context_window,
    );
    hook.last_thresh = clamped_t;
    let active_cap = hook.learned_model_caps.get(&model_key).copied().unwrap_or(learned_cap);
    let thresh = (eff_tok / 2).min(active_cap).max(1);
    let pinned_prefix = resolve_pinned_prefix(&hook, &sys, ns, thresh);
    let (mut after, dropped, mut freed, mut new_est, used_pinned) =
        compact_slice_with_focus_and_pinned(FocusCompactReq {
            sys_len: floor_bytes,
            msgs: ns,
            eff_tok,
            thresh,
            emerg: true,
            cfg: &cfg,
            focus: None,
            pinned_prefix,
        });
    if freed == 0 {
        if clamped_t > 0 {
            bump(&mut hook.cooldown, eff_tok, clamped_t);
        }
        return Ok((state_patch_out(st, &prev, &hook, None, None, None), false));
    }
    let depth = payload.get("spawn_depth").and_then(Value::as_u64).unwrap_or(cfg.spawn_depth);
    if cfg.write_segments {
        if let Some(seg) = archive_segment(&cfg, sys.len(), ns, after.len(), true, depth) {
            if let Some(cap) = eff_tok.saturating_sub(new_est).min(freed).checked_sub(1) {
                let added_tok = tok(strategies::attach_archive_pointer(
                    &mut after,
                    &strategies::ArchiveAttach {
                        before: ns,
                        used_pinned,
                        had_dropped: !dropped.is_empty(),
                        segment: &seg,
                        max_added_tokens: Some(cap),
                    },
                ));
                new_est = new_est.saturating_add(added_tok);
                freed = freed.saturating_sub(added_tok);
            }
        }
    }
    let rep_freed = eff_tok.saturating_sub(new_est).max(freed);
    eprintln!(
        "[compact] freed ~{rep_freed} tokens (emergency: {} -> {} msgs, est ~{new_est} tokens, strategy={})",
        ns.len(),
        after.len(),
        cfg.strategy.as_str()
    );
    hook.anchor = None;
    hook.prefix_anchor = (used_pinned > 0 && used_pinned <= after.len())
        .then(|| (used_pinned, msgs_hash(&sys, &after[..used_pinned])));
    hook.cooldown = 0;
    if clamped_t > 0 && new_est > clamped_t {
        bump(&mut hook.cooldown, new_est, clamped_t);
    }
    hook.awaiting_reply = false;
    let (done, rotation) = record_compaction_outcome(
        &mut hook,
        &cfg,
        CompactionOutcome {
            reason: "emergency",
            freed_tokens: rep_freed,
            est_tokens_after: new_est,
            messages_before: ns.len(),
            messages_after: after.len(),
            model: Some(model_key),
        },
    );
    let replaced = [&st.messages[..sys_n], &after].concat();
    Ok((state_patch_out(st, &prev, &hook, Some(replaced), done, rotation), true))
}

pub(crate) fn resolve_compaction_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit
        .map(Path::to_path_buf)
        .or_else(|| opt_trimmed(std::env::var("IMP_CONFIG_PATH").ok().as_deref()).map(PathBuf::from))
}
