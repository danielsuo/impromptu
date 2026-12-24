//! Unified `effective_bucket_key` usage, cost, quota, and incremental `.jsonl` transcript cursor
//! extraction for `plugins/claude` (shared `ANTHROPIC_API_KEY` `key_fp8` buckets vs isolated
//! `5h`/`7d` OAuth subscription windows, `LiveTurn > HarnessTranscript` deduplication, and
//! `billed_usd` vs `shadow_usd` accounting).

use crate::config::{CLAUDE_PROVIDER_FAMILY, PLUGIN_NAME};
use impromptu_agents::usage_bridge::{compute_key_fp8, effective_bucket_keys, UsageBridge};
use impromptu_agents::wire::{
    agent_origin, validate_identifier_slug, AgentUsageEvent, AgentUsageReport, CredentialBinding,
    DisjointTokenUsage, QuotaConstraint, QuotaPoolKind, QuotaProfile, QuotaSnapshot, SharingScope,
    TokenJob, UsageCallOutcome, UsageContextTier, UsageCost, UsageCostSource, UsageProvenance,
    UsageSourceKind, UsageTarget,
};
use impromptu_core::redact::{
    redact_exact_literals, redact_json, redact_secrets, ZeroizingSecret, MIN_LITERAL_SECRET_LEN,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const WINDOW_5H_ID: &str = "window_5h";
pub const WINDOW_7D_ID: &str = "window_7d";
pub const WINDOW_OPUS_7D_ID: &str = "model_opus_7d";
pub const WINDOW_SONNET_7D_ID: &str = "model_sonnet_7d";
pub const WINDOW_OAUTH_APPS_7D_ID: &str = "model_oauth_apps_7d";
pub const WINDOW_COWORK_7D_ID: &str = "model_cowork_7d";
pub const WINDOW_5H_MS: i64 = 5 * 60 * 60 * 1_000;
pub const WINDOW_7D_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
pub const DEFAULT_QUOTA_STALE_AFTER_MS: i64 = 15 * 60 * 1_000;
pub const CLAUDE_LONG_CONTEXT_THRESHOLD_TOKENS: u64 = 200_000;
pub const DEFAULT_SUBSCRIPTION_ACCOUNT: &str = "default";
const CURSOR_HASH_PREFIX_BYTES: usize = 512;

/// Zeroing in-memory exact-literal secret scrubber delegating to [`impromptu_core::redact`].
#[derive(Clone, Default)]
pub struct LiteralRedactor {
    literals: Vec<ZeroizingSecret>,
}

impl std::fmt::Debug for LiteralRedactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiteralRedactor")
            .field("literal_count", &self.literals.len())
            .finish()
    }
}

impl LiteralRedactor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, secret: &str) {
        let trimmed = secret.trim();
        if trimmed.len() < MIN_LITERAL_SECRET_LEN {
            return;
        }
        if !self.literals.iter().any(|e| e.as_str() == trimmed) {
            self.literals.push(ZeroizingSecret::new(trimmed));
        }
    }

    pub fn scrub_str(&self, input: &str) -> String {
        if input.is_empty() {
            return String::new();
        }
        if self.literals.is_empty() {
            return redact_secrets(input);
        }
        let refs: Vec<&str> = self.literals.iter().map(ZeroizingSecret::as_str).collect();
        redact_secrets(&redact_exact_literals(input, &refs))
    }

    pub fn scrub_json(&self, value: &Value) -> Value {
        let base = redact_json(value);
        if self.literals.is_empty() {
            return base;
        }
        self.scrub_literals_in_value(base)
    }

    fn scrub_literals_in_value(&self, value: Value) -> Value {
        match value {
            Value::String(s) => Value::String(self.scrub_str(&s)),
            Value::Array(items) => Value::Array(
                items
                    .into_iter()
                    .map(|v| self.scrub_literals_in_value(v))
                    .collect(),
            ),
            Value::Object(map) => {
                let mut out = Map::with_capacity(map.len());
                for (k, v) in map {
                    out.insert(k, self.scrub_literals_in_value(v));
                }
                Value::Object(out)
            }
            other => other,
        }
    }
}

/// Normalizes an arbitrary account label (such as email or UUID) into a valid slug.
pub fn normalize_account_slug(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_SUBSCRIPTION_ACCOUNT.to_string();
    };
    if let Ok(valid) = validate_identifier_slug("account_id", s) {
        return valid;
    }
    let mut slug = String::with_capacity(s.len().min(64));
    for ch in s.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || matches!(lower, '-' | '_' | '.')
        {
            slug.push(lower);
        } else if !slug.is_empty() && !slug.ends_with('_') {
            slug.push('_');
        }
        if slug.len() == 64 {
            break;
        }
    }
    let trimmed = slug.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    validate_identifier_slug("account_id", trimmed)
        .unwrap_or_else(|_| DEFAULT_SUBSCRIPTION_ACCOUNT.to_string())
}

/// Builds a shared Anthropic API-key [`CredentialBinding`] using only irreversible 8-hex HMAC
/// `key_fp8` (never persisting plaintext secret bytes).
pub fn api_key_credential(
    host_salt: &[u8],
    api_key_secret: &str,
    scope: Option<&str>,
) -> Result<CredentialBinding, String> {
    let key_fp8 = compute_key_fp8(host_salt, api_key_secret)?;
    let clean_scope = match scope.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(validate_identifier_slug("api_key.scope", raw)?),
        None => None,
    };
    Ok(CredentialBinding::ApiKey {
        key_fp8,
        scope: clean_scope,
    })
}

