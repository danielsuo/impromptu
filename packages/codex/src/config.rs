//! Fail-closed `[plugins.codex]` / `runtime_config` types, single-source `plugin.toml`
//! `[config_schema]` loader, default agent preset, and non-clobbering per-session MCP config.

pub use crate::bridge::RuntimeCredentialMode as CodexCredentialMode;
use impromptu_core::agent::wire::{
    validate_identifier_slug, AgentToolPolicy, DefaultAgentPreset, McpMountSpec, McpMountTransport,
    SessionIsolation,
};
use impromptu_core::redact::redact_secrets;
use impromptu_core::rpc::validate_json_schema;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const DEFAULT_CODEX_BINARY: &str = "codex";
pub const DEFAULT_CODEX_MODEL: &str = "gpt-5.4";
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 30_000;
pub const MIN_REQUEST_TIMEOUT_MS: u64 = 100;
pub const MAX_REQUEST_TIMEOUT_MS: u64 = 600_000;
pub const DEFAULT_RESTART_BACKOFF_MS: u64 = 250;
pub const MIN_RESTART_BACKOFF_MS: u64 = 10;
pub const MAX_INITIAL_RESTART_BACKOFF_MS: u64 = 60_000;
pub const DEFAULT_MAX_RESTART_BACKOFF_MS: u64 = 5_000;
pub const MAX_RESTART_BACKOFF_LIMIT_MS: u64 = 300_000;
pub const DEFAULT_MAX_RESTART_ATTEMPTS: u32 = 4;
pub const MAX_RESTART_ATTEMPTS_LIMIT: u32 = 16;
pub const MAX_EXTRA_ARGS: usize = 32;
pub const OPENAI_API_KEY_ENV: &str = "OPENAI_API_KEY";
pub const MCP_BEARER_TOKEN_ENV: &str = "IMPROMPTU_MCP_BEARER_TOKEN";

pub const DEFAULT_CODEX_MCP_CAPABILITIES: &[&str] = &[
    "cron",
    "diff",
    "knowledge",
    "store",
    "swarm",
    "tasks",
    "workspace",
];

const FORBIDDEN_SECRET_ARG_FLAGS: &[&str] = &[
    "--api-key",
    "--apikey",
    "--token",
    "--auth-token",
    "--access-token",
    "--bearer-token",
    "--secret",
    "--password",
    "--openai-api-key",
];

const FORBIDDEN_SECRET_CONFIG_KEYS: &[&str] = &[
    "openai_api_key",
    "api_key",
    "apikey",
    "bearer_token",
    "access_token",
    "refresh_token",
    "auth_token",
    "client_secret",
    "password",
    "secret",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CodexReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    #[default]
    High,
    XHigh,
}

impl CodexReasoningEffort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "none" => Ok(Self::None),
            "minimal" => Ok(Self::Minimal),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" => Ok(Self::XHigh),
            other => Err(format!(
                "invalid reasoning_effort '{other}' (expected one of: none, minimal, low, medium, high, xhigh)"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CodexApprovalPolicy {
    Untrusted,
    OnFailure,
    #[default]
    OnRequest,
    Never,
}

impl CodexApprovalPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Untrusted => "untrusted",
            Self::OnFailure => "on-failure",
            Self::OnRequest => "on-request",
            Self::Never => "never",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CodexSandboxMode {
    ReadOnly,
    #[default]
    WorkspaceWrite,
    DangerFullAccess,
}

impl CodexSandboxMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::DangerFullAccess => "danger-full-access",
        }
    }

    /// Formats the structured `turn/start` `sandboxPolicy` object for `codex app-server` v2.
    pub fn turn_sandbox_policy(self, cwd: &str, network_access: bool) -> Value {
        match self {
            Self::ReadOnly => json!({ "type": "readOnly" }),
            Self::WorkspaceWrite => json!({
                "type": "workspaceWrite",
                "writableRoots": [cwd],
                "networkAccess": network_access,
            }),
            Self::DangerFullAccess => json!({ "type": "dangerFullAccess" }),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CodexWebSearchMode {
    #[default]
    Disabled,
    Cached,
    Live,
}

impl CodexWebSearchMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Cached => "cached",
            Self::Live => "live",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CodexAuthMode {
    #[default]
    Inherit,
    Overlay,
    Isolated,
}

impl CodexAuthMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Overlay => "overlay",
            Self::Isolated => "isolated",
        }
    }
}

