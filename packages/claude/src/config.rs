//! Fail-closed Claude Code runtime configuration (`[plugins.claude]` and per-agent
//! `runtime_config` overrides), manifest `[config_schema]` loader, and default `claude` preset.

pub use crate::bridge::RuntimeCredentialMode as ClaudeCredentialMode;
use impromptu_core::agent::wire::{
    validate_agent_runtime_contracts, AgentCapabilities, AgentRuntimeDescriptor, AgentSessionSpec,
    AgentToolPolicy, DefaultAgentPreset, SessionIsolation,
};
use impromptu_core::redact::redact_secrets;
use impromptu_core::rpc::{validate_json_schema, validate_schema_definition};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const PLUGIN_NAME: &str = "claude";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const CLAUDE_BIN_NAME: &str = "impromptu-claude";
pub const CLAUDE_DEFAULT_CLI: &str = "claude";
pub const CLAUDE_DISPLAY_NAME: &str = "Claude Code";
pub const CLAUDE_PROVIDER_FAMILY: &str = "anthropic";
pub const CLAUDE_DEFAULT_MODEL: &str = "sonnet";
pub const ANTHROPIC_API_KEY_ENV: &str = "ANTHROPIC_API_KEY";
pub const CLAUDE_DISABLE_CRON_ENV: &str = "CLAUDE_CODE_DISABLE_CRON";
pub const CLAUDE_ENABLE_FILE_CHECKPOINTING_ENV: &str = "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING";
pub const DEFAULT_IDLE_TTL_MS: u64 = 600_000;
pub const DEFAULT_INTERRUPT_GRACE_MS: u64 = 3_000;
pub const MIN_INTERRUPT_GRACE_MS: u64 = 50;
pub const MAX_INTERRUPT_GRACE_MS: u64 = 60_000;
pub const MAX_EXTRA_ARGS: usize = 64;
pub const CLAUDE_PLUGIN_TOML: &str = include_str!("../plugin.toml");

/// CLI flags owned by `packages/claude` or forbidding safe governance that `extra_args` must never set.
const FORBIDDEN_EXTRA_FLAGS: &[&str] = &[
    "-p",
    "--print",
    "-r",
    "--resume",
    "-c",
    "--continue",
    "--fork-session",
    "--session-id",
    "--output-format",
    "--input-format",
    "--permission-prompt-tool",
    "--permission-mode",
    "--dangerously-skip-permissions",
    "--allow-dangerously-skip-permissions",
    "--mcp-config",
    "--strict-mcp-config",
    "--settings",
    "--setting-sources",
    "--system-prompt",
    "--system-prompt-file",
    "--append-system-prompt",
    "--append-system-prompt-file",
    "--allowedTools",
    "--allowed-tools",
    "--disallowedTools",
    "--disallowed-tools",
    "--tools",
    "--bare",
    "--api-key",
];

const SECRET_CONFIG_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "anthropic_api_key",
    "ANTHROPIC_AUTH_TOKEN",
    "anthropic_auth_token",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "claude_code_oauth_token",
    "api_key",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeEffort {
    Low,
    Medium,
    #[default]
    High,
    Max,
}

impl ClaudeEffort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "max" => Ok(Self::Max),
            other => Err(format!(
                "invalid Claude effort '{other}' (expected one of: low, medium, high, max)"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ClaudePermissionMode {
    #[default]
    #[serde(rename = "default")]
    Default,
    #[serde(rename = "acceptEdits")]
    AcceptEdits,
    #[serde(rename = "plan")]
    Plan,
    #[serde(rename = "auto")]
    Auto,
}

impl ClaudePermissionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeSystemPromptMode {
    #[default]
    Append,
    Replace,
    Default,
}

impl ClaudeSystemPromptMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Append => "append",
            Self::Replace => "replace",
            Self::Default => "default",
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeSettingSource {
    User,
    Project,
    Local,
}

impl ClaudeSettingSource {
    pub const ALL: [Self; 3] = [Self::User, Self::Project, Self::Local];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeUserHooksMode {
    #[default]
    Preserve,
    Isolated,
}

impl ClaudeUserHooksMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Preserve => "preserve",
            Self::Isolated => "isolated",
        }
    }
}

fn default_model() -> String {
    CLAUDE_DEFAULT_MODEL.to_string()
}
fn default_setting_sources() -> Vec<ClaudeSettingSource> {
    ClaudeSettingSource::ALL.to_vec()
}
fn default_true() -> bool {
    true
}
fn default_idle_ttl_ms() -> u64 {
    DEFAULT_IDLE_TTL_MS
}
fn default_interrupt_grace_ms() -> u64 {
    DEFAULT_INTERRUPT_GRACE_MS
}