/// Builds an isolated Claude OAuth subscription [`CredentialBinding`] covering the standard
/// rolling `window_5h` and `window_7d` windows plus any observed model-specific windows.
pub fn subscription_credential(
    account_id: Option<&str>,
    plan_tier: Option<&str>,
    extra_windows: &[String],
) -> CredentialBinding {
    let acct = normalize_account_slug(account_id);
    let mut seen = BTreeSet::new();
    let mut windows = Vec::with_capacity(2 + extra_windows.len());
    for w in [WINDOW_5H_ID, WINDOW_7D_ID]
        .into_iter()
        .chain(extra_windows.iter().map(String::as_str))
    {
        if let Ok(valid) = validate_identifier_slug("subscription.window", w) {
            if seen.insert(valid.clone()) {
                windows.push(valid);
            }
        }
    }
    CredentialBinding::Subscription {
        account_id: acct,
        plan_tier: plan_tier
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        windows,
    }
}

/// Resolves `(primary, secondary)` canonical `effective_bucket_key`s for a Claude credential.
pub fn claude_bucket_keys(credential: &CredentialBinding) -> Result<(String, Vec<String>), String> {
    effective_bucket_keys(CLAUDE_PROVIDER_FAMILY, PLUGIN_NAME, credential)
}

/// Canonical request-level deduplication key shared between `LiveTurn` and `HarnessTranscript`.
pub fn claude_request_dedup_key(request_id: &str) -> String {
    format!("claude:req:{}", request_id.trim())
}

/// Canonical turn-level deduplication key when no upstream API `request_id` was emitted.
pub fn claude_turn_dedup_key(session_id: &str, turn_id: &str) -> String {
    format!("claude:{}:{}", session_id.trim(), turn_id.trim())
}

fn u64_any(obj: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_u64))
}

/// Extracts disjoint [`DisjointTokenUsage`] from Anthropic/Claude `usage` or `modelUsage` JSON
/// without double-counting `cache_creation_input_tokens` vs `ephemeral_{5m,1h}_input_tokens`.
pub fn extract_disjoint_tokens(value: &Value) -> DisjointTokenUsage {
    let Some(obj) = value.as_object() else {
        return DisjointTokenUsage::default();
    };
    let uncached = u64_any(
        obj,
        &["input_tokens", "inputTokens", "uncached_input_tokens"],
    )
    .unwrap_or(0);
    let cache_read = u64_any(
        obj,
        &[
            "cache_read_input_tokens",
            "cacheReadInputTokens",
            "cache_read_tokens",
        ],
    )
    .unwrap_or(0);
    let total_cache_write = u64_any(
        obj,
        &[
            "cache_creation_input_tokens",
            "cacheCreationInputTokens",
            "cache_write_tokens",
        ],
    )
    .unwrap_or(0);
    let nested_cc = obj
        .get("cache_creation")
        .or_else(|| obj.get("cacheCreation"))
        .and_then(Value::as_object);
    let explicit_5m = nested_cc
        .and_then(|cc| u64_any(cc, &["ephemeral_5m_input_tokens", "ephemeral5mInputTokens"]))
        .or_else(|| {
            u64_any(
                obj,
                &[
                    "cache_write_5m_tokens",
                    "ephemeral_5m_input_tokens",
                    "cacheCreation5mInputTokens",
                ],
            )
        });
    let explicit_1h = nested_cc
        .and_then(|cc| u64_any(cc, &["ephemeral_1h_input_tokens", "ephemeral1hInputTokens"]))
        .or_else(|| {
            u64_any(
                obj,
                &[
                    "cache_write_1h_tokens",
                    "ephemeral_1h_input_tokens",
                    "cacheCreation1hInputTokens",
                ],
            )
        });
    let (cache_write_5m, cache_write_1h) = match (explicit_5m, explicit_1h) {
        (None, None) => (total_cache_write, 0),
        (c5, c1) => {
            let w5 = c5.unwrap_or(0);
            let w1 = c1.unwrap_or(0);
            let split_sum = w5.saturating_add(w1);
            let remainder = total_cache_write.saturating_sub(split_sum);
            (w5.saturating_add(remainder), w1)
        }
    };
    let output = u64_any(obj, &["output_tokens", "outputTokens"]).unwrap_or(0);
    let thinking = u64_any(
        obj,
        &[
            "thinking_tokens",
            "thinkingTokens",
            "reasoning_output_tokens",
        ],
    )
    .unwrap_or(0);
    let tool_input = u64_any(obj, &["tool_input_tokens", "toolInputTokens"])
        .or_else(|| {
            obj.get("server_tool_use")
                .or_else(|| obj.get("serverToolUse"))
                .and_then(Value::as_object)
                .map(|stu| {
                    u64_any(stu, &["web_search_requests", "webSearchRequests"]).unwrap_or(0)
                        + u64_any(stu, &["web_fetch_requests", "webFetchRequests"]).unwrap_or(0)
                })
                .filter(|v| *v > 0)
        })
        .unwrap_or(0);

    let mut usage = DisjointTokenUsage {
        uncached_input_tokens: uncached,
        cache_read_tokens: cache_read,
        cache_write_5m_tokens: cache_write_5m,
        cache_write_1h_tokens: cache_write_1h,
        output_tokens: output,
        thinking_tokens: thinking,
        tool_input_tokens: tool_input,
        total_tokens: None,
        service_units: 0,
    };
    let computed = usage.computed_total_tokens();
    if let Some(reported_total) = u64_any(obj, &["total_tokens", "totalTokens"]) {
        if reported_total >= computed {
            usage.total_tokens = Some(reported_total);
        }
    }
    usage
}