/// Typed, fail-closed `[plugins.codex]` and merged per-session `runtime_config` contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CodexRuntimeConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    pub model: String,
    pub reasoning_effort: CodexReasoningEffort,
    pub approval_policy: CodexApprovalPolicy,
    pub sandbox_mode: CodexSandboxMode,
    pub network_access: bool,
    pub web_search: CodexWebSearchMode,
    pub credential_mode: CodexCredentialMode,
    pub auth_mode: CodexAuthMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_home: Option<String>,
    pub extra_args: Vec<String>,
    pub request_timeout_ms: u64,
    pub restart_backoff_ms: u64,
    pub max_restart_backoff_ms: u64,
    pub max_restart_attempts: u32,
}

impl Default for CodexRuntimeConfig {
    fn default() -> Self {
        Self {
            binary_path: None,
            model: DEFAULT_CODEX_MODEL.into(),
            reasoning_effort: CodexReasoningEffort::default(),
            approval_policy: CodexApprovalPolicy::default(),
            sandbox_mode: CodexSandboxMode::default(),
            network_access: false,
            web_search: CodexWebSearchMode::default(),
            credential_mode: CodexCredentialMode::default(),
            auth_mode: CodexAuthMode::default(),
            codex_home: None,
            extra_args: Vec::new(),
            request_timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS,
            restart_backoff_ms: DEFAULT_RESTART_BACKOFF_MS,
            max_restart_backoff_ms: DEFAULT_MAX_RESTART_BACKOFF_MS,
            max_restart_attempts: DEFAULT_MAX_RESTART_ATTEMPTS,
        }
    }
}

impl CodexRuntimeConfig {
    /// Parses and validates a JSON object against both `plugin.toml [config_schema]` and typed
    /// invariants, failing closed on unknown keys, invalid enums, out-of-range numbers, or
    /// secret-bearing `extra_args`.
    pub fn from_json_value(raw: &Value) -> Result<Self, String> {
        if !raw.is_object() {
            return Err("plugins.codex: expected config object".into());
        }
        validate_json_schema(codex_config_schema(), raw)
            .map_err(|e| format!("plugins.codex: {e}"))?;
        let parsed: Self =
            serde_json::from_value(raw.clone()).map_err(|e| format!("plugins.codex: {e}"))?;
        parsed.validated()
    }

    /// Merges a per-session `runtime_config` overlay onto this base config and validates the
    /// result fail-closed.
    pub fn merged_with(&self, overlay: &Value) -> Result<Self, String> {
        let overlay_obj = overlay
            .as_object()
            .ok_or_else(|| "plugins.codex.runtime_config: expected object".to_string())?;
        let mut base = match serde_json::to_value(self)
            .map_err(|e| format!("plugins.codex: serialize base config: {e}"))?
        {
            Value::Object(m) => m,
            _ => unreachable!("CodexRuntimeConfig serializes as object"),
        };
        for (k, v) in overlay_obj {
            base.insert(k.clone(), v.clone());
        }
        Self::from_json_value(&Value::Object(base))
    }

