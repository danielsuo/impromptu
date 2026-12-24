//! Declarative `[setup]` onboarding projection, 90-day freshness evaluation, zero-echo advisory
//! secret format checks, and structural harness-provider onboarding audit.
//!
//! Single source of truth: every provider's onboarding steps, official console/docs URLs,
//! find/update instructions, format hints, and `last_verified` stamp live strictly in
//! `plugin.toml [setup]`. This module holds zero provider-specific copy or URLs.

use super::{AuthSetupStatus, BinarySetupStatus, PluginSetupState};
use crate::secrets::{PluginSecretStatus, SecretBackend};
use crate::settings::CONTRACT_AGENT_RUNTIME;
use impromptu_core::plugin::{
    check_no_secret_refs, is_strict_https_url, is_valid_plugin_ident, validate_manifest_setup,
    ManifestSetup, PluginSpec, SetupAuthDecl, SetupSecretDecl, SetupStepDecl, SetupStepKind,
    SetupValidateKind,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// `[contracts]` keys that identify a harness / runtime / model provider plugin (as opposed to
/// L1 coordinator plugins such as `agents` or `models`, which omit these provider contracts).
pub const PROVIDER_CONTRACTS: &[&str] = &[CONTRACT_AGENT_RUNTIME, "model_provider"];

/// Maximum allowed age (in UTC calendar days) of a provider manifest's `[setup].last_verified`
/// stamp before onboarding instructions are flagged as stale.
pub const ONBOARDING_FRESHNESS_MAX_AGE_DAYS: i64 = 90;

/// Small forward tolerance (in UTC calendar days) so timezone skew between local authoring and UTC
/// does not falsely mark a same-day `last_verified` stamp as future-dated.
pub const ONBOARDING_FUTURE_SKEW_DAYS: i64 = 1;

const MS_PER_DAY: i64 = 86_400_000;

/// Returns `true` when a manifest's `[contracts]` map declares a harness provider contract.
pub fn is_harness_provider_contracts(contracts: &BTreeMap<String, u32>) -> bool {
    PROVIDER_CONTRACTS.iter().any(|c| contracts.contains_key(*c))
}

/// Returns `true` when `spec` is a harness provider plugin (`agent_runtime` or `model_provider`).
pub fn is_harness_provider(spec: &PluginSpec) -> bool {
    is_harness_provider_contracts(&spec.contracts)
}

/// Effective manifest-level `default_enabled` flag (prior to user config overrides).
pub fn manifest_default_enabled(spec: &PluginSpec) -> bool {
    spec.default_enabled.unwrap_or_else(|| {
        spec.groups.is_empty() || spec.groups.iter().any(|g| g.default_enabled.unwrap_or(true))
    })
}

/// Returns `true` when `decl.satisfies_secrets` is satisfied by the resolved plugin secrets:
/// every non-optional listed secret is present and at least one listed secret is present.
pub(super) fn auth_alt_keys_satisfied(
    decl: &SetupAuthDecl,
    secrets: &[PluginSecretStatus],
) -> bool {
    !decl.satisfies_secrets.is_empty()
        && decl
            .satisfies_secrets
            .iter()
            .all(|sk| secrets.iter().any(|s| s.key == *sk && (s.present || s.optional)))
        && decl
            .satisfies_secrets
            .iter()
            .any(|sk| secrets.iter().any(|s| s.key == *sk && s.present))
}

/// Freshness classification of `[setup].last_verified`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingFreshnessStatus {
    Fresh,
    Stale,
    Future,
    Missing,
    Invalid,
}

impl OnboardingFreshnessStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Stale => "stale",
            Self::Future => "future",
            Self::Missing => "missing",
            Self::Invalid => "invalid",
        }
    }
}

/// Evaluated freshness metadata for `[setup].last_verified`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OnboardingFreshness {
    pub status: OnboardingFreshnessStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_days: Option<i64>,
    pub max_age_days: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

