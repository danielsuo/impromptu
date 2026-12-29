//! Pure watchdog configuration, stream-state, and cursor-comparison wire types (zero timers, zero I/O).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_STALL_THRESHOLD_MS: u64 = 120_000;
pub const DEFAULT_RECONCILE_INTERVAL_MS: u64 = 30_000;
pub const DEFAULT_FALLBACK_CACHE_CAP: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct WatchdogConfig {
    pub stall_threshold_ms: u64,
    pub reconcile_interval_ms: u64,
    pub fallback_cache_cap: usize,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            stall_threshold_ms: DEFAULT_STALL_THRESHOLD_MS,
            reconcile_interval_ms: DEFAULT_RECONCILE_INTERVAL_MS,
            fallback_cache_cap: DEFAULT_FALLBACK_CACHE_CAP,
        }
    }
}

pub type SourceWatchdogConfig = WatchdogConfig;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceStreamState {
    pub source_id: String,
    pub cursor: Option<String>,
    pub last_heartbeat_ms: u64,
    pub last_event_ms: Option<u64>,
    pub last_reconcile_ms: Option<u64>,
    pub stalled: bool,
    pub stall_count: u64,
    pub reconcile_count: u64,
    pub reopen_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatchdogTransition {
    Stalled { state: SourceStreamState, age_ms: u64 },
    Recovered { state: SourceStreamState },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CachePushOutcome {
    Cached,
    Deduplicated,
    Disabled,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FallbackCacheStats {
    pub len: usize,
    pub capacity: usize,
    pub seen_keys_len: usize,
    pub evicted_total: u64,
    pub deduplicated_total: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WatchdogTickReport {
    pub newly_stalled: Vec<WatchdogTransition>,
    pub needs_reconcile: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WatchdogSnapshot {
    pub now_ms: u64,
    pub config: WatchdogConfig,
    pub sources: Vec<SourceStreamState>,
    pub cache: FallbackCacheStats,
}

fn parse_u64_cursor(raw: &str) -> Option<u64> {
    raw.trim().parse::<u64>().ok()
}

pub fn cursor_is_newer(prev: Option<&str>, next: &str) -> bool {
    let next_t = next.trim();
    if next_t.is_empty() {
        return false;
    }
    let Some(prev_t) = prev.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    match (parse_u64_cursor(prev_t), parse_u64_cursor(next_t)) {
        (Some(p), Some(n)) => n > p,
        _ => next_t != prev_t,
    }
}

pub fn cursor_is_stale(item_cursor: Option<&str>, acked_cursor: Option<&str>) -> bool {
    let Some(item_t) = item_cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(acked_t) = acked_cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    match (parse_u64_cursor(item_t), parse_u64_cursor(acked_t)) {
        (Some(i), Some(a)) => i <= a,
        _ => item_t == acked_t,
    }
}

pub fn extract_cursor(payload: &Value) -> Option<String> {
    match &payload["cursor"] {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn extract_idempotency_key(
    payload: &Value,
    source_id: &str,
    cursor: Option<&str>,
) -> Option<String> {
    payload["idempotency_key"]
        .as_str()
        .or_else(|| payload["event_id"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| cursor.map(|c| format!("{source_id}:{c}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn watchdog_config_and_cursor_helpers_roundtrip() {
        let cfg = WatchdogConfig::default();
        assert_eq!(cfg.stall_threshold_ms, DEFAULT_STALL_THRESHOLD_MS);
        let round: WatchdogConfig = serde_json::from_value(json!({})).unwrap();
        assert_eq!(round, cfg);

        assert!(cursor_is_newer(Some("9"), "10"));
        assert!(!cursor_is_newer(Some("10"), "9"));
        assert!(cursor_is_stale(Some("10"), Some("10")));
        assert!(!cursor_is_stale(Some("11"), Some("10")));
        assert_eq!(
            extract_idempotency_key(&json!({"cursor": 42}), "gh", Some("42")).as_deref(),
            Some("gh:42")
        );
    }
}