/// Evaluates Claude's `> 200k` long-context pricing cliff strictly per single API call (never
/// triggered by summing multiple `< 200k` steps across a multi-step turn).
pub fn classify_context_tier(single_call_prompt_tokens: u64) -> UsageContextTier {
    if single_call_prompt_tokens > CLAUDE_LONG_CONTEXT_THRESHOLD_TOKENS {
        UsageContextTier::LongContext
    } else {
        UsageContextTier::Standard
    }
}

struct ClaudeRateCard {
    input_per_mtok: f64,
    output_per_mtok: f64,
}

fn rate_card_for_model(model: &str, tier: UsageContextTier) -> ClaudeRateCard {
    let lower = model.trim().to_ascii_lowercase();
    let is_long = tier == UsageContextTier::LongContext;
    if lower.contains("opus") {
        if lower.contains("4-5")
            || lower.contains("4.5")
            || lower.contains("4-6")
            || lower.contains("4.6")
            || lower == "opus"
        {
            if is_long {
                ClaudeRateCard {
                    input_per_mtok: 10.0,
                    output_per_mtok: 37.5,
                }
            } else {
                ClaudeRateCard {
                    input_per_mtok: 5.0,
                    output_per_mtok: 25.0,
                }
            }
        } else {
            ClaudeRateCard {
                input_per_mtok: 15.0,
                output_per_mtok: 75.0,
            }
        }
    } else if lower.contains("haiku") {
        ClaudeRateCard {
            input_per_mtok: 1.0,
            output_per_mtok: 5.0,
        }
    } else if is_long {
        // Default / Sonnet family >200k tier.
        ClaudeRateCard {
            input_per_mtok: 6.0,
            output_per_mtok: 22.5,
        }
    } else {
        // Default / Sonnet family standard tier.
        ClaudeRateCard {
            input_per_mtok: 3.0,
            output_per_mtok: 15.0,
        }
    }
}

/// Computes USD cost from disjoint token leaves using Claude cache multipliers (`0.1x` read,
/// `1.25x` 5m write, `2.0x` 1h write).
pub fn estimate_claude_cost_usd(
    model: &str,
    tokens: &DisjointTokenUsage,
    tier: UsageContextTier,
) -> f64 {
    let r = rate_card_for_model(model, tier);
    let in_cost = (tokens.uncached_input_tokens as f64 * r.input_per_mtok
        + tokens.cache_read_tokens as f64 * (r.input_per_mtok * 0.1)
        + tokens.cache_write_5m_tokens as f64 * (r.input_per_mtok * 1.25)
        + tokens.cache_write_1h_tokens as f64 * (r.input_per_mtok * 2.0))
        / 1_000_000.0;
    let out_tokens = tokens.output_tokens.saturating_add(tokens.thinking_tokens);
    let out_cost = (out_tokens as f64 * r.output_per_mtok) / 1_000_000.0;
    let total = in_cost + out_cost;
    // Round to nanodollar precision for deterministic cross-platform accounting.
    (total * 1_000_000_000.0).round() / 1_000_000_000.0
}

/// Builds normalized [`UsageCost`]:
/// - `ApiKey` / `Enterprise`: populates `billed_usd` (`RuntimeReported` or `PriceSchedule`),
///   leaving `shadow_usd = None`.
/// - `Subscription`: leaves `billed_usd = None` (0.0 in billed rollups) and populates computed
///   `shadow_usd` (`SubscriptionShadow`).
pub fn build_usage_cost(
    credential: &CredentialBinding,
    model: &str,
    tokens: &DisjointTokenUsage,
    tier: UsageContextTier,
    reported_cost_usd: Option<f64>,
) -> UsageCost {
    let clean_reported = reported_cost_usd.filter(|v| v.is_finite() && *v >= 0.0);
    match credential {
        CredentialBinding::Subscription { .. } => {
            let shadow = clean_reported
                .filter(|v| *v > 0.0)
                .unwrap_or_else(|| estimate_claude_cost_usd(model, tokens, tier));
            UsageCost {
                billed_usd: None,
                shadow_usd: Some(shadow),
                cost_source: UsageCostSource::SubscriptionShadow,
            }
        }
        CredentialBinding::ApiKey { .. } | CredentialBinding::Enterprise { .. } => {
            match clean_reported {
                Some(billed) => UsageCost {
                    billed_usd: Some(billed),
                    shadow_usd: None,
                    cost_source: UsageCostSource::RuntimeReported,
                },
                None => UsageCost {
                    billed_usd: Some(estimate_claude_cost_usd(model, tokens, tier)),
                    shadow_usd: None,
                    cost_source: UsageCostSource::PriceSchedule,
                },
            }
        }
    }
}

/// Maps a known Claude Code rolling `rateLimitType` identifier to its canonical `(window_id, window_ms)`.
/// Returns `None` for non-window or unrecognized types (for example `"overage"`) so they never
/// overwrite a healthy `window_5h` [`QuotaProfile`] or [`QuotaSnapshot`].
pub fn window_spec_for_rate_limit_type(raw: &str) -> Option<(&'static str, i64)> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "five_hour" | "5h" | "window_5h" => Some((WINDOW_5H_ID, WINDOW_5H_MS)),
        "seven_day" | "7d" | "window_7d" => Some((WINDOW_7D_ID, WINDOW_7D_MS)),
        "seven_day_opus" | "opus_7d" | "model_opus_7d" => Some((WINDOW_OPUS_7D_ID, WINDOW_7D_MS)),
        "seven_day_sonnet" | "sonnet_7d" | "model_sonnet_7d" => {
            Some((WINDOW_SONNET_7D_ID, WINDOW_7D_MS))
        }
        "seven_day_oauth_apps" | "oauth_apps_7d" | "model_oauth_apps_7d" => {
            Some((WINDOW_OAUTH_APPS_7D_ID, WINDOW_7D_MS))
        }
        "seven_day_cowork" | "cowork_7d" | "model_cowork_7d" => {
            Some((WINDOW_COWORK_7D_ID, WINDOW_7D_MS))
        }
        _ => None,
    }
}