/// Howard Hinnant's proleptic Gregorian calendar date to days since `1970-01-01`.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Evaluates `[setup].last_verified` against `now_ms` (UTC epoch milliseconds).
pub fn evaluate_onboarding_freshness(
    last_verified: Option<&str>,
    now_ms: i64,
) -> OnboardingFreshness {
    let max_age_days = ONBOARDING_FRESHNESS_MAX_AGE_DAYS;
    let Some(raw) = last_verified else {
        return OnboardingFreshness {
            status: OnboardingFreshnessStatus::Missing,
            last_verified: None,
            age_days: None,
            max_age_days,
            stale: false,
        };
    };
    let Some((y, m, d)) = parse_iso_date_ymd(raw) else {
        return OnboardingFreshness {
            status: OnboardingFreshnessStatus::Invalid,
            last_verified: Some(raw.to_string()),
            age_days: None,
            max_age_days,
            stale: false,
        };
    };
    let age_days = now_ms.div_euclid(MS_PER_DAY) - days_from_civil(y, m, d);
    let status = if age_days < -ONBOARDING_FUTURE_SKEW_DAYS {
        OnboardingFreshnessStatus::Future
    } else if age_days > max_age_days {
        OnboardingFreshnessStatus::Stale
    } else {
        OnboardingFreshnessStatus::Fresh
    };
    OnboardingFreshness {
        status,
        last_verified: Some(raw.to_string()),
        age_days: Some(age_days),
        max_age_days,
        stale: status == OnboardingFreshnessStatus::Stale,
    }
}

/// Non-secret source of an auto-detected credential or active CLI session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutoDetectedAuthSource {
    CliAuth,
    Keychain,
    Vault,
    Environment,
}

impl AutoDetectedAuthSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CliAuth => "cli_auth",
            Self::Keychain => "keychain",
            Self::Vault => "vault",
            Self::Environment => "environment",
        }
    }

    const fn from_backend(b: SecretBackend) -> Self {
        match b {
            SecretBackend::Keychain => Self::Keychain,
            SecretBackend::Vault => Self::Vault,
            SecretBackend::Environment => Self::Environment,
        }
    }
}

/// Summary of already-present CLIs, active CLI auth sessions, and configured secret keys (names
/// and storage tiers only — never secret bytes). Lets UI/CLI skip key creation while still
/// offering an "Update / override key" action whenever `can_override_key` is `true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupAutoDetect {
    pub already_authenticated: bool,
    pub binaries_ready: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detected_binaries: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<AutoDetectedAuthSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detected_secret_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_override_key: bool,
}

/// Computed readiness state for one ordered `[[setup.steps]]` onboarding step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupStepStatus {
    Complete,
    Skipped,
    ActionRequired,
    Optional,
    Pending,
}

impl SetupStepStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Skipped => "skipped",
            Self::ActionRequired => "action_required",
            Self::Optional => "optional",
            Self::Pending => "pending",
        }
    }
}

