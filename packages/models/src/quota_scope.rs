//! Multi-user `QuotaScope` enforcement (`team_or_deny` / `personal_capped` /
//! `personal_unlimited`) and usage attribution resolution (`specs/multi-user.md` §3.3, §4.4.5, `M4.3`).

use crate::policy::QuotaGuard;
use crate::wire::{BillingScope, QuotaConstraint, QuotaProfile, QuotaScope, UsageAttribution};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const STATE_QUOTA_SCOPE_USAGE: &str = "quota.scope.usage";
pub const DEFAULT_PERSONAL_CAP_WINDOW_MS: u64 = 3_600_000;

/// Rolling personal-quota usage ledger for non-owner teammate wakes under [`QuotaScope::PersonalCapped`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersonalCapUsage {
    pub window_start_ms: u64,
    pub window_ms: u64,
    pub tokens_used: u64,
    pub requests_used: u64,
}

impl PersonalCapUsage {
    pub fn active_totals(&self, now_ms: u64, window_ms: u64) -> (u64, u64) {
        let eff_win = if window_ms > 0 {
            window_ms
        } else if self.window_ms > 0 {
            self.window_ms
        } else {
            DEFAULT_PERSONAL_CAP_WINDOW_MS
        };
        if self.window_start_ms == 0 || now_ms.saturating_sub(self.window_start_ms) >= eff_win {
            (0, 0)
        } else {
            (self.tokens_used, self.requests_used)
        }
    }

    pub fn record(&mut self, now_ms: u64, window_ms: u64, tokens: u64, requests: u64) {
        let eff_win = if window_ms > 0 {
            window_ms
        } else {
            DEFAULT_PERSONAL_CAP_WINDOW_MS
        };
        if self.window_start_ms == 0 || now_ms.saturating_sub(self.window_start_ms) >= eff_win {
            self.window_start_ms = now_ms;
            self.window_ms = eff_win;
            self.tokens_used = tokens;
            self.requests_used = requests;
        } else {
            self.window_ms = eff_win;
            self.tokens_used = self.tokens_used.saturating_add(tokens);
            self.requests_used = self.requests_used.saturating_add(requests);
        }
    }
}

/// Inputs evaluated to enforce [`QuotaScope`] and compute [`UsageAttribution`] on a `model.call` /
/// `model.done` event.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuotaScopeContext {
    pub quota_scope: QuotaScope,
    pub is_shared_store: bool,
    pub is_team_runner: bool,
    pub store_uid: Option<String>,
    pub controller_principal: Option<String>,
    pub initiating_principal: Option<String>,
    pub has_team_key: bool,
    pub personal_cap_tokens: Option<u64>,
    pub personal_cap_requests: Option<u64>,
    pub personal_cap_window_ms: u64,
    pub estimated_tokens: u64,
}

/// Enforcement result returned by [`evaluate_quota_scope`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaScopeOutcome {
    pub billing_scope: BillingScope,
    pub attribution: UsageAttribution,
    pub is_teammate_wake: bool,
}