/// Typed `[plugins.claude]` / `runtime_config` schema (1:1 with `packages/claude/plugin.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ClaudeRuntimeConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    #[serde(default = "default_model")]
    pub model: String,
    pub effort: ClaudeEffort,
    pub permission_mode: ClaudePermissionMode,
    pub credential_mode: ClaudeCredentialMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_budget_usd: Option<f64>,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub system_prompt_mode: ClaudeSystemPromptMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    pub disable_ephemeral_cron: bool,
    pub strict_mcp_config: bool,
    #[serde(default = "default_setting_sources")]
    pub setting_sources: Vec<ClaudeSettingSource>,
    pub user_hooks: ClaudeUserHooksMode,
    #[serde(default = "default_true")]
    pub include_partial_messages: bool,
    #[serde(default = "default_true")]
    pub include_hook_events: bool,
    #[serde(default = "default_idle_ttl_ms")]
    pub idle_ttl_ms: u64,
    #[serde(default = "default_interrupt_grace_ms")]
    pub interrupt_grace_ms: u64,
    pub extra_args: Vec<String>,
}

impl Default for ClaudeRuntimeConfig {
    fn default() -> Self {
        Self {
            binary_path: None,
            model: default_model(),
            effort: ClaudeEffort::High,
            permission_mode: ClaudePermissionMode::Default,
            credential_mode: ClaudeCredentialMode::Auto,
            max_budget_usd: None,
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
            system_prompt_mode: ClaudeSystemPromptMode::Append,
            system_prompt: None,
            disable_ephemeral_cron: false,
            strict_mcp_config: false,
            setting_sources: default_setting_sources(),
            user_hooks: ClaudeUserHooksMode::Preserve,
            include_partial_messages: true,
            include_hook_events: true,
            idle_ttl_ms: DEFAULT_IDLE_TTL_MS,
            interrupt_grace_ms: DEFAULT_INTERRUPT_GRACE_MS,
            extra_args: Vec::new(),
        }
    }
}

fn has_ctl(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f)
}

fn validate_non_empty_clean(path: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{path}: must not be empty"));
    }
    if has_ctl(trimmed) {
        return Err(format!("{path}: must not contain control characters"));
    }
    Ok(trimmed.to_string())
}

fn validate_tool_patterns(path: &str, items: &[String]) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let p = format!("{path}[{idx}]");
        let val = validate_non_empty_clean(&p, item)?;
        if val.starts_with('-') {
            return Err(format!("{p}: tool pattern '{val}' must not start with '-'"));
        }
        if seen.insert(val.clone()) {
            out.push(val);
        }
    }
    Ok(out)
}

fn validate_extra_args(args: &[String]) -> Result<Vec<String>, String> {
    if args.len() > MAX_EXTRA_ARGS {
        return Err(format!(
            "plugins.claude.extra_args: length {} exceeds maximum {MAX_EXTRA_ARGS}",
            args.len()
        ));
    }
    let mut out = Vec::with_capacity(args.len());
    for (idx, raw) in args.iter().enumerate() {
        let path = format!("plugins.claude.extra_args[{idx}]");
        if raw.is_empty() || raw.trim().is_empty() {
            return Err(format!("{path}: must not be empty"));
        }
        if has_ctl(raw) {
            return Err(format!("{path}: must not contain control characters"));
        }
        let flag_head = raw.split('=').next().unwrap_or(raw.as_str()).trim();
        if FORBIDDEN_EXTRA_FLAGS
            .iter()
            .any(|banned| flag_head.eq_ignore_ascii_case(banned))
        {
            return Err(format!(
                "{path}: flag '{flag_head}' is managed by packages/claude or disallowed in extra_args"
            ));
        }
        let upper = raw.to_ascii_uppercase();
        if upper.contains("ANTHROPIC_API_KEY")
            || upper.contains("ANTHROPIC_AUTH_TOKEN")
            || upper.contains("CLAUDE_CODE_OAUTH_TOKEN")
            || redact_secrets(raw) != *raw
        {
            return Err(format!(
                "{path}: secrets are forbidden in CLI extra_args; use SecretStore instead"
            ));
        }
        out.push(raw.clone());
    }
    Ok(out)
}

