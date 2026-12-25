//! Dual-track Claude authentication probing (`claude auth status`) and fail-closed
//! `credential_mode` resolution isolating CLI subscription logins from metered `ANTHROPIC_API_KEY`.

use crate::config::{ClaudeCredentialMode, ClaudeRuntimeConfig, ANTHROPIC_API_KEY_ENV};
use crate::usage::{
    api_key_credential, claude_bucket_keys, normalize_account_slug, subscription_credential,
    LiteralRedactor,
};
use impromptu_agents::wire::CredentialBinding;
use impromptu_agents::{select_effective_credential, ApiKeySource, EffectiveCredentialMode};
use impromptu_core::child::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
use impromptu_core::redact::ZeroizingSecret;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::process::Command;
use std::time::Duration;

pub(crate) const DEFAULT_AUTH_PROBE_TIMEOUT_MS: u64 = 3_000;
pub(crate) const ANTHROPIC_AUTH_TOKEN_ENV: &str = "ANTHROPIC_AUTH_TOKEN";
pub(crate) const CLAUDE_CODE_OAUTH_TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// Non-interactive Claude authentication readiness report (`agent_runtime/auth_status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClaudeAuthStatus {
    pub authenticated: bool,
    pub mode: String,
    #[serde(default)]
    pub credential_mode: ClaudeCredentialMode,
    #[serde(default)]
    pub cli_authenticated: bool,
    #[serde(default)]
    pub api_key_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_source: Option<ApiKeySource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bucket_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

pub(crate) struct ResolvedApiKey {
    pub(crate) secret: ZeroizingSecret,
    pub(crate) source: ApiKeySource,
}

pub(crate) struct ClaudeCliProbe {
    pub(crate) authenticated: bool,
    pub(crate) auth_method: Option<String>,
    pub(crate) account_id: Option<String>,
    pub(crate) plan: Option<String>,
    pub(crate) detail: Option<String>,
}

pub(crate) fn missing_api_key_error() -> String {
    format!(
        "Claude credential_mode = \"api_key\" requires {ANTHROPIC_API_KEY_ENV}; store it via \
         `imp secret set {ANTHROPIC_API_KEY_ENV} --plugin claude` (or switch credential_mode to \
         \"cli_login\" or \"auto\"). Refusing to fall back to personal CLI login."
    )
}

pub(crate) fn missing_cli_login_error(detail: Option<&str>) -> String {
    let suffix = detail
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|d| format!(" ({d})"))
        .unwrap_or_default();
    format!(
        "Claude credential_mode = \"cli_login\" requires an active CLI login; run \
         `claude auth login` (or switch credential_mode to \"api_key\" or \"auto\"){suffix}. \
         Refusing to bill {ANTHROPIC_API_KEY_ENV}."
    )
}

/// Runs `claude auth status` in a scrubbed, zero-browser PGID bounded to 3 seconds.
pub(crate) async fn probe_claude_cli_login(
    cfg: &ClaudeRuntimeConfig,
    child_env: &BTreeMap<String, String>,
    redactor: &LiteralRedactor,
) -> Result<ClaudeCliProbe, String> {
    let mut cmd = Command::new(cfg.effective_binary());
    scrub_std_child_env(&mut cmd, &[]);
    for (k, v) in child_env {
        cmd.env(k, v);
    }
    cmd.env_remove(ANTHROPIC_API_KEY_ENV)
        .env_remove(ANTHROPIC_AUTH_TOKEN_ENV)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("BROWSER")
        .env("NO_BROWSER", "1")
        .args(["auth", "status"]);

    let outcome = run_command_pgid(
        cmd,
        None,
        Duration::from_millis(DEFAULT_AUTH_PROBE_TIMEOUT_MS),
        None,
    )
    .await;

    match outcome {
        Ok(CommandRunOutcome::Exited {
            code,
            stdout,
            stderr,
        }) => {
            let out_str = String::from_utf8_lossy(&stdout);
            if let Ok(val) = serde_json::from_str::<Value>(out_str.trim()) {
                let auth_method = val
                    .get("authMethod")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| redactor.scrub_str(s));
                let is_api_key_method = auth_method
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case("api_key"));
                let logged_in = val
                    .get("loggedIn")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    && !is_api_key_method;
                let account_id = val
                    .get("email")
                    .or_else(|| val.get("accountId"))
                    .and_then(Value::as_str)
                    .map(|s| normalize_account_slug(Some(s)));
                let plan = val
                    .get("subscriptionType")
                    .or_else(|| val.get("plan"))
                    .and_then(Value::as_str)
                    .map(|s| redactor.scrub_str(s));
                Ok(ClaudeCliProbe {
                    authenticated: logged_in,
                    auth_method,
                    account_id,
                    plan,
                    detail: (!logged_in).then(|| {
                        if is_api_key_method {
                            "claude auth status reported api_key rather than a CLI subscription login"
                                .to_string()
                        } else {
                            format!("Run `claude auth login` or store {ANTHROPIC_API_KEY_ENV}")
                        }
                    }),
                })
            } else {
                let err_tail = redactor.scrub_str(String::from_utf8_lossy(&stderr).trim());
                Ok(ClaudeCliProbe {
                    authenticated: false,
                    auth_method: None,
                    account_id: None,
                    plan: None,
                    detail: Some(if err_tail.is_empty() {
                        format!("claude auth status exited with code {code}")
                    } else {
                        err_tail
                    }),
                })
            }
        }
        Ok(CommandRunOutcome::TimedOut) => Ok(ClaudeCliProbe {
            authenticated: false,
            auth_method: None,
            account_id: None,
            plan: None,
            detail: Some("claude auth status timed out".to_string()),
        }),
        Ok(CommandRunOutcome::Cancelled) => Err("auth probe cancelled".into()),
        Err(e) => Ok(ClaudeCliProbe {
            authenticated: false,
            auth_method: None,
            account_id: None,
            plan: None,
            detail: Some(redactor.scrub_str(&format!("claude binary unavailable: {e}"))),
        }),
    }
}