fn opt_trim(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn read_str(v: Option<&Value>, keys: &[&str]) -> Option<String> {
    let obj = v?.as_object()?;
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn read_bool(v: Option<&Value>, keys: &[&str]) -> Option<bool> {
    let obj = v?.as_object()?;
    for k in keys {
        if let Some(b) = obj.get(*k).and_then(Value::as_bool) {
            return Some(b);
        }
    }
    None
}

fn read_u64(v: Option<&Value>, keys: &[&str]) -> Option<u64> {
    let obj = v?.as_object()?;
    for k in keys {
        if let Some(n) = obj.get(*k).and_then(Value::as_u64) {
            return Some(n);
        }
    }
    None
}

const TRUSTED_QUOTA_SCOPE_KEYS: &[&str] = &[
    "turn_store",
    "store_uid",
    "origin_uid",
    "controller_principal",
    "initiating_principal",
    "is_team_runner",
    "origin_profile",
    "is_shared_store",
    "has_team_key",
    "quota_scope",
    "personal_cap_tokens",
    "personal_cap_requests",
    "personal_cap_window_ms",
];

fn has_non_null(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> bool {
    keys.iter().any(|k| obj.get(*k).is_some_and(|v| !v.is_null()))
}

fn read_origin_profile_shared(v: Option<&Value>) -> Option<bool> {
    match v?.as_object()?.get("origin_profile") {
        None | Some(Value::Null) => None,
        Some(Value::String(p)) => Some(p.trim() != "personal"),
        Some(_) => Some(true),
    }
}

fn read_shared_flag(v: Option<&Value>, key: &str) -> Option<bool> {
    match v?.as_object()?.get(key) {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => Some(true),
    }
}

/// Strips any caller-supplied `payload["trusted"]` and injects the host-owned out-of-band
/// `trusted` map only when non-empty.
pub(crate) fn apply_host_trusted(
    payload: &mut Value,
    trusted: Option<&BTreeMap<String, Value>>,
) {
    if let Some(obj) = payload.as_object_mut() {
        obj.remove("trusted");
    }
    let Some(map) = trusted.filter(|m| !m.is_empty()) else {
        return;
    };
    let t_obj: serde_json::Map<String, Value> =
        map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    match payload {
        Value::Object(obj) => {
            obj.insert("trusted".into(), Value::Object(t_obj));
        }
        other => {
            let mut obj = serde_json::Map::new();
            obj.insert("trusted".into(), Value::Object(t_obj));
            *other = Value::Object(obj);
        }
    }
}

pub fn payload_has_quota_scope_context(payload: &Value) -> bool {
    let Some(obj) = payload.as_object() else {
        return false;
    };
    let has_trusted_scope = obj
        .get("trusted")
        .and_then(Value::as_object)
        .is_some_and(|t| has_non_null(t, TRUSTED_QUOTA_SCOPE_KEYS));
    has_trusted_scope
        || has_non_null(obj, &["turn_store", "store_uid", "origin_uid"])
        || obj.get("is_shared_store").and_then(Value::as_bool) == Some(true)
}

/// Returns `true` only for `model.call` / `model.done` events whose resolved scope is a shared,
/// non-team-runner [`QuotaScope::PersonalCapped`] turn that may read or update
/// [`STATE_QUOTA_SCOPE_USAGE`].
pub(crate) fn needs_quota_scope_usage(
    guard: &QuotaGuard,
    kind: &str,
    payload: &Value,
    profiles: &BTreeMap<String, QuotaProfile>,
    model: &str,
) -> bool {
    if !matches!(kind, "model.call" | "model.done") || !guard.has_quota_scope_context(payload) {
        return false;
    }
    let scope_ctx = extract_quota_scope_context(guard, payload, profiles, model);
    scope_ctx.is_shared_store
        && !scope_ctx.is_team_runner
        && scope_ctx.quota_scope == QuotaScope::PersonalCapped
}

/// Extracts [`QuotaScopeContext`] strictly from [`QuotaGuard`] config, host-owned
/// `payload.trusted` / `payload.trusted.turn_store`, and matching [`QuotaProfile`] constraints.
/// Untrusted top-level payload keys can never expand privilege or bypass `team_or_deny` /
/// `personal_capped` (and top-level `is_shared_store: true` may only tighten).
pub fn extract_quota_scope_context(
    guard: &QuotaGuard,
    payload: &Value,
    profiles: &BTreeMap<String, QuotaProfile>,
    model: &str,
) -> QuotaScopeContext {
    let trusted = payload.get("trusted").filter(|v| v.is_object());
    let raw_t_ts = trusted.and_then(|t| t.get("turn_store")).filter(|v| !v.is_null());
    let malformed_t_ts = raw_t_ts.is_some_and(|v| !v.is_object());
    let t_ts = raw_t_ts.filter(|v| v.is_object());
    let p_ts = payload.get("turn_store").filter(|v| v.is_object());
    let has_trusted = trusted.is_some();

    let store_uid = if has_trusted {
        read_str(t_ts, &["origin_uid", "store_uid"])
            .or_else(|| read_str(trusted, &["store_uid", "origin_uid"]))
    } else {
        read_str(p_ts, &["origin_uid", "store_uid"])
            .or_else(|| read_str(Some(payload), &["store_uid", "origin_uid"]))
    };

    let controller_principal = opt_trim(guard.controller_principal.as_deref())
        .or_else(|| read_str(trusted, &["controller_principal"]))
        .or_else(|| read_str(t_ts, &["controller_principal"]));

    let initiating_principal = read_str(t_ts, &["initiating_principal"])
        .or_else(|| read_str(trusted, &["initiating_principal"]));

    let is_team_runner = read_bool(trusted, &["is_team_runner"])
        .or_else(|| read_bool(t_ts, &["is_team_runner"]))
        .unwrap_or(false);

    // Combine every trusted sharedness signal fail-closed so `false` never downgrades `shared` or
    // malformed values, while all-absent/null stays `None`.
    let trusted_shared = [
        malformed_t_ts.then_some(true),
        read_shared_flag(t_ts, "is_shared_store"),
        read_shared_flag(t_ts, "shared"),
        read_shared_flag(trusted, "is_shared_store"),
        read_origin_profile_shared(t_ts),
        read_origin_profile_shared(trusted),
    ]
    .into_iter()
    .flatten()
    .reduce(|a, b| a || b);

    // Top-level payload can only tighten (`true`), never downgrade a shared/scoped turn to `false`.
    let untrusted_tighten_shared = read_bool(Some(payload), &["is_shared_store"]) == Some(true);
    let is_shared_store = match trusted_shared {
        Some(true) => true,
        Some(false) => untrusted_tighten_shared || is_team_runner,
        None => {
            untrusted_tighten_shared
                || store_uid.is_some()
                || is_team_runner
                || guard.quota_scope.is_some()
        }
    };

    let has_team_key = guard.has_team_key
        || read_bool(trusted, &["has_team_key"])
            .or_else(|| read_bool(t_ts, &["has_team_key"]))
            .unwrap_or(false);

    let profile_scope = profiles.get(model).map(QuotaProfile::quota_scope);
    let trusted_scope = read_str(trusted, &["quota_scope"])
        .or_else(|| read_str(t_ts, &["quota_scope"]))
        .and_then(|s| QuotaScope::parse(&s).ok());

    let quota_scope = guard
        .quota_scope
        .or(trusted_scope)
        .or(profile_scope)
        .unwrap_or(if is_shared_store {
            QuotaScope::TeamOrDeny
        } else {
            QuotaScope::PersonalUnlimited
        });

    let mut personal_cap_tokens = guard
        .personal_cap_tokens
        .or_else(|| read_u64(trusted, &["personal_cap_tokens"]))
        .or_else(|| read_u64(t_ts, &["personal_cap_tokens"]));
    let mut personal_cap_requests = guard
        .personal_cap_requests
        .or_else(|| read_u64(trusted, &["personal_cap_requests"]))
        .or_else(|| read_u64(t_ts, &["personal_cap_requests"]));
    let mut personal_cap_window_ms = guard
        .personal_cap_window_ms
        .or_else(|| read_u64(trusted, &["personal_cap_window_ms"]))
        .or_else(|| read_u64(t_ts, &["personal_cap_window_ms"]))
        .unwrap_or(DEFAULT_PERSONAL_CAP_WINDOW_MS);

    if let Some(profile) = profiles.get(model) {
        for c in &profile.constraints {
            if let QuotaConstraint::RollingBudget {
                unit,
                limit_units,
                window_ms,
                ..
            } = c
            {
                if let Some(lim) = limit_units.filter(|v| v.is_finite() && *v > 0.0) {
                    let lim_u64 = lim.floor() as u64;
                    let u = unit.trim().to_ascii_lowercase();
                    if matches!(u.as_str(), "tok" | "token" | "tokens")
                        && personal_cap_tokens.is_none()
                    {
                        personal_cap_tokens = Some(lim_u64);
                    } else if matches!(u.as_str(), "req" | "request" | "requests")
                        && personal_cap_requests.is_none()
                    {
                        personal_cap_requests = Some(lim_u64);
                    }
                }
                if guard.personal_cap_window_ms.is_none() && *window_ms > 0 {
                    personal_cap_window_ms =
                        u64::try_from(*window_ms).unwrap_or(DEFAULT_PERSONAL_CAP_WINDOW_MS);
                }
            }
        }
    }

    let estimated_tokens = payload
        .get("estimated_tokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            payload
                .get("usage")
                .and_then(|u| u.get("total_tokens"))
                .and_then(Value::as_u64)
        })
        .unwrap_or(0);

    QuotaScopeContext {
        quota_scope,
        is_shared_store,
        is_team_runner,
        store_uid,
        controller_principal,
        initiating_principal,
        has_team_key,
        personal_cap_tokens,
        personal_cap_requests,
        personal_cap_window_ms,
        estimated_tokens,
    }
}

/// Evaluates [`QuotaScope`] fail-closed gate and resolves the canonical [`BillingScope`] and
/// [`UsageAttribution`] tuple (`store_uid`, `initiating_principal`, `controller_principal`,
/// `billing_scope`).
pub fn evaluate_quota_scope(
    ctx: &QuotaScopeContext,
    ledger: &PersonalCapUsage,
    now_ms: u64,
) -> Result<QuotaScopeOutcome, String> {
    let store_uid = opt_trim(ctx.store_uid.as_deref());
    let controller = opt_trim(ctx.controller_principal.as_deref());
    let initiator = opt_trim(ctx.initiating_principal.as_deref());

    let is_owner_turn = match (controller.as_deref(), initiator.as_deref()) {
        (Some(c), Some(i)) => c == i,
        _ => false,
    };
    let is_teammate_wake = ctx.is_shared_store && !ctx.is_team_runner && !is_owner_turn;

    let billing_scope = if ctx.is_team_runner {
        BillingScope::Team
    } else if !ctx.is_shared_store {
        BillingScope::Personal
    } else {
        match ctx.quota_scope {
            QuotaScope::TeamOrDeny => {
                if ctx.has_team_key {
                    BillingScope::Team
                } else if is_owner_turn {
                    BillingScope::Personal
                } else {
                    let who = initiator.as_deref().unwrap_or("unknown");
                    return Err(format!(
                        "QuotaScope policy (team_or_deny): teammate wake from '{who}' blocked because no team-issued model key is configured"
                    ));
                }
            }
            QuotaScope::PersonalCapped => {
                if ctx.has_team_key {
                    BillingScope::Team
                } else if is_owner_turn {
                    BillingScope::Personal
                } else {
                    let tok_cap = ctx.personal_cap_tokens.filter(|&n| n > 0);
                    let req_cap = ctx.personal_cap_requests.filter(|&n| n > 0);
                    if tok_cap.is_none() && req_cap.is_none() {
                        return Err(
                            "QuotaScope policy (personal_capped): teammate wake blocked because no positive personal cap budget is configured".into(),
                        );
                    }
                    let (used_tokens, used_requests) =
                        ledger.active_totals(now_ms, ctx.personal_cap_window_ms);
                    if let Some(cap_req) = req_cap {
                        if used_requests >= cap_req {
                            return Err(format!(
                                "QuotaScope policy (personal_capped): teammate request cap exhausted ({used_requests} >= {cap_req})"
                            ));
                        }
                    }
                    if let Some(cap_tok) = tok_cap {
                        if used_tokens >= cap_tok {
                            return Err(format!(
                                "QuotaScope policy (personal_capped): teammate token cap exhausted ({used_tokens} >= {cap_tok})"
                            ));
                        }
                        if ctx.estimated_tokens > 0
                            && used_tokens.saturating_add(ctx.estimated_tokens) > cap_tok
                        {
                            return Err(format!(
                                "QuotaScope policy (personal_capped): teammate request ({} + {} estimated > {} cap) exceeds budget",
                                used_tokens, ctx.estimated_tokens, cap_tok
                            ));
                        }
                    }
                    BillingScope::Personal
                }
            }
            QuotaScope::PersonalUnlimited => {
                if ctx.has_team_key {
                    BillingScope::Team
                } else {
                    BillingScope::Personal
                }
            }
        }
    };

    let attribution = UsageAttribution {
        store_uid,
        initiating_principal: initiator,
        controller_principal: controller,
        billing_scope: Some(billing_scope),
    }
    .normalized();

    Ok(QuotaScopeOutcome {
        billing_scope,
        attribution,
        is_teammate_wake,
    })
}

/// Resolves post-call [`QuotaScopeOutcome`] for `model.done` accounting without re-checking
/// pre-call cap thresholds so a call that finishes right at or slightly above budget is still
/// recorded in [`STATE_QUOTA_SCOPE_USAGE`].
pub fn resolve_post_call_quota_scope(ctx: &QuotaScopeContext) -> QuotaScopeOutcome {
    let store_uid = opt_trim(ctx.store_uid.as_deref());
    let controller = opt_trim(ctx.controller_principal.as_deref());
    let initiator = opt_trim(ctx.initiating_principal.as_deref());
    let is_owner_turn = match (controller.as_deref(), initiator.as_deref()) {
        (Some(c), Some(i)) => c == i,
        _ => false,
    };
    let is_teammate_wake = ctx.is_shared_store && !ctx.is_team_runner && !is_owner_turn;
    let billing_scope = if ctx.is_team_runner || (ctx.is_shared_store && ctx.has_team_key) {
        BillingScope::Team
    } else {
        BillingScope::Personal
    };
    let attribution = UsageAttribution {
        store_uid,
        initiating_principal: initiator,
        controller_principal: controller,
        billing_scope: Some(billing_scope),
    }
    .normalized();
    QuotaScopeOutcome {
        billing_scope,
        attribution,
        is_teammate_wake,
    }
}
