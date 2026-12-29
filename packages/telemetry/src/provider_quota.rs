//! Pure OSS provider quota & capability adapters (OpenAI, Anthropic, Gemini API, and local vLLM /
//! SGLang / Ollama engines).
//!
//! All parsers are deterministic, perform zero network I/O, never fabricate fake quota buckets on
//! headerless responses, and keep local-engine metrics completely free of synthetic cloud budgets.

use crate::events::{
    canonical_quota_bucket_key, CapabilityValue, ContextTier, CostAccounting, ModalityTokens,
    PoolHealthSignals, QuotaConstraint, QuotaPoolKind, QuotaProfile, QuotaSnapshot, RateAxisLimit,
    RateLimitSource, SharingScope, TokenUsage, UnavailableReason,
};
use crate::quota_burn::{snapshots_from_profile, QuotaProfileMeta};
use crate::usage::CostSource;
use chrono::DateTime;
use serde_json::Value;

/// Default OpenAI long-context pricing threshold (`> 272_000` input tokens, e.g. GPT-5.4).
pub const OPENAI_DEFAULT_LONG_CONTEXT_TOKENS: u64 = 272_000;
/// Anthropic long-context pricing threshold (`> 200_000` total input tokens incl. cache read/write).
pub const ANTHROPIC_LONG_CONTEXT_TOKENS: u64 = 200_000;
/// Gemini long-context pricing threshold (`> 200_000` total input tokens incl. cache read & tool use).
pub const GEMINI_LONG_CONTEXT_TOKENS: u64 = 200_000;
/// Default freshness window for response-header rate-limit profiles (15 minutes).
pub const API_HEADER_STALE_AFTER_MS: i64 = 15 * 60_000;
/// Default freshness window for local-engine capacity samples (60 seconds).
pub const LOCAL_ENGINE_STALE_AFTER_MS: i64 = 60_000;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const FIVE_HOURS_MS: i64 = 5 * HOUR_MS;
const DAY_MS: i64 = 86_400_000;
const SEVEN_DAYS_MS: i64 = 7 * DAY_MS;

fn header_get<'a, K: AsRef<str>, V: AsRef<str>>(headers: &'a [(K, V)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.as_ref().trim().eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_ref().trim())
        .filter(|v| !v.is_empty())
}

fn header_f64<K: AsRef<str>, V: AsRef<str>>(headers: &[(K, V)], name: &str) -> Option<f64> {
    header_get(headers, name)
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
}

/// Parses compound duration strings (`"6m0s"`, `"1h2m3.5s"`, `"250ms"`, `"1.5s"`, `"2d"`) into ms.
pub fn parse_duration_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut total_ms = 0.0_f64;
    let mut matched_any = false;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let num_start = i;
        let mut saw_dot = false;
        while i < bytes.len() {
            let b = bytes[i];
            if b.is_ascii_digit() {
                i += 1;
            } else if b == b'.' && !saw_dot {
                saw_dot = true;
                i += 1;
            } else {
                break;
            }
        }
        if i == num_start {
            return None;
        }
        let val = s[num_start..i].parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)?;
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        if i == unit_start {
            return None;
        }
        let mult_ms = match s[unit_start..i].to_ascii_lowercase().as_str() {
            "ns" => 1e-6,
            "us" => 1e-3,
            "ms" => 1.0,
            "s" | "sec" | "secs" => 1_000.0,
            "m" | "min" | "mins" => 60_000.0,
            "h" | "hr" | "hrs" => 3_600_000.0,
            "d" | "day" | "days" => 86_400_000.0,
            _ => return None,
        };
        total_ms += val * mult_ms;
        matched_any = true;
    }
    if !matched_any || !total_ms.is_finite() || total_ms < 0.0 {
        return None;
    }
    Some(total_ms.round() as i64)
}

/// Parses a provider rate-limit reset value (RFC3339, HTTP-date, compound duration, epoch s/ms, or
/// delta seconds) into an absolute epoch-ms timestamp.
pub fn parse_ratelimit_reset_ms(raw: &str, now_ms: i64) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(s) {
        return Some(dt.timestamp_millis());
    }
    if let Some(dur_ms) = parse_duration_ms(s) {
        return Some(now_ms.saturating_add(dur_ms));
    }
    let num = s.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)?;
    if num >= 1_000_000_000_000.0 {
        Some(num.round() as i64)
    } else if num >= 1_000_000_000.0 {
        Some((num * 1_000.0).round() as i64)
    } else {
        Some(now_ms.saturating_add((num * 1_000.0).round() as i64))
    }
}

/// Extracts `retry_after_ms` from `retry-after-ms` or `retry-after` HTTP headers.
pub fn parse_retry_after_ms<K: AsRef<str>, V: AsRef<str>>(
    headers: &[(K, V)],
    now_ms: i64,
) -> Option<i64> {
    if let Some(raw_ms) = header_get(headers, "retry-after-ms") {
        if let Some(ms) = raw_ms
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| v.round() as i64)
            .or_else(|| parse_duration_ms(raw_ms))
        {
            return (ms > 0).then_some(ms);
        }
    }
    let raw = header_get(headers, "retry-after")?;
    if let Ok(dt) = DateTime::parse_from_rfc2822(raw).or_else(|_| DateTime::parse_from_rfc3339(raw))
    {
        let delta = dt.timestamp_millis().saturating_sub(now_ms);
        return (delta > 0).then_some(delta);
    }
    if let Some(ms) = parse_duration_ms(raw) {
        return (ms > 0).then_some(ms);
    }
    let secs = raw.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)?;
    let ms = (secs * 1_000.0).round() as i64;
    (ms > 0).then_some(ms)
}

fn tracked_health(is_429: bool, now_ms: i64) -> PoolHealthSignals {
    PoolHealthSignals {
        errors_429: CapabilityValue::reported(u64::from(is_429), now_ms),
        latency_p50_ms: CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
        errors_429_tracked: true,
        ..Default::default()
    }
}