impl ClaudeRuntimeConfig {
    /// Parses and validates a JSON config object (fail-closed; rejects unknown and secret keys).
    pub fn from_json_value(path: &str, value: &Value) -> Result<Self, String> {
        let obj = value
            .as_object()
            .ok_or_else(|| format!("{path}: expected JSON object"))?;
        for key in obj.keys() {
            if SECRET_CONFIG_KEYS
                .iter()
                .any(|sk| key.eq_ignore_ascii_case(sk))
            {
                return Err(format!(
                    "{path}.{key}: plaintext secrets are forbidden in config; store {ANTHROPIC_API_KEY_ENV} via SecretStore"
                ));
            }
        }
        let schema = claude_config_schema()?;
        validate_json_schema(&schema, value).map_err(|e| format!("{path}: {e}"))?;
        serde_json::from_value::<Self>(value.clone())
            .map_err(|e| format!("{path}: {e}"))?
            .validated()
    }

    /// Overlays a sparse JSON object onto `base` and validates the merged config (fail-closed).
    pub fn overlay_json(&self, path: &str, layer: &Value) -> Result<Self, String> {
        let obj = layer
            .as_object()
            .ok_or_else(|| format!("{path}: expected JSON object"))?;
        if obj.is_empty() {
            return self.clone().validated();
        }
        for key in obj.keys() {
            if SECRET_CONFIG_KEYS
                .iter()
                .any(|sk| key.eq_ignore_ascii_case(sk))
            {
                return Err(format!(
                    "{path}.{key}: plaintext secrets are forbidden in config; store {ANTHROPIC_API_KEY_ENV} via SecretStore"
                ));
            }
        }
        let mut merged = match self.to_json_value()? {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        for (k, v) in obj {
            merged.insert(k.clone(), v.clone());
        }
        Self::from_json_value(path, &Value::Object(merged))
    }

    pub fn validated(mut self) -> Result<Self, String> {
        if let Some(bin) = &self.binary_path {
            let clean = validate_non_empty_clean("plugins.claude.binary_path", bin)?;
            if clean.starts_with('-') {
                return Err("plugins.claude.binary_path: must not start with '-'".into());
            }
            self.binary_path = Some(clean);
        }
        let model = validate_non_empty_clean("plugins.claude.model", &self.model)?;
        if model.starts_with('-') {
            return Err("plugins.claude.model: must not start with '-'".into());
        }
        self.model = model;
        if let Some(budget) = self.max_budget_usd {
            if !budget.is_finite() || budget <= 0.0 {
                return Err("plugins.claude.max_budget_usd: must be a finite number > 0".into());
            }
        }
        self.allowed_tools =
            validate_tool_patterns("plugins.claude.allowed_tools", &self.allowed_tools)?;
        self.disallowed_tools =
            validate_tool_patterns("plugins.claude.disallowed_tools", &self.disallowed_tools)?;
        if let Some(sp) = &self.system_prompt {
            let trimmed = sp.trim();
            if trimmed.is_empty() {
                return Err("plugins.claude.system_prompt: must not be empty when set".into());
            }
            if sp.contains('\0') {
                return Err("plugins.claude.system_prompt: must not contain NUL bytes".into());
            }
        }
        let mut seen_src = BTreeSet::new();
        self.setting_sources.retain(|s| seen_src.insert(*s));
        if !(MIN_INTERRUPT_GRACE_MS..=MAX_INTERRUPT_GRACE_MS).contains(&self.interrupt_grace_ms) {
            return Err(format!(
                "plugins.claude.interrupt_grace_ms: must be in {MIN_INTERRUPT_GRACE_MS}..={MAX_INTERRUPT_GRACE_MS}"
            ));
        }
        self.extra_args = validate_extra_args(&self.extra_args)?;
        Ok(self)
    }

    pub fn to_json_value(&self) -> Result<Value, String> {
        serde_json::to_value(self).map_err(|e| format!("serialize ClaudeRuntimeConfig: {e}"))
    }

    pub fn effective_binary(&self) -> &str {
        self.binary_path.as_deref().unwrap_or(CLAUDE_DEFAULT_CLI)
    }

    pub fn is_isolated(&self, spec: &AgentSessionSpec) -> bool {
        self.user_hooks == ClaudeUserHooksMode::Isolated
            || spec.isolation == SessionIsolation::Sandbox
    }

    /// Returns `true` when `CLAUDE_CODE_DISABLE_CRON=1` must be injected into the child process:
    /// explicit `disable_ephemeral_cron = true`, isolated/sandbox execution, or durable Impromptu
    /// `cron` capability enabled via `mcp_capabilities` or `mcp_mounts`.
    pub fn should_disable_ephemeral_cron(&self, spec: &AgentSessionSpec) -> bool {
        self.disable_ephemeral_cron
            || self.is_isolated(spec)
            || spec
                .mcp_capabilities
                .iter()
                .any(|c| c.trim().eq_ignore_ascii_case("cron"))
            || spec.mcp_mounts.iter().any(|m| {
                m.name.trim().eq_ignore_ascii_case("cron")
                    || m.capabilities
                        .iter()
                        .any(|c| c.trim().eq_ignore_ascii_case("cron"))
            })
    }

    pub fn should_use_strict_mcp(&self, spec: &AgentSessionSpec) -> bool {
        self.strict_mcp_config || self.is_isolated(spec)
    }

    /// Resolves effective system prompt text and mode for ephemeral `0600` file injection.
    pub fn resolved_system_prompt(
        &self,
        spec: &AgentSessionSpec,
    ) -> Option<(ClaudeSystemPromptMode, String)> {
        if self.system_prompt_mode == ClaudeSystemPromptMode::Default {
            return None;
        }
        let mut parts = Vec::new();
        if let Some(base) = self
            .system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(base);
        }
        if let Some(app) = spec
            .system_prompt_append
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(app);
        }
        (!parts.is_empty()).then(|| (self.system_prompt_mode, parts.join("\n\n")))
    }

    pub fn has_default_setting_sources(&self) -> bool {
        self.setting_sources.len() == ClaudeSettingSource::ALL.len()
            && ClaudeSettingSource::ALL
                .iter()
                .all(|s| self.setting_sources.contains(s))
    }
}