/// Builds default `window_5h` and `window_7d` subscription [`QuotaProfile`]s with honest `None`
/// ceilings when no live utilization header has been observed yet (never fabricating zeros).
pub fn subscription_window_profiles(
    credential: &CredentialBinding,
    ts_ms: i64,
) -> Result<Vec<QuotaProfile>, String> {
    let CredentialBinding::Subscription {
        account_id,
        plan_tier,
        windows,
    } = credential
    else {
        return Ok(Vec::new());
    };
    let (primary, secondary) = claude_bucket_keys(credential)?;
    let all_keys: Vec<String> = std::iter::once(primary).chain(secondary).collect();
    let tier_suffix = plan_tier
        .as_deref()
        .map(|t| format!(" ({t})"))
        .unwrap_or_default();
    let now = ts_ms.max(0);
    let mut profiles = Vec::with_capacity(all_keys.len());
    for (idx, bucket_key) in all_keys.into_iter().enumerate() {
        let win_id = windows
            .get(idx)
            .map(String::as_str)
            .or_else(|| bucket_key.rsplit(':').next())
            .unwrap_or(WINDOW_5H_ID)
            .to_string();
        let window_ms = window_spec_for_rate_limit_type(&win_id).map_or_else(
            || {
                if win_id.contains("7d") {
                    WINDOW_7D_MS
                } else {
                    WINDOW_5H_MS
                }
            },
            |(_, ms)| ms,
        );
        let profile = QuotaProfile {
            bucket_key,
            rollup_group: Some(format!("claude:sub:{account_id}")),
            display_name: format!("Claude {account_id}{tier_suffix} {win_id}"),
            pool_kind: QuotaPoolKind::Account,
            sharing_scope: SharingScope::Isolated,
            stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
            updated_ms: now,
            errors_429_tracked: true,
            constraints: vec![QuotaConstraint::RollingBudget {
                id: win_id.to_string(),
                window_ms,
                unit: "fraction".to_string(),
                remaining_fraction: None,
                remaining_units: None,
                limit_units: None,
                reset_at_ms: None,
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: Vec::new(),
            }],
            ..Default::default()
        }
        .normalized()?;
        profiles.push(profile);
    }
    Ok(profiles)
}

/// Parsed live `rate_limit_event` observation containing normalized profile + snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedRateLimit {
    pub window_id: String,
    pub rejected: bool,
    pub profile: QuotaProfile,
    pub snapshot: QuotaSnapshot,
}

fn parse_reset_ms(obj: &Map<String, Value>) -> Option<i64> {
    if let Some(ms) = obj
        .get("resets_at_ms")
        .or_else(|| obj.get("resetsAtMs"))
        .and_then(Value::as_i64)
    {
        return (ms > 0).then_some(ms);
    }
    if let Some(sec) = obj
        .get("resetsAt")
        .or_else(|| obj.get("resets_at"))
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
    {
        if sec <= 0 {
            return None;
        }
        // Treat values >= 1e12 as already-milliseconds, otherwise epoch seconds.
        return Some(if sec >= 1_000_000_000_000 {
            sec
        } else {
            sec.saturating_mul(1_000)
        });
    }
    None
}