/// Evaluated view of one `[[setup.steps]]` entry served over `GET /api/plugins/setup` and
/// `imp plugin setup <id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupStepView {
    pub id: String,
    pub kind: SetupStepKind,
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_key: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    pub status: SetupStepStatus,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_override: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Complete declarative onboarding payload attached to [`super::PluginSetupReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupOnboardingReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_instructions: Option<String>,
    pub freshness: OnboardingFreshness,
    pub auto_detected: SetupAutoDetect,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<SetupStepView>,
}

pub(super) struct OnboardingInputs<'a> {
    pub setup: &'a ManifestSetup,
    pub is_harness_provider: bool,
    pub state: PluginSetupState,
    pub binaries_ready: bool,
    pub binaries: &'a [BinarySetupStatus],
    pub auth: Option<&'a AuthSetupStatus>,
    pub secrets: &'a [PluginSecretStatus],
    pub checked_at_ms: i64,
}

pub(super) fn has_onboarding_metadata(setup: &ManifestSetup) -> bool {
    setup.docs_url.is_some()
        || setup.last_verified.is_some()
        || setup.update_instructions.is_some()
        || !setup.steps.is_empty()
}

pub(super) fn annotate_secret_auth_flags(
    secrets: &mut [PluginSecretStatus],
    auth: Option<&AuthSetupStatus>,
) {
    for s in secrets {
        let sat_by_auth = auth.is_some_and(|a| {
            a.authenticated && a.satisfies_secrets.iter().any(|k| k == &s.key)
        });
        s.satisfied_by_auth = sat_by_auth;
        s.can_override = s.present || sat_by_auth;
    }
}

pub(super) fn build_onboarding_report(
    inp: &OnboardingInputs<'_>,
) -> Option<SetupOnboardingReport> {
    if !inp.is_harness_provider && !has_onboarding_metadata(inp.setup) {
        return None;
    }
    let detected_binaries: Vec<String> = inp
        .binaries
        .iter()
        .filter(|b| b.state == PluginSetupState::Ready)
        .map(|b| b.binary.clone())
        .collect();

    let mut sources = Vec::new();
    let cli_auth = inp.auth.is_some_and(|a| a.authenticated);
    if cli_auth {
        sources.push(AutoDetectedAuthSource::CliAuth);
    }
    let mut detected_secret_keys = Vec::new();
    for s in inp.secrets.iter().filter(|s| s.present) {
        detected_secret_keys.push(s.key.clone());
        if let Some(b) = s.backend {
            let src = AutoDetectedAuthSource::from_backend(b);
            if !sources.contains(&src) {
                sources.push(src);
            }
        }
    }
    sources.sort();

    let auth_ok = inp.auth.is_none_or(|a| a.authenticated || a.satisfied_by_secret);
    let required_secrets_ok = inp.secrets.iter().all(|s| {
        s.optional
            || s.present
            || inp.auth.is_some_and(|a| {
                (a.authenticated || a.satisfied_by_secret)
                    && a.satisfies_secrets.iter().any(|k| k == &s.key)
            })
    });
    let already_authenticated =
        (cli_auth || !detected_secret_keys.is_empty()) && auth_ok && required_secrets_ok;
    let can_override_key = !inp.setup.secrets.is_empty()
        && (already_authenticated || !detected_secret_keys.is_empty());
    let auto_detected = SetupAutoDetect {
        already_authenticated,
        binaries_ready: inp.binaries_ready,
        detected_binaries,
        sources,
        detected_secret_keys,
        can_override_key,
    };

    let steps = inp
        .setup
        .steps
        .iter()
        .map(|st| evaluate_step(st, inp, &auto_detected, required_secrets_ok))
        .collect();

    Some(SetupOnboardingReport {
        docs_url: inp.setup.docs_url.clone(),
        update_instructions: inp.setup.update_instructions.clone(),
        freshness: evaluate_onboarding_freshness(
            inp.setup.last_verified.as_deref(),
            inp.checked_at_ms,
        ),
        auto_detected,
        steps,
    })
}

fn evaluate_step(
    st: &SetupStepDecl,
    inp: &OnboardingInputs<'_>,
    auto: &SetupAutoDetect,
    required_secrets_ok: bool,
) -> SetupStepView {
    let (status, detail) = match st.kind {
        SetupStepKind::Detect => {
            if inp.state == PluginSetupState::Error {
                (SetupStepStatus::ActionRequired, Some("Readiness probe reported an error".into()))
            } else if auto.already_authenticated {
                let labels: Vec<&str> = auto.sources.iter().map(|s| s.as_str()).collect();
                (
                    SetupStepStatus::Complete,
                    Some(format!("Already authenticated via {}", labels.join(", "))),
                )
            } else if !auto.detected_binaries.is_empty() {
                (
                    SetupStepStatus::Complete,
                    Some(format!("Detected CLI: {}", auto.detected_binaries.join(", "))),
                )
            } else {
                (SetupStepStatus::Complete, Some("No existing credentials detected".into()))
            }
        }
        SetupStepKind::Install => {
            if inp.binaries_ready {
                let note = (!auto.detected_binaries.is_empty())
                    .then(|| format!("Ready: {}", auto.detected_binaries.join(", ")));
                (SetupStepStatus::Complete, note)
            } else if st.optional {
                (SetupStepStatus::Optional, None)
            } else {
                (SetupStepStatus::ActionRequired, None)
            }
        }
        SetupStepKind::Auth => match inp.auth {
            Some(a) if a.authenticated => {
                (SetupStepStatus::Complete, Some("Active CLI sign-in detected".into()))
            }
            Some(a) if a.satisfied_by_secret => {
                (SetupStepStatus::Skipped, Some("Satisfied by configured API key".into()))
            }
            Some(_) if !inp.binaries_ready => {
                (SetupStepStatus::Pending, Some("Install required CLI first".into()))
            }
            Some(_) if st.optional => (SetupStepStatus::Optional, None),
            Some(_) => (SetupStepStatus::ActionRequired, None),
            None if auto.already_authenticated => (SetupStepStatus::Skipped, None),
            None if st.optional => (SetupStepStatus::Optional, None),
            None => (SetupStepStatus::Pending, None),
        },
        SetupStepKind::Secret => evaluate_secret_step(st, inp, required_secrets_ok),
        SetupStepKind::Verify => match inp.state {
            PluginSetupState::Ready => (SetupStepStatus::Complete, Some("Provider is ready".into())),
            PluginSetupState::Error => (SetupStepStatus::ActionRequired, None),
            _ => (SetupStepStatus::Pending, None),
        },
    };
    let can_override = st.kind == SetupStepKind::Secret
        && !inp.setup.secrets.is_empty()
        && matches!(status, SetupStepStatus::Complete | SetupStepStatus::Skipped);
    SetupStepView {
        id: st.id.clone(),
        kind: st.kind,
        title: st.title.clone(),
        body: st.body.clone(),
        url: st.url.clone(),
        url_label: st.url_label.clone(),
        secret_key: st.secret_key.clone(),
        optional: st.optional,
        status,
        can_override,
        detail,
    }
}

fn evaluate_secret_step(
    st: &SetupStepDecl,
    inp: &OnboardingInputs<'_>,
    required_secrets_ok: bool,
) -> (SetupStepStatus, Option<String>) {
    if let Some(ref key) = st.secret_key {
        let sec = inp.secrets.iter().find(|s| &s.key == key);
        if let Some(s) = sec.filter(|s| s.present) {
            let tier = s.backend.map_or("configured", SecretBackend::as_str);
            return (SetupStepStatus::Complete, Some(format!("Configured via {tier} ({key})")));
        }
        if let Some(a) = inp.auth.filter(|a| a.satisfies_secrets.iter().any(|k| k == key)) {
            if a.authenticated {
                return (
                    SetupStepStatus::Skipped,
                    Some("Satisfied by active CLI sign-in".into()),
                );
            }
            if a.satisfied_by_secret {
                return (
                    SetupStepStatus::Skipped,
                    Some("Satisfied by another configured API key".into()),
                );
            }
        }
        let is_opt = st.optional || sec.is_some_and(|s| s.optional);
        return if is_opt {
            (SetupStepStatus::Optional, None)
        } else {
            (SetupStepStatus::ActionRequired, None)
        };
    }

    let present: Vec<&str> =
        inp.secrets.iter().filter(|s| s.present).map(|s| s.key.as_str()).collect();
    if !present.is_empty() && required_secrets_ok {
        return (SetupStepStatus::Complete, Some(format!("Configured: {}", present.join(", "))));
    }
    if inp.auth.is_some_and(|a| a.authenticated) && required_secrets_ok {
        return (SetupStepStatus::Skipped, Some("Satisfied by active CLI sign-in".into()));
    }
    if st.optional || (!inp.secrets.is_empty() && inp.secrets.iter().all(|s| s.optional)) {
        (SetupStepStatus::Optional, None)
    } else {
        (SetupStepStatus::ActionRequired, None)
    }
}

/// Advisory, zero-echo format check for a candidate secret value against `decl.key_prefix` and
/// `decl.format_hint`. Never logs, returns, or embeds any byte, prefix, suffix, or length of
/// `raw_value`; empty values return `None` because `SecretStore::set_secret` rejects them directly.
pub fn check_secret_format_hint(decl: &SetupSecretDecl, raw_value: &str) -> Option<String> {
    if raw_value.trim().is_empty() {
        return None;
    }
    if raw_value.chars().any(char::is_whitespace) {
        return Some(format!(
            "{} contains whitespace; verify no extra spaces or newlines were pasted.",
            decl.key
        ));
    }
    if let Some(prefix) = decl.key_prefix.as_deref() {
        if !raw_value.starts_with(prefix) {
            return Some(match decl.format_hint.as_deref() {
                Some(hint) => format!(
                    "{} does not match the expected '{prefix}' prefix ({hint}).",
                    decl.key
                ),
                None => format!("{} does not match the expected '{prefix}' prefix.", decl.key),
            });
        }
    }
    None
}

/// Maximum number of `extra_headers` entries allowed on an `http_get` setup validation probe.
pub const MAX_PROBE_EXTRA_HEADERS: usize = 16;

const FORBIDDEN_PROBE_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "upgrade",
];

/// Parses a strict `YYYY-MM-DD` Gregorian calendar date (`1970..=9999`).
pub fn parse_iso_date_ymd(raw: &str) -> Option<(i64, u32, u32)> {
    let b = raw.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || !b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    {
        return None;
    }
    let y = raw[0..4].parse::<i64>().ok()?;
    let m = raw[5..7].parse::<u32>().ok()?;
    let d = raw[8..10].parse::<u32>().ok()?;
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let max_d = match m {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    ((1970..=9999).contains(&y) && (1..=max_d).contains(&d)).then_some((y, m, d))
}

macro_rules! ob_ensure {
    ($cond:expr, $($arg:tt)+) => {
        if !($cond) {
            return Err(format!($($arg)+));
        }
    };
}

fn is_valid_probe_header_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !FORBIDDEN_PROBE_HEADERS.iter().any(|f| name.eq_ignore_ascii_case(f))
}

/// Validates the declarative onboarding fields of `plugin.toml [setup]` (strict `https://` URLs,
/// Gregorian `last_verified` date, bounded non-empty copy, `validate` probe shape and headers,
/// unique bounded `[[setup.steps]]`, and zero secret-variable interpolation).
pub fn validate_setup_onboarding(plugin: &str, setup: &ManifestSetup) -> Result<(), String> {
    let ok_txt = |s: &str, max: usize| !s.trim().is_empty() && s.len() <= max && !s.contains('\0');
    let ok_ascii =
        |s: &str, max: usize| ok_txt(s, max) && s.bytes().all(|b| (0x20..=0x7e).contains(&b));
    let mut seen_keys = BTreeSet::new();
    let mut secret_vars = BTreeSet::new();
    for s in &setup.secrets {
        let key = s.key.trim();
        let env_var = s.effective_env_var();
        if !key.is_empty() {
            seen_keys.insert(key.to_string());
            secret_vars.insert(key.to_string());
        }
        if !env_var.is_empty() {
            secret_vars.insert(env_var.to_string());
        }
    }
    let no_ref = |lbl: &str, v: Option<&String>| {
        v.map_or(Ok(()), |s| check_no_secret_refs(plugin, lbl, std::slice::from_ref(s), &secret_vars))
    };

    ob_ensure!(
        setup.docs_url.as_deref().is_none_or(is_strict_https_url),
        "plugin '{plugin}': setup.docs_url must be https://"
    );
    ob_ensure!(
        setup.last_verified.as_deref().is_none_or(|d| parse_iso_date_ymd(d).is_some()),
        "plugin '{plugin}': setup.last_verified must be a valid YYYY-MM-DD date"
    );
    ob_ensure!(
        setup.update_instructions.as_deref().is_none_or(|s| ok_txt(s, 1024)),
        "plugin '{plugin}': setup.update_instructions must be 1..=1024 bytes"
    );
    no_ref("setup.docs_url", setup.docs_url.as_ref())?;
    no_ref("setup.update_instructions", setup.update_instructions.as_ref())?;

    for s in &setup.secrets {
        let k = s.key.as_str();
        ob_ensure!(
            s.key_prefix.as_deref().is_none_or(|p| {
                p.trim() == p
                    && (1..=24).contains(&p.len())
                    && !p.contains("...")
                    && p.bytes().all(|b| (0x21..=0x7e).contains(&b))
            }),
            "plugin '{plugin}': secret '{k}' key_prefix must be 1..=24 printable non-space ASCII chars without '...'"
        );
        ob_ensure!(
            s.format_hint.as_deref().is_none_or(|t| ok_txt(t, 256)),
            "plugin '{plugin}': secret '{k}' format_hint must be 1..=256 bytes"
        );
        ob_ensure!(
            s.find_instructions.as_deref().is_none_or(|t| ok_txt(t, 1024))
                && s.update_instructions.as_deref().is_none_or(|t| ok_txt(t, 1024)),
            "plugin '{plugin}': secret '{k}' find/update_instructions must be 1..=1024 bytes"
        );
        for (f, v) in [
            ("help_url", &s.help_url),
            ("key_prefix", &s.key_prefix),
            ("format_hint", &s.format_hint),
            ("find_instructions", &s.find_instructions),
            ("update_instructions", &s.update_instructions),
        ] {
            no_ref(&format!("secret '{k}' {f}"), v.as_ref())?;
        }
        if let Some(v) = &s.validate {
            let loc = format!("secret '{k}' validate");
            match v.kind {
                SetupValidateKind::HttpGet => {
                    ob_ensure!(
                        v.url.as_deref().is_some_and(is_strict_https_url) && v.method.is_none(),
                        "plugin '{plugin}': {loc} http_get requires https:// url and no method"
                    );
                    let h = v.header.as_deref().unwrap_or("");
                    let (hn, scheme_ok) = match h.split_once(':') {
                        None => (h, true),
                        Some((name, rest)) => (
                            name,
                            rest.strip_prefix(' ')
                                .is_some_and(|p| ok_ascii(p, 64) && !p.contains(' ')),
                        ),
                    };
                    ob_ensure!(
                        is_valid_probe_header_name(hn) && scheme_ok,
                        "plugin '{plugin}': {loc} http_get requires valid header name (or 'Name: Scheme')"
                    );
                    ob_ensure!(
                        v.extra_headers.len() <= MAX_PROBE_EXTRA_HEADERS,
                        "plugin '{plugin}': {loc} extra_headers allows at most {MAX_PROBE_EXTRA_HEADERS} entries"
                    );
                    let mut seen_headers = BTreeSet::new();
                    seen_headers.insert(hn.to_ascii_lowercase());
                    for (ek, ev) in &v.extra_headers {
                        ob_ensure!(
                            is_valid_probe_header_name(ek)
                                && seen_headers.insert(ek.to_ascii_lowercase())
                                && ok_ascii(ev, 256),
                            "plugin '{plugin}': {loc} invalid extra_headers entry '{ek}'"
                        );
                        no_ref(&loc, Some(ev))?;
                    }
                }
                SetupValidateKind::Rpc => ob_ensure!(
                    v.method.as_deref().is_some_and(|m| {
                        m.trim() == m
                            && (1..=128).contains(&m.len())
                            && !m.bytes().any(|b| b <= 0x20 || b == 0x7f)
                    }) && v.url.is_none()
                        && v.header.is_none()
                        && v.extra_headers.is_empty(),
                    "plugin '{plugin}': {loc} rpc requires method only"
                ),
                SetupValidateKind::AuthProbe => ob_ensure!(
                    setup.auth.is_some()
                        && v.url.is_none()
                        && v.header.is_none()
                        && v.extra_headers.is_empty()
                        && v.method.is_none(),
                    "plugin '{plugin}': {loc} auth_probe requires [setup.auth] and no url/header/method"
                ),
            }
            for f in [v.url.as_ref(), v.header.as_ref(), v.method.as_ref()] {
                no_ref(&loc, f)?;
            }
        }
    }

    ob_ensure!(
        setup.steps.len() <= 12,
        "plugin '{plugin}': setup.steps allows at most 12 steps"
    );
    let mut step_ids = BTreeSet::new();
    for st in &setup.steps {
        let id = st.id.as_str();
        ob_ensure!(
            id.trim() == id
                && is_valid_plugin_ident(id)
                && id.len() <= 64
                && step_ids.insert(id),
            "plugin '{plugin}': invalid or duplicate setup.steps id '{id}'"
        );
        ob_ensure!(
            ok_txt(&st.title, 128) && ok_txt(&st.body, 1024),
            "plugin '{plugin}': setup.steps '{id}' title (1..=128) and body (1..=1024) must be non-empty"
        );
        ob_ensure!(
            st.url.as_deref().is_none_or(is_strict_https_url),
            "plugin '{plugin}': setup.steps '{id}' url must be https://"
        );
        ob_ensure!(
            st.url_label.as_deref().is_none_or(|l| ok_txt(l, 64) && st.url.is_some()),
            "plugin '{plugin}': setup.steps '{id}' url_label requires url and 1..=64 bytes"
        );
        ob_ensure!(
            st.secret_key.as_deref().is_none_or(|k| seen_keys.contains(k)),
            "plugin '{plugin}': setup.steps '{id}' references undeclared secret_key"
        );
        let loc = format!("setup.steps '{id}'");
        for v in [Some(&st.title), Some(&st.body), st.url.as_ref(), st.url_label.as_ref()] {
            no_ref(&loc, v)?;
        }
    }
    Ok(())
}

/// Audits a [`PluginSpec`] against the harness-provider onboarding contract:
/// 1. Explicit `default_enabled = false` at top level and on every `[[groups]]` entry.
/// 2. Non-empty, schema-valid `[setup]` (strict `https://` URLs, valid ISO date, no secret refs).
/// 3. `docs_url`, `update_instructions`, and fresh `last_verified` (`<= 90` days, not future).
/// 4. Ordered `[[setup.steps]]` starting with `detect`, including `verify`, plus `install`/`auth`/
///    `secret` whenever the manifest declares binaries/auth/secrets.
/// 5. Every `[[setup.secrets]]` entry declares `help_url`, `key_prefix`, `format_hint`,
///    `find_instructions`, `update_instructions`, and `validate`.
///
/// Non-provider plugins (including L1 coordinators without `agent_runtime` / `model_provider`)
/// return an empty list.
pub fn audit_provider_onboarding(spec: &PluginSpec, now_ms: i64) -> Vec<String> {
    if !is_harness_provider(spec) {
        return Vec::new();
    }
    let p = spec.name.as_str();
    let mut errs = Vec::new();
    if spec.default_enabled != Some(false) {
        errs.push(format!(
            "plugin '{p}': harness provider must explicitly declare default_enabled = false (got {:?})",
            spec.default_enabled
        ));
    }
    for g in &spec.groups {
        if g.default_enabled != Some(false) {
            errs.push(format!(
                "plugin '{p}': group '{}' must explicitly declare default_enabled = false (got {:?})",
                g.name, g.default_enabled
            ));
        }
    }
    let Some(ref setup) = spec.setup else {
        errs.push(format!("plugin '{p}': harness provider is missing [setup]"));
        return errs;
    };
    if setup.is_empty() {
        errs.push(format!("plugin '{p}': harness provider [setup] must not be empty"));
        return errs;
    }
    if let Err(e) = validate_manifest_setup(p, setup, &spec.cmd, &spec.env) {
        errs.push(e);
    }
    if let Err(e) = validate_setup_onboarding(p, setup) {
        errs.push(e);
    }
    if setup.docs_url.is_none() {
        errs.push(format!("plugin '{p}': missing [setup].docs_url"));
    }
    if setup.update_instructions.as_deref().is_none_or(|s| s.trim().is_empty()) {
        errs.push(format!("plugin '{p}': missing [setup].update_instructions"));
    }
    let fresh = evaluate_onboarding_freshness(setup.last_verified.as_deref(), now_ms);
    match fresh.status {
        OnboardingFreshnessStatus::Fresh => {}
        OnboardingFreshnessStatus::Missing => {
            errs.push(format!("plugin '{p}': missing [setup].last_verified (YYYY-MM-DD)"));
        }
        OnboardingFreshnessStatus::Invalid => {
            errs.push(format!(
                "plugin '{p}': invalid [setup].last_verified {:?}",
                fresh.last_verified
            ));
        }
        OnboardingFreshnessStatus::Stale => {
            errs.push(format!(
                "plugin '{p}': [setup].last_verified '{}' is stale ({}d old > {}d max)",
                fresh.last_verified.as_deref().unwrap_or(""),
                fresh.age_days.unwrap_or_default(),
                fresh.max_age_days
            ));
        }
        OnboardingFreshnessStatus::Future => {
            errs.push(format!(
                "plugin '{p}': [setup].last_verified '{}' is in the future ({}d)",
                fresh.last_verified.as_deref().unwrap_or(""),
                fresh.age_days.unwrap_or_default()
            ));
        }
    }
    if setup.steps.is_empty() {
        errs.push(format!("plugin '{p}': missing [[setup.steps]] onboarding flow"));
    } else {
        if setup.steps[0].kind != SetupStepKind::Detect {
            errs.push(format!(
                "plugin '{p}': first [[setup.steps]] entry must be kind = \"detect\" (auto-detect first)"
            ));
        }
        let has_kind = |k: SetupStepKind| setup.steps.iter().any(|s| s.kind == k);
        if !setup.requires_binaries.is_empty() && !has_kind(SetupStepKind::Install) {
            errs.push(format!("plugin '{p}': [[setup.steps]] missing kind = \"install\" step"));
        }
        if setup.auth.is_some() && !has_kind(SetupStepKind::Auth) {
            errs.push(format!("plugin '{p}': [[setup.steps]] missing kind = \"auth\" step"));
        }
        if !setup.secrets.is_empty() && !has_kind(SetupStepKind::Secret) {
            errs.push(format!("plugin '{p}': [[setup.steps]] missing kind = \"secret\" step"));
        }
        if !has_kind(SetupStepKind::Verify) {
            errs.push(format!("plugin '{p}': [[setup.steps]] missing kind = \"verify\" step"));
        }
    }
    for s in &setup.secrets {
        let k = s.key.as_str();
        for (field, present) in [
            ("help_url", s.help_url.is_some()),
            ("key_prefix", s.key_prefix.is_some()),
            ("format_hint", s.format_hint.is_some()),
            ("find_instructions", s.find_instructions.is_some()),
            ("update_instructions", s.update_instructions.is_some()),
            ("validate", s.validate.is_some()),
        ] {
            if !present {
                errs.push(format!("plugin '{p}': secret '{k}' missing {field}"));
            }
        }
    }
    errs
}