pub(crate) fn bucket_key_list(cred: &CredentialBinding) -> Result<Vec<String>, String> {
    let (primary, mut secondary) = claude_bucket_keys(cred)?;
    secondary.insert(0, primary);
    Ok(secondary)
}

pub(crate) struct AuthStatusInput<'a> {
    pub(crate) credential_mode: ClaudeCredentialMode,
    pub(crate) host_salt: &'a [u8],
    pub(crate) api_key: Option<&'a ResolvedApiKey>,
    pub(crate) cli: ClaudeCliProbe,
    pub(crate) account_id: Option<&'a str>,
    pub(crate) default_plan: Option<&'a str>,
}

pub(crate) fn build_claude_auth_status(
    inp: AuthStatusInput<'_>,
) -> Result<ClaudeAuthStatus, String> {
    let api_key_source = inp.api_key.map(|k| k.source);
    let api_key_present = api_key_source.is_some();
    let cli_authenticated = inp.cli.authenticated;
    let effective =
        select_effective_credential(inp.credential_mode, api_key_source, cli_authenticated);

    match effective {
        Some(EffectiveCredentialMode::ApiKey) => {
            let key = inp.api_key.ok_or_else(missing_api_key_error)?;
            let scope = inp.account_id.map(str::trim).filter(|s| !s.is_empty());
            let cred = api_key_credential(inp.host_salt, key.secret.as_str(), scope)?;
            Ok(ClaudeAuthStatus {
                authenticated: true,
                mode: EffectiveCredentialMode::ApiKey.as_str().to_string(),
                credential_mode: inp.credential_mode,
                cli_authenticated,
                api_key_present,
                api_key_source,
                auth_method: inp.cli.auth_method,
                account_id: inp.account_id.map(str::to_string),
                plan: None,
                bucket_keys: bucket_key_list(&cred)?,
                message: None,
            })
        }
        Some(EffectiveCredentialMode::CliLogin) => {
            let acct = inp.account_id.map(str::to_string).or(inp.cli.account_id);
            let plan = inp
                .cli
                .plan
                .or_else(|| inp.default_plan.map(str::to_string));
            let cred = subscription_credential(acct.as_deref(), plan.as_deref(), &[]);
            Ok(ClaudeAuthStatus {
                authenticated: true,
                mode: EffectiveCredentialMode::CliLogin.as_str().to_string(),
                credential_mode: inp.credential_mode,
                cli_authenticated,
                api_key_present,
                api_key_source,
                auth_method: inp.cli.auth_method,
                account_id: acct,
                plan,
                bucket_keys: bucket_key_list(&cred)?,
                message: None,
            })
        }
        None => {
            let message = match inp.credential_mode {
                ClaudeCredentialMode::ApiKey => Some(missing_api_key_error()),
                ClaudeCredentialMode::CliLogin => {
                    Some(missing_cli_login_error(inp.cli.detail.as_deref()))
                }
                ClaudeCredentialMode::Auto => inp.cli.detail.or_else(|| {
                    Some(format!(
                        "Run `claude auth login` or store {ANTHROPIC_API_KEY_ENV}"
                    ))
                }),
            };
            Ok(ClaudeAuthStatus {
                authenticated: false,
                mode: "none".to_string(),
                credential_mode: inp.credential_mode,
                cli_authenticated,
                api_key_present,
                api_key_source,
                auth_method: inp.cli.auth_method,
                account_id: inp.account_id.map(str::to_string).or(inp.cli.account_id),
                plan: inp.cli.plan,
                bucket_keys: Vec::new(),
                message,
            })
        }
    }
}