    pub fn validated(mut self) -> Result<Self, String> {
        if let Some(raw_bin) = self.binary_path.take() {
            let trimmed = raw_bin.trim();
            if trimmed.is_empty() || has_control_chars(trimmed) {
                return Err(
                    "plugins.codex.binary_path: must be a non-empty path without control characters"
                        .into(),
                );
            }
            self.binary_path = Some(trimmed.to_string());
        }

        let model = self.model.trim();
        if model.is_empty() || has_control_chars(model) {
            return Err(
                "plugins.codex.model: must be a non-empty model identifier without control characters"
                    .into(),
            );
        }
        self.model = model.to_string();

        if let Some(raw_home) = self.codex_home.take() {
            let trimmed = raw_home.trim();
            if trimmed.is_empty() || has_control_chars(trimmed) || !Path::new(trimmed).is_absolute()
            {
                return Err(
                    "plugins.codex.codex_home: must be a non-empty absolute path without control characters"
                        .into(),
                );
            }
            self.codex_home = Some(trimmed.to_string());
        }

        if self.credential_mode == CodexCredentialMode::CliLogin
            && self.auth_mode == CodexAuthMode::Isolated
        {
            return Err(cli_login_isolated_conflict_error());
        }

        validate_extra_args(&self.extra_args)?;

        if !(MIN_REQUEST_TIMEOUT_MS..=MAX_REQUEST_TIMEOUT_MS).contains(&self.request_timeout_ms) {
            return Err(format!(
                "plugins.codex.request_timeout_ms: {} must be in {MIN_REQUEST_TIMEOUT_MS}..={MAX_REQUEST_TIMEOUT_MS}",
                self.request_timeout_ms
            ));
        }
        if !(MIN_RESTART_BACKOFF_MS..=MAX_INITIAL_RESTART_BACKOFF_MS)
            .contains(&self.restart_backoff_ms)
        {
            return Err(format!(
                "plugins.codex.restart_backoff_ms: {} must be in {MIN_RESTART_BACKOFF_MS}..={MAX_INITIAL_RESTART_BACKOFF_MS}",
                self.restart_backoff_ms
            ));
        }
        if !(MIN_RESTART_BACKOFF_MS..=MAX_RESTART_BACKOFF_LIMIT_MS)
            .contains(&self.max_restart_backoff_ms)
        {
            return Err(format!(
                "plugins.codex.max_restart_backoff_ms: {} must be in {MIN_RESTART_BACKOFF_MS}..={MAX_RESTART_BACKOFF_LIMIT_MS}",
                self.max_restart_backoff_ms
            ));
        }
        if self.max_restart_backoff_ms < self.restart_backoff_ms {
            return Err(format!(
                "plugins.codex.max_restart_backoff_ms ({}) must be >= restart_backoff_ms ({})",
                self.max_restart_backoff_ms, self.restart_backoff_ms
            ));
        }
        if self.max_restart_attempts > MAX_RESTART_ATTEMPTS_LIMIT {
            return Err(format!(
                "plugins.codex.max_restart_attempts: {} must be <= {MAX_RESTART_ATTEMPTS_LIMIT}",
                self.max_restart_attempts
            ));
        }
        Ok(self)
    }

    pub fn effective_binary(&self) -> &str {
        self.binary_path.as_deref().unwrap_or(DEFAULT_CODEX_BINARY)
    }

    /// Computes exponential restart backoff (1-based `attempt`) clamped to
    /// `max_restart_backoff_ms`.
    pub fn backoff_for_attempt_ms(&self, attempt: u32) -> u64 {
        let shift = attempt.saturating_sub(1).min(16);
        let factor = 1_u64 << shift;
        self.restart_backoff_ms
            .saturating_mul(factor)
            .min(self.max_restart_backoff_ms)
    }

    pub fn to_default_json(&self) -> Value {
        serde_json::to_value(self).expect("validated CodexRuntimeConfig serializes cleanly")
    }
}

fn has_control_chars(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn validate_extra_args(args: &[String]) -> Result<(), String> {
    if args.len() > MAX_EXTRA_ARGS {
        return Err(format!(
            "plugins.codex.extra_args: length {} exceeds maximum {MAX_EXTRA_ARGS}",
            args.len()
        ));
    }
    let mut expect_config_kv = false;
    for (idx, arg) in args.iter().enumerate() {
        if arg.trim().is_empty() || has_control_chars(arg) {
            return Err(format!(
                "plugins.codex.extra_args[{idx}]: must be non-empty without control characters"
            ));
        }
        let lower = arg.to_ascii_lowercase();
        let flag_name = lower.split('=').next().unwrap_or(&lower);
        if FORBIDDEN_SECRET_ARG_FLAGS.contains(&flag_name) {
            return Err(format!(
                "plugins.codex.extra_args[{idx}]: secret flag '{flag_name}' is forbidden in argv (use SecretStore / OPENAI_API_KEY)"
            ));
        }
        if redact_secrets(arg) != *arg {
            return Err(format!(
                "plugins.codex.extra_args[{idx}]: contains credential material forbidden in argv"
            ));
        }
        if expect_config_kv {
            check_config_override_not_secret(idx, arg)?;
            expect_config_kv = false;
            continue;
        }
        if arg == "-c" || arg == "--config" {
            expect_config_kv = true;
            continue;
        }
        if let Some(kv) = arg
            .strip_prefix("-c=")
            .or_else(|| arg.strip_prefix("--config="))
        {
            check_config_override_not_secret(idx, kv)?;
        }
    }
    if expect_config_kv {
        return Err("plugins.codex.extra_args: trailing '-c'/'--config' missing key=value".into());
    }
    Ok(())
}

fn check_config_override_not_secret(idx: usize, kv: &str) -> Result<(), String> {
    let Some((raw_key, _)) = kv.split_once('=') else {
        return Err(format!(
            "plugins.codex.extra_args[{idx}]: '-c' override must have 'key=value' form"
        ));
    };
    let leaf = raw_key
        .trim()
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if FORBIDDEN_SECRET_CONFIG_KEYS.contains(&leaf.as_str())
        || leaf.ends_with("_api_key")
        || leaf.ends_with("_token")
        || leaf.ends_with("_secret")
        || leaf.ends_with("_password")
    {
        return Err(format!(
            "plugins.codex.extra_args[{idx}]: secret config key '{}' is forbidden in argv",
            raw_key.trim()
        ));
    }
    Ok(())
}

/// Returns the canonical `[config_schema]` parsed directly from `packages/codex/plugin.toml`.
pub fn codex_config_schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        let parsed: toml::Value = toml::from_str(crate::CODEX_PLUGIN_TOML)
            .expect("embedded packages/codex/plugin.toml is valid TOML");
        let schema_toml = parsed
            .get("config_schema")
            .expect("packages/codex/plugin.toml declares [config_schema]");
        serde_json::to_value(schema_toml).expect("[config_schema] converts to JSON Schema")
    })
}