fn rate_limit_constraint(
    id: &str,
    unit: &str,
    window_ms: i64,
    remaining: Option<f64>,
    limit: Option<f64>,
    reset_at_ms: Option<i64>,
    retry_after_ms: Option<i64>,
) -> QuotaConstraint {
    QuotaConstraint::RateLimit {
        id: id.into(),
        window_ms,
        source: RateLimitSource::ResponseHeaders,
        retry_after_ms,
        axes: vec![RateAxisLimit {
            unit: unit.into(),
            limit: limit.unwrap_or(0.0),
            remaining,
            reset_at_ms,
            burndown_multiplier: None,
        }],
    }
}

fn attach_retry_after(constraints: &mut Vec<QuotaConstraint>, retry_ms: Option<i64>, now_ms: i64) {
    let Some(ms) = retry_ms.filter(|&m| m > 0) else {
        return;
    };
    let retry_until = now_ms.saturating_add(ms);
    let mut attached = false;
    for c in constraints.iter_mut() {
        if let QuotaConstraint::RateLimit { retry_after_ms, axes, .. } = c {
            let exhausted = axes.iter().any(|a| a.remaining == Some(0.0));
            if exhausted {
                *retry_after_ms = Some(retry_after_ms.map_or(ms, |prev| prev.max(ms)));
                for ax in axes.iter_mut() {
                    if ax.remaining == Some(0.0) {
                        ax.reset_at_ms =
                            Some(ax.reset_at_ms.map_or(retry_until, |prev| prev.max(retry_until)));
                    }
                }
                attached = true;
            }
        }
    }
    if !attached {
        if let Some(QuotaConstraint::RateLimit { retry_after_ms, axes, .. }) =
            constraints.iter_mut().find(|c| matches!(c, QuotaConstraint::RateLimit { .. }))
        {
            *retry_after_ms = Some(ms);
            if let Some(ax) = axes.first_mut() {
                ax.reset_at_ms =
                    Some(ax.reset_at_ms.map_or(retry_until, |prev| prev.max(retry_until)));
            }
        } else {
            constraints.push(rate_limit_constraint(
                "retry_after",
                "rpm",
                MINUTE_MS,
                Some(0.0),
                None,
                Some(retry_until),
                Some(ms),
            ));
        }
    }
}

// ── OpenAI ────────────────────────────────────────────────────────────────────────────────────────

/// Classifies OpenAI request context tier (`> cutoff` -> `LongContext`, default `> 272_000`).
pub fn classify_openai_context_tier(
    tokens: &TokenUsage,
    long_context_cutoff: Option<u64>,
) -> ContextTier {
    let cutoff = long_context_cutoff.unwrap_or(OPENAI_DEFAULT_LONG_CONTEXT_TOKENS);
    match tokens.context_tier_input() {
        Some(total) if total > cutoff => ContextTier::Long,
        Some(_) => ContextTier::Standard,
        None => ContextTier::Unknown,
    }
}

/// Extracts `(request_id, service_tier)` from an OpenAI Chat Completions or Responses JSON body.
pub fn extract_openai_response_meta(body: &Value) -> (Option<String>, Option<String>) {
    let req_id = body
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let service_tier = body
        .get("service_tier")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (req_id, service_tier)
}

/// Parses OpenAI `x-ratelimit-*`, `retry-after(-ms)`, and `x-request-id` response headers into a
/// multi-constraint [`QuotaProfile`]. Returns `None` when no rate-limit headers are present.
pub fn parse_openai_ratelimit_headers<K: AsRef<str>, V: AsRef<str>>(
    headers: &[(K, V)],
    bucket_key: &str,
    display_name: &str,
    status_code: Option<u16>,
    now_ms: i64,
) -> Option<QuotaProfile> {
    let is_429 = status_code == Some(429);
    let mut constraints = Vec::new();

    let req_limit = header_f64(headers, "x-ratelimit-limit-requests");
    let req_rem = header_f64(headers, "x-ratelimit-remaining-requests");
    let req_reset = header_get(headers, "x-ratelimit-reset-requests")
        .and_then(|r| parse_ratelimit_reset_ms(r, now_ms));
    if req_limit.is_some() || req_rem.is_some() || req_reset.is_some() {
        let is_daily = req_reset.is_some_and(|r| r.saturating_sub(now_ms) > HOUR_MS);
        let id = if is_daily { "rpd" } else { "rpm" };
        constraints.push(rate_limit_constraint(
            id,
            id,
            if is_daily { DAY_MS } else { MINUTE_MS },
            req_rem,
            req_limit,
            req_reset,
            None,
        ));
    }

    let rpd_limit = header_f64(headers, "x-ratelimit-limit-requests-1day");
    let rpd_rem = header_f64(headers, "x-ratelimit-remaining-requests-1day");
    let rpd_reset = header_get(headers, "x-ratelimit-reset-requests-1day")
        .and_then(|r| parse_ratelimit_reset_ms(r, now_ms));
    if (rpd_limit.is_some() || rpd_rem.is_some() || rpd_reset.is_some())
        && !constraints.iter().any(|c| c.constraint_id() == "rpd")
    {
        constraints.push(rate_limit_constraint(
            "rpd", "rpd", DAY_MS, rpd_rem, rpd_limit, rpd_reset, None,
        ));
    }

    let tok_limit = header_f64(headers, "x-ratelimit-limit-tokens");
    let tok_rem = header_f64(headers, "x-ratelimit-remaining-tokens");
    let tok_reset = header_get(headers, "x-ratelimit-reset-tokens")
        .and_then(|r| parse_ratelimit_reset_ms(r, now_ms));
    if tok_limit.is_some() || tok_rem.is_some() || tok_reset.is_some() {
        constraints.push(rate_limit_constraint(
            "tpm", "tpm", MINUTE_MS, tok_rem, tok_limit, tok_reset, None,
        ));
    }

    let retry_ms = parse_retry_after_ms(headers, now_ms);
    if is_429 {
        attach_retry_after(&mut constraints, retry_ms, now_ms);
    }
    if constraints.is_empty() {
        return None;
    }

    let meta = QuotaProfileMeta {
        source: Some("openai-ratelimit-headers".into()),
        request_id: header_get(headers, "x-request-id").map(str::to_string),
        service_tier: header_get(headers, "openai-processing-tier").map(str::to_string),
        ..Default::default()
    }
    .to_value()
    .ok()
    .flatten();

    QuotaProfile {
        bucket_key: bucket_key.trim().to_string(),
        display_name: display_name.trim().to_string(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::Org,
        stale_after_ms: API_HEADER_STALE_AFTER_MS,
        updated_ms: now_ms.max(0),
        errors_429_tracked: true,
        circuit_open_until_ms: if is_429 {
            retry_ms.map(|ms| now_ms.saturating_add(ms))
        } else {
            None
        },
        constraints,
        health_signals: Some(tracked_health(is_429, now_ms)),
        meta,
        ..Default::default()
    }
    .normalized()
    .ok()
}

// ── Anthropic ─────────────────────────────────────────────────────────────────────────────────────

/// Per-million-token USD pricing parameters for Anthropic shadow/PAYG cost calculation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnthropicPricingRates {
    pub input_per_mtok: f64,
    pub output_per_mtok: f64,
    pub cache_read_multiplier: f64,
    pub cache_write_5m_multiplier: f64,
    pub cache_write_1h_multiplier: f64,
    pub long_context_input_multiplier: f64,
    pub long_context_output_multiplier: f64,
}