/// Parses and validates `[config_schema]` directly from `packages/claude/plugin.toml`.
pub fn claude_config_schema() -> Result<Value, String> {
    let raw: toml::Value =
        toml::from_str(CLAUDE_PLUGIN_TOML).map_err(|e| format!("parse plugin.toml: {e}"))?;
    let contracts_val = raw
        .get("contracts")
        .ok_or_else(|| "packages/claude/plugin.toml missing [contracts]".to_string())?;
    let contracts: BTreeMap<String, u32> = contracts_val
        .clone()
        .try_into()
        .map_err(|e| format!("parse [contracts]: {e}"))?;
    validate_agent_runtime_contracts(&contracts)?;
    let schema_toml = raw
        .get("config_schema")
        .ok_or_else(|| "packages/claude/plugin.toml missing [config_schema]".to_string())?;
    let schema = serde_json::to_value(schema_toml)
        .map_err(|e| format!("convert [config_schema] to JSON: {e}"))?;
    validate_schema_definition(&schema)
        .map_err(|e| format!("invalid [config_schema] in packages/claude/plugin.toml: {e}"))?;
    Ok(schema)
}

/// Full capability set advertised by the native Claude Code `stream-json` driver.
pub fn claude_capabilities() -> AgentCapabilities {
    AgentCapabilities {
        resume: true,
        fork: true,
        revert: true,
        steer: true,
        cancel: true,
        mcp_attach: true,
        hooks: true,
        interactive_permissions: true,
        interactive_questions: true,
        interactive_elicitation: true,
        subagents: true,
        live_usage: true,
        live_quota: true,
    }
}

/// Zero-config default `claude` composed agent preset.
pub fn default_claude_preset(cfg: &ClaudeRuntimeConfig) -> DefaultAgentPreset {
    DefaultAgentPreset {
        agent_id: PLUGIN_NAME.to_string(),
        display_name: Some(CLAUDE_DISPLAY_NAME.to_string()),
        model: Some(cfg.model.clone()),
        effort: Some(cfg.effort.as_str().to_string()),
        mcp_capabilities: vec![
            "store".to_string(),
            "tasks".to_string(),
            "knowledge".to_string(),
            "diff".to_string(),
        ],
        system_prompt_append: None,
        isolation: SessionIsolation::Shared,
        tool_policy: AgentToolPolicy::default(),
    }
}

/// Builds the canonical [`AgentRuntimeDescriptor`] for `packages/claude`.
pub fn claude_runtime_descriptor(
    cfg: &ClaudeRuntimeConfig,
    runtime_version: Option<String>,
) -> Result<AgentRuntimeDescriptor, String> {
    let validated = cfg.clone().validated()?;
    let config_schema = claude_config_schema()?;
    let default_config = validated.to_json_value()?;
    Ok(AgentRuntimeDescriptor {
        runtime_id: PLUGIN_NAME.to_string(),
        display_name: CLAUDE_DISPLAY_NAME.to_string(),
        provider_family: CLAUDE_PROVIDER_FAMILY.to_string(),
        runtime_version,
        capabilities: claude_capabilities(),
        config_schema,
        default_config,
        default_preset: default_claude_preset(&validated),
    })
}
