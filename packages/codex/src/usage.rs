//! Unified Codex usage & quota extraction: disjoint per-turn token breakdown,
//! `account/rateLimits/{read,updated}` -> normalized `QuotaProfile` / `QuotaSnapshot` mapping,
//! and shared `openai:api_key:<key_fp8>:<scope>` vs isolated `codex:sub:<account>:<window>`
//! `effective_bucket_key` resolution.

use crate::bridge::{
    compute_key_fp8, effective_bucket_keys, validate_key_fp8, DEFAULT_SUBSCRIPTION_WINDOW,
    SURFACE_SUBSCRIPTION,
};
use crate::config::CodexCredentialMode;
use impromptu_core::agent::wire::{
    canonical_quota_bucket_key, validate_identifier_slug, AgentUsageEvent, AgentUsageReport,
    CredentialBinding, DisjointTokenUsage, QuotaConstraint, QuotaPoolKind, QuotaProfile,
    QuotaSnapshot, SharingScope, TokenJob, UsageCallOutcome, UsageContextTier, UsageCost,
    UsageCostSource, UsageProvenance, UsageSourceKind, UsageTarget,
};
use impromptu_core::redact::redact_json;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const OPENAI_PROVIDER_FAMILY: &str = "openai";
pub const CODEX_RUNTIME_ID: &str = "codex";
pub const DEFAULT_CODEX_LIMIT_ID: &str = "codex";
pub const DEFAULT_CODEX_ACCOUNT_SLUG: &str = "default";
pub const CODEX_LONG_CONTEXT_CLIFF_TOKENS: u64 = 272_000;
pub const CODEX_QUOTA_STALE_AFTER_MS: i64 = 300_000;
pub const DEFAULT_PRIMARY_WINDOW_MINS: i64 = 300;
pub const DEFAULT_SECONDARY_WINDOW_MINS: i64 = 10_080;
const MS_PER_MIN: i64 = 60_000;
const MS_PER_SEC: i64 = 1_000;
const EPOCH_MS_THRESHOLD: i64 = 100_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CodexAuthKind {
    ApiKey,
    Chatgpt,
    Unauthenticated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexAccountInfo {
    pub kind: CodexAuthKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_tier: Option<String>,
    #[serde(default)]
    pub requires_openai_auth: bool,
}

impl Default for CodexAccountInfo {
    fn default() -> Self {
        Self {
            kind: CodexAuthKind::Unauthenticated,
            account_slug: None,
            plan_tier: None,
            requires_openai_auth: false,
        }
    }
}

/// Computes an irreversible 8-hex HMAC-SHA256 `key_fp8` for `OPENAI_API_KEY` matching native `imp`
/// and `packages/agents`; raw secret bytes are never retained.
pub fn derive_openai_key_fp8(host_salt: &[u8], api_key_secret: &str) -> Result<String, String> {
    compute_key_fp8(host_salt, api_key_secret)
}

/// Normalizes a Codex account identifier into a safe, PII-free `effective_bucket_key` slug.
///
/// Explicit identifier slugs (such as `"personal"` or `"team-west"`) are preserved verbatim; email
/// addresses or arbitrary opaque identifiers are hashed deterministically to `acct-<8hex>` so raw
/// email addresses never enter bucket keys or quota telemetry.
pub fn normalize_account_slug(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DEFAULT_CODEX_ACCOUNT_SLUG.into();
    }
    if !trimmed.contains('@') {
        if let Ok(slug) = validate_identifier_slug("account_id", trimmed) {
            return slug;
        }
        let lower = trimmed.to_ascii_lowercase();
        if let Ok(slug) = validate_identifier_slug("account_id", &lower) {
            return slug;
        }
    }
    let mut hasher = Sha256::new();
    hasher.update(b"impromptu:codex_account:v1:");
    hasher.update(trimmed.to_ascii_lowercase().as_bytes());
    format!("acct-{}", hex::encode(&hasher.finalize()[..4]))
}

/// Normalizes an arbitrary Codex `limitId` into a valid bucket-key slug component.
pub fn normalize_limit_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !out.is_empty() && !prev_sep {
            out.push('_');
            prev_sep = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        DEFAULT_CODEX_LIMIT_ID.into()
    } else {
        out.truncate(40);
        out
    }
}

