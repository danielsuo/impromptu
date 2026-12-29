//! Retry policy, HTTP `Retry-After` (delta-seconds & IMF-fixdate HTTP-date) parsing,
//! bounded jitter calculation, and `InvalidFunctionCall` corrective prompt generation.

use super::duration::{parse_go_duration, parse_quota_reset_delay};
use impromptu_core::agent::Message;
use schemars::JsonSchema;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Pure `Gemini` is single-attempt by default (`0` inline retries); retry/backoff and
/// 429/503 cooldown failover live in the decoupled `TurnRetry` and `QuotaGuard` policy plugins.
pub const DEFAULT_MAX_RETRIES: u32 = 0;
pub const DEFAULT_BASE_DELAY_MS: u64 = 250;
pub const DEFAULT_MAX_DELAY_MS: u64 = 5_000;
pub const DEFAULT_MAX_RETRY_AFTER_MS: u64 = 10_000;
pub const DEFAULT_JITTER_RATIO: f64 = 0.25;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GeminiRetryConfig {
    pub max_retries: u32,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
    pub max_retry_after_ms: u64,
    #[schemars(range(min = 0.0, max = 1.0))]
    pub jitter_ratio: f64,
    pub retry_invalid_function_call: bool,
}

impl Default for GeminiRetryConfig {
    fn default() -> Self {
        Self {
            max_retries: DEFAULT_MAX_RETRIES,
            base_delay_ms: DEFAULT_BASE_DELAY_MS,
            max_delay_ms: DEFAULT_MAX_DELAY_MS,
            max_retry_after_ms: DEFAULT_MAX_RETRY_AFTER_MS,
            jitter_ratio: DEFAULT_JITTER_RATIO,
            retry_invalid_function_call: false,
        }
    }
}