/// Parses a Claude Code `rate_limit_event` frame into a normalized [`QuotaProfile`] and
/// [`QuotaSnapshot`] bound to the active credential's `effective_bucket_key`.
pub fn parse_rate_limit_event(
    frame: &Value,
    credential: &CredentialBinding,
    ts_ms: i64,
) -> Result<Option<ParsedRateLimit>, String> {
    let info = frame
        .get("rate_limit_info")
        .or_else(|| frame.get("rateLimitInfo"))
        .unwrap_or(frame);
    let Some(obj) = info.as_object() else {
        return Ok(None);
    };
    let raw_type = obj
        .get("rateLimitType")
        .or_else(|| obj.get("rate_limit_type"))
        .or_else(|| obj.get("window"))
        .and_then(Value::as_str);
    let (win_id, window_ms) = match raw_type {
        Some(rt) => match window_spec_for_rate_limit_type(rt) {
            Some(spec) => spec,
            None => return Ok(None),
        },
        None => (WINDOW_5H_ID, WINDOW_5H_MS),
    };
    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("allowed");
    let rejected = status.eq_ignore_ascii_case("rejected")
        || status.eq_ignore_ascii_case("rate_limited")
        || status.eq_ignore_ascii_case("exhausted");

    let remaining_fraction = obj
        .get("remaining_fraction")
        .or_else(|| obj.get("remainingFraction"))
        .and_then(Value::as_f64)
        .filter(|f| f.is_finite())
        .map(|f| f.clamp(0.0, 1.0))
        .or_else(|| {
            obj.get("utilization")
                .and_then(Value::as_f64)
                .filter(|u| u.is_finite())
                .map(|u| {
                    let frac = if u > 1.0 && u <= 100.0 { u / 100.0 } else { u };
                    (1.0 - frac).clamp(0.0, 1.0)
                })
        })
        .or_else(|| rejected.then_some(0.0));
    let reset_at_ms = parse_reset_ms(obj);
    let now = ts_ms.max(0);

    let (bucket_key, rollup_group, display_name, sharing_scope) = match credential {
        CredentialBinding::Subscription {
            account_id,
            plan_tier,
            ..
        } => {
            let single = CredentialBinding::Subscription {
                account_id: account_id.clone(),
                plan_tier: plan_tier.clone(),
                windows: vec![win_id.to_string()],
            };
            let (bk, _) = claude_bucket_keys(&single)?;
            let tier = plan_tier
                .as_deref()
                .map(|t| format!(" ({t})"))
                .unwrap_or_default();
            (
                bk,
                Some(format!("claude:sub:{account_id}")),
                format!("Claude {account_id}{tier} {win_id}"),
                SharingScope::Isolated,
            )
        }
        CredentialBinding::ApiKey { key_fp8, .. } => {
            let (bk, _) = claude_bucket_keys(credential)?;
            (
                bk,
                None,
                format!("Anthropic API key {key_fp8}"),
                SharingScope::SharedUser,
            )
        }
        CredentialBinding::Enterprise { pool_key, .. } => {
            let (bk, _) = claude_bucket_keys(credential)?;
            (
                bk,
                None,
                format!("Anthropic pool {pool_key}"),
                SharingScope::SharedPool,
            )
        }
    };

    let profile = QuotaProfile {
        bucket_key: bucket_key.clone(),
        rollup_group,
        display_name,
        pool_kind: QuotaPoolKind::Account,
        sharing_scope,
        stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
        updated_ms: now,
        errors_429_tracked: true,
        circuit_open_until_ms: if rejected { reset_at_ms } else { None },
        constraints: vec![QuotaConstraint::RollingBudget {
            id: win_id.to_string(),
            window_ms,
            unit: "fraction".to_string(),
            remaining_fraction,
            remaining_units: None,
            limit_units: None,
            reset_at_ms,
            burn_pct_per_hr: None,
            eta_to_exhaust_ms: None,
            scopes_sharing_cap: Vec::new(),
        }],
        ..Default::default()
    }
    .normalized()?;

    let snapshot = QuotaSnapshot {
        id: QuotaSnapshot::canonical_id(&bucket_key, win_id, now),
        bucket_key,
        constraint_id: win_id.to_string(),
        ts_ms: now,
        remaining_fraction,
        reset_at_ms,
        errors_429: u64::from(rejected),
        ..Default::default()
    }
    .normalized()?;

    Ok(Some(ParsedRateLimit {
        window_id: win_id.to_string(),
        rejected,
        profile,
        snapshot,
    }))
}

/// Inputs for building a live-turn [`AgentUsageReport`].
pub struct LiveUsageInput<'a> {
    pub session_id: &'a str,
    pub turn_id: &'a str,
    pub model: &'a str,
    pub credential: &'a CredentialBinding,
    pub tokens: DisjointTokenUsage,
    pub max_single_call_prompt_tokens: u64,
    pub reported_cost_usd: Option<f64>,
    pub duration_ms: u64,
    pub rate_limited: bool,
    pub retry_after_ms: Option<u64>,
    pub request_id: Option<String>,
    pub fast_mode: bool,
    pub quota_profiles: Vec<QuotaProfile>,
    pub quota_snapshots: Vec<QuotaSnapshot>,
}

pub fn build_live_usage_report(input: LiveUsageInput<'_>) -> AgentUsageReport {
    let tier = classify_context_tier(input.max_single_call_prompt_tokens);
    let cost = build_usage_cost(
        input.credential,
        input.model,
        &input.tokens,
        tier,
        input.reported_cost_usd,
    );
    let req_id = input
        .request_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let dedup_key = match &req_id {
        Some(rid) => claude_request_dedup_key(rid),
        None => claude_turn_dedup_key(input.session_id, input.turn_id),
    };
    AgentUsageReport {
        provider_family: CLAUDE_PROVIDER_FAMILY.to_string(),
        model: input.model.trim().to_string(),
        credential: input.credential.clone(),
        tokens: input.tokens,
        cost,
        call: UsageCallOutcome {
            duration_ms: input.duration_ms,
            status_code: if input.rate_limited { Some(429) } else { None },
            rate_limited: input.rate_limited,
            retry_after_ms: input.retry_after_ms,
        },
        source_kind: UsageSourceKind::LiveTurn,
        context_tier: tier,
        fast_mode: input.fast_mode,
        dedup_key: Some(dedup_key),
        request_id: req_id,
        quota_profiles: input.quota_profiles,
        quota_snapshots: input.quota_snapshots,
        extra: Value::Object(Map::new()),
    }
}

/// Builds an [`AgentUsageEvent`] for a secondary model observed in multi-model `modelUsage`
/// (such as a Haiku subagent spawned during an Opus turn).
pub struct SecondaryModelUsageInput<'a> {
    pub agent_id: &'a str,
    pub session_id: &'a str,
    pub turn_id: &'a str,
    pub task_id: Option<&'a str>,
    pub host: &'a str,
    pub ts_ms: i64,
    pub model: &'a str,
    pub credential: &'a CredentialBinding,
    pub tokens: DisjointTokenUsage,
    pub reported_cost_usd: Option<f64>,
}