impl AnthropicPricingRates {
    pub const fn standard(input_per_mtok: f64, output_per_mtok: f64) -> Self {
        Self {
            input_per_mtok,
            output_per_mtok,
            cache_read_multiplier: 0.10,
            cache_write_5m_multiplier: 1.25,
            cache_write_1h_multiplier: 2.00,
            long_context_input_multiplier: 2.00,
            long_context_output_multiplier: 1.50,
        }
    }
}

/// Classifies Anthropic context tier: strict `> 200_000` across `input_uncached + cache_read +
/// cache_write_5m + cache_write_1h + cache_write_unspecified`.
pub fn classify_anthropic_context_tier(tokens: &TokenUsage) -> ContextTier {
    match tokens.context_tier_input() {
        Some(total) if total > ANTHROPIC_LONG_CONTEXT_TOKENS => ContextTier::Long,
        Some(_) => ContextTier::Standard,
        None => ContextTier::Unknown,
    }
}

/// Returns the input token count charged against Anthropic `ITPM` (`cache_read` excluded when
/// `cache_aware_itpm` is true, matching Anthropic cache-aware ITPM tiers).
pub fn anthropic_itpm_charged_tokens(tokens: &TokenUsage, cache_aware_itpm: bool) -> Option<u64> {
    if !cache_aware_itpm {
        return tokens.context_tier_input();
    }
    let write = tokens.cache_write_total();
    if tokens.input_uncached.is_none() && write.is_none() {
        return None;
    }
    Some(tokens.input_uncached.unwrap_or(0).saturating_add(write.unwrap_or(0)))
}

/// Computes exact Anthropic token cost respecting separate `5m` (`1.25x`) and `1h` (`2.0x`)
/// prompt-cache write multipliers and the strict `> 200k` total-input tier transition.
///
/// When `payg_billed` is true, sets both `billed_usd` and `shadow_usd`; otherwise sets
/// `billed_usd = Some(0.0)` (subscription/included) and `shadow_usd = Some(usd)`.
pub fn compute_anthropic_cost(
    tokens: &TokenUsage,
    rates: &AnthropicPricingRates,
    payg_billed: bool,
) -> CostAccounting {
    let tier = classify_anthropic_context_tier(tokens);
    let (in_mult, out_mult) = if tier == ContextTier::Long {
        (rates.long_context_input_multiplier, rates.long_context_output_multiplier)
    } else {
        (1.0, 1.0)
    };
    let in_rate = rates.input_per_mtok * in_mult;
    let out_rate = rates.output_per_mtok * out_mult;

    let uncached = tokens.input_uncached.unwrap_or(0) as f64;
    let cache_read = tokens.cache_read.unwrap_or(0) as f64;
    let cw_5m =
        tokens.cache_write_5m.unwrap_or(0) as f64 + tokens.cache_write_other.unwrap_or(0) as f64;
    let cw_1h = tokens.cache_write_1h.unwrap_or(0) as f64;
    let out_total = tokens
        .output_visible
        .unwrap_or(0)
        .saturating_add(tokens.output_thought.unwrap_or(0)) as f64;

    let usd = (uncached * in_rate
        + cache_read * in_rate * rates.cache_read_multiplier
        + cw_5m * in_rate * rates.cache_write_5m_multiplier
        + cw_1h * in_rate * rates.cache_write_1h_multiplier
        + out_total * out_rate)
        / 1_000_000.0;
    CostAccounting {
        billed_usd: Some(if payg_billed { usd } else { 0.0 }),
        shadow_usd: Some(usd),
        weighted_units: None,
        cost_source: Some(CostSource::Estimated),
    }
}