/// Builds the zero-config default `codex` composed agent preset.
pub fn default_codex_preset(cfg: &CodexRuntimeConfig) -> DefaultAgentPreset {
    DefaultAgentPreset {
        agent_id: crate::PLUGIN_NAME.into(),
        display_name: Some("OpenAI Codex".into()),
        model: Some(cfg.model.clone()),
        effort: Some(cfg.reasoning_effort.as_str().into()),
        mcp_capabilities: DEFAULT_CODEX_MCP_CAPABILITIES
            .iter()
            .map(|s| (*s).into())
            .collect(),
        system_prompt_append: None,
        isolation: SessionIsolation::Shared,
        tool_policy: AgentToolPolicy::default(),
    }
}

/// Builds the exact `argv` passed to the `codex` binary for a pooled `app-server` process.
pub fn build_app_server_args(cfg: &CodexRuntimeConfig) -> Vec<String> {
    let mut args = Vec::with_capacity(1 + cfg.extra_args.len());
    args.push("app-server".into());
    args.extend(cfg.extra_args.iter().cloned());
    args
}

/// Validates an MCP server key for safe inclusion in Codex `mcp_servers.<name>` overrides.
pub fn validate_mcp_server_name(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let ok = !s.is_empty()
        && s.len() <= 64
        && !s.contains("__")
        && s.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    ok.then(|| s.to_string()).ok_or_else(|| {
        format!(
            "invalid MCP mount name '{raw}' (must match ^[A-Za-z0-9][A-Za-z0-9_-]{{0,63}}$ without '__')"
        )
    })
}

/// Builds the in-memory `config` object passed to `thread/{start,resume,fork}` (reasoning effort,
/// workspace network access, web search mode, and per-session MCP server mounts) — never mutating
/// `~/.codex/config.toml`.
pub fn build_session_config_overrides(
    cfg: &CodexRuntimeConfig,
    effort_override: Option<CodexReasoningEffort>,
    mcp_mounts: &[McpMountSpec],
) -> Result<Value, String> {
    let effort = effort_override.unwrap_or(cfg.reasoning_effort);
    let mut root = Map::new();
    root.insert("model_reasoning_effort".into(), json!(effort.as_str()));
    root.insert("web_search".into(), json!(cfg.web_search.as_str()));
    if cfg.sandbox_mode == CodexSandboxMode::WorkspaceWrite {
        root.insert(
            "sandbox_workspace_write".into(),
            json!({ "network_access": cfg.network_access }),
        );
    }
    if !mcp_mounts.is_empty() {
        let mut servers = Map::new();
        let mut seen = BTreeSet::new();
        for mount in mcp_mounts {
            let name = validate_mcp_server_name(&mount.name)?;
            if !seen.insert(name.clone()) {
                return Err(format!("duplicate MCP mount name '{name}'"));
            }
            servers.insert(name, mcp_mount_to_codex_value(mount)?);
        }
        root.insert("mcp_servers".into(), Value::Object(servers));
    }
    Ok(Value::Object(root))
}