pub fn build_secondary_model_event(
    input: SecondaryModelUsageInput<'_>,
) -> Result<AgentUsageEvent, String> {
    let (primary, secondary) = claude_bucket_keys(input.credential)?;
    let tier = UsageContextTier::Standard;
    let cost = build_usage_cost(
        input.credential,
        input.model,
        &input.tokens,
        tier,
        input.reported_cost_usd,
    );
    let dedup_key = format!(
        "claude:{}:{}:model:{}",
        input.session_id.trim(),
        input.turn_id.trim(),
        input.model.trim()
    );
    Ok(AgentUsageEvent {
        id: AgentUsageEvent::compute_id(&dedup_key),
        ts_ms: input.ts_ms,
        dedup_key,
        provenance: UsageProvenance {
            agent_id: input.agent_id.to_string(),
            session_id: Some(input.session_id.to_string()),
            turn_id: Some(input.turn_id.to_string()),
            turn_seq: None,
            task_id: input.task_id.map(str::to_string),
            job: TokenJob::Scouting,
            host: input.host.to_string(),
            source_kind: UsageSourceKind::LiveTurn,
            request_id: None,
        },
        target: UsageTarget {
            runtime_id: PLUGIN_NAME.to_string(),
            provider_family: CLAUDE_PROVIDER_FAMILY.to_string(),
            model: input.model.trim().to_string(),
            credential: input.credential.clone(),
            effective_bucket_key: primary,
            secondary_bucket_keys: secondary,
            context_tier: tier,
            fast_mode: false,
        },
        tokens: input.tokens,
        cost,
        call: UsageCallOutcome::default(),
        extra: Value::Object(Map::new()),
    })
}

/// Incremental byte-offset cursor for Claude Code `~/.claude/projects/**/*.jsonl` transcripts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TranscriptCursor {
    pub path: String,
    pub byte_offset: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix_sha256: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TranscriptScanResult {
    pub events: Vec<AgentUsageEvent>,
    pub cursors: Vec<TranscriptCursor>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<QuotaProfile>,
    pub malformed_lines: u64,
}

/// Context for scanning Claude Code `.jsonl` transcript files.
pub struct TranscriptScanContext<'a> {
    pub credential: &'a CredentialBinding,
    pub agent_id: &'a str,
    pub session_id_override: Option<&'a str>,
    pub task_id: Option<&'a str>,
    pub host: &'a str,
    pub fallback_ts_ms: i64,
    pub is_subagent: bool,
}

fn compute_prefix_hash(file: &mut File, file_len: u64) -> Result<Option<String>, String> {
    let want = (file_len as usize).min(CURSOR_HASH_PREFIX_BYTES);
    if want == 0 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("seek transcript start: {e}"))?;
    let mut buf = vec![0u8; want];
    file.read_exact(&mut buf)
        .map_err(|e| format!("read transcript prefix: {e}"))?;
    let mut h = Sha256::new();
    h.update(&buf);
    Ok(Some(hex::encode(&h.finalize()[..8])))
}

/// Howard Hinnant's proleptic Gregorian civil-to-days conversion (days since `1970-01-01`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let (m, d) = (i64::from(month), i64::from(day));
    let y = if m <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_ascii_digits_u32(slice: &str) -> Option<u32> {
    (!slice.is_empty() && slice.bytes().all(|b| b.is_ascii_digit()))
        .then(|| slice.parse::<u32>().ok())
        .flatten()
}

fn parse_rfc3339_offset_sec(tz: &str) -> Option<i64> {
    if matches!(tz, "Z" | "z") {
        return Some(0);
    }
    let tb = tz.as_bytes();
    let sign: i64 = match *tb.first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (oh, om) = if tb.len() == 6 && tb[3] == b':' {
        (
            parse_ascii_digits_u32(tz.get(1..3)?)?,
            parse_ascii_digits_u32(tz.get(4..6)?)?,
        )
    } else if tb.len() == 5 {
        (
            parse_ascii_digits_u32(tz.get(1..3)?)?,
            parse_ascii_digits_u32(tz.get(3..5)?)?,
        )
    } else {
        return None;
    };
    if oh > 23 || om > 59 {
        return None;
    }
    Some(sign * (i64::from(oh) * 3_600 + i64::from(om) * 60))
}

/// Parses an RFC-3339 / ISO-8601 timestamp (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM|±HHMM)`)
/// into Unix epoch milliseconds without external date crates.
pub fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let b = s.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let year = i64::from(parse_ascii_digits_u32(s.get(0..4)?)?);
    let month = parse_ascii_digits_u32(s.get(5..7)?)?;
    let day = parse_ascii_digits_u32(s.get(8..10)?)?;
    let hour = parse_ascii_digits_u32(s.get(11..13)?)?;
    let min = parse_ascii_digits_u32(s.get(14..16)?)?;
    let sec = parse_ascii_digits_u32(s.get(17..19)?)?;
    let is_leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap => 29,
        2 => 28,
        _ => return None,
    };
    if day < 1 || day > max_day || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let rest = s.get(19..)?;
    let (frac_ms, tz) = if let Some(after_dot) = rest.strip_prefix('.') {
        let n = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return None;
        }
        let ab = after_dot.as_bytes();
        let d0 = i64::from(ab[0] - b'0');
        let d1 = if n > 1 { i64::from(ab[1] - b'0') } else { 0 };
        let d2 = if n > 2 { i64::from(ab[2] - b'0') } else { 0 };
        (d0 * 100 + d1 * 10 + d2, after_dot.get(n..)?)
    } else {
        (0, rest)
    };
    let offset_sec = parse_rfc3339_offset_sec(tz)?;
    let day_sec = i64::from(hour) * 3_600 + i64::from(min) * 60 + i64::from(sec.min(59));
    let epoch_sec = days_from_civil(year, month, day)
        .checked_mul(86_400)?
        .checked_add(day_sec)?
        .checked_sub(offset_sec)?;
    epoch_sec.checked_mul(1_000)?.checked_add(frac_ms)
}