/// Parses a `codex app-server` v2 `account/read` response or `account/updated` notification.
pub fn parse_codex_account(raw: &Value) -> CodexAccountInfo {
    let obj = match raw.as_object() {
        Some(m) => m,
        None => return CodexAccountInfo::default(),
    };
    let requires_openai_auth = obj
        .get("requiresOpenaiAuth")
        .or_else(|| obj.get("requires_openai_auth"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if let Some(acct) = obj.get("account").and_then(Value::as_object) {
        let kind = match acct.get("type").and_then(Value::as_str).unwrap_or("") {
            "apiKey" | "api_key" | "apikey" => CodexAuthKind::ApiKey,
            "chatgpt" | "chatgptAuthTokens" | "subscription" | "oauth" => CodexAuthKind::Chatgpt,
            _ => CodexAuthKind::Unauthenticated,
        };
        let raw_id = str_field(acct, &["accountId", "account_id", "id", "email"]);
        let plan =
            str_field(acct, &["planType", "plan_type", "plan"]).map(|p| normalize_limit_slug(&p));
        return CodexAccountInfo {
            kind,
            account_slug: raw_id.as_deref().map(normalize_account_slug),
            plan_tier: plan,
            requires_openai_auth,
        };
    }

    if let Some(mode) = str_field(obj, &["authMode", "auth_mode"]) {
        let kind = match mode.as_str() {
            "apikey" | "apiKey" | "api_key" => CodexAuthKind::ApiKey,
            "chatgpt" | "chatgptAuthTokens" | "subscription" | "oauth" => CodexAuthKind::Chatgpt,
            _ => CodexAuthKind::Unauthenticated,
        };
        let raw_id = str_field(obj, &["accountId", "account_id", "email"]);
        let plan = str_field(obj, &["planType", "plan_type"]).map(|p| normalize_limit_slug(&p));
        return CodexAccountInfo {
            kind,
            account_slug: raw_id.as_deref().map(normalize_account_slug),
            plan_tier: plan,
            requires_openai_auth,
        };
    }

    CodexAccountInfo {
        kind: CodexAuthKind::Unauthenticated,
        account_slug: None,
        plan_tier: None,
        requires_openai_auth,
    }
}

/// Inputs resolving the active session/server [`CredentialBinding`].
#[derive(Debug, Clone, Default)]
pub struct CredentialResolveInput<'a> {
    pub credential_mode: CodexCredentialMode,
    pub api_key_fp8: Option<&'a str>,
    pub api_key_scope: Option<&'a str>,
    pub managed_key_salt: Option<&'a [u8]>,
    pub account: Option<&'a CodexAccountInfo>,
    pub session_account_id: Option<&'a str>,
    pub plan_tier_hint: Option<&'a str>,
    pub windows: &'a [String],
}

fn build_api_key_binding(
    raw_fp: &str,
    raw_scope: Option<&str>,
) -> Result<CredentialBinding, String> {
    let key_fp8 = validate_key_fp8(raw_fp)?;
    let scope = match raw_scope.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(validate_identifier_slug("api_key.scope", raw)?),
        None => None,
    };
    Ok(CredentialBinding::ApiKey { key_fp8, scope })
}

/// Resolves the canonical [`CredentialBinding`] for Codex:
/// - `ApiKey` -> merges with native `imp` under `openai:api_key:<key_fp8>:<scope>`
/// - `Subscription` -> isolates per ChatGPT/Codex account under `codex:sub:<account>:<window>`
pub fn resolve_codex_credential(
    input: &CredentialResolveInput<'_>,
) -> Result<CredentialBinding, String> {
    match input.credential_mode {
        CodexCredentialMode::ApiKey => {
            let raw_fp = input
                .api_key_fp8
                .ok_or_else(crate::auth::missing_api_key_error)?;
            return build_api_key_binding(raw_fp, input.api_key_scope);
        }
        CodexCredentialMode::CliLogin => {}
        CodexCredentialMode::Auto => {
            let explicit_chatgpt = input
                .account
                .is_some_and(|a| a.kind == CodexAuthKind::Chatgpt);

            if !explicit_chatgpt {
                if let Some(raw_fp) = input.api_key_fp8 {
                    return build_api_key_binding(raw_fp, input.api_key_scope);
                }
                if input
                    .account
                    .is_some_and(|a| a.kind == CodexAuthKind::ApiKey)
                {
                    if let Some(salt) = input.managed_key_salt.filter(|s| !s.is_empty()) {
                        let key_fp8 =
                            derive_openai_key_fp8(salt, "codex-app-server-managed-api-key")?;
                        return Ok(CredentialBinding::ApiKey {
                            key_fp8,
                            scope: Some("codex-login".into()),
                        });
                    }
                }
            }
        }
    }

    let account_id = input
        .session_account_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_account_slug)
        .or_else(|| input.account.and_then(|a| a.account_slug.clone()))
        .unwrap_or_else(|| DEFAULT_CODEX_ACCOUNT_SLUG.into());

    let plan_tier = input.account.and_then(|a| a.plan_tier.clone()).or_else(|| {
        input
            .plan_tier_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_limit_slug)
    });

    let mut seen = BTreeSet::new();
    let mut clean_windows = Vec::new();
    for w in input.windows {
        let slug = validate_identifier_slug("subscription.window", w)?;
        if seen.insert(slug.clone()) {
            clean_windows.push(slug);
        }
    }

    Ok(CredentialBinding::Subscription {
        account_id,
        plan_tier,
        windows: clean_windows,
    })
}

/// Computes `(primary, secondary)` `effective_bucket_key`s for a Codex [`CredentialBinding`].
pub fn codex_effective_bucket_keys(
    credential: &CredentialBinding,
) -> Result<(String, Vec<String>), String> {
    effective_bucket_keys(OPENAI_PROVIDER_FAMILY, CODEX_RUNTIME_ID, credential)
}