/// Parses Anthropic `anthropic-ratelimit-*` (RPM, ITPM, OTPM, TPM, plus unified `5h`/`7d` rolling
/// windows), `retry-after`, and `request-id` headers into a [`QuotaProfile`].
pub fn parse_anthropic_ratelimit_headers<K: AsRef<str>, V: AsRef<str>>(
    headers: &[(K, V)],
    bucket_key: &str,
    display_name: &str,
    status_code: Option<u16>,
    now_ms: i64,
) -> Option<QuotaProfile> {
    let is_429 = status_code == Some(429);
    let mut constraints = Vec::new();
    let mut has_unified_rolling = false;

    for (win_key, cid, window_ms) in [
        ("5h", "rolling_5h", FIVE_HOURS_MS),
        ("7d", "rolling_7d", SEVEN_DAYS_MS),
    ] {
        let util = header_f64(headers, &format!("anthropic-ratelimit-unified-{win_key}-utilization"));
        let reset = header_get(headers, &format!("anthropic-ratelimit-unified-{win_key}-reset"))
            .and_then(|r| parse_ratelimit_reset_ms(r, now_ms));
        let status = header_get(headers, &format!("anthropic-ratelimit-unified-{win_key}-status"));
        if util.is_some() || reset.is_some() || status.is_some() {
            has_unified_rolling = true;
            let rejected = status.is_some_and(|s| s.eq_ignore_ascii_case("rejected"));
            let remaining_fraction = if rejected {
                Some(0.0)
            } else {
                // Anthropic `anthropic-ratelimit-unified-{5h,7d}-utilization` is a `0.0..=1.0`
                // ratio that can exceed `1.0` during extra-usage/overage (even with `allowed` /
                // `allowed_warning`); clamp `(1.0 - u)` directly so any `u >= 1.0` yields `0.0`.
                util.filter(|u| u.is_finite() && *u >= 0.0).map(|u| (1.0 - u).clamp(0.0, 1.0))
            };
            constraints.push(QuotaConstraint::RollingBudget {
                id: cid.into(),
                window_ms,
                unit: "percent".into(),
                remaining_fraction,
                remaining_units: remaining_fraction.map(|f| (f * 100.0 * 100.0).round() / 100.0),
                limit_units: Some(100.0),
                reset_at_ms: reset,
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: (remaining_fraction == Some(0.0)).then_some(0),
                scopes_sharing_cap: Vec::new(),
            });
        }
    }

    for (prefix, cid) in [
        ("anthropic-ratelimit-requests", "rpm"),
        ("anthropic-ratelimit-input-tokens", "itpm"),
        ("anthropic-ratelimit-output-tokens", "otpm"),
        ("anthropic-ratelimit-tokens", "tpm"),
    ] {
        let limit = header_f64(headers, &format!("{prefix}-limit"));
        let remaining = header_f64(headers, &format!("{prefix}-remaining"));
        let reset = header_get(headers, &format!("{prefix}-reset"))
            .and_then(|r| parse_ratelimit_reset_ms(r, now_ms));
        if limit.is_some() || remaining.is_some() || reset.is_some() {
            constraints.push(rate_limit_constraint(
                cid, cid, MINUTE_MS, remaining, limit, reset, None,
            ));
        }
    }

    let retry_ms = parse_retry_after_ms(headers, now_ms);
    if is_429 {
        attach_retry_after(&mut constraints, retry_ms, now_ms);
    }
    if constraints.is_empty() {
        return None;
    }

    let request_id = header_get(headers, "request-id")
        .or_else(|| header_get(headers, "x-request-id"))
        .map(str::to_string);
    let meta = QuotaProfileMeta {
        source: Some("anthropic-ratelimit-headers".into()),
        request_id,
        ..Default::default()
    }
    .to_value()
    .ok()
    .flatten();

    QuotaProfile {
        bucket_key: bucket_key.trim().to_string(),
        display_name: display_name.trim().to_string(),
        pool_kind: if has_unified_rolling {
            QuotaPoolKind::Account
        } else {
            QuotaPoolKind::Model
        },
        sharing_scope: if has_unified_rolling {
            SharingScope::SharedUser
        } else {
            SharingScope::Org
        },
        stale_after_ms: API_HEADER_STALE_AFTER_MS,
        updated_ms: now_ms.max(0),
        errors_429_tracked: true,
        circuit_open_until_ms: if is_429 {
            retry_ms.map(|ms| now_ms.saturating_add(ms))
        } else {
            None
        },
        constraints,
        health_signals: Some(tracked_health(is_429, now_ms)),
        meta,
        ..Default::default()
    }
    .normalized()
    .ok()
}

// ── Gemini API ────────────────────────────────────────────────────────────────────────────────────

fn parse_gemini_modality_details(arr: Option<&Vec<Value>>) -> Option<ModalityTokens> {
    let items = arr?;
    let mut out = ModalityTokens::default();
    for item in items {
        let Some(modality) = item.get("modality").and_then(Value::as_str) else {
            continue;
        };
        let Some(count) = item.get("tokenCount").and_then(Value::as_u64) else {
            continue;
        };
        let slot = match modality.trim().to_ascii_uppercase().as_str() {
            "TEXT" => &mut out.text,
            "IMAGE" => &mut out.image_tokens,
            "AUDIO" => &mut out.audio,
            "VIDEO" => &mut out.video,
            "DOCUMENT" => &mut out.document,
            _ => continue,
        };
        *slot = Some(slot.unwrap_or(0).saturating_add(count));
    }
    (out != ModalityTokens::default()).then_some(out)
}

/// Parses Gemini `usageMetadata` (including `cachedContentTokenCount`, `toolUsePromptTokenCount`,
/// `thoughtsTokenCount`, and `promptTokensDetails` modalities) and classifies the strict `> 200k`
/// [`ContextTier`] across total input including tool-use prompts.
pub fn parse_gemini_usage_metadata(usage_metadata: &Value) -> (TokenUsage, ContextTier) {
    let prompt = usage_metadata.get("promptTokenCount").and_then(Value::as_u64);
    let cached = usage_metadata.get("cachedContentTokenCount").and_then(Value::as_u64);
    let tool_use = usage_metadata.get("toolUsePromptTokenCount").and_then(Value::as_u64);
    let candidates = usage_metadata.get("candidatesTokenCount").and_then(Value::as_u64);
    let thoughts = usage_metadata.get("thoughtsTokenCount").and_then(Value::as_u64);
    let input_uncached = prompt.map(|p| p.saturating_sub(cached.unwrap_or(0)));
    let modalities = parse_gemini_modality_details(
        usage_metadata.get("promptTokensDetails").and_then(Value::as_array),
    );
    let tokens = TokenUsage {
        input_uncached,
        cache_read: cached,
        input_tool_use: tool_use,
        output_visible: candidates,
        output_thought: thoughts,
        modalities,
        ..Default::default()
    };
    let tier = match tokens.context_tier_input() {
        Some(total) if total > GEMINI_LONG_CONTEXT_TOKENS => ContextTier::Long,
        Some(_) => ContextTier::Standard,
        None => ContextTier::Unknown,
    };
    (tokens, tier)
}

