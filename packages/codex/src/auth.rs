//! Scoped Codex credentials, dual-track `agent_runtime/auth_status` reporting, and
//! credential-mode-partitioned `PoolKey` helpers keeping `app_server.rs <= 2,500` LOC.

use crate::bridge::{
    default_key_fp8_host_salt, resolve_loopback_mcp_bearer_mount, select_effective_credential,
    ApiKeySource, EffectiveCredentialMode, SecretSlotGuard,
};
use crate::config::{
    effective_auth_mode, CodexAuthMode, CodexCredentialMode, CodexRuntimeConfig,
    MCP_BEARER_TOKEN_ENV, OPENAI_API_KEY_ENV,
};
use crate::usage::{
    codex_effective_bucket_keys, derive_openai_key_fp8, normalize_account_slug, CodexAuthKind,
    CODEX_RUNTIME_ID,
};
use impromptu_core::agent::wire::{
    AgentEvent, AgentSessionSpec, CredentialBinding, SessionIsolation,
};
use impromptu_core::redact::{
    redact_json, redact_secrets, register_secret_literal, ScopedSecretEnv,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fmt;

const SLOT_OPENAI_API_KEY_PREFIX: &str = "plugins.codex.OPENAI_API_KEY";
const SLOT_MCP_BEARER_TOKEN_PREFIX: &str = "plugins.codex.IMPROMPTU_MCP_BEARER_TOKEN";
pub(crate) const DECLARED_CHILD_SECRET_ENVS: &[&str] = &[OPENAI_API_KEY_ENV, MCP_BEARER_TOKEN_ENV];
pub(crate) const AUTH_PROBE_TIMEOUT_MS: u64 = 3_000;

fn secret_slot(prefix: &str, value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    format!("{prefix}.{}", hex::encode(&digest[..4]))
}

/// Per-session loopback MCP bearer redaction guard paired with its single-gate approval policy.
pub(crate) struct AttachedMcpBearer {
    _guard: Option<SecretSlotGuard>,
    single_gate: crate::protocol::SingleGateMcpPolicy,
}

impl AttachedMcpBearer {
    pub(crate) fn single_gate_reply(&self, method: &str, params: &Value) -> Option<Value> {
        self.single_gate.immediate_reply(method, params)
    }
}

/// Reads and validates a coordinator-minted `0600` loopback MCP bearer token for `spec` and
/// attaches it exclusively to the bound mount's in-memory `thread/{start,resume,fork}`
/// `config.mcp_servers.<name>.http_headers.Authorization` (dropping `bearer_token_env_var` on
/// that mount so Codex treats it as explicit HTTP authorization without OAuth fallback).
///
/// Keeps the token out of `argv`, `~/.codex/config.toml`, and the shared `app-server` process
/// environment so compatible sessions remain multiplexed on one pooled `codex app-server` and
/// sibling `has_bearer_auth` mounts never receive the loopback token.
pub(crate) fn attach_session_mcp_bearer(
    spec: &AgentSessionSpec,
    thread_params: &mut Value,
) -> Result<AttachedMcpBearer, String> {
    let Some((_, bound_name, token)) =
        resolve_loopback_mcp_bearer_mount(&spec.mcp_mounts, spec.bridges.as_ref())?
    else {
        return Ok(AttachedMcpBearer {
            _guard: None,
            single_gate: crate::protocol::SingleGateMcpPolicy::default(),
        });
    };
    let server = thread_params
        .get_mut("config")
        .and_then(|c| c.get_mut("mcp_servers"))
        .and_then(|m| m.get_mut(&bound_name))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| format!("missing encoded MCP mount '{bound_name}' in thread params"))?;
    let guard =
        SecretSlotGuard::register_mcp_bearer(CODEX_RUNTIME_ID, &spec.session_id, token.as_str());
    server.remove("bearer_token_env_var");
    server.insert(
        "http_headers".into(),
        json!({ "Authorization": format!("Bearer {}", token.as_str()) }),
    );
    Ok(AttachedMcpBearer {
        _guard: Some(guard),
        single_gate: crate::protocol::SingleGateMcpPolicy {
            servers: std::iter::once(bound_name).collect(),
            denied_tools: spec.tool_policy.denied_tools.iter().cloned().collect(),
            always_ask_tools: spec.tool_policy.always_ask_tools.iter().cloned().collect(),
        },
    })
}