pub fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn current_jitter_seed(attempt: u32) -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u64, |d| d.as_nanos() as u64);
    nanos ^ (u64::from(attempt).wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

/// Parses a duration expression (`500ms`, `1.5s`, `1m`, or bare seconds `"12"`) into
/// milliseconds using `crate::parse_go_duration`.
pub fn parse_retry_after_duration_ms(raw: &str) -> Option<u64> {
    parse_go_duration(raw).map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
}

fn month_number(mon: &str) -> Option<u32> {
    match mon {
        "Jan" => Some(1),
        "Feb" => Some(2),
        "Mar" => Some(3),
        "Apr" => Some(4),
        "May" => Some(5),
        "Jun" => Some(6),
        "Jul" => Some(7),
        "Aug" => Some(8),
        "Sep" => Some(9),
        "Oct" => Some(10),
        "Nov" => Some(11),
        "Dec" => Some(12),
        _ => None,
    }
}

// Howard Hinnant's civil-from-days inverse: days since 1970-01-01.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(m);
    let d = u64::from(d);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn max_day_for_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if leap {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Parses an RFC 7231 IMF-fixdate HTTP-date (e.g. `Wed, 09 Dec 2026 14:40:05 GMT`) into UNIX
/// epoch seconds.
pub fn parse_http_date_epoch_secs(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let (_, rest) = s.split_once(',')?;
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() != 5 || !parts[4].eq_ignore_ascii_case("GMT") {
        return None;
    }
    let day: u32 = parts[0].parse().ok()?;
    let month = month_number(parts[1])?;
    let year: i64 = parts[2].parse().ok()?;
    if !(1970..=9999).contains(&year) || !(1..=max_day_for_month(year, month)).contains(&day) {
        return None;
    }
    let mut hms = parts[3].split(':');
    let hour: u64 = hms.next()?.parse().ok()?;
    let min: u64 = hms.next()?.parse().ok()?;
    let sec: u64 = hms.next()?.parse().ok()?;
    if hms.next().is_some() || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3_600 + min * 60 + sec)
}

pub(crate) fn parse_retry_after_header_ms(raw: &str, now_secs: u64) -> Option<u64> {
    if let Some(ms) = parse_retry_after_duration_ms(raw) {
        return Some(ms);
    }
    let target_secs = parse_http_date_epoch_secs(raw)?;
    Some(target_secs.saturating_sub(now_secs).saturating_mul(1_000))
}

/// Extracts a retry delay in milliseconds from `Retry-After-Ms`, `Retry-After` (delta-seconds or
/// IMF-fixdate HTTP-date), `x-ratelimit-reset*`, `RetryInfo.retryDelay`, and body reset messages.
pub fn parse_retry_after_ms(headers: &HeaderMap, body: Option<&str>, now_secs: u64) -> Option<u64> {
    let mut best: Option<u64> = None;
    let mut consider = |ms: Option<u64>| {
        if let Some(v) = ms {
            best = Some(best.map_or(v, |prev| prev.max(v)));
        }
    };

    if let Some(v) = headers.get("retry-after-ms").and_then(|h| h.to_str().ok()) {
        if let Ok(ms) = v.trim().parse::<f64>() {
            if ms.is_finite() && ms >= 0.0 {
                consider(Some(ms.round() as u64));
            }
        }
    }
    if let Some(v) = headers.get("retry-after").and_then(|h| h.to_str().ok()) {
        consider(parse_retry_after_header_ms(v, now_secs));
    }
    for name in [
        "x-ratelimit-reset-requests",
        "x-ratelimit-reset-tokens",
        "x-ratelimit-reset",
    ] {
        if let Some(v) = headers.get(name).and_then(|h| h.to_str().ok()) {
            consider(parse_retry_after_duration_ms(v));
        }
    }
    if let Some(raw_body) = body {
        if let Some(details) = serde_json::from_str::<Value>(raw_body)
            .ok()
            .and_then(|v| v.pointer("/error/details").cloned())
            .and_then(|d| d.as_array().cloned())
        {
            for det in details {
                if let Some(delay) = det
                    .get("retryDelay")
                    .and_then(Value::as_str)
                    .and_then(parse_retry_after_duration_ms)
                {
                    consider(Some(delay));
                }
            }
        }
        if let Some(d) = parse_quota_reset_delay(raw_body) {
            consider(Some(d.as_millis().min(u128::from(u64::MAX)) as u64));
        }
    }
    best
}

/// Computes the retry delay for `attempt` (`0`-indexed) honoring `server_retry_after_ms` plus
/// bounded positive jitter `[0, base * jitter_ratio]` capped by `max_retry_after_ms`. Returns
/// `None` if `server_retry_after_ms > cfg.max_retry_after_ms` so callers fail over fast.
pub fn compute_retry_delay(
    attempt: u32,
    server_retry_after_ms: Option<u64>,
    cfg: &GeminiRetryConfig,
    jitter_seed: u64,
) -> Option<Duration> {
    if let Some(ms) = server_retry_after_ms {
        if ms > cfg.max_retry_after_ms {
            return None;
        }
    }
    let exp_base = cfg
        .base_delay_ms
        .saturating_mul(1u64 << attempt.min(10))
        .min(cfg.max_delay_ms.max(cfg.base_delay_ms));
    let base_ms = server_retry_after_ms.unwrap_or(exp_base);
    let ratio = if cfg.jitter_ratio.is_finite() {
        cfg.jitter_ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let max_jitter = ((base_ms as f64) * ratio).round() as u64;
    let mixed = jitter_seed
        .wrapping_mul(0x6c62_272e_07bb_0142)
        .wrapping_add(u64::from(attempt));
    let jitter = if max_jitter > 0 {
        mixed % (max_jitter + 1)
    } else {
        0
    };
    let cap = if server_retry_after_ms.is_some() {
        cfg.max_retry_after_ms
    } else {
        cfg.max_delay_ms.max(cfg.base_delay_ms)
    };
    Some(Duration::from_millis(
        base_ms.saturating_add(jitter).min(cap),
    ))
}

pub fn build_invalid_function_call_correction(
    finish_reason: Option<&str>,
    reason: &str,
) -> Message {
    let code = finish_reason.unwrap_or("INVALID_FUNCTION_CALL");
    Message::user(format!(
        "[Retry correction] Your previous tool call failed validation ({code}: {reason}). Re-emit the response with an exact declared tool name and valid JSON object arguments matching the parameter schema, or reply in plain text."
    ))
}