fn classify_gemini_quota_violation(v: &Value) -> (&'static str, i64) {
    let qid = v.get("quotaId").and_then(Value::as_str).unwrap_or("");
    let qmetric = v.get("quotaMetric").and_then(Value::as_str).unwrap_or("");
    let combined = format!("{qid} {qmetric}").to_ascii_lowercase();
    let is_day =
        combined.contains("perday") || combined.contains("per_day") || combined.contains("daily");
    let is_input_tok = combined.contains("input_token") || combined.contains("inputtoken");
    let is_output_tok = combined.contains("output_token") || combined.contains("outputtoken");
    let is_tok = is_input_tok || is_output_tok || combined.contains("token");
    match (is_tok, is_day) {
        (false, true) => ("rpd", DAY_MS),
        (false, false) => ("rpm", MINUTE_MS),
        (true, true) => ("tpd", DAY_MS),
        (true, false) if is_input_tok => ("itpm", MINUTE_MS),
        (true, false) if is_output_tok => ("otpm", MINUTE_MS),
        (true, false) => ("tpm", MINUTE_MS),
    }
}

/// Parses Gemini API rate-limit headers (when present) and 429 `google.rpc.QuotaFailure` /
/// `RetryInfo` bodies into a multi-constraint [`QuotaProfile`] (`RPM`, `TPM`, `RPD`).
///
/// Headerless `200 OK` responses return `None` — never fabricating synthetic zeroed buckets.
pub fn parse_gemini_quota_response<K: AsRef<str>, V: AsRef<str>>(
    headers: &[(K, V)],
    error_body: Option<&Value>,
    bucket_key: &str,
    display_name: &str,
    status_code: Option<u16>,
    now_ms: i64,
) -> Option<QuotaProfile> {
    let is_429 = status_code == Some(429)
        || error_body
            .and_then(|b| b.get("error"))
            .and_then(|e| e.get("code"))
            .and_then(Value::as_u64)
            == Some(429);
    let mut constraints: Vec<QuotaConstraint> = Vec::new();
    let mut retry_ms = parse_retry_after_ms(headers, now_ms);

    // Optional `x-ratelimit-*` headers (present on OpenAI-compatible and gateway Gemini surfaces).
    for (lim_h, rem_h, rst_h, cid, win) in [
        (
            "x-ratelimit-limit-requests",
            "x-ratelimit-remaining-requests",
            "x-ratelimit-reset-requests",
            "rpm",
            MINUTE_MS,
        ),
        (
            "x-ratelimit-limit-tokens",
            "x-ratelimit-remaining-tokens",
            "x-ratelimit-reset-tokens",
            "tpm",
            MINUTE_MS,
        ),
        (
            "x-ratelimit-limit-requests-per-day",
            "x-ratelimit-remaining-requests-per-day",
            "x-ratelimit-reset-requests-per-day",
            "rpd",
            DAY_MS,
        ),
    ] {
        let lim = header_f64(headers, lim_h);
        let rem = header_f64(headers, rem_h);
        let rst = header_get(headers, rst_h).and_then(|r| parse_ratelimit_reset_ms(r, now_ms));
        if lim.is_some() || rem.is_some() || rst.is_some() {
            constraints.push(rate_limit_constraint(cid, cid, win, rem, lim, rst, None));
        }
    }

    // Parse 429 `error.details` (`QuotaFailure` + `RetryInfo`).
    if let Some(details) = error_body
        .and_then(|b| b.get("error").or(Some(b)))
        .and_then(|e| e.get("details"))
        .and_then(Value::as_array)
    {
        for detail in details {
            let ty = detail.get("@type").and_then(Value::as_str).unwrap_or("");
            if ty.ends_with("google.rpc.RetryInfo") {
                if let Some(delay) = detail
                    .get("retryDelay")
                    .and_then(Value::as_str)
                    .and_then(parse_duration_ms)
                    .filter(|&ms| ms > 0)
                {
                    retry_ms = Some(retry_ms.map_or(delay, |prev| prev.max(delay)));
                }
            }
        }
        for detail in details {
            let ty = detail.get("@type").and_then(Value::as_str).unwrap_or("");
            if !ty.ends_with("google.rpc.QuotaFailure") {
                continue;
            }
            let Some(violations) = detail.get("violations").and_then(Value::as_array) else {
                continue;
            };
            for v in violations {
                let (cid, window_ms) = classify_gemini_quota_violation(v);
                let limit = v
                    .get("quotaValue")
                    .and_then(|qv| {
                        qv.as_f64().or_else(|| qv.as_str().and_then(|s| s.parse::<f64>().ok()))
                    })
                    .filter(|n| n.is_finite() && *n >= 0.0);
                let reset_at_ms = retry_ms.map(|ms| now_ms.saturating_add(ms));
                if let Some(QuotaConstraint::RateLimit {
                    retry_after_ms: ex_retry,
                    axes,
                    ..
                }) = constraints.iter_mut().find(|c| c.constraint_id() == cid)
                {
                    if let Some(ms) = retry_ms {
                        *ex_retry = Some(ex_retry.map_or(ms, |prev| prev.max(ms)));
                    }
                    if let Some(ax) = axes.first_mut() {
                        ax.remaining = Some(0.0);
                        if ax.limit <= 0.0 {
                            if let Some(lim) = limit {
                                ax.limit = lim;
                            }
                        }
                        if let Some(r) = reset_at_ms {
                            ax.reset_at_ms = Some(ax.reset_at_ms.map_or(r, |prev| prev.max(r)));
                        }
                    }
                } else {
                    constraints.push(QuotaConstraint::RateLimit {
                        id: cid.into(),
                        window_ms,
                        source: RateLimitSource::Rpc,
                        retry_after_ms: retry_ms,
                        axes: vec![RateAxisLimit {
                            unit: cid.into(),
                            limit: limit.unwrap_or(0.0),
                            remaining: Some(0.0),
                            reset_at_ms,
                            burndown_multiplier: None,
                        }],
                    });
                }
            }
        }
    }

    if is_429 {
        if constraints.is_empty() && retry_ms.is_none() {
            constraints.push(rate_limit_constraint(
                "resource_exhausted",
                "rpm",
                MINUTE_MS,
                Some(0.0),
                None,
                None,
                None,
            ));
        } else {
            attach_retry_after(&mut constraints, retry_ms, now_ms);
        }
    }

    if constraints.is_empty() {
        return None;
    }

    let meta = QuotaProfileMeta {
        source: Some(if is_429 {
            "gemini-quota-failure".into()
        } else {
            "gemini-ratelimit-headers".into()
        }),
        request_id: header_get(headers, "x-request-id")
            .or_else(|| header_get(headers, "x-goog-request-id"))
            .map(str::to_string),
        ..Default::default()
    }
    .to_value()
    .ok()
    .flatten();

    QuotaProfile {
        bucket_key: bucket_key.trim().to_string(),
        display_name: display_name.trim().to_string(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::Org,
        stale_after_ms: API_HEADER_STALE_AFTER_MS,
        updated_ms: now_ms.max(0),
        errors_429_tracked: true,
        circuit_open_until_ms: if is_429 {
            retry_ms.map(|ms| now_ms.saturating_add(ms))
        } else {
            None
        },
        constraints,
        health_signals: Some(tracked_health(is_429, now_ms)),
        meta,
        ..Default::default()
    }
    .normalized()
    .ok()
}

// ── Local engines (vLLM, SGLang, Ollama) ──────────────────────────────────────────────────────────

fn parse_prometheus_line(line: &str) -> Option<(&str, f64)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let (name, after_labels) = if let Some(brace_start) = trimmed.find('{') {
        let name = trimmed[..brace_start].trim();
        let mut in_quotes = false;
        let mut escaped = false;
        let mut close_idx = None;
        for (offset, ch) in trimmed[brace_start + 1..].char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' && in_quotes {
                escaped = true;
            } else if ch == '"' {
                in_quotes = !in_quotes;
            } else if ch == '}' && !in_quotes {
                close_idx = Some(brace_start + 1 + offset);
                break;
            }
        }
        let close = close_idx?;
        (name, trimmed[close + 1..].trim())
    } else {
        let mut parts = trimmed.split_whitespace();
        let name = parts.next()?;
        let rest = trimmed[name.len()..].trim();
        (name, rest)
    };
    if name.is_empty() {
        return None;
    }
    let val_tok = after_labels.split_whitespace().next()?;
    let val = val_tok.parse::<f64>().ok().filter(|v| v.is_finite())?;
    Some((name, val))
}