pub(crate) fn missing_api_key_error() -> String {
    format!(
        "Codex credential_mode = \"api_key\" requires {OPENAI_API_KEY_ENV}; store it via \
         `imp secret set {OPENAI_API_KEY_ENV} --pkg codex` (or switch credential_mode to \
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
        "Codex credential_mode = \"cli_login\" requires an active ChatGPT CLI login; run \
         `codex login` (or `codex login --device-auth` on a headless host){suffix}. \
         Refusing to bill {OPENAI_API_KEY_ENV}."
    )
}

/// Scoped, post-scrub credentials for `codex app-server` child processes.
///
/// Never serialized, never passed in `argv`, and redacted from `Debug` and all emitted strings.
#[derive(Clone, Default)]
pub struct CodexCredentials {
    openai_api_key: Option<ScopedSecretEnv>,
    api_key_source: Option<ApiKeySource>,
    api_key_fp8: Option<String>,
    api_key_scope: Option<String>,
    mcp_bearer_token: Option<ScopedSecretEnv>,
}

impl fmt::Debug for CodexCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexCredentials")
            .field("has_openai_api_key", &self.openai_api_key.is_some())
            .field("api_key_source", &self.api_key_source)
            .field("api_key_fp8", &self.api_key_fp8)
            .field("api_key_scope", &self.api_key_scope)
            .field("has_mcp_bearer_token", &self.mcp_bearer_token.is_some())
            .finish()
    }
}

impl CodexCredentials {
    /// Reads `OPENAI_API_KEY` from process env (if set) into a zeroizing [`ScopedSecretEnv`],
    /// tagged as [`ApiKeySource::Environment`], and derives its irreversible `key_fp8`.
    pub fn from_process_env() -> Self {
        let mut creds = Self::default();
        if let Ok(mut raw) = std::env::var(OPENAI_API_KEY_ENV) {
            creds.apply_openai_api_key(&raw, ApiKeySource::Environment);
            raw.clear();
        }
        if let Ok(mut raw) = std::env::var(MCP_BEARER_TOKEN_ENV) {
            creds.apply_mcp_bearer_token(&raw);
            raw.clear();
        }
        creds
    }

    /// Resolves declared `codex` credentials strictly from `SecretStore` [`ScopedSecretEnv`]s,
    /// preserving stored (`plugin:*` / `global/*`) vs ambient (`env:*`) slot provenance.
    pub fn from_scoped_secrets(scoped_secrets: &[ScopedSecretEnv]) -> Self {
        let mut creds = Self::default();
        for s in scoped_secrets {
            match s.env_var() {
                OPENAI_API_KEY_ENV => creds.apply_openai_api_key(
                    s.expose_secret(),
                    ApiKeySource::from_scoped_slot(s.slot()),
                ),
                MCP_BEARER_TOKEN_ENV => creds.apply_mcp_bearer_token(s.expose_secret()),
                _ => {}
            }
        }
        creds
    }