#[derive(Debug, Clone, PartialEq)]
pub struct CodexRateLimitWindow {
    pub used_percent: f64,
    pub window_duration_mins: Option<i64>,
    pub resets_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CodexCreditsSnapshot {
    pub has_credits: bool,
    pub unlimited: bool,
    pub balance: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CodexRateLimitBucket {
    pub limit_id: String,
    pub limit_name: Option<String>,
    pub primary: Option<CodexRateLimitWindow>,
    pub secondary: Option<CodexRateLimitWindow>,
    pub credits: Option<CodexCreditsSnapshot>,
    pub plan_type: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CodexRateLimitsEnvelope {
    pub buckets: Vec<CodexRateLimitBucket>,
    pub plan_type: Option<String>,
    pub ordinary_usage_allowed: Option<bool>,
    pub spend_control_reached: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MappedCodexQuota {
    pub profiles: Vec<QuotaProfile>,
    pub snapshots: Vec<QuotaSnapshot>,
    pub window_slugs: Vec<String>,
    pub plan_type: Option<String>,
}

/// Parses a `codex app-server` v2 `account/rateLimits/read` response or
/// `account/rateLimits/updated` notification payload.
pub fn parse_codex_rate_limits(raw: &Value) -> Result<CodexRateLimitsEnvelope, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "codex rateLimits payload must be a JSON object".to_string())?;

    let ordinary_usage_allowed = obj
        .get("ordinaryUsageAllowed")
        .or_else(|| obj.get("ordinary_usage_allowed"))
        .and_then(Value::as_bool);
    let spend_control_reached = obj
        .get("spendControlReached")
        .or_else(|| obj.get("spend_control_reached"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut by_id: BTreeMap<String, CodexRateLimitBucket> = BTreeMap::new();
    let mut primary_id: Option<String> = None;

    if let Some(rl) = obj.get("rateLimits").or_else(|| obj.get("rate_limits")) {
        if !rl.is_null() {
            let bucket = parse_single_rate_limit_bucket(rl, None)?;
            primary_id = Some(bucket.limit_id.clone());
            by_id.insert(bucket.limit_id.clone(), bucket);
        }
    } else if obj.contains_key("primary")
        || obj.contains_key("secondary")
        || obj.contains_key("credits")
    {
        let bucket = parse_single_rate_limit_bucket(raw, None)?;
        primary_id = Some(bucket.limit_id.clone());
        by_id.insert(bucket.limit_id.clone(), bucket);
    }

    if let Some(map) = obj
        .get("rateLimitsByLimitId")
        .or_else(|| obj.get("rate_limits_by_limit_id"))
        .and_then(Value::as_object)
    {
        for (key, val) in map {
            if val.is_null() {
                continue;
            }
            let bucket = parse_single_rate_limit_bucket(val, Some(key))?;
            by_id.insert(bucket.limit_id.clone(), bucket);
        }
    }

    if let Some(ind) = obj
        .get("individualLimit")
        .or_else(|| obj.get("individual_limit"))
    {
        if !ind.is_null() {
            let bucket = parse_single_rate_limit_bucket(ind, Some("individual"))?;
            by_id.entry(bucket.limit_id.clone()).or_insert(bucket);
        }
    }

    // Order primary (`codex` or top-level `rateLimits`) first, followed by deterministic sorted
    // secondary buckets.
    let mut buckets = Vec::with_capacity(by_id.len());
    let first_key = primary_id.filter(|k| by_id.contains_key(k)).or_else(|| {
        by_id
            .contains_key(DEFAULT_CODEX_LIMIT_ID)
            .then(|| DEFAULT_CODEX_LIMIT_ID.into())
    });
    if let Some(k) = first_key {
        if let Some(b) = by_id.remove(&k) {
            buckets.push(b);
        }
    }
    buckets.extend(by_id.into_values());

    let plan_type = buckets
        .iter()
        .find_map(|b| b.plan_type.clone())
        .or_else(|| str_field(obj, &["planType", "plan_type"]).map(|p| normalize_limit_slug(&p)));

    Ok(CodexRateLimitsEnvelope {
        buckets,
        plan_type,
        ordinary_usage_allowed,
        spend_control_reached,
    })
}

fn parse_single_rate_limit_bucket(
    raw: &Value,
    fallback_id: Option<&str>,
) -> Result<CodexRateLimitBucket, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "codex rateLimit snapshot must be a JSON object".to_string())?;
    let limit_id = str_field(obj, &["limitId", "limit_id"])
        .or_else(|| fallback_id.map(str::to_string))
        .map(|s| normalize_limit_slug(&s))
        .unwrap_or_else(|| DEFAULT_CODEX_LIMIT_ID.into());
    let limit_name = str_field(obj, &["limitName", "limit_name"]);
    let primary = match obj.get("primary") {
        Some(v) if !v.is_null() => Some(parse_rate_limit_window(v, "primary")?),
        _ => None,
    };
    let secondary = match obj.get("secondary") {
        Some(v) if !v.is_null() => Some(parse_rate_limit_window(v, "secondary")?),
        _ => None,
    };
    let credits = match obj.get("credits") {
        Some(v) if !v.is_null() => Some(parse_credits_snapshot(v)?),
        _ => None,
    };
    let plan_type = str_field(obj, &["planType", "plan_type"]).map(|p| normalize_limit_slug(&p));
    Ok(CodexRateLimitBucket {
        limit_id,
        limit_name,
        primary,
        secondary,
        credits,
        plan_type,
    })
}

fn parse_rate_limit_window(raw: &Value, slot: &str) -> Result<CodexRateLimitWindow, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| format!("codex rateLimit window '{slot}' must be a JSON object"))?;
    let used_percent = obj
        .get("usedPercent")
        .or_else(|| obj.get("used_percent"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(|| {
            format!("codex rateLimit window '{slot}' missing finite numeric usedPercent")
        })?
        .clamp(0.0, 100.0);
    let window_duration_mins = obj
        .get("windowDurationMins")
        .or_else(|| obj.get("window_duration_mins"))
        .and_then(Value::as_i64)
        .filter(|&m| m > 0);
    let resets_at_ms = obj
        .get("resetsAt")
        .or_else(|| obj.get("resets_at"))
        .and_then(Value::as_i64)
        .filter(|&ts| ts > 0)
        .map(epoch_to_ms);
    Ok(CodexRateLimitWindow {
        used_percent,
        window_duration_mins,
        resets_at_ms,
    })
}

fn parse_credits_snapshot(raw: &Value) -> Result<CodexCreditsSnapshot, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "codex credits snapshot must be a JSON object".to_string())?;
    let has_credits = obj
        .get("hasCredits")
        .or_else(|| obj.get("has_credits"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let unlimited = obj
        .get("unlimited")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let balance = match obj.get("balance") {
        Some(Value::Number(n)) => n.as_f64().filter(|v| v.is_finite() && *v >= 0.0),
        Some(Value::String(s)) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0),
        _ => None,
    };
    Ok(CodexCreditsSnapshot {
        has_credits,
        unlimited,
        balance,
    })
}

fn epoch_to_ms(raw: i64) -> i64 {
    if raw >= EPOCH_MS_THRESHOLD {
        raw
    } else {
        raw.saturating_mul(MS_PER_SEC)
    }
}

fn window_duration_slug(mins: i64) -> String {
    match mins {
        300 => "5h".into(),
        10_080 => "7d".into(),
        m if m > 0 && m % 1_440 == 0 => format!("{}d", m / 1_440),
        m if m > 0 && m % 60 == 0 => format!("{}h", m / 60),
        m => format!("{m}m"),
    }
}

fn scoped_window_slug(limit_id: &str, base_slug: &str) -> String {
    if limit_id == DEFAULT_CODEX_LIMIT_ID {
        base_slug.to_string()
    } else {
        format!("{limit_id}_{base_slug}")
    }
}

fn build_rolling_constraint(
    id: String,
    window: &CodexRateLimitWindow,
    default_mins: i64,
) -> (QuotaConstraint, f64, f64) {
    let mins = window.window_duration_mins.unwrap_or(default_mins).max(1);
    let window_ms = mins.saturating_mul(MS_PER_MIN);
    let remaining_pct = (100.0 - window.used_percent).clamp(0.0, 100.0);
    let remaining_fraction = (remaining_pct / 100.0).clamp(0.0, 1.0);
    let constraint = QuotaConstraint::RollingBudget {
        id,
        window_ms,
        unit: "percent".into(),
        remaining_fraction: Some(remaining_fraction),
        remaining_units: Some(remaining_pct),
        limit_units: Some(100.0),
        reset_at_ms: window.resets_at_ms,
        burn_pct_per_hr: None,
        eta_to_exhaust_ms: None,
        scopes_sharing_cap: Vec::new(),
    };
    (constraint, remaining_fraction, remaining_pct)
}

fn build_credits_constraint(id: String, credits: &CodexCreditsSnapshot) -> Option<QuotaConstraint> {
    if credits.unlimited {
        return Some(QuotaConstraint::Unmetered {
            id,
            reason: Default::default(),
        });
    }
    if credits.has_credits || credits.balance.is_some() {
        return Some(QuotaConstraint::CreditBalance {
            id,
            unit: "credits".into(),
            remaining: credits.balance,
            limit: None,
            spend_window_ms: None,
            reset_at_ms: None,
        });
    }
    None
}

fn build_meta(
    limit_id: &str,
    plan_type: Option<&str>,
    envelope: &CodexRateLimitsEnvelope,
) -> Option<Value> {
    let mut meta = Map::new();
    meta.insert("runtime_id".into(), json!(CODEX_RUNTIME_ID));
    meta.insert("limit_id".into(), json!(limit_id));
    if let Some(plan) = plan_type {
        meta.insert("plan_type".into(), json!(plan));
    }
    if let Some(allowed) = envelope.ordinary_usage_allowed {
        meta.insert("ordinary_usage_allowed".into(), json!(allowed));
    }
    if envelope.spend_control_reached {
        meta.insert("spend_control_reached".into(), json!(true));
    }
    Some(Value::Object(meta))
}

/// Maps parsed Codex `account/rateLimits/{read,updated}` state into normalized
/// [`QuotaProfile`] and [`QuotaSnapshot`] records aligned with `credential`'s canonical
/// `effective_bucket_key`(s).
pub fn map_rate_limits_to_quota(
    envelope: &CodexRateLimitsEnvelope,
    credential: &CredentialBinding,
    ts_ms: i64,
) -> Result<MappedCodexQuota, String> {
    let ts_ms = ts_ms.max(0);
    let global_blocked =
        envelope.spend_control_reached || envelope.ordinary_usage_allowed == Some(false);

    match credential {
        CredentialBinding::Subscription {
            account_id,
            plan_tier,
            ..
        } => {
            let acct = validate_identifier_slug("subscription.account_id", account_id)?;
            let rollup_group = format!("{CODEX_RUNTIME_ID}:{SURFACE_SUBSCRIPTION}:{acct}");
            let eff_plan = envelope.plan_type.clone().or_else(|| plan_tier.clone());
            let mut profiles = Vec::new();
            let mut snapshots = Vec::new();
            let mut window_slugs = Vec::new();
            let mut seen_slugs = BTreeSet::new();

            for bucket in &envelope.buckets {
                let b_plan = bucket.plan_type.as_deref().or(eff_plan.as_deref());
                let label_base = bucket
                    .limit_name
                    .as_deref()
                    .unwrap_or(bucket.limit_id.as_str());
                let mut first_profile_idx: Option<usize> = None;

                for (win_opt, default_mins, fallback_label) in [
                    (&bucket.primary, DEFAULT_PRIMARY_WINDOW_MINS, "primary"),
                    (
                        &bucket.secondary,
                        DEFAULT_SECONDARY_WINDOW_MINS,
                        "secondary",
                    ),
                ] {
                    let Some(win) = win_opt else { continue };
                    let dur_slug = window_duration_slug(
                        win.window_duration_mins.unwrap_or(default_mins).max(1),
                    );
                    let mut slug = scoped_window_slug(&bucket.limit_id, &dur_slug);
                    if !seen_slugs.insert(slug.clone()) {
                        slug = scoped_window_slug(
                            &bucket.limit_id,
                            &format!("{fallback_label}_{dur_slug}"),
                        );
                        if !seen_slugs.insert(slug.clone()) {
                            continue;
                        }
                    }
                    let bucket_key = canonical_quota_bucket_key(
                        CODEX_RUNTIME_ID,
                        SURFACE_SUBSCRIPTION,
                        &format!("{acct}:{slug}"),
                    );
                    let cid = format!("window_{slug}");
                    let (constraint, rem_frac, rem_pct) =
                        build_rolling_constraint(cid.clone(), win, default_mins);
                    let blocked = global_blocked || win.used_percent >= 100.0;
                    let profile = QuotaProfile {
                        bucket_key: bucket_key.clone(),
                        provider: CODEX_RUNTIME_ID.into(),
                        surface: SURFACE_SUBSCRIPTION.into(),
                        bucket_id: format!("{acct}:{slug}"),
                        rollup_group: Some(rollup_group.clone()),
                        display_name: format!("Codex {label_base} ({dur_slug})"),
                        pool_kind: QuotaPoolKind::Account,
                        sharing_scope: SharingScope::Isolated,
                        stale_after_ms: CODEX_QUOTA_STALE_AFTER_MS,
                        updated_ms: ts_ms,
                        errors_429_tracked: true,
                        circuit_open_until_ms: if blocked { win.resets_at_ms } else { None },
                        constraints: vec![constraint],
                        health_signals: None,
                        meta: build_meta(&bucket.limit_id, b_plan, envelope),
                    }
                    .normalized()?;
                    let snapshot = QuotaSnapshot {
                        id: String::new(),
                        bucket_key,
                        constraint_id: cid,
                        ts_ms,
                        remaining_fraction: Some(rem_frac),
                        remaining_units: Some(rem_pct),
                        limit_units: Some(100.0),
                        reset_at_ms: win.resets_at_ms,
                        ..Default::default()
                    }
                    .normalized()?;
                    if first_profile_idx.is_none() {
                        first_profile_idx = Some(profiles.len());
                    }
                    profiles.push(profile);
                    snapshots.push(snapshot);
                    window_slugs.push(slug);
                }

                if let Some(credits) = &bucket.credits {
                    let cid = scoped_window_slug(&bucket.limit_id, "credits");
                    if let Some(cc) = build_credits_constraint(cid.clone(), credits) {
                        if let Some(idx) = first_profile_idx {
                            let bkey = profiles[idx].bucket_key.clone();
                            profiles[idx].constraints.push(cc.normalized()?);
                            if !credits.unlimited {
                                snapshots.push(
                                    QuotaSnapshot {
                                        id: String::new(),
                                        bucket_key: bkey,
                                        constraint_id: cid,
                                        ts_ms,
                                        remaining_units: credits.balance,
                                        ..Default::default()
                                    }
                                    .normalized()?,
                                );
                            }
                        } else if seen_slugs.insert(cid.clone()) {
                            let bucket_key = canonical_quota_bucket_key(
                                CODEX_RUNTIME_ID,
                                SURFACE_SUBSCRIPTION,
                                &format!("{acct}:{cid}"),
                            );
                            profiles.push(
                                QuotaProfile {
                                    bucket_key: bucket_key.clone(),
                                    provider: CODEX_RUNTIME_ID.into(),
                                    surface: SURFACE_SUBSCRIPTION.into(),
                                    bucket_id: format!("{acct}:{cid}"),
                                    rollup_group: Some(rollup_group.clone()),
                                    display_name: format!("Codex {label_base} (credits)"),
                                    pool_kind: QuotaPoolKind::Account,
                                    sharing_scope: SharingScope::Isolated,
                                    stale_after_ms: CODEX_QUOTA_STALE_AFTER_MS,
                                    updated_ms: ts_ms,
                                    errors_429_tracked: true,
                                    constraints: vec![cc],
                                    meta: build_meta(&bucket.limit_id, b_plan, envelope),
                                    ..Default::default()
                                }
                                .normalized()?,
                            );
                            if !credits.unlimited {
                                snapshots.push(
                                    QuotaSnapshot {
                                        id: String::new(),
                                        bucket_key,
                                        constraint_id: cid.clone(),
                                        ts_ms,
                                        remaining_units: credits.balance,
                                        ..Default::default()
                                    }
                                    .normalized()?,
                                );
                            }
                            window_slugs.push(cid);
                        }
                    }
                }
            }

            if window_slugs.is_empty() && global_blocked {
                let slug = DEFAULT_SUBSCRIPTION_WINDOW.to_string();
                let bucket_key = canonical_quota_bucket_key(
                    CODEX_RUNTIME_ID,
                    SURFACE_SUBSCRIPTION,
                    &format!("{acct}:{slug}"),
                );
                profiles.push(
                    QuotaProfile {
                        bucket_key,
                        provider: CODEX_RUNTIME_ID.into(),
                        surface: SURFACE_SUBSCRIPTION.into(),
                        bucket_id: format!("{acct}:{slug}"),
                        rollup_group: Some(rollup_group),
                        display_name: "Codex subscription".into(),
                        pool_kind: QuotaPoolKind::Account,
                        sharing_scope: SharingScope::Isolated,
                        stale_after_ms: CODEX_QUOTA_STALE_AFTER_MS,
                        updated_ms: ts_ms,
                        errors_429_tracked: true,
                        meta: build_meta(DEFAULT_CODEX_LIMIT_ID, eff_plan.as_deref(), envelope),
                        ..Default::default()
                    }
                    .normalized()?,
                );
                window_slugs.push(slug);
            }

            Ok(MappedCodexQuota {
                profiles,
                snapshots,
                window_slugs,
                plan_type: eff_plan,
            })
        }
        CredentialBinding::ApiKey { .. } | CredentialBinding::Enterprise { .. } => {
            let (bucket_key, _) = codex_effective_bucket_keys(credential)?;
            let sharing_scope = match credential {
                CredentialBinding::ApiKey { .. } => SharingScope::SharedUser,
                CredentialBinding::Enterprise { .. } => SharingScope::SharedPool,
                CredentialBinding::Subscription { .. } => unreachable!(),
            };
            let display_name = match credential {
                CredentialBinding::ApiKey { key_fp8, .. } => format!("OpenAI API key ({key_fp8})"),
                CredentialBinding::Enterprise { pool_key, .. } => {
                    format!("OpenAI pool ({pool_key})")
                }
                CredentialBinding::Subscription { .. } => unreachable!(),
            };

            let mut constraints = Vec::new();
            let mut snapshots = Vec::new();
            let mut circuit_until: Option<i64> = None;
            let mut seen_cids = BTreeSet::new();

            for bucket in &envelope.buckets {
                for (win_opt, default_mins, slot_name) in [
                    (&bucket.primary, DEFAULT_PRIMARY_WINDOW_MINS, "primary"),
                    (
                        &bucket.secondary,
                        DEFAULT_SECONDARY_WINDOW_MINS,
                        "secondary",
                    ),
                ] {
                    let Some(win) = win_opt else { continue };
                    let dur_slug = window_duration_slug(
                        win.window_duration_mins.unwrap_or(default_mins).max(1),
                    );
                    let mut cid =
                        format!("window_{}", scoped_window_slug(&bucket.limit_id, &dur_slug));
                    if !seen_cids.insert(cid.clone()) {
                        cid = format!(
                            "window_{}",
                            scoped_window_slug(
                                &bucket.limit_id,
                                &format!("{slot_name}_{dur_slug}")
                            )
                        );
                        if !seen_cids.insert(cid.clone()) {
                            continue;
                        }
                    }
                    let (constraint, rem_frac, rem_pct) =
                        build_rolling_constraint(cid.clone(), win, default_mins);
                    if global_blocked || win.used_percent >= 100.0 {
                        if let Some(reset) = win.resets_at_ms {
                            circuit_until = Some(circuit_until.map_or(reset, |cur| cur.max(reset)));
                        }
                    }
                    constraints.push(constraint);
                    snapshots.push(
                        QuotaSnapshot {
                            id: String::new(),
                            bucket_key: bucket_key.clone(),
                            constraint_id: cid,
                            ts_ms,
                            remaining_fraction: Some(rem_frac),
                            remaining_units: Some(rem_pct),
                            limit_units: Some(100.0),
                            reset_at_ms: win.resets_at_ms,
                            ..Default::default()
                        }
                        .normalized()?,
                    );
                }
                if let Some(credits) = &bucket.credits {
                    let cid = scoped_window_slug(&bucket.limit_id, "credits");
                    if seen_cids.insert(cid.clone()) {
                        if let Some(cc) = build_credits_constraint(cid.clone(), credits) {
                            constraints.push(cc);
                            if !credits.unlimited {
                                snapshots.push(
                                    QuotaSnapshot {
                                        id: String::new(),
                                        bucket_key: bucket_key.clone(),
                                        constraint_id: cid,
                                        ts_ms,
                                        remaining_units: credits.balance,
                                        ..Default::default()
                                    }
                                    .normalized()?,
                                );
                            }
                        }
                    }
                }
            }

            let mut profiles = Vec::new();
            if !constraints.is_empty() || global_blocked {
                profiles.push(
                    QuotaProfile {
                        bucket_key,
                        display_name,
                        pool_kind: QuotaPoolKind::Account,
                        sharing_scope,
                        stale_after_ms: CODEX_QUOTA_STALE_AFTER_MS,
                        updated_ms: ts_ms,
                        errors_429_tracked: true,
                        circuit_open_until_ms: circuit_until,
                        constraints,
                        meta: build_meta(
                            DEFAULT_CODEX_LIMIT_ID,
                            envelope.plan_type.as_deref(),
                            envelope,
                        ),
                        ..Default::default()
                    }
                    .normalized()?,
                );
            }

            Ok(MappedCodexQuota {
                profiles,
                snapshots,
                window_slugs: Vec::new(),
                plan_type: envelope.plan_type.clone(),
            })
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedCodexTokenUsage {
    pub tokens: DisjointTokenUsage,
    pub cumulative_total: Option<DisjointTokenUsage>,
    pub context_tier: UsageContextTier,
    pub model_context_window: Option<u64>,
}

fn parse_token_breakdown(breakdown: &Map<String, Value>) -> Option<DisjointTokenUsage> {
    let input = u64_field(breakdown, &["inputTokens", "input_tokens"]);
    let cached = u64_field(
        breakdown,
        &[
            "cachedInputTokens",
            "cached_input_tokens",
            "cacheReadTokens",
            "cache_read_tokens",
        ],
    );
    let output = u64_field(breakdown, &["outputTokens", "output_tokens"]);
    let reasoning = u64_field(
        breakdown,
        &[
            "reasoningOutputTokens",
            "reasoning_output_tokens",
            "thinkingTokens",
            "thinking_tokens",
        ],
    );
    let total = u64_field(breakdown, &["totalTokens", "total_tokens"]);

    if input.is_none()
        && cached.is_none()
        && output.is_none()
        && reasoning.is_none()
        && total.is_none()
    {
        return None;
    }

    let input_val = input.unwrap_or(0);
    let cached_val = cached.unwrap_or(0);
    let uncached_input = input_val.saturating_sub(cached_val);
    let output_val = output.unwrap_or(0);
    let reasoning_val = reasoning.unwrap_or(0);
    let visible_output = if output_val >= reasoning_val {
        output_val - reasoning_val
    } else {
        output_val
    };

    let mut tokens = DisjointTokenUsage {
        uncached_input_tokens: uncached_input,
        cache_read_tokens: cached_val,
        output_tokens: visible_output,
        thinking_tokens: reasoning_val,
        ..Default::default()
    };
    let computed = tokens.computed_total_tokens();
    tokens.total_tokens = Some(total.map_or(computed, |t| t.max(computed)));
    Some(tokens)
}

/// Computes the monotonic per-turn delta `current - baseline` across cumulative Codex thread
/// `total` breakdowns when every leaf counter is non-decreasing.
pub(crate) fn diff_cumulative_token_usage(
    current: DisjointTokenUsage,
    baseline: DisjointTokenUsage,
) -> Option<DisjointTokenUsage> {
    if current.uncached_input_tokens < baseline.uncached_input_tokens
        || current.cache_read_tokens < baseline.cache_read_tokens
        || current.cache_write_5m_tokens < baseline.cache_write_5m_tokens
        || current.cache_write_1h_tokens < baseline.cache_write_1h_tokens
        || current.output_tokens < baseline.output_tokens
        || current.thinking_tokens < baseline.thinking_tokens
    {
        return None;
    }
    let mut delta = DisjointTokenUsage {
        uncached_input_tokens: current.uncached_input_tokens - baseline.uncached_input_tokens,
        cache_read_tokens: current.cache_read_tokens - baseline.cache_read_tokens,
        cache_write_5m_tokens: current.cache_write_5m_tokens - baseline.cache_write_5m_tokens,
        cache_write_1h_tokens: current.cache_write_1h_tokens - baseline.cache_write_1h_tokens,
        output_tokens: current.output_tokens - baseline.output_tokens,
        thinking_tokens: current.thinking_tokens - baseline.thinking_tokens,
        tool_input_tokens: current
            .tool_input_tokens
            .saturating_sub(baseline.tool_input_tokens),
        total_tokens: None,
        ..Default::default()
    };
    let computed = delta.computed_total_tokens();
    let raw_delta = match (current.total_tokens, baseline.total_tokens) {
        (Some(c), Some(b)) if c >= b => c - b,
        _ => computed,
    };
    delta.total_tokens = Some(raw_delta.max(computed));
    Some(delta)
}

/// Parses Codex token usage from `thread/tokenUsage/updated` or `turn/completed`, splitting
/// aggregate `inputTokens` (which includes `cachedInputTokens`) and aggregate `outputTokens`
/// (which includes `reasoningOutputTokens`) into disjoint leaf counts while preserving optional
/// cumulative `total` for multi-step agentic turn delta calculation.
pub fn parse_codex_token_usage(raw: &Value) -> Option<ParsedCodexTokenUsage> {
    let obj = raw.as_object()?;
    let container = obj
        .get("tokenUsage")
        .or_else(|| obj.get("token_usage"))
        .and_then(Value::as_object)
        .unwrap_or(obj);

    let model_context_window =
        u64_field(container, &["modelContextWindow", "model_context_window"]);

    let last = container
        .get("last")
        .or_else(|| container.get("lastTokenUsage"))
        .or_else(|| container.get("last_token_usage"))
        .and_then(Value::as_object)
        .and_then(parse_token_breakdown);
    let cumulative_total = container
        .get("total")
        .or_else(|| container.get("totalTokenUsage"))
        .or_else(|| container.get("total_token_usage"))
        .and_then(Value::as_object)
        .and_then(parse_token_breakdown);

    let tokens = last
        .or(cumulative_total)
        .or_else(|| parse_token_breakdown(container))?;

    let peak_input = tokens
        .uncached_input_tokens
        .saturating_add(tokens.cache_read_tokens);
    let context_tier = if peak_input > CODEX_LONG_CONTEXT_CLIFF_TOKENS {
        UsageContextTier::LongContext
    } else {
        UsageContextTier::Standard
    };

    Some(ParsedCodexTokenUsage {
        tokens,
        cumulative_total,
        context_tier,
        model_context_window,
    })
}

/// Canonical per-turn deduplication key (`codex:turn:<thread_id>:<turn_id>`).
pub fn codex_turn_dedup_key(thread_id: &str, turn_id: &str) -> String {
    format!(
        "{CODEX_RUNTIME_ID}:turn:{}:{}",
        thread_id.trim(),
        turn_id.trim()
    )
}

#[derive(Debug, Clone)]
pub struct TurnUsageInput<'a> {
    pub thread_id: &'a str,
    pub codex_turn_id: &'a str,
    pub model: &'a str,
    pub credential: CredentialBinding,
    pub parsed: Option<ParsedCodexTokenUsage>,
    pub billed_usd: Option<f64>,
    pub shadow_usd: Option<f64>,
    pub duration_ms: u64,
    pub rate_limited: bool,
    pub retry_after_ms: Option<u64>,
    pub quota_profiles: Vec<QuotaProfile>,
    pub quota_snapshots: Vec<QuotaSnapshot>,
}

/// Builds a normalized [`AgentUsageReport`] attached to `AgentEvent::TurnCompleted`.
pub fn build_turn_usage_report(input: TurnUsageInput<'_>) -> AgentUsageReport {
    let tokens = input.parsed.map(|p| p.tokens).unwrap_or_default();
    let context_tier = input
        .parsed
        .map(|p| p.context_tier)
        .unwrap_or(UsageContextTier::Unknown);

    let cost = match &input.credential {
        CredentialBinding::Subscription { .. } => {
            let shadow = clean_usd(input.shadow_usd).or_else(|| clean_usd(input.billed_usd));
            UsageCost {
                billed_usd: None,
                shadow_usd: shadow,
                cost_source: if shadow.is_some() {
                    UsageCostSource::SubscriptionShadow
                } else {
                    UsageCostSource::Unknown
                },
            }
        }
        CredentialBinding::ApiKey { .. } | CredentialBinding::Enterprise { .. } => {
            let billed = clean_usd(input.billed_usd);
            let shadow = clean_usd(input.shadow_usd);
            UsageCost {
                billed_usd: billed,
                shadow_usd: shadow,
                cost_source: if billed.is_some() {
                    UsageCostSource::RuntimeReported
                } else {
                    UsageCostSource::Unknown
                },
            }
        }
    };

    let mut extra = Map::new();
    extra.insert("thread_id".into(), json!(input.thread_id));
    extra.insert("codex_turn_id".into(), json!(input.codex_turn_id));
    if let Some(ctx_win) = input.parsed.and_then(|p| p.model_context_window) {
        extra.insert("model_context_window".into(), json!(ctx_win));
    }

    AgentUsageReport {
        provider_family: OPENAI_PROVIDER_FAMILY.into(),
        model: input.model.trim().into(),
        credential: input.credential,
        tokens,
        cost,
        call: UsageCallOutcome {
            duration_ms: input.duration_ms,
            status_code: if input.rate_limited { Some(429) } else { None },
            rate_limited: input.rate_limited,
            retry_after_ms: input.retry_after_ms,
        },
        source_kind: UsageSourceKind::LiveTurn,
        context_tier,
        fast_mode: false,
        dedup_key: Some(codex_turn_dedup_key(input.thread_id, input.codex_turn_id)),
        request_id: Some(input.codex_turn_id.into()),
        quota_profiles: input.quota_profiles,
        quota_snapshots: input.quota_snapshots,
        extra: redact_json(&Value::Object(extra)),
    }
}

/// Converts a turn [`AgentUsageReport`] into a standalone [`AgentUsageEvent`] recorded in the
/// runtime's session [`impromptu_core::agent::wire::RuntimeUsageSnapshot`].
pub fn build_session_usage_event(
    session_id: &str,
    agent_id: &str,
    impromptu_turn_id: &str,
    turn_seq: u64,
    task_id: Option<&str>,
    ts_ms: i64,
    report: &AgentUsageReport,
) -> Result<AgentUsageEvent, String> {
    let (primary, secondary) = codex_effective_bucket_keys(&report.credential)?;
    let dedup_key = report
        .dedup_key
        .clone()
        .unwrap_or_else(|| codex_turn_dedup_key(session_id, impromptu_turn_id));
    Ok(AgentUsageEvent {
        id: AgentUsageEvent::compute_id(&dedup_key),
        ts_ms,
        dedup_key,
        provenance: UsageProvenance {
            agent_id: agent_id.into(),
            session_id: Some(session_id.into()),
            turn_id: Some(impromptu_turn_id.into()),
            turn_seq: Some(turn_seq),
            task_id: task_id.map(Into::into),
            job: TokenJob::Interactive,
            host: "local".into(),
            source_kind: report.source_kind,
            request_id: report.request_id.clone(),
        },
        target: UsageTarget {
            runtime_id: CODEX_RUNTIME_ID.into(),
            provider_family: report.provider_family.clone(),
            model: report.model.clone(),
            credential: report.credential.clone(),
            effective_bucket_key: primary,
            secondary_bucket_keys: secondary,
            context_tier: report.context_tier,
            fast_mode: report.fast_mode,
        },
        tokens: report.tokens,
        cost: report.cost.clone(),
        call: report.call.clone(),
        extra: redact_json(&report.extra),
    })
}

fn clean_usd(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite() && *x >= 0.0)
}

fn str_field(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        obj.get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

fn u64_field(obj: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_u64))
}