fn ratio_to_pct(v: f64) -> f64 {
    let pct = if v <= 1.0 { v * 100.0 } else { v };
    ((pct.clamp(0.0, 100.0)) * 100.0).round() / 100.0
}

fn build_local_engine_profile(
    engine: &str,
    bucket_key: &str,
    display_name: &str,
    constraint: QuotaConstraint,
    models: Vec<String>,
    now_ms: i64,
) -> Result<QuotaProfile, String> {
    let (cache_hit_pct, queue_depth) = match &constraint {
        QuotaConstraint::LocalCapacity { prefix_cache_hit_pct, queue_depth, .. } => {
            (*prefix_cache_hit_pct, *queue_depth)
        }
        _ => (None, None),
    };
    let meta = QuotaProfileMeta {
        source: Some(format!("{engine}-local-metrics")),
        local_engine: Some(engine.to_string()),
        models,
        refresh_cadence_ms: Some(LOCAL_ENGINE_STALE_AFTER_MS),
        ..Default::default()
    }
    .to_value()?;

    QuotaProfile {
        bucket_key: bucket_key.trim().to_string(),
        display_name: display_name.trim().to_string(),
        pool_kind: QuotaPoolKind::Cluster,
        sharing_scope: SharingScope::Isolated,
        stale_after_ms: LOCAL_ENGINE_STALE_AFTER_MS,
        updated_ms: now_ms.max(0),
        errors_429_tracked: false,
        constraints: vec![constraint],
        health_signals: Some(PoolHealthSignals {
            errors_429: CapabilityValue::unavailable(UnavailableReason::ProviderDoesNotReport),
            latency_p50_ms: CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
            errors_429_tracked: false,
            cache_hit_pct,
            queue_depth,
            ..Default::default()
        }),
        meta,
        ..Default::default()
    }
    .normalized()
}