    fn apply_openai_api_key(&mut self, raw: &str, source: ApiKeySource) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let salt = default_key_fp8_host_salt();
        let slot = secret_slot(SLOT_OPENAI_API_KEY_PREFIX, trimmed);
        if let (Ok(fp), Ok(scoped)) = (
            derive_openai_key_fp8(&salt, trimmed),
            ScopedSecretEnv::new(&slot, OPENAI_API_KEY_ENV, trimmed),
        ) {
            register_secret_literal(&slot, trimmed);
            self.openai_api_key = Some(scoped);
            self.api_key_source = Some(source);
            self.api_key_fp8 = Some(fp);
        }
    }

    fn apply_mcp_bearer_token(&mut self, raw: &str) {
        let trimmed = raw.trim();
        let slot = secret_slot(SLOT_MCP_BEARER_TOKEN_PREFIX, trimmed);
        if let Ok(scoped) = ScopedSecretEnv::new(&slot, MCP_BEARER_TOKEN_ENV, trimmed) {
            register_secret_literal(&slot, trimmed);
            self.mcp_bearer_token = Some(scoped);
        }
    }

    /// Configures an explicit `OPENAI_API_KEY` with a host salt so `key_fp8` merges identically
    /// with native `imp` and `impromptu_agents::UsageBridge`.
    pub fn with_openai_api_key(
        host_salt: &[u8],
        api_key: impl Into<String>,
        scope: Option<String>,
    ) -> Result<Self, String> {
        let raw = api_key.into();
        let trimmed = raw.trim();
        let fp = derive_openai_key_fp8(host_salt, trimmed)?;
        let slot = secret_slot(SLOT_OPENAI_API_KEY_PREFIX, trimmed);
        let scoped = ScopedSecretEnv::new(&slot, OPENAI_API_KEY_ENV, trimmed)?;
        register_secret_literal(&slot, trimmed);
        Ok(Self {
            openai_api_key: Some(scoped),
            api_key_source: Some(ApiKeySource::Stored),
            api_key_fp8: Some(fp),
            api_key_scope: scope,
            mcp_bearer_token: None,
        })
    }

    pub fn with_mcp_bearer_token(mut self, token: impl Into<String>) -> Self {
        let raw = token.into();
        let trimmed = raw.trim();
        let slot = secret_slot(SLOT_MCP_BEARER_TOKEN_PREFIX, trimmed);
        if let Ok(scoped) = ScopedSecretEnv::new(&slot, MCP_BEARER_TOKEN_ENV, trimmed) {
            register_secret_literal(&slot, trimmed);
            self.mcp_bearer_token = Some(scoped);
        } else {
            self.mcp_bearer_token = None;
        }
        self
    }

    pub fn has_openai_api_key(&self) -> bool {
        self.openai_api_key.is_some() && self.api_key_fp8.is_some()
    }

    pub fn api_key_source(&self) -> Option<ApiKeySource> {
        self.has_openai_api_key()
            .then_some(self.api_key_source)
            .flatten()
    }

    pub fn api_key_fp8(&self) -> Option<&str> {
        self.api_key_fp8.as_deref()
    }

    pub fn api_key_scope(&self) -> Option<&str> {
        self.api_key_scope.as_deref()
    }

    pub(crate) fn scoped_env_entries_for(
        &self,
        mode: EffectiveCredentialMode,
    ) -> Result<Vec<ScopedSecretEnv>, String> {
        let mut out = Vec::with_capacity(2);
        if mode == EffectiveCredentialMode::ApiKey {
            let key = self
                .openai_api_key
                .as_ref()
                .ok_or_else(missing_api_key_error)?;
            out.push(key.clone());
        }
        if let Some(tok) = &self.mcp_bearer_token {
            out.push(tok.clone());
        }
        Ok(out)
    }

    pub(crate) fn scrub_str(&self, input: &str) -> String {
        redact_secrets(input)
    }

    pub(crate) fn scrub_event(&self, event: AgentEvent) -> AgentEvent {
        let Ok(val) = serde_json::to_value(&event) else {
            return event;
        };
        let redacted = redact_json(&val);
        if redacted == val {
            return event;
        }
        serde_json::from_value(redacted).unwrap_or(event)
    }
}

/// Non-interactive auth status response exposed via `agent_runtime/auth_status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodexAuthStatus {
    pub authenticated: bool,
    pub mode: CodexAuthKind,
    #[serde(default)]
    pub credential_mode: CodexCredentialMode,
    #[serde(default)]
    pub cli_authenticated: bool,
    #[serde(default)]
    pub api_key_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_source: Option<ApiKeySource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bucket_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Default)]
pub(crate) struct CodexCliProbe {
    pub(crate) authenticated: bool,
    pub(crate) account_id: Option<String>,
    pub(crate) plan_tier: Option<String>,
    pub(crate) bucket_keys: Vec<String>,
    pub(crate) detail: Option<String>,
}

pub(crate) fn bucket_key_list(binding: &CredentialBinding) -> Result<Vec<String>, String> {
    let (primary, mut secondary) = codex_effective_bucket_keys(binding)?;
    secondary.insert(0, primary);
    Ok(secondary)
}