/// Encodes per-session MCP server mounts as TOML-typed `-c mcp_servers.<name>.<field>=<val>` CLI
/// flags (zero user `~/.codex/config.toml` writes and zero inline bearer token secrets).
pub fn build_mcp_cli_overrides(mcp_mounts: &[McpMountSpec]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for mount in mcp_mounts {
        let name = validate_mcp_server_name(&mount.name)?;
        if !seen.insert(name.clone()) {
            return Err(format!("duplicate MCP mount name '{name}'"));
        }
        let prefix = format!("mcp_servers.{name}");
        match &mount.transport {
            McpMountTransport::StreamableHttp { url } => {
                let clean = validate_non_secret_endpoint("url", url)?;
                out.push("-c".into());
                out.push(format!("{prefix}.url={}", toml_string(&clean)));
                if mount.has_bearer_auth {
                    out.push("-c".into());
                    out.push(format!(
                        "{prefix}.bearer_token_env_var={}",
                        toml_string(MCP_BEARER_TOKEN_ENV)
                    ));
                }
            }
            McpMountTransport::Stdio { command, args } => {
                let clean_cmd = validate_non_secret_endpoint("command", command)?;
                out.push("-c".into());
                out.push(format!("{prefix}.command={}", toml_string(&clean_cmd)));
                if !args.is_empty() {
                    let mut encoded = Vec::with_capacity(args.len());
                    for arg in args {
                        let clean_arg = validate_non_secret_endpoint("args[]", arg)?;
                        encoded.push(toml_string(&clean_arg));
                    }
                    out.push("-c".into());
                    out.push(format!("{prefix}.args=[{}]", encoded.join(", ")));
                }
            }
            McpMountTransport::UnixSocket { path } => {
                let clean_path = validate_non_secret_endpoint("path", path)?;
                out.push("-c".into());
                out.push(format!("{prefix}.transport={}", toml_string("unix")));
                out.push("-c".into());
                out.push(format!("{prefix}.path={}", toml_string(&clean_path)));
            }
        }
    }
    Ok(out)
}

fn mcp_mount_to_codex_value(mount: &McpMountSpec) -> Result<Value, String> {
    let mut obj = Map::new();
    match &mount.transport {
        McpMountTransport::StreamableHttp { url } => {
            let clean = validate_non_secret_endpoint("url", url)?;
            // Codex `RawMcpServerConfig` (`deny_unknown_fields` under strict config) infers
            // transport from `url` vs `command` and has no `type` field.
            obj.insert("url".into(), json!(clean));
            if mount.has_bearer_auth {
                obj.insert("bearer_token_env_var".into(), json!(MCP_BEARER_TOKEN_ENV));
            }
        }
        McpMountTransport::Stdio { command, args } => {
            let clean_cmd = validate_non_secret_endpoint("command", command)?;
            let mut clean_args = Vec::with_capacity(args.len());
            for arg in args {
                clean_args.push(validate_non_secret_endpoint("args[]", arg)?);
            }
            obj.insert("command".into(), json!(clean_cmd));
            obj.insert("args".into(), json!(clean_args));
        }
        McpMountTransport::UnixSocket { path } => {
            let clean_path = validate_non_secret_endpoint("path", path)?;
            obj.insert("type".into(), json!("unix"));
            obj.insert("path".into(), json!(clean_path));
        }
    }
    if !mount.capabilities.is_empty() {
        obj.insert("enabled".into(), json!(true));
    }
    Ok(Value::Object(obj))
}

fn validate_non_secret_endpoint(field: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || has_control_chars(trimmed) {
        return Err(format!(
            "MCP mount {field} must be non-empty without control characters"
        ));
    }
    if redact_secrets(trimmed) != trimmed {
        return Err(format!(
            "MCP mount {field} must not embed inline credentials (use bearer_token_env_var)"
        ));
    }
    Ok(trimmed.to_string())
}

fn toml_string(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// Resolved environment overrides for `CODEX_HOME` and `CODEX_SQLITE_HOME` that never touch or
/// modify the user's `~/.codex/config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexHomeEnv {
    pub codex_home: Option<PathBuf>,
    pub codex_sqlite_home: Option<PathBuf>,
}