/// Parses vLLM Prometheus `/metrics` exposition text into a `LocalEngine` [`QuotaProfile`].
pub fn parse_vllm_prometheus_metrics(
    text: &str,
    bucket_key: &str,
    display_name: &str,
    now_ms: i64,
) -> Option<QuotaProfile> {
    let mut kv_cache_max: Option<f64> = None;
    let mut running_sum: Option<f64> = None;
    let mut waiting_sum: Option<f64> = None;
    let mut prefix_hits: Option<f64> = None;
    let mut prefix_queries: Option<f64> = None;
    let mut decode_tps: Option<f64> = None;

    for line in text.lines() {
        let Some((name, val)) = parse_prometheus_line(line) else {
            continue;
        };
        if val < 0.0 {
            continue;
        }
        match name {
            "vllm:kv_cache_usage_perc" | "vllm:gpu_cache_usage_perc" => {
                let pct = ratio_to_pct(val);
                kv_cache_max = Some(kv_cache_max.map_or(pct, |p| p.max(pct)));
            }
            "vllm:num_requests_running" => {
                running_sum = Some(running_sum.unwrap_or(0.0) + val);
            }
            "vllm:num_requests_waiting" | "vllm:num_requests_swapped" => {
                waiting_sum = Some(waiting_sum.unwrap_or(0.0) + val);
            }
            "vllm:prefix_cache_hits_total"
            | "vllm:gpu_prefix_cache_hits_total"
            | "vllm:prefix_cache_hits" => {
                prefix_hits = Some(prefix_hits.unwrap_or(0.0) + val);
            }
            "vllm:prefix_cache_queries_total"
            | "vllm:gpu_prefix_cache_queries_total"
            | "vllm:prefix_cache_queries" => {
                prefix_queries = Some(prefix_queries.unwrap_or(0.0) + val);
            }
            "vllm:avg_generation_throughput_toks_per_s" => {
                decode_tps = Some(decode_tps.unwrap_or(0.0) + val);
            }
            _ => {}
        }
    }

    let prefix_cache_hit_pct = match (prefix_hits, prefix_queries) {
        (Some(h), Some(q)) if q > 0.0 => Some(((h / q).clamp(0.0, 1.0) * 10_000.0).round() / 100.0),
        _ => None,
    };
    if kv_cache_max.is_none()
        && running_sum.is_none()
        && waiting_sum.is_none()
        && prefix_cache_hit_pct.is_none()
        && decode_tps.is_none()
    {
        return None;
    }

    build_local_engine_profile(
        "vllm",
        bucket_key,
        display_name,
        QuotaConstraint::LocalCapacity {
            id: "local_capacity".into(),
            running_requests: running_sum.map(|v| v.round().max(0.0) as u64),
            concurrency_limit: None,
            queue_depth: waiting_sum.map(|v| v.round().max(0.0) as u64),
            kv_cache_util_pct: kv_cache_max,
            prefix_cache_hit_pct,
            loaded_vram_bytes: None,
            decode_tok_per_s: decode_tps,
        },
        Vec::new(),
        now_ms,
    )
    .ok()
}

/// Parses SGLang Prometheus `/metrics` exposition text into a `LocalEngine` [`QuotaProfile`].
pub fn parse_sglang_prometheus_metrics(
    text: &str,
    bucket_key: &str,
    display_name: &str,
    now_ms: i64,
) -> Option<QuotaProfile> {
    let mut kv_cache_max: Option<f64> = None;
    let mut running_sum: Option<f64> = None;
    let mut queue_sum: Option<f64> = None;
    let mut cache_hit_max: Option<f64> = None;
    let mut gen_tps: Option<f64> = None;

    for line in text.lines() {
        let Some((name, val)) = parse_prometheus_line(line) else {
            continue;
        };
        if val < 0.0 {
            continue;
        }
        match name {
            "sglang:token_usage" => {
                let pct = ratio_to_pct(val);
                kv_cache_max = Some(kv_cache_max.map_or(pct, |p| p.max(pct)));
            }
            "sglang:num_running_reqs" => {
                running_sum = Some(running_sum.unwrap_or(0.0) + val);
            }
            "sglang:num_queue_reqs" => {
                queue_sum = Some(queue_sum.unwrap_or(0.0) + val);
            }
            "sglang:cache_hit_rate" => {
                let pct = ratio_to_pct(val);
                cache_hit_max = Some(cache_hit_max.map_or(pct, |p| p.max(pct)));
            }
            "sglang:gen_throughput" => {
                gen_tps = Some(gen_tps.unwrap_or(0.0) + val);
            }
            _ => {}
        }
    }

    if kv_cache_max.is_none()
        && running_sum.is_none()
        && queue_sum.is_none()
        && cache_hit_max.is_none()
        && gen_tps.is_none()
    {
        return None;
    }

    build_local_engine_profile(
        "sglang",
        bucket_key,
        display_name,
        QuotaConstraint::LocalCapacity {
            id: "local_capacity".into(),
            running_requests: running_sum.map(|v| v.round().max(0.0) as u64),
            concurrency_limit: None,
            queue_depth: queue_sum.map(|v| v.round().max(0.0) as u64),
            kv_cache_util_pct: kv_cache_max,
            prefix_cache_hit_pct: cache_hit_max,
            loaded_vram_bytes: None,
            decode_tok_per_s: gen_tps,
        },
        Vec::new(),
        now_ms,
    )
    .ok()
}

/// Auto-detects vLLM vs SGLang Prometheus exposition metrics and builds a `LocalEngine` profile.
pub fn parse_local_prometheus_metrics(
    text: &str,
    bucket_key: &str,
    display_name: &str,
    now_ms: i64,
) -> Option<QuotaProfile> {
    parse_vllm_prometheus_metrics(text, bucket_key, display_name, now_ms)
        .or_else(|| parse_sglang_prometheus_metrics(text, bucket_key, display_name, now_ms))
}

/// Parses an Ollama `/api/ps` JSON response into a `LocalEngine` [`QuotaProfile`] with zero
/// synthetic cloud quota budgets.
pub fn parse_ollama_ps_json(
    body: &Value,
    bucket_key: &str,
    display_name: &str,
    now_ms: i64,
) -> Result<QuotaProfile, String> {
    let models_arr = body
        .get("models")
        .and_then(Value::as_array)
        .ok_or_else(|| "ollama /api/ps response must contain a 'models' array".to_string())?;
    let mut loaded_vram: u64 = 0;
    let mut names: Vec<String> = Vec::with_capacity(models_arr.len());
    for entry in models_arr {
        if let Some(vram) = entry
            .get("size_vram")
            .and_then(Value::as_u64)
            .or_else(|| entry.get("size").and_then(Value::as_u64))
        {
            loaded_vram = loaded_vram.saturating_add(vram);
        }
        if let Some(name) = entry
            .get("model")
            .or_else(|| entry.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            names.push(name.to_string());
        }
    }
    build_local_engine_profile(
        "ollama",
        bucket_key,
        display_name,
        QuotaConstraint::LocalCapacity {
            id: "local_capacity".into(),
            running_requests: Some(models_arr.len() as u64),
            concurrency_limit: None,
            queue_depth: None,
            kv_cache_util_pct: None,
            prefix_cache_hit_pct: None,
            loaded_vram_bytes: Some(loaded_vram),
            decode_tok_per_s: None,
        },
        names,
        now_ms,
    )
}