fn parse_transcript_ts_ms(entry: &Map<String, Value>, fallback_ts_ms: i64) -> i64 {
    if let Some(ms) = entry
        .get("ts_ms")
        .or_else(|| entry.get("timestamp_ms"))
        .and_then(Value::as_i64)
    {
        return ms;
    }
    if let Some(ts_val) = entry.get("timestamp") {
        if let Some(sec) = ts_val.as_i64() {
            return if sec >= 1_000_000_000_000 {
                sec
            } else {
                sec.saturating_mul(1_000)
            };
        }
        if let Some(iso) = ts_val.as_str().and_then(parse_rfc3339_ms) {
            return iso;
        }
    }
    fallback_ts_ms
}

/// Incrementally scans a single Claude Code `.jsonl` transcript file from `cursor.byte_offset`,
/// resetting on truncation/rotation, preserving trailing incomplete lines, and emitting
/// `UsageSourceKind::HarnessTranscript` events keyed for exact `LiveTurn > HarnessTranscript` dedup.
pub fn scan_transcript_file(
    path: &Path,
    prev_cursor: Option<&TranscriptCursor>,
    ctx: &TranscriptScanContext<'_>,
) -> Result<(Vec<AgentUsageEvent>, TranscriptCursor, u64), String> {
    let path_str = path.to_string_lossy().to_string();
    let mut file = File::open(path).map_err(|e| format!("open transcript '{path_str}': {e}"))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("stat transcript '{path_str}': {e}"))?
        .len();
    let current_prefix = if file_len >= CURSOR_HASH_PREFIX_BYTES as u64 {
        compute_prefix_hash(&mut file, file_len)?
    } else {
        None
    };

    let start_offset = match prev_cursor {
        Some(c) if c.byte_offset <= file_len => {
            let rotated = match (&c.prefix_sha256, &current_prefix) {
                (Some(old), Some(cur)) => old != cur,
                _ => false,
            };
            if rotated {
                0
            } else {
                c.byte_offset
            }
        }
        _ => 0,
    };

    file.seek(SeekFrom::Start(start_offset))
        .map_err(|e| format!("seek transcript '{path_str}': {e}"))?;
    let mut delta = Vec::new();
    file.read_to_end(&mut delta)
        .map_err(|e| format!("read transcript '{path_str}': {e}"))?;

    // Consume strictly through the last newline so partial in-flight appends wait for next scan.
    let consumed = match delta.iter().rposition(|&b| b == b'\n') {
        Some(pos) => pos + 1,
        None => {
            let next_cursor = TranscriptCursor {
                path: path_str,
                byte_offset: start_offset,
                prefix_sha256: current_prefix,
            };
            return Ok((Vec::new(), next_cursor, 0));
        }
    };

    let (primary, secondary) = claude_bucket_keys(ctx.credential)?;
    // Consolidate repeated streaming chunks sharing the same API `requestId`, preserving order.
    let mut ordered: Vec<(String, AgentUsageEvent)> = Vec::new();
    let mut idx_by_key: BTreeMap<String, usize> = BTreeMap::new();
    let mut malformed = 0u64;

    for raw_line in delta[..consumed].split(|&b| b == b'\n') {
        let line = String::from_utf8_lossy(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            malformed += 1;
            continue;
        };
        let Some(obj) = val.as_object() else {
            malformed += 1;
            continue;
        };
        let entry_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if entry_type != "assistant" {
            continue;
        }
        let Some(msg) = obj.get("message").and_then(Value::as_object) else {
            continue;
        };
        let Some(usage_val) = msg.get("usage") else {
            continue;
        };
        let model = msg
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty() && *m != "<synthetic>");
        let Some(model) = model else {
            continue;
        };
        let tokens = extract_disjoint_tokens(usage_val);
        if tokens.effective_total_tokens() == 0 {
            continue;
        }
        let request_id = obj
            .get("requestId")
            .or_else(|| obj.get("request_id"))
            .or_else(|| msg.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let entry_session = ctx
            .session_id_override
            .map(str::to_string)
            .or_else(|| {
                obj.get("sessionId")
                    .or_else(|| obj.get("session_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            });
        let dedup_key = if let Some(rid) = &request_id {
            claude_request_dedup_key(rid)
        } else if let Some(uuid) = obj
            .get("uuid")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            format!(
                "claude:transcript:{}:{uuid}",
                entry_session.as_deref().unwrap_or("unknown")
            )
        } else {
            continue;
        };

        let is_sidechain = ctx.is_subagent
            || obj
                .get("isSidechain")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let tier = classify_context_tier(tokens.input_tokens());
        let reported_cost = obj
            .get("costUSD")
            .or_else(|| obj.get("cost_usd"))
            .and_then(Value::as_f64);
        let cost = build_usage_cost(ctx.credential, model, &tokens, tier, reported_cost);
        let ts_ms = parse_transcript_ts_ms(obj, ctx.fallback_ts_ms);
        let turn_id = obj
            .get("turn_id")
            .or_else(|| obj.get("turnId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let ev = AgentUsageEvent {
            id: AgentUsageEvent::compute_id(&dedup_key),
            ts_ms,
            dedup_key: dedup_key.clone(),
            provenance: UsageProvenance {
                agent_id: ctx.agent_id.to_string(),
                session_id: entry_session,
                turn_id,
                turn_seq: None,
                task_id: ctx.task_id.map(str::to_string),
                job: if is_sidechain {
                    TokenJob::Scouting
                } else {
                    TokenJob::Interactive
                },
                host: ctx.host.to_string(),
                source_kind: UsageSourceKind::HarnessTranscript,
                request_id,
            },
            target: UsageTarget {
                runtime_id: PLUGIN_NAME.to_string(),
                provider_family: CLAUDE_PROVIDER_FAMILY.to_string(),
                model: model.to_string(),
                credential: ctx.credential.clone(),
                effective_bucket_key: primary.clone(),
                secondary_bucket_keys: secondary.clone(),
                context_tier: tier,
                fast_mode: false,
            },
            tokens,
            cost,
            call: UsageCallOutcome::default(),
            extra: Value::Object(Map::new()),
        };

        if let Some(&pos) = idx_by_key.get(&dedup_key) {
            // Later transcript frames for the same `requestId` carry final output_tokens.
            if ev.tokens.effective_total_tokens() >= ordered[pos].1.tokens.effective_total_tokens()
            {
                ordered[pos].1 = ev;
            }
        } else {
            idx_by_key.insert(dedup_key.clone(), ordered.len());
            ordered.push((dedup_key, ev));
        }
    }

    let next_cursor = TranscriptCursor {
        path: path_str,
        byte_offset: start_offset + consumed as u64,
        prefix_sha256: current_prefix,
    };
    let events = ordered.into_iter().map(|(_, ev)| ev).collect();
    Ok((events, next_cursor, malformed))
}

fn collect_jsonl_files(dir: &Path, session_filter: Option<&str>, out: &mut Vec<(PathBuf, bool)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() && p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let in_subagents = p
                .parent()
                .and_then(|par| par.file_name())
                .and_then(|n| n.to_str())
                == Some("subagents");
            let parent_session = if in_subagents {
                p.parent()
                    .and_then(Path::parent)
                    .and_then(|gp| gp.file_name())
                    .and_then(|n| n.to_str())
            } else {
                None
            };
            let matches = match session_filter {
                None => true,
                Some(target) => stem == target || parent_session == Some(target),
            };
            if matches {
                out.push((p, in_subagents));
            }
        } else if meta.is_dir() {
            collect_jsonl_files(&p, session_filter, out);
        }
    }
}

/// Incrementally scans a Claude Code `projects` root (`~/.claude/projects`, including nested
/// `<session_id>/subagents/*.jsonl`), optionally filtered to one `native_session_id`.
pub fn scan_projects_dir(
    projects_dir: &Path,
    prev_cursors: &[TranscriptCursor],
    session_filter: Option<&str>,
    base_ctx: &TranscriptScanContext<'_>,
    limit: Option<usize>,
) -> Result<TranscriptScanResult, String> {
    if !projects_dir.exists() {
        return Ok(TranscriptScanResult {
            cursors: prev_cursors.to_vec(),
            ..Default::default()
        });
    }
    let mut cursor_map: BTreeMap<String, TranscriptCursor> = prev_cursors
        .iter()
        .map(|c| (c.path.clone(), c.clone()))
        .collect();
    let mut files = Vec::new();
    collect_jsonl_files(projects_dir, session_filter, &mut files);

    let mut result = TranscriptScanResult::default();
    let max_events = limit.unwrap_or(usize::MAX);
    for (file_path, is_subagent) in files {
        if result.events.len() >= max_events {
            break;
        }
        let key = file_path.to_string_lossy().to_string();
        let prev = cursor_map.get(&key).cloned();
        let file_ctx = TranscriptScanContext {
            credential: base_ctx.credential,
            agent_id: base_ctx.agent_id,
            session_id_override: base_ctx.session_id_override,
            task_id: base_ctx.task_id,
            host: base_ctx.host,
            fallback_ts_ms: base_ctx.fallback_ts_ms,
            is_subagent: base_ctx.is_subagent || is_subagent,
        };
        let (events, next_cursor, malformed) =
            scan_transcript_file(&file_path, prev.as_ref(), &file_ctx)?;
        result.malformed_lines += malformed;
        if result.events.len().saturating_add(events.len()) <= max_events {
            cursor_map.insert(key, next_cursor);
            result.events.extend(events);
        } else {
            // Do not advance the cursor past events that were truncated by `limit`.
            let remaining = max_events - result.events.len();
            result.events.extend(events.into_iter().take(remaining));
            break;
        }
    }
    result.cursors = cursor_map.into_values().collect();
    result.profiles = subscription_window_profiles(base_ctx.credential, base_ctx.fallback_ts_ms)?;
    Ok(result)
}

/// Ingests scanned transcript fallback events into a [`UsageBridge`], relying on canonical
/// `LiveTurn (3) > HarnessTranscript (2)` precedence so live turns are never double-counted.
pub fn ingest_transcript_events(
    bridge: &UsageBridge,
    events: Vec<AgentUsageEvent>,
) -> Result<usize, String> {
    let origin = agent_origin(PLUGIN_NAME);
    let mut inserted = 0usize;
    for ev in events {
        if matches!(
            bridge.ingest_event(&origin, ev)?,
            impromptu_agents::usage_bridge::IngestOutcome::Inserted { .. }
        ) {
            inserted += 1;
        }
    }
    Ok(inserted)
}