pub(crate) fn cli_login_isolated_conflict_error() -> String {
    "plugins.codex.credential_mode: \"cli_login\" conflicts with auth_mode = \"isolated\" \
     (an isolated ephemeral CODEX_HOME cannot reuse a cached `codex login` session); use \
     auth_mode = \"inherit\" or \"overlay\", or switch credential_mode to \"api_key\" or \"auto\""
        .into()
}

pub(crate) fn effective_auth_mode(
    auth_mode: CodexAuthMode,
    isolation: SessionIsolation,
) -> CodexAuthMode {
    match (auth_mode, isolation) {
        (CodexAuthMode::Inherit, SessionIsolation::Sandbox) => CodexAuthMode::Isolated,
        (mode, _) => mode,
    }
}

/// Prepares optional account-overlay or isolated `CODEX_HOME` directories under `runtime_root`
/// (with POSIX `0700` permissions), leaving the user's `~/.codex/` completely untouched.
pub fn prepare_codex_home_env(
    cfg: &CodexRuntimeConfig,
    isolation: SessionIsolation,
    account_id: Option<&str>,
    runtime_root: &Path,
) -> Result<CodexHomeEnv, String> {
    let effective_mode = effective_auth_mode(cfg.auth_mode, isolation);
    match effective_mode {
        CodexAuthMode::Inherit => Ok(CodexHomeEnv::default()),
        CodexAuthMode::Overlay => {
            let slot = match account_id.map(str::trim).filter(|s| !s.is_empty()) {
                Some(raw) => validate_identifier_slug("account_id", raw)?,
                None => "default".into(),
            };
            let overlay_dir = runtime_root.join("codex-overlay").join(&slot);
            create_private_dir(&overlay_dir)?;
            let shared_sqlite = match cfg.codex_home.as_deref() {
                Some(base) => PathBuf::from(base),
                None => {
                    let shared = runtime_root.join("codex-sqlite-shared");
                    create_private_dir(&shared)?;
                    shared
                }
            };
            Ok(CodexHomeEnv {
                codex_home: Some(overlay_dir),
                codex_sqlite_home: Some(shared_sqlite),
            })
        }
        CodexAuthMode::Isolated => {
            let slot = match account_id.map(str::trim).filter(|s| !s.is_empty()) {
                Some(raw) => validate_identifier_slug("account_id", raw)?,
                None => "sandbox".into(),
            };
            let iso_dir = runtime_root.join("codex-isolated").join(slot);
            create_private_dir(&iso_dir)?;
            Ok(CodexHomeEnv {
                codex_home: Some(iso_dir.clone()),
                codex_sqlite_home: Some(iso_dir),
            })
        }
    }
}

/// Prepares a `0700` `CODEX_HOME` for an API-key session so cached ChatGPT OAuth files inside
/// `~/.codex` (or a `cli_login` overlay directory) can never silently satisfy or hijack an
/// `api_key` session. Leaves the user's `~/.codex/` untouched.
pub(crate) fn prepare_api_key_codex_home_env(
    cfg: &CodexRuntimeConfig,
    isolation: SessionIsolation,
    account_slot: &str,
    api_key_fp8: &str,
    runtime_root: &Path,
) -> Result<CodexHomeEnv, String> {
    if effective_auth_mode(cfg.auth_mode, isolation) == CodexAuthMode::Isolated {
        return prepare_codex_home_env(cfg, isolation, Some(account_slot), runtime_root);
    }
    let slot = validate_identifier_slug("account_id", account_slot)?;
    let fp = validate_identifier_slug("api_key_fp8", api_key_fp8)?;
    let api_dir = runtime_root
        .join("codex-apikey")
        .join(format!("{slot}-{fp}"));
    create_private_dir(&api_dir)?;
    let shared_sqlite = match cfg.codex_home.as_deref() {
        Some(base) => PathBuf::from(base),
        None => {
            let shared = runtime_root.join("codex-sqlite-shared");
            create_private_dir(&shared)?;
            shared
        }
    };
    Ok(CodexHomeEnv {
        codex_home: Some(api_dir),
        codex_sqlite_home: Some(shared_sqlite),
    })
}

fn create_private_dir(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|e| format!("create private codex runtime dir '{}': {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod 0700 '{}': {e}", path.display()))?;
    }
    Ok(())
}