pub(crate) fn build_codex_auth_status(
    credential_mode: CodexCredentialMode,
    creds: &CodexCredentials,
    cli: CodexCliProbe,
) -> Result<CodexAuthStatus, String> {
    let api_key_source = creds.api_key_source();
    let api_key_present = api_key_source.is_some();
    let cli_authenticated = cli.authenticated;
    match select_effective_credential(credential_mode, api_key_source, cli_authenticated) {
        Some(EffectiveCredentialMode::ApiKey) => {
            let fp = creds.api_key_fp8().ok_or_else(missing_api_key_error)?;
            let binding = CredentialBinding::ApiKey {
                key_fp8: fp.to_string(),
                scope: creds.api_key_scope().map(str::to_string),
            };
            Ok(CodexAuthStatus {
                authenticated: true,
                mode: CodexAuthKind::ApiKey,
                credential_mode,
                cli_authenticated,
                api_key_present,
                api_key_source,
                account_id: None,
                plan_tier: None,
                bucket_keys: bucket_key_list(&binding)?,
                message: None,
            })
        }
        Some(EffectiveCredentialMode::CliLogin) => Ok(CodexAuthStatus {
            authenticated: true,
            mode: CodexAuthKind::Chatgpt,
            credential_mode,
            cli_authenticated,
            api_key_present,
            api_key_source,
            account_id: cli.account_id,
            plan_tier: cli.plan_tier,
            bucket_keys: cli.bucket_keys,
            message: None,
        }),
        None => {
            let message = match credential_mode {
                CodexCredentialMode::ApiKey => Some(missing_api_key_error()),
                CodexCredentialMode::CliLogin => {
                    Some(missing_cli_login_error(cli.detail.as_deref()))
                }
                CodexCredentialMode::Auto => cli.detail.or_else(|| {
                    Some(format!(
                        "Not signed in to Codex; run `codex login` or configure {OPENAI_API_KEY_ENV}."
                    ))
                }),
            };
            Ok(CodexAuthStatus {
                authenticated: false,
                mode: CodexAuthKind::Unauthenticated,
                credential_mode,
                cli_authenticated,
                api_key_present,
                api_key_source,
                account_id: None,
                plan_tier: None,
                bucket_keys: Vec::new(),
                message,
            })
        }
    }
}

/// Pool key partitioning supervised `codex app-server` processes by `(binary, args, auth_mode,
/// credential_mode, api_key_fp8, account_slot, sandbox_mode, codex_home)` so `cli_login` and
/// `api_key` profiles (and rotated keys) never cross-contaminate `OPENAI_API_KEY` or quota buckets.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PoolKey {
    binary: String,
    extra_args: Vec<String>,
    auth_mode: String,
    pub(crate) credential_mode: EffectiveCredentialMode,
    pub(crate) api_key_fp8: Option<String>,
    pub(crate) account_slot: String,
    sandbox_mode: String,
    codex_home: Option<String>,
}

impl PoolKey {
    pub(crate) fn from_session(
        cfg: &CodexRuntimeConfig,
        isolation: SessionIsolation,
        account_id: Option<&str>,
        session_id: &str,
        credential_mode: EffectiveCredentialMode,
        api_key_fp8: Option<&str>,
    ) -> Self {
        let effective_auth = effective_auth_mode(cfg.auth_mode, isolation);
        let account_slot = match effective_auth {
            CodexAuthMode::Inherit | CodexAuthMode::Overlay => account_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(normalize_account_slug)
                .unwrap_or_else(|| "default".into()),
            CodexAuthMode::Isolated => account_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(normalize_account_slug)
                .unwrap_or_else(|| normalize_account_slug(session_id)),
        };
        let scoped_fp = (credential_mode == EffectiveCredentialMode::ApiKey)
            .then_some(api_key_fp8)
            .flatten()
            .map(str::to_string);
        Self {
            binary: cfg.effective_binary().to_string(),
            extra_args: cfg.extra_args.clone(),
            auth_mode: effective_auth.as_str().to_string(),
            credential_mode,
            api_key_fp8: scoped_fp,
            account_slot,
            sandbox_mode: cfg.sandbox_mode.as_str().to_string(),
            codex_home: cfg.codex_home.clone(),
        }
    }
}
