//! Declarative `[setup]` onboarding projection, 90-day freshness evaluation, zero-echo advisory
//! secret format checks, and structural harness-provider onboarding audit.
//!
//! Single source of truth: every provider's onboarding steps, official console/docs URLs,
//! find/update instructions, format hints, and `last_verified` stamp live strictly in
//! `plugin.toml [setup]`. This module holds zero provider-specific copy or URLs.

use super::{AuthSetupStatus, BinaryProbeOutcome, BinarySetupStatus, PluginSetupState, SetupProbe};
use crate::secrets::{PluginSecretStatus, SecretBackend};
use crate::settings::CONTRACT_AGENT_RUNTIME;
use impromptu_core::plugin::{
    check_no_secret_refs, is_strict_https_url, is_valid_plugin_ident, validate_manifest_setup,
    ManifestSetup, PluginSpec, SetupAuthDecl, SetupBinaryDecl, SetupSecretDecl, SetupStepDecl,
    SetupStepKind, SetupValidateKind,
};
use impromptu_core::redact::redact_secrets;
use impromptu_core::tool::DoorClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Declared credential-selection preference (`[plugins.<id>].credential_mode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CredentialMode {
    #[default]
    Auto,
    CliLogin,
    ApiKey,
    Subscription,
    Enterprise,
}

impl CredentialMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::CliLogin => "cli_login",
            Self::ApiKey => "api_key",
            Self::Subscription => "subscription",
            Self::Enterprise => "enterprise",
        }
    }

    pub fn from_config_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "cli_login" => Ok(Self::CliLogin),
            "api_key" => Ok(Self::ApiKey),
            "subscription" => Ok(Self::Subscription),
            "enterprise" => Ok(Self::Enterprise),
            other => Err(format!(
                "invalid credential_mode '{other}': expected one of auto, cli_login, api_key, subscription, enterprise"
            )),
        }
    }
}

/// Effective runtime authentication track selected for a plugin given its configured
/// `credential_mode` and currently available CLI/API credentials.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveAccess {
    CliLogin,
    ApiKey,
    #[default]
    Unconfigured,
}

impl EffectiveAccess {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CliLogin => "cli_login",
            Self::ApiKey => "api_key",
            Self::Unconfigured => "unconfigured",
        }
    }
}

/// Structured readiness projection for a plugin's CLI-login (`[setup.auth]`) track.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CliAccessStatus {
    pub declared: bool,
    pub authenticated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_cmd: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_login_cmd: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logout_cmd: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_login: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_device_login: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_logout: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub device_auth_recommended: bool,
    /// Reversibility classification for CLI sign-in/sign-out (`two_way` when declared).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub door: Option<DoorClass>,
    /// `true` when `login_cmd` requires an interactive TTY picker (cannot run over piped stdio).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_terminal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

/// Structured readiness projection for a plugin's API-key (`[[setup.secrets]]`) track.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApiAccessStatus {
    pub declared: bool,
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub configured_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backends: Vec<SecretBackend>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_stored_key: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_env_key: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ungranted_shareable_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shareable_from: BTreeMap<String, String>,
}

/// Combined dual-track CLI-login vs API-key readiness projection for a plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DualTrackProjection {
    pub cli_access: CliAccessStatus,
    pub api_access: ApiAccessStatus,
    pub both_configured: bool,
    pub credential_mode: CredentialMode,
    pub effective_access: EffectiveAccess,
    pub precedence_note: Option<String>,
}

/// Returns `true` when the current host environment looks headless or SSH-remote (so device-code
/// login flows should be recommended/preferred over local-browser OAuth).
pub fn is_headless_host_env() -> bool {
    let ssh = ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| !v.trim().is_empty()));
    #[cfg(target_os = "linux")]
    {
        if ssh {
            return true;
        }
        let has_display = std::env::var("DISPLAY").is_ok_and(|v| !v.trim().is_empty())
            || std::env::var("WAYLAND_DISPLAY").is_ok_and(|v| !v.trim().is_empty());
        !has_display
    }
    #[cfg(not(target_os = "linux"))]
    {
        ssh
    }
}

/// Reads `[plugins.<id>].credential_mode` from `spec.config` (falling back to group config),
/// failing closed on non-string values or unknown mode names.
pub fn resolve_credential_mode(spec: &PluginSpec) -> Result<CredentialMode, String> {
    match super::lookup_config_value(spec, "credential_mode") {
        None | Some(Value::Null) => Ok(CredentialMode::Auto),
        Some(Value::String(raw)) => CredentialMode::from_config_str(raw)
            .map_err(|e| format!("plugin '{}' {e}", spec.name)),
        Some(_) => Err(format!(
            "plugin '{}' invalid credential_mode: expected string (auto, cli_login, api_key, subscription, enterprise)",
            spec.name
        )),
    }
}

pub(super) fn build_dual_track_projection(
    setup: &ManifestSetup,
    auth: Option<&AuthSetupStatus>,
    secrets: &[PluginSecretStatus],
    credential_mode: CredentialMode,
    headless_or_remote: bool,
) -> DualTrackProjection {
    let cli_access = match auth {
        Some(a) => {
            let has_login = !a.login_cmd.is_empty();
            let has_device_login = !a.device_login_cmd.is_empty();
            let has_logout = !a.logout_cmd.is_empty();
            CliAccessStatus {
                declared: true,
                authenticated: a.authenticated,
                label: a.label.clone(),
                login_cmd: a.login_cmd.clone(),
                device_login_cmd: a.device_login_cmd.clone(),
                logout_cmd: a.logout_cmd.clone(),
                has_login,
                has_device_login,
                has_logout,
                device_auth_recommended: has_device_login && (headless_or_remote || !has_login),
                door: Some(a.door),
                requires_terminal: a.requires_terminal,
                docs_url: a.docs_url.clone(),
                help: a.help.clone(),
                diagnostic: a.diagnostic.clone(),
            }
        }
        None => CliAccessStatus {
            declared: setup.auth.is_some(),
            ..CliAccessStatus::default()
        },
    };

    let mut configured_keys = Vec::new();
    let mut backends = Vec::new();
    let mut has_stored_key = false;
    let mut has_env_key = false;
    let mut ungranted_shareable_keys = Vec::new();
    let mut shareable_from = BTreeMap::new();
    for s in secrets {
        if s.present {
            configured_keys.push(s.key.clone());
            if let Some(b) = s.backend {
                match b {
                    SecretBackend::Keychain | SecretBackend::Vault => has_stored_key = true,
                    SecretBackend::Environment => has_env_key = true,
                }
                if !backends.contains(&b) {
                    backends.push(b);
                }
            }
        } else if s.grant_required || s.shareable_from.is_some() {
            ungranted_shareable_keys.push(s.key.clone());
            if let Some(ref owner) = s.shareable_from {
                shareable_from.insert(s.key.clone(), owner.clone());
            }
        }
    }
    backends.sort_by_key(|b| match b {
        SecretBackend::Keychain => 0u8,
        SecretBackend::Vault => 1u8,
        SecretBackend::Environment => 2u8,
    });
    let api_access = ApiAccessStatus {
        declared: !setup.secrets.is_empty(),
        configured: !configured_keys.is_empty(),
        configured_keys,
        backends,
        has_stored_key,
        has_env_key,
        ungranted_shareable_keys,
        shareable_from,
    };

    let cli_ok = cli_access.authenticated;
    let api_ok = api_access.configured;
    let both_configured = cli_ok && api_ok;

    let (effective_access, precedence_note) = match credential_mode {
        CredentialMode::CliLogin | CredentialMode::Subscription => {
            if cli_ok {
                let note = api_ok.then(|| {
                    format!(
                        "credential_mode = '{}' selects CLI login over the configured API key.",
                        credential_mode.as_str()
                    )
                });
                (EffectiveAccess::CliLogin, note)
            } else {
                let note = api_ok.then(|| {
                    format!(
                        "credential_mode = '{}' requires an active CLI login; the configured API key is bypassed until CLI sign-in succeeds or credential_mode changes.",
                        credential_mode.as_str()
                    )
                });
                (EffectiveAccess::Unconfigured, note)
            }
        }
        CredentialMode::ApiKey => {
            if api_ok {
                let note = cli_ok.then(|| {
                    "credential_mode = 'api_key' selects the API key over the active CLI login."
                        .to_string()
                });
                (EffectiveAccess::ApiKey, note)
            } else {
                let note = cli_ok.then(|| {
                    "credential_mode = 'api_key' requires a configured API key; the active CLI login is bypassed until an API key is set or credential_mode changes."
                        .to_string()
                });
                (EffectiveAccess::Unconfigured, note)
            }
        }
        CredentialMode::Auto | CredentialMode::Enterprise => {
            let mode_lbl = credential_mode.as_str();
            if has_stored_key {
                let note = cli_ok.then(|| {
                    format!(
                        "Stored API key takes precedence over active CLI login in {mode_lbl} mode; set credential_mode = 'cli_login' to prefer CLI sign-in."
                    )
                });
                (EffectiveAccess::ApiKey, note)
            } else if cli_ok {
                let note = has_env_key.then(|| {
                    format!(
                        "Active CLI login takes precedence over ambient environment API key in {mode_lbl} mode; note that some external CLIs still honor ambient env vars unless scrubbed or credential_mode is set explicitly."
                    )
                });
                (EffectiveAccess::CliLogin, note)
            } else if has_env_key {
                (EffectiveAccess::ApiKey, None)
            } else {
                (EffectiveAccess::Unconfigured, None)
            }
        }
    };

    DualTrackProjection {
        cli_access,
        api_access,
        both_configured,
        credential_mode,
        effective_access,
        precedence_note,
    }
}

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

fn is_ascii_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn matches_identity_alt(output: &str, alt: &str) -> bool {
    let mut rest = alt;
    let anchor_start = rest.strip_prefix('^').map(|r| rest = r).is_some();
    let anchor_end = rest.strip_suffix('$').map(|r| rest = r).is_some();
    let word_start = rest.strip_prefix(r"\b").map(|r| rest = r).is_some();
    let word_end = rest.strip_suffix(r"\b").map(|r| rest = r).is_some();
    if rest.is_empty() {
        return false;
    }
    // Preserve exact literal substring matching for banners/fixtures containing literal anchor
    // characters (e.g. `imp/tests/inproc_builtins_test.rs` echoing raw `identity_match`).
    if output.contains(alt) {
        return true;
    }
    let check_bounds = |line: &str, start: usize| {
        let bytes = line.as_bytes();
        let end = start + rest.len();
        if word_start {
            let prev = start > 0 && is_ascii_word_byte(bytes[start - 1]);
            let cur = is_ascii_word_byte(bytes[start]);
            if prev == cur {
                return false;
            }
        }
        if word_end {
            let last = is_ascii_word_byte(bytes[end - 1]);
            let next = end < bytes.len() && is_ascii_word_byte(bytes[end]);
            if last == next {
                return false;
            }
        }
        true
    };
    output.lines().any(|line| match (anchor_start, anchor_end) {
        (true, true) => line == rest && check_bounds(line, 0),
        (true, false) => line.starts_with(rest) && check_bounds(line, 0),
        (false, true) => line.ends_with(rest) && check_bounds(line, line.len() - rest.len()),
        (false, false) => line.match_indices(rest).any(|(pos, _)| check_bounds(line, pos)),
    })
}

/// Zero-ReDoS matcher for `[[setup.requires_binaries]].identity_match` supporting `|`
/// alternatives, line anchors (`^`, `$`), and leading/trailing ASCII word boundaries (`\b`).
pub(super) fn matches_identity_pattern(output: &str, pattern: &str) -> bool {
    pattern
        .split('|')
        .map(str::trim)
        .filter(|alt| !alt.is_empty())
        .any(|alt| matches_identity_alt(output, alt))
}

/// Failure returned by [`verify_auth_binary_identity`] before executing an auth command.
pub(super) enum AuthBinaryIdentityError {
    Missing { binary: String, prog: String, recovery: String },
    Failed { message: String, recovery: String },
}

impl AuthBinaryIdentityError {
    pub(super) fn into_action_error(self) -> String {
        match self {
            Self::Missing { binary, .. } => {
                format!("binary '{binary}' failed identity check: binary not found on PATH")
            }
            Self::Failed { message, .. } => message,
        }
    }
}

/// Guards `[setup.auth]` command execution (`probe_cmd`, `login_cmd`, `device_login_cmd`,
/// `logout_cmd`) against PATH-colliding or missing binaries when the matching
/// `[[setup.requires_binaries]]` entry declares `identity_match`. Returns `Ok(())` when no
/// `identity_match` is declared.
pub(super) fn verify_auth_binary_identity(
    raw_prog: Option<&str>,
    spec: &PluginSpec,
    requires_binaries: &[SetupBinaryDecl],
    probe: &dyn SetupProbe,
) -> Result<(), AuthBinaryIdentityError> {
    let Some(prog) = raw_prog else {
        return Ok(());
    };
    let Some(decl) = requires_binaries
        .iter()
        .find(|b| b.effective_binary() == prog && b.identity_match.is_some())
    else {
        return Ok(());
    };
    let id_pat = decl.identity_match.as_deref().unwrap_or("");
    let bin = decl.effective_binary();
    let recovery = match decl.config_key.as_deref() {
        Some(key) => format!(
            "Install the official {} (`{bin}`) or set `[plugins.{}].{key}` to its path, then retry.",
            decl.name, spec.name
        ),
        None => format!("Install the official {} (`{bin}`) on PATH, then retry.", decl.name),
    };
    let override_path = decl
        .config_key
        .as_deref()
        .and_then(|k| super::lookup_config_string(spec, k))
        .filter(|c| super::is_valid_binary_override(c));
    match probe.probe_binary(decl, override_path) {
        BinaryProbeOutcome::Found { path, version_output } => {
            if matches_identity_pattern(&version_output, id_pat) {
                Ok(())
            } else {
                Err(AuthBinaryIdentityError::Failed {
                    message: format!(
                        "binary '{bin}' at '{path}' failed identity check (output did not match expected tool)"
                    ),
                    recovery,
                })
            }
        }
        BinaryProbeOutcome::Error(err) => Err(AuthBinaryIdentityError::Failed {
            message: format!("binary '{bin}' failed identity check: {}", redact_secrets(&err)),
            recovery,
        }),
        BinaryProbeOutcome::Missing => Err(AuthBinaryIdentityError::Missing {
            binary: bin.to_string(),
            prog: redact_secrets(override_path.unwrap_or(bin)),
            recovery,
        }),
    }
}

/// Returns a `NeedsSecret` gate when `credential_mode = "api_key"` is active and no declared API
/// key (or `satisfies_secrets` entry) is configured, even if all declared secrets are `optional`
/// or a CLI login is active.
pub(super) fn api_key_mode_missing_secret_gate(
    plugin: &str,
    credential_mode: CredentialMode,
    auth_decl: Option<&SetupAuthDecl>,
    secrets: &[PluginSecretStatus],
) -> Option<(PluginSetupState, String, String)> {
    if credential_mode != CredentialMode::ApiKey {
        return None;
    }
    let keys: Vec<&str> = match auth_decl {
        Some(a) if !a.satisfies_secrets.is_empty() => {
            if auth_alt_keys_satisfied(a, secrets) {
                return None;
            }
            a.satisfies_secrets.iter().map(String::as_str).collect()
        }
        _ => {
            if secrets.is_empty() || secrets.iter().any(|s| s.present) {
                return None;
            }
            secrets.iter().map(|s| s.key.as_str()).collect()
        }
    };
    let first = keys.first().copied().unwrap_or("API_KEY");
    Some((
        PluginSetupState::NeedsSecret,
        format!(
            "Plugin '{plugin}' requires a configured API key ({}) for credential_mode = 'api_key'",
            keys.join(", ")
        ),
        format!("Run `imp secret set {first} --pkg {plugin}`"),
    ))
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
    pub credential_mode: CredentialMode,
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
    allow_auth_satisfaction: bool,
) {
    for s in secrets {
        let sat_by_auth = allow_auth_satisfaction
            && auth.is_some_and(|a| {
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

    let allow_secret_for_auth = !matches!(
        inp.credential_mode,
        CredentialMode::CliLogin | CredentialMode::Subscription
    );
    let allow_auth_for_secret = inp.credential_mode != CredentialMode::ApiKey;
    let auth_ok = inp.auth.is_none_or(|a| {
        (!allow_auth_for_secret && !a.satisfies_secrets.is_empty())
            || a.authenticated
            || (allow_secret_for_auth && a.satisfied_by_secret)
    });
    let required_secrets_ok = inp.secrets.iter().all(|s| {
        s.optional
            || s.present
            || s.satisfied_by_auth
            || inp.auth.is_some_and(|a| {
                ((allow_auth_for_secret && a.authenticated)
                    || (allow_secret_for_auth && a.satisfied_by_secret))
                    && a.satisfies_secrets.iter().any(|k| k == &s.key)
            })
    });
    let api_key_missing = api_key_mode_missing_secret_gate(
        "",
        inp.credential_mode,
        inp.setup.auth.as_ref(),
        inp.secrets,
    )
    .is_some();
    let has_eligible_cred = (allow_auth_for_secret && cli_auth)
        || (allow_secret_for_auth && !detected_secret_keys.is_empty());
    let already_authenticated =
        has_eligible_cred && auth_ok && required_secrets_ok && !api_key_missing;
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
        .map(|st| evaluate_step(st, inp, &auto_detected, required_secrets_ok, api_key_missing))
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
    api_key_missing: bool,
) -> SetupStepView {
    let allow_secret_for_auth = !matches!(
        inp.credential_mode,
        CredentialMode::CliLogin | CredentialMode::Subscription
    );
    let allow_auth_for_secret = inp.credential_mode != CredentialMode::ApiKey;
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
                let note = if !allow_auth_for_secret && !a.satisfies_secrets.is_empty() {
                    "Active CLI sign-in detected (unused while credential_mode = 'api_key')"
                } else {
                    "Active CLI sign-in detected"
                };
                (SetupStepStatus::Complete, Some(note.into()))
            }
            Some(a) if allow_secret_for_auth && a.satisfied_by_secret => (
                SetupStepStatus::Skipped,
                Some("Satisfied by configured API key (CLI sign-in still available)".into()),
            ),
            Some(a) if !allow_auth_for_secret && !a.satisfies_secrets.is_empty() => (
                SetupStepStatus::Optional,
                Some("Not required while credential_mode = 'api_key'".into()),
            ),
            Some(_) if !inp.binaries_ready => {
                (SetupStepStatus::Pending, Some("Install required CLI first".into()))
            }
            Some(_) if st.optional && allow_secret_for_auth => (SetupStepStatus::Optional, None),
            Some(_) => (SetupStepStatus::ActionRequired, None),
            None if auto.already_authenticated => (SetupStepStatus::Skipped, None),
            None if st.optional => (SetupStepStatus::Optional, None),
            None => (SetupStepStatus::Pending, None),
        },
        SetupStepKind::Secret => {
            evaluate_secret_step(st, inp, required_secrets_ok, api_key_missing)
        }
        SetupStepKind::Verify => match inp.state {
            PluginSetupState::Ready => (SetupStepStatus::Complete, Some("Provider is ready".into())),
            PluginSetupState::Error => (SetupStepStatus::ActionRequired, None),
            _ => (SetupStepStatus::Pending, None),
        },
    };
    let can_override = match st.kind {
        SetupStepKind::Secret => {
            !inp.setup.secrets.is_empty()
                && matches!(status, SetupStepStatus::Complete | SetupStepStatus::Skipped)
        }
        SetupStepKind::Auth => {
            inp.auth.is_some()
                && matches!(status, SetupStepStatus::Complete | SetupStepStatus::Skipped)
        }
        _ => false,
    };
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
    api_key_missing: bool,
) -> (SetupStepStatus, Option<String>) {
    let allow_secret_for_auth = !matches!(
        inp.credential_mode,
        CredentialMode::CliLogin | CredentialMode::Subscription
    );
    let allow_auth_for_secret = inp.credential_mode != CredentialMode::ApiKey;
    if let Some(ref key) = st.secret_key {
        let sec = inp.secrets.iter().find(|s| &s.key == key);
        if let Some(s) = sec.filter(|s| s.present) {
            let tier = s.backend.map_or("configured", SecretBackend::as_str);
            return (SetupStepStatus::Complete, Some(format!("Configured via {tier} ({key})")));
        }
        if let Some(a) = inp.auth.filter(|a| a.satisfies_secrets.iter().any(|k| k == key)) {
            if sec.is_some_and(|s| s.satisfied_by_auth)
                || (allow_auth_for_secret && a.authenticated)
            {
                return (
                    SetupStepStatus::Skipped,
                    Some("Satisfied by active CLI sign-in".into()),
                );
            }
            if allow_secret_for_auth && a.satisfied_by_secret {
                return (
                    SetupStepStatus::Skipped,
                    Some("Satisfied by another configured API key".into()),
                );
            }
        }
        let required_by_mode = api_key_missing
            && match inp.setup.auth.as_ref() {
                Some(a) if !a.satisfies_secrets.is_empty() => {
                    a.satisfies_secrets.iter().any(|k| k == key)
                }
                _ => true,
            };
        if required_by_mode {
            return (
                SetupStepStatus::ActionRequired,
                Some("Required for credential_mode = 'api_key'".into()),
            );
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
    if !present.is_empty() && required_secrets_ok && !api_key_missing {
        return (SetupStepStatus::Complete, Some(format!("Configured: {}", present.join(", "))));
    }
    if allow_auth_for_secret && inp.auth.is_some_and(|a| a.authenticated) && required_secrets_ok {
        return (SetupStepStatus::Skipped, Some("Satisfied by active CLI sign-in".into()));
    }
    if api_key_missing {
        return (
            SetupStepStatus::ActionRequired,
            Some("Required for credential_mode = 'api_key'".into()),
        );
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

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_secret(key: &str, backend: SecretBackend) -> PluginSecretStatus {
        PluginSecretStatus {
            key: key.into(),
            env_var: key.into(),
            optional: true,
            present: true,
            backend: Some(backend),
            fingerprint: None,
            grant_required: false,
            shareable_from: None,
            label: None,
            description: None,
            help_url: None,
            placeholder: None,
            key_prefix: None,
            format_hint: None,
            find_instructions: None,
            update_instructions: None,
            validate: None,
            satisfied_by_auth: false,
            can_override: true,
        }
    }

    fn mk_auth(authenticated: bool) -> AuthSetupStatus {
        AuthSetupStatus {
            label: Some("CLI OAuth".into()),
            authenticated,
            satisfied_by_secret: false,
            door: DoorClass::TwoWay,
            requires_terminal: false,
            login_cmd: vec!["demo".into(), "login".into()],
            device_login_cmd: vec!["demo".into(), "login".into(), "--device-auth".into()],
            logout_cmd: vec!["demo".into(), "logout".into()],
            satisfies_secrets: vec!["DEMO_API_KEY".into()],
            docs_url: None,
            help: None,
            diagnostic: None,
        }
    }

    #[test]
    fn credential_mode_parses_strict_canonical_values_and_rejects_aliases_or_non_strings() {
        for (raw, expected) in [
            ("auto", CredentialMode::Auto),
            ("  CLI_LOGIN ", CredentialMode::CliLogin),
            ("api_key", CredentialMode::ApiKey),
            ("subscription", CredentialMode::Subscription),
            ("enterprise", CredentialMode::Enterprise),
        ] {
            assert_eq!(CredentialMode::from_config_str(raw), Ok(expected), "raw={raw}");
        }
        for bad in ["cli", "oauth", "apikey", "cli-login", "bogus", ""] {
            assert!(
                CredentialMode::from_config_str(bad).is_err(),
                "expected undocumented/invalid credential_mode '{bad}' to fail closed"
            );
        }

        let mut spec = PluginSpec {
            name: "demo".into(),
            ..PluginSpec::default()
        };
        assert_eq!(resolve_credential_mode(&spec), Ok(CredentialMode::Auto));
        spec.config = serde_json::json!({ "credential_mode": null });
        assert_eq!(resolve_credential_mode(&spec), Ok(CredentialMode::Auto));
        spec.config = serde_json::json!({ "credential_mode": 42 });
        assert!(resolve_credential_mode(&spec).is_err());
        spec.config = serde_json::json!({ "credential_mode": "cli" });
        assert!(resolve_credential_mode(&spec).is_err());
    }

    #[test]
    fn dual_track_projection_handles_ambient_env_precedence_and_mode_mismatches() {
        let mut setup = ManifestSetup::default();
        setup.secrets.push(SetupSecretDecl {
            key: "DEMO_API_KEY".into(),
            optional: true,
            ..SetupSecretDecl::default()
        });

        let env_secret = vec![mk_secret("DEMO_API_KEY", SecretBackend::Environment)];
        let stored_secret = vec![mk_secret("DEMO_API_KEY", SecretBackend::Vault)];

        // auto + active CLI login + ambient env key -> CliLogin with explicit precedence note.
        let p_env_cli = build_dual_track_projection(
            &setup,
            Some(&mk_auth(true)),
            &env_secret,
            CredentialMode::Auto,
            false,
        );
        assert!(p_env_cli.both_configured);
        assert!(p_env_cli.api_access.has_env_key && !p_env_cli.api_access.has_stored_key);
        assert_eq!(p_env_cli.api_access.backends, vec![SecretBackend::Environment]);
        assert_eq!(p_env_cli.effective_access, EffectiveAccess::CliLogin);
        assert!(p_env_cli
            .precedence_note
            .as_deref()
            .is_some_and(|n| n.contains("ambient environment API key") && n.contains("auto mode")));

        // auto + ambient env key alone (CLI unauthenticated) -> ApiKey.
        let p_env_only = build_dual_track_projection(
            &setup,
            Some(&mk_auth(false)),
            &env_secret,
            CredentialMode::Auto,
            false,
        );
        assert!(!p_env_only.both_configured);
        assert_eq!(p_env_only.effective_access, EffectiveAccess::ApiKey);
        assert_eq!(p_env_only.api_access.backends, vec![SecretBackend::Environment]);

        // api_key mode + CLI login only (no API key) -> Unconfigured + explicit bypass note.
        let p_api_mode_cli_only = build_dual_track_projection(
            &setup,
            Some(&mk_auth(true)),
            &[],
            CredentialMode::ApiKey,
            false,
        );
        assert_eq!(p_api_mode_cli_only.effective_access, EffectiveAccess::Unconfigured);
        assert!(p_api_mode_cli_only
            .precedence_note
            .as_deref()
            .is_some_and(|n| n.contains("credential_mode = 'api_key'") && n.contains("bypassed")));

        // enterprise mode copy names `enterprise mode` instead of `auto mode`.
        let p_ent = build_dual_track_projection(
            &setup,
            Some(&mk_auth(true)),
            &stored_secret,
            CredentialMode::Enterprise,
            false,
        );
        assert!(p_ent
            .precedence_note
            .as_deref()
            .is_some_and(|n| n.contains("enterprise mode") && !n.contains("auto mode")));
    }
}