/// Observed usage and timing from an Ollama `/api/chat` or `/api/generate` completion payload.
#[derive(Debug, Clone, PartialEq)]
pub struct OllamaCompletionMetrics {
    pub tokens: TokenUsage,
    pub latency_ms: Option<u64>,
    pub ttft_ms: Option<u64>,
    pub decode_tok_per_s: Option<f64>,
}

/// Parses Ollama `prompt_eval_count`, `eval_count`, and nanosecond timing fields into typed metrics.
pub fn parse_ollama_completion_metrics(body: &Value) -> OllamaCompletionMetrics {
    let input_uncached = body.get("prompt_eval_count").and_then(Value::as_u64);
    let output_visible = body.get("eval_count").and_then(Value::as_u64);
    let total_ns = body.get("total_duration").and_then(Value::as_u64);
    let load_ns = body.get("load_duration").and_then(Value::as_u64);
    let prompt_ns = body.get("prompt_eval_duration").and_then(Value::as_u64);
    let eval_ns = body.get("eval_duration").and_then(Value::as_u64);

    let latency_ms = total_ns.map(|ns| ns / 1_000_000);
    let ttft_ms = match (load_ns, prompt_ns) {
        (None, None) => None,
        (l, p) => Some(l.unwrap_or(0).saturating_add(p.unwrap_or(0)) / 1_000_000),
    };
    let decode_tok_per_s = match (output_visible, eval_ns) {
        (Some(toks), Some(ns)) if ns > 0 => {
            let tps = (toks as f64) / ((ns as f64) / 1_000_000_000.0);
            tps.is_finite().then(|| (tps * 100.0).round() / 100.0)
        }
        _ => None,
    };
    OllamaCompletionMetrics {
        tokens: TokenUsage { input_uncached, output_visible, ..Default::default() },
        latency_ms,
        ttft_ms,
        decode_tok_per_s,
    }
}

/// Produces an explicit `StaleOrUnreachable` [`QuotaProfile`] when a local engine (`vllm`,
/// `sglang`, `ollama`) cannot be contacted — zero fake cloud buckets, zero crashes on callers.
pub fn unreachable_local_engine_profile(
    engine: &str,
    bucket_key: &str,
    display_name: &str,
    now_ms: i64,
) -> Result<QuotaProfile, String> {
    let eng = engine.trim();
    let meta = QuotaProfileMeta {
        source: Some(format!("{eng}-unreachable")),
        local_engine: (!eng.is_empty()).then(|| eng.to_string()),
        note: Some("local engine unreachable".into()),
        ..Default::default()
    }
    .to_value()?;
    QuotaProfile {
        bucket_key: bucket_key.trim().to_string(),
        display_name: display_name.trim().to_string(),
        pool_kind: QuotaPoolKind::Cluster,
        sharing_scope: SharingScope::Isolated,
        stale_after_ms: LOCAL_ENGINE_STALE_AFTER_MS,
        // Mark immediately stale/unreachable relative to `now_ms` without negative timestamps.
        updated_ms: now_ms.saturating_sub(LOCAL_ENGINE_STALE_AFTER_MS + 1).max(0),
        errors_429_tracked: false,
        constraints: Vec::new(),
        health_signals: Some(PoolHealthSignals {
            errors_429: CapabilityValue::unavailable(UnavailableReason::StaleOrUnreachable),
            latency_p50_ms: CapabilityValue::unavailable(UnavailableReason::StaleOrUnreachable),
            errors_429_tracked: false,
            ..Default::default()
        }),
        meta,
        ..Default::default()
    }
    .normalized()
}

// ── Unified live-response quota adapter ───────────────────────────────────────────────────────────

/// Dispatches response headers (and optional error body) to the matching OSS provider quota
/// adapter and emits both the normalized [`QuotaProfile`] and its per-constraint
/// [`QuotaSnapshot`] rows. Returns `None` when the provider emits no quota signal on this response.
pub fn parse_provider_quota_observation<K: AsRef<str>, V: AsRef<str>>(
    bucket_key: &str,
    display_name: &str,
    headers: &[(K, V)],
    error_body: Option<&Value>,
    status_code: Option<u16>,
    now_ms: i64,
) -> Option<(QuotaProfile, Vec<QuotaSnapshot>)> {
    let mut parts = bucket_key.trim().splitn(3, ':');
    let p = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let s_raw = parts.next().unwrap_or("").trim();
    let s = if s_raw.is_empty() { "api" } else { s_raw };
    let b = parts.next().unwrap_or("").trim();
    if p.is_empty() || b.is_empty() {
        return None;
    }
    let bucket_key = canonical_quota_bucket_key(&p, s, b);
    let label = if display_name.trim().is_empty() { b } else { display_name.trim() };
    let profile = match p.as_str() {
        "anthropic" => {
            parse_anthropic_ratelimit_headers(headers, &bucket_key, label, status_code, now_ms)
        }
        "gemini" | "google-genai" => parse_gemini_quota_response(
            headers,
            error_body,
            &bucket_key,
            label,
            status_code,
            now_ms,
        ),
        "openai" => {
            parse_openai_ratelimit_headers(headers, &bucket_key, label, status_code, now_ms)
        }
        "vllm" | "sglang" | "ollama" | "local" => None,
        _ => parse_openai_ratelimit_headers(headers, &bucket_key, label, status_code, now_ms)
            .or_else(|| {
                parse_anthropic_ratelimit_headers(headers, &bucket_key, label, status_code, now_ms)
            }),
    }?;
    let snaps = snapshots_from_profile(&profile);
    Some((profile, snaps))
}
