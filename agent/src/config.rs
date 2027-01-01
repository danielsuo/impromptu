//! Fail-closed Plugin-vs-Agent config parsing (`[plugins.agents]`, `[plugins.<runtime_id>]`,
//! `[agents.<agent_id>]`), deep-object merge, and path-attributed `runtime_config` schema checks.

use crate::mcp_bridge::is_forbidden_mcp_capability;
use crate::permission_policy::AgentPermissionPolicy;
use crate::quota_wake::{
    QuotaAutoResumePolicy, DEFAULT_QUOTA_AUTO_RESUME_MAX_JITTER_MS,
    DEFAULT_QUOTA_AUTO_RESUME_MAX_RETRIES, DEFAULT_QUOTA_AUTO_RESUME_MIN_JITTER_MS,
    DEFAULT_QUOTA_AUTO_RESUME_PROMPT,
};
use crate::wire::{
    empty_obj, validate_identifier_slug, AgentToolPolicy, DefaultAgentPreset, SessionIsolation,
};
use impromptu_core::plugin::{PluginsConfig, PLUGIN_POLICY_KEYS, RESERVED_PLUGINS_TABLE_KEYS};
use impromptu_core::rpc::{validate_json_schema, validate_schema_definition};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub const DEFAULT_INTERACTION_TIMEOUT_MS: u64 = 180_000;
pub const DEFAULT_MAX_STOP_CONTINUATIONS: u32 = 1;
pub const DEFAULT_MAX_SPAWN_DEPTH: u32 = 3;
pub const MAX_QUOTA_AUTO_RESUME_JITTER_MS: u64 = 300_000;
pub const DEFAULT_ALLOWED_MCP_CAPABILITIES: &[&str] = &[
    "cron",
    "diff",
    "knowledge",
    "store",
    "swarm",
    "tasks",
    "workspace",
];
/// Native/unmanaged `[agents.<id>].runtime` discriminators from `specs/agent-types.md`
/// (omitted `runtime` defaults to `"imp"`), skipped when parsing peer-runtime profiles.
pub const NATIVE_AGENT_RUNTIMES: &[&str] = &["imp", "exec", "endpoint"];

fn trimmed(o: Option<&str>) -> Option<String> {
    o.map(str::trim).filter(|s| !s.is_empty()).map(Into::into)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub path: String,
    pub message: String,
}

impl ConfigError {
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}
impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}
impl std::error::Error for ConfigError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AgentsCoordinatorConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<String>,
    pub permission_policy: AgentPermissionPolicy,
    pub default_interaction_timeout_ms: u64,
    pub max_stop_continuations: u32,
    pub max_spawn_depth: u32,
    pub allowed_mcp_capabilities: Vec<String>,
    pub auto_register_default_presets: bool,
    pub file_checkpoints_enabled: bool,
    pub quota_auto_resume_enabled: bool,
    pub quota_auto_resume_max_retries: u32,
    pub quota_auto_resume_min_jitter_ms: u64,
    pub quota_auto_resume_max_jitter_ms: u64,
}

impl Default for AgentsCoordinatorConfig {
    fn default() -> Self {
        Self {
            default_agent: None,
            permission_policy: AgentPermissionPolicy::default(),
            default_interaction_timeout_ms: DEFAULT_INTERACTION_TIMEOUT_MS,
            max_stop_continuations: DEFAULT_MAX_STOP_CONTINUATIONS,
            max_spawn_depth: DEFAULT_MAX_SPAWN_DEPTH,
            allowed_mcp_capabilities: DEFAULT_ALLOWED_MCP_CAPABILITIES
                .iter()
                .map(|s| (*s).into())
                .collect(),
            auto_register_default_presets: true,
            file_checkpoints_enabled: true,
            quota_auto_resume_enabled: true,
            quota_auto_resume_max_retries: DEFAULT_QUOTA_AUTO_RESUME_MAX_RETRIES,
            quota_auto_resume_min_jitter_ms: DEFAULT_QUOTA_AUTO_RESUME_MIN_JITTER_MS,
            quota_auto_resume_max_jitter_ms: DEFAULT_QUOTA_AUTO_RESUME_MAX_JITTER_MS,
        }
    }
}

impl AgentsCoordinatorConfig {
    pub fn quota_auto_resume_policy(&self) -> QuotaAutoResumePolicy {
        QuotaAutoResumePolicy {
            enabled: self.quota_auto_resume_enabled,
            max_retries: self.quota_auto_resume_max_retries,
            min_jitter_ms: self.quota_auto_resume_min_jitter_ms,
            max_jitter_ms: self.quota_auto_resume_max_jitter_ms,
            resume_prompt: DEFAULT_QUOTA_AUTO_RESUME_PROMPT.to_string(),
        }
    }

    pub fn validated(mut self) -> Result<Self, ConfigError> {
        if let Some(da) = &self.default_agent {
            self.default_agent = Some(
                validate_identifier_slug("default_agent", da)
                    .map_err(|m| ConfigError::new("plugins.agents.default_agent", m))?,
            );
        }
        if self.default_interaction_timeout_ms == 0 {
            return Err(ConfigError::new(
                "plugins.agents.default_interaction_timeout_ms",
                "must be >= 1",
            ));
        }
        if self.max_stop_continuations > 16 {
            return Err(ConfigError::new(
                "plugins.agents.max_stop_continuations",
                "must be <= 16",
            ));
        }
        if self.max_spawn_depth > 16 {
            return Err(ConfigError::new(
                "plugins.agents.max_spawn_depth",
                "must be <= 16",
            ));
        }
        if self.quota_auto_resume_max_retries > 16 {
            return Err(ConfigError::new(
                "plugins.agents.quota_auto_resume_max_retries",
                "must be <= 16",
            ));
        }
        if self.quota_auto_resume_min_jitter_ms > MAX_QUOTA_AUTO_RESUME_JITTER_MS {
            return Err(ConfigError::new(
                "plugins.agents.quota_auto_resume_min_jitter_ms",
                "must be <= 300000",
            ));
        }
        if self.quota_auto_resume_max_jitter_ms > MAX_QUOTA_AUTO_RESUME_JITTER_MS {
            return Err(ConfigError::new(
                "plugins.agents.quota_auto_resume_max_jitter_ms",
                "must be <= 300000",
            ));
        }
        if self.quota_auto_resume_max_jitter_ms < self.quota_auto_resume_min_jitter_ms {
            return Err(ConfigError::new(
                "plugins.agents.quota_auto_resume_max_jitter_ms",
                "must be >= quota_auto_resume_min_jitter_ms",
            ));
        }
        let mut seen = BTreeSet::new();
        self.allowed_mcp_capabilities = self
            .allowed_mcp_capabilities
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let path = format!("plugins.agents.allowed_mcp_capabilities[{i}]");
                let slug = validate_identifier_slug("mcp_capability", c)
                    .map_err(|m| ConfigError::new(&path, m))?;
                if is_forbidden_mcp_capability(&slug) {
                    return Err(ConfigError::new(
                        path,
                        format!(
                            "forbidden MCP capability '{slug}' (native fs/shell tools are never duplicated)"
                        ),
                    ));
                }
                Ok(slug)
            })
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|c| seen.insert(c.clone()))
            .collect();
        Ok(self)
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentProfileConfig {
    pub runtime: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_capabilities: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_append: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<SessionIsolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_policy: Option<AgentToolPolicy>,
    #[serde(default = "empty_obj")]
    pub runtime_config: Value,
}

impl Default for AgentProfileConfig {
    fn default() -> Self {
        Self {
            runtime: String::new(),
            enabled: true,
            display_name: None,
            model: None,
            effort: None,
            mcp_capabilities: None,
            system_prompt_append: None,
            isolation: None,
            account_id: None,
            tool_policy: None,
            runtime_config: empty_obj(),
        }
    }
}

impl AgentProfileConfig {
    pub fn new(runtime: impl Into<String>) -> Self {
        Self {
            runtime: runtime.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentsConfigSet {
    pub coordinator: AgentsCoordinatorConfig,
    pub plugin_enabled: BTreeMap<String, bool>,
    pub plugin_configs: BTreeMap<String, Value>,
    pub agents: BTreeMap<String, AgentProfileConfig>,
    pub deployments: BTreeMap<String, StandingDeployConfig>,
}

impl AgentsConfigSet {
    pub fn from_toml_str(src: &str) -> Result<Self, ConfigError> {
        let tv: toml::Value =
            toml::from_str(src).map_err(|e| ConfigError::new("config", e.to_string()))?;
        Self::from_root_value(
            &serde_json::to_value(tv).map_err(|e| ConfigError::new("config", e.to_string()))?,
        )
    }

    pub fn from_root_value(root: &Value) -> Result<Self, ConfigError> {
        let obj = root
            .as_object()
            .ok_or_else(|| ConfigError::new("config", "expected object"))?;
        let mut out = Self::default();
        if let Some(pv) = obj.get("plugins") {
            let pmap = pv
                .as_object()
                .ok_or_else(|| ConfigError::new("plugins", "expected object"))?;
            let host: PluginsConfig = serde_json::from_value(pv.clone())
                .map_err(|e| ConfigError::new("plugins", e.to_string()))?;
            let policies = host
                .parse_policies()
                .map_err(|m| ConfigError::new("plugins", m))?;
            for (pid, pol) in policies {
                if let Some(en) = pol.enabled {
                    let s = validate_identifier_slug("plugin_id", &pid)
                        .map_err(|m| ConfigError::new(format!("plugins.{pid}"), m))?;
                    out.plugin_enabled.insert(s, en);
                }
            }
            for (pid, val) in pmap {
                if RESERVED_PLUGINS_TABLE_KEYS.contains(&pid.as_str())
                    || val.is_null()
                    || val.is_boolean()
                {
                    continue;
                }
                let s = validate_identifier_slug("plugin_id", pid)
                    .map_err(|m| ConfigError::new(format!("plugins.{pid}"), m))?;
                let Some(map) = val.as_object() else {
                    return Err(ConfigError::new(
                        format!("plugins.{s}"),
                        "expected table or boolean",
                    ));
                };
                let stripped: Map<String, Value> = map
                    .iter()
                    .filter(|(k, _)| !PLUGIN_POLICY_KEYS.contains(&k.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                if s == "agents" {
                    out.coordinator =
                        serde_json::from_value::<AgentsCoordinatorConfig>(Value::Object(stripped))
                            .map_err(|e| ConfigError::new("plugins.agents", e.to_string()))?
                            .validated()?;
                } else {
                    out.plugin_configs.insert(s, Value::Object(stripped));
                }
            }
        }
        if let Some(av) = obj.get("agents") {
            for (aid, val) in av
                .as_object()
                .ok_or_else(|| ConfigError::new("agents", "expected object"))?
            {
                let map = val
                    .as_object()
                    .ok_or_else(|| ConfigError::new(format!("agents.{aid}"), "expected object"))?;
                match map.get("runtime") {
                    None if !map.contains_key("runtime_config") => continue,
                    Some(Value::String(rt)) if NATIVE_AGENT_RUNTIMES.contains(&rt.as_str()) => {
                        continue;
                    }
                    _ => {}
                }
                let s = validate_identifier_slug("agent_id", aid)
                    .map_err(|m| ConfigError::new(format!("agents.{aid}"), m))?;
                let mut p: AgentProfileConfig = serde_json::from_value(val.clone())
                    .map_err(|e| ConfigError::new(format!("agents.{s}"), e.to_string()))?;
                p.runtime = validate_identifier_slug("runtime", &p.runtime)
                    .map_err(|m| ConfigError::new(format!("agents.{s}.runtime"), m))?;
                if !p.runtime_config.is_object() {
                    return Err(ConfigError::new(
                        format!("agents.{s}.runtime_config"),
                        "expected object",
                    ));
                }
                out.agents.insert(s, p);
            }
        }
        if let Some(dv) = obj.get("deploy").filter(|v| !v.is_null()) {
            out.deployments = parse_standing_deployments(dv, &out.agents)?;
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentProfileSource {
    DefaultPreset,
    Configured,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComposedAgentProfile {
    pub agent_id: String,
    pub runtime_id: String,
    pub display_name: String,
    pub source: AgentProfileSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_append: Option<String>,
    pub isolation: SessionIsolation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub tool_policy: AgentToolPolicy,
    pub runtime_config: Value,
}

pub fn merge_runtime_config(layers: &[(&str, &Value)]) -> Result<Value, ConfigError> {
    let mut dst = Map::new();
    for (p, v) in layers {
        merge_map(
            &mut dst,
            v.as_object()
                .ok_or_else(|| ConfigError::new(*p, "expected object"))?,
        );
    }
    Ok(Value::Object(dst))
}

fn merge_map(dst: &mut Map<String, Value>, src: &Map<String, Value>) {
    for (k, v) in src {
        match (dst.get_mut(k), v) {
            (Some(Value::Object(d)), Value::Object(s)) => merge_map(d, s),
            _ => {
                dst.insert(k.clone(), v.clone());
            }
        }
    }
}

pub fn validate_runtime_config_schema(rt: &str, schema: &Value) -> Result<(), ConfigError> {
    let path = format!("plugins.{rt}.config_schema");
    let obj = schema
        .as_object()
        .ok_or_else(|| ConfigError::new(&path, "expected JSON Schema object"))?;
    validate_schema_definition(schema).map_err(|e| ConfigError::new(&path, e))?;
    if let Some(ty) = obj.get("type") {
        let ok = ty.as_str() == Some("object")
            || ty
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some("object")));
        if !ok {
            return Err(ConfigError::new(path, "root type must accept 'object'"));
        }
    }
    Ok(())
}

pub fn validate_runtime_config(
    rt: &str,
    schema: &Value,
    val: &Value,
    path: &str,
) -> Result<(), ConfigError> {
    validate_runtime_config_schema(rt, schema)?;
    if !val.is_object() {
        return Err(ConfigError::new(path, "expected object"));
    }
    validate_json_schema(schema, val).map_err(|e| attribute_err(rt, path, &e))
}

pub fn validate_runtime_config_layer(
    rt: &str,
    schema: &Value,
    val: &Value,
    path: &str,
) -> Result<(), ConfigError> {
    validate_runtime_config_schema(rt, schema)?;
    if !val.is_object() {
        return Err(ConfigError::new(path, "expected object"));
    }
    let mut partial = schema.clone();
    strip_required(&mut partial);
    validate_json_schema(&partial, val).map_err(|e| attribute_err(rt, path, &e))
}

fn strip_required(v: &mut Value) {
    match v {
        Value::Object(m) => {
            if matches!(m.get("required"), Some(Value::Array(_))) {
                m.remove("required");
            }
            for (k, sub) in m.iter_mut() {
                match k.as_str() {
                    // Maps of `<name> -> <subschema>`: preserve keys (including a property
                    // literally named `"required"`) and strip only each entry's subschema.
                    "properties" | "patternProperties" | "$defs" | "definitions"
                    | "dependentSchemas" => {
                        if let Value::Object(entries) = sub {
                            entries.values_mut().for_each(strip_required);
                        }
                    }
                    // Literal value keywords (not subschemas): never mutate user literals.
                    "const" | "enum" | "default" | "examples" => {}
                    _ => strip_required(sub),
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(strip_required),
        _ => {}
    }
}

fn attribute_err(rt: &str, base: &str, mut rest: &str) -> ConfigError {
    let mut path = base.to_string();
    loop {
        if let Some((f, t)) = rest
            .strip_prefix("field '")
            .or_else(|| rest.strip_prefix("additional field '"))
            .and_then(|s| s.split_once("': "))
        {
            path.push('.');
            path.push_str(f);
            rest = t;
        } else if let Some((i, t)) = rest
            .strip_prefix("at index [")
            .and_then(|s| s.split_once("]: "))
        {
            path.push_str(&format!("[{i}]"));
            rest = t;
        } else {
            break;
        }
    }
    if let Some((f, _)) = rest
        .strip_prefix("unknown field '")
        .or_else(|| rest.strip_prefix("missing required field '"))
        .and_then(|s| s.split_once('\''))
    {
        path.push('.');
        path.push_str(f);
    }
    ConfigError::new(path, format!("runtime '{rt}': {rest}"))
}

pub struct ProfileComposeInput<'a> {
    pub agent_id: &'a str,
    pub runtime_id: &'a str,
    pub config_schema: &'a Value,
    pub default_config: &'a Value,
    pub plugin_config: Option<&'a Value>,
    pub preset: Option<&'a DefaultAgentPreset>,
    pub explicit: Option<&'a AgentProfileConfig>,
    pub source: AgentProfileSource,
    pub allowed_mcp_caps: &'a [String],
}

pub fn compose_agent_profile(
    inp: ProfileComposeInput<'_>,
) -> Result<ComposedAgentProfile, ConfigError> {
    let (dp, pp, ap) = (
        format!("plugins.{}.default_config", inp.runtime_id),
        format!("plugins.{}", inp.runtime_id),
        format!("agents.{}.runtime_config", inp.agent_id),
    );
    let mut layers = vec![(dp.as_str(), inp.default_config)];
    if let Some(pc) = inp.plugin_config {
        validate_runtime_config_layer(inp.runtime_id, inp.config_schema, pc, &pp)?;
        layers.push((&pp, pc));
    }
    if let Some(ep) = inp.explicit {
        validate_runtime_config_layer(inp.runtime_id, inp.config_schema, &ep.runtime_config, &ap)?;
        layers.push((&ap, &ep.runtime_config));
    }
    let runtime_config = merge_runtime_config(&layers)?;
    validate_runtime_config(
        inp.runtime_id,
        inp.config_schema,
        &runtime_config,
        if inp.explicit.is_some() { &ap } else { &pp },
    )?;

    let raw = inp
        .explicit
        .and_then(|e| e.mcp_capabilities.as_deref())
        .or_else(|| inp.preset.map(|p| p.mcp_capabilities.as_slice()))
        .unwrap_or(&[]);
    let allow: BTreeSet<&str> = inp.allowed_mcp_caps.iter().map(String::as_str).collect();
    let mut seen = BTreeSet::new();
    let mut mcp_capabilities = Vec::with_capacity(raw.len());
    for (i, cap) in raw.iter().enumerate() {
        let p = format!("agents.{}.mcp_capabilities[{i}]", inp.agent_id);
        let s =
            validate_identifier_slug("mcp_capability", cap).map_err(|m| ConfigError::new(&p, m))?;
        if is_forbidden_mcp_capability(&s) || !allow.contains(s.as_str()) {
            return Err(ConfigError::new(
                p,
                format!("disallowed MCP capability '{s}'"),
            ));
        }
        if seen.insert(s.clone()) {
            mcp_capabilities.push(s);
        }
    }
    let (ex, pr) = (inp.explicit, inp.preset);
    Ok(ComposedAgentProfile {
        agent_id: inp.agent_id.into(),
        runtime_id: inp.runtime_id.into(),
        source: inp.source,
        display_name: trimmed(ex.and_then(|e| e.display_name.as_deref()))
            .or_else(|| trimmed(pr.and_then(|p| p.display_name.as_deref())))
            .unwrap_or_else(|| inp.agent_id.into()),
        model: trimmed(ex.and_then(|e| e.model.as_deref()))
            .or_else(|| trimmed(pr.and_then(|p| p.model.as_deref()))),
        effort: trimmed(ex.and_then(|e| e.effort.as_deref()))
            .or_else(|| trimmed(pr.and_then(|p| p.effort.as_deref()))),
        mcp_capabilities,
        system_prompt_append: trimmed(ex.and_then(|e| e.system_prompt_append.as_deref()))
            .or_else(|| trimmed(pr.and_then(|p| p.system_prompt_append.as_deref()))),
        isolation: ex
            .and_then(|e| e.isolation)
            .or_else(|| pr.map(|p| p.isolation))
            .unwrap_or_default(),
        account_id: trimmed(ex.and_then(|e| e.account_id.as_deref())),
        tool_policy: ex
            .and_then(|e| e.tool_policy.clone())
            .or_else(|| pr.map(|p| p.tool_policy.clone()))
            .unwrap_or_default(),
        runtime_config,
    })
}

pub const DEFAULT_STANDING_MIN_BACKOFF_MS: u64 = 2_000;
pub const DEFAULT_STANDING_MAX_BACKOFF_MS: u64 = 300_000;
pub const MAX_CHANNEL_SLUG_LEN: usize = 64;

const RESERVED_TYPE_IDS: &[&str] = &["owner", "admin", "editor", "revoked"];
const RESERVED_PRINCIPALS: &[&str] = &[
    "admin",
    "agent",
    "agents",
    "all",
    "anonymous",
    "any",
    "auto",
    "bulk",
    "default",
    "editor",
    "external",
    "human",
    "me",
    "new",
    "none",
    "null",
    "owner",
    "revoked",
    "role",
    "root",
    "self",
    "store",
    "supervisor",
    "system",
    "unknown",
    "user",
];

/// Restart policy kind for a standing peer-runtime `[deploy.<name>].restart`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StandingRestartPolicyKind {
    Never,
    #[default]
    OnFailure,
    Always,
}

/// Bounded exponential restart backoff for a standing peer-runtime `[deploy.<name>]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct StandingRestartPolicy {
    pub policy: StandingRestartPolicyKind,
    pub min_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl Default for StandingRestartPolicy {
    fn default() -> Self {
        Self {
            policy: StandingRestartPolicyKind::OnFailure,
            min_backoff_ms: DEFAULT_STANDING_MIN_BACKOFF_MS,
            max_backoff_ms: DEFAULT_STANDING_MAX_BACKOFF_MS,
        }
    }
}

impl StandingRestartPolicy {
    /// Computes bounded exponential backoff for 1-based failure `attempt`.
    pub fn backoff_for_attempt(&self, attempt: u32) -> std::time::Duration {
        let lo = self.min_backoff_ms;
        let hi = self.max_backoff_ms.max(lo);
        let shift = attempt.saturating_sub(1).min(30);
        let ms = lo.saturating_mul(1u64 << shift).min(hi);
        std::time::Duration::from_millis(ms)
    }
}

/// Validated standing (`lifecycle = "standing"`) peer-runtime `[deploy.<name>]` configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StandingDeployConfig {
    pub name: String,
    pub agent_id: String,
    /// Bare canonical agent principal (Store actor ID is `agent:<principal>`).
    pub principal: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handles: Vec<String>,
    /// Normalized `channel:<slug>` scopes bound via `leads` edges.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leads: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub restart: StandingRestartPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_grace_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_consecutive_failures: Option<u32>,
}

impl StandingDeployConfig {
    pub fn actor_id(&self) -> String {
        format!("agent:{}", self.principal)
    }
}

fn validate_type_id_slug(raw: &str, allow_slash: bool) -> Result<(), String> {
    if raw.is_empty() || raw.len() > 123 {
        return Err(format!("invalid identifier '{raw}': must be 1..=123 bytes"));
    }
    if !allow_slash && raw.contains('/') {
        return Err(format!("invalid identifier '{raw}': must not contain '/'"));
    }
    let mut depth = 0usize;
    for seg in raw.split('/') {
        depth += 1;
        if depth > 8 || seg.is_empty() || seg.len() > 64 {
            return Err(format!("invalid identifier '{raw}': bad segment '{seg}'"));
        }
        let b = seg.as_bytes();
        if !b[0].is_ascii_lowercase()
            || !b[1..]
                .iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
        {
            return Err(format!(
                "invalid identifier '{raw}': segment '{seg}' must match [a-z][a-z0-9_-]{{0,63}}"
            ));
        }
    }
    if RESERVED_TYPE_IDS.contains(&raw) {
        return Err(format!("identifier '{raw}' is reserved"));
    }
    Ok(())
}

/// Normalizes `"<id>"` or `"agent:<id>"` into a bare canonical agent principal, rejecting
/// non-agent prefixes and reserved principals (including `store` and `agents`).
pub fn normalize_agent_principal(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("principal must be non-empty".into());
    }
    let bare = if let Some((prefix, rest)) = t.split_once(':') {
        if prefix != "agent" {
            return Err(format!(
                "invalid principal '{raw}': expected bare '<id>' or 'agent:<id>' (got '{prefix}:')"
            ));
        }
        rest
    } else {
        t
    };
    if bare.is_empty() || bare.len() > 64 {
        return Err(format!(
            "invalid principal '{raw}': identifier must be 1..=64 bytes"
        ));
    }
    let b = bare.as_bytes();
    let is_alnum = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    if !is_alnum(b[0]) || !is_alnum(b[b.len() - 1]) {
        return Err(format!(
            "invalid principal '{raw}': must start and end with lowercase ASCII [a-z0-9]"
        ));
    }
    if !b.iter().all(|&c| is_alnum(c) || matches!(c, b'-' | b'_')) {
        return Err(format!(
            "invalid principal '{raw}': only lowercase ASCII [a-z0-9_-] are allowed"
        ));
    }
    if RESERVED_PRINCIPALS.contains(&bare) {
        return Err(format!("principal '{bare}' is reserved"));
    }
    Ok(bare.to_string())
}

/// Normalizes `"topic"`, `"#topic"`, `"channel:topic"`, or `"node:channel:topic"` to bare `<slug>`.
pub fn normalize_channel_slug(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let s = s.strip_prefix("node:").unwrap_or(s).trim();
    let has_ch = s.len() >= 8
        && s.is_char_boundary(8)
        && s[..8].eq_ignore_ascii_case("channel:");
    let slug = if has_ch {
        &s[8..]
    } else {
        s.strip_prefix('#').unwrap_or(s)
    }
    .to_ascii_lowercase();
    let ident = slug.strip_prefix("imp::").unwrap_or(&slug);
    let ok = !slug.is_empty()
        && slug.len() <= MAX_CHANNEL_SLUG_LEN
        && !ident.is_empty()
        && !ident.starts_with('-')
        && !ident.ends_with('-')
        && ident
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
    if !ok {
        return Err(format!(
            "invalid channel '{raw}': expected 1..={MAX_CHANNEL_SLUG_LEN} byte [a-z0-9_-] or imp::<name> slug"
        ));
    }
    Ok(slug)
}

/// Normalizes a channel binding into `"channel:<slug>"`.
pub fn normalize_channel_scope(raw: &str) -> Result<String, String> {
    normalize_channel_slug(raw).map(|slug| format!("channel:{slug}"))
}

/// Validates one `[deploy.<name>].handles` entry for a standing peer-runtime deployment.
pub fn normalize_standing_handle(raw: &str, principal: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || t.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "invalid handle '{raw}': must be non-empty without whitespace"
        ));
    }
    if let Some((prefix, rest)) = t.split_once(':') {
        match prefix {
            "role" => {
                validate_type_id_slug(rest, true)
                    .map_err(|e| format!("invalid handle '{raw}': {e}"))?;
                if rest.ends_with('-')
                    || matches!(
                        rest,
                        "human"
                            | "store"
                            | "agent"
                            | "role"
                            | "external"
                            | "ephemeral"
                            | "retired"
                            | "offline"
                            | "paged_out"
                    )
                {
                    return Err(format!("invalid handle '{raw}': role '{rest}' is not allowed"));
                }
                Ok(format!("role:{rest}"))
            }
            "type" => {
                validate_type_id_slug(rest, true)
                    .map_err(|e| format!("invalid handle '{raw}': {e}"))?;
                if rest.ends_with('-')
                    || matches!(rest, "ephemeral" | "retired" | "offline" | "paged_out")
                {
                    return Err(format!("invalid handle '{raw}': type '{rest}' is not allowed"));
                }
                Ok(format!("type:{rest}"))
            }
            "agent" => {
                if rest != principal {
                    return Err(format!(
                        "invalid handle '{raw}': must match deployment principal 'agent:{principal}'"
                    ));
                }
                Ok(format!("agent:{principal}"))
            }
            "leads" => Err(format!(
                "invalid handle '{raw}': declare channel bindings in 'leads = [...]' instead"
            )),
            _ => Err(format!(
                "invalid handle '{raw}': expected 'role:<id>', 'type:<id>', 'agent:{principal}', or bare alias"
            )),
        }
    } else {
        if t.ends_with('-') {
            return Err(format!(
                "invalid handle '{raw}': bare alias must not end with '-'"
            ));
        }
        validate_type_id_slug(t, false).map_err(|e| format!("invalid handle '{raw}': {e}"))?;
        if matches!(
            t,
            "ephemeral"
                | "retired"
                | "offline"
                | "paged_out"
                | "human"
                | "actor"
                | "agent"
                | "agents"
                | "store"
        ) {
            return Err(format!(
                "invalid handle '{raw}': reserved or non-standing handle"
            ));
        }
        Ok(t.to_string())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawWorkspaceSpec {
    backend: Option<String>,
    name: Option<String>,
    source_cwd: Option<String>,
    base_rev: Option<String>,
    branch: Option<String>,
    fork: bool,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawDeployWorkspace {
    Mode(String),
    Spec(RawWorkspaceSpec),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPeerDeploy {
    #[serde(rename = "type")]
    agent_type: String,
    #[serde(default)]
    principal: Option<String>,
    #[serde(default)]
    handles: Vec<String>,
    #[serde(default)]
    leads: Option<Vec<String>>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    lifecycle: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    binding: Option<String>,
    #[serde(default)]
    on_status: Option<String>,
    #[serde(default)]
    max_concurrent: Option<usize>,
    #[serde(default)]
    max_forks: usize,
    #[serde(default)]
    supports_fork: bool,
    #[serde(default)]
    max_consecutive_failures: Option<u32>,
    #[serde(default)]
    id_prefix: Option<String>,
    #[serde(default)]
    model_by_tag: BTreeMap<String, String>,
    #[serde(default)]
    sandbox: Option<String>,
    #[serde(default)]
    read_only: bool,
    #[serde(default)]
    workspace_mode: Option<String>,
    #[serde(default)]
    workspace: Option<RawDeployWorkspace>,
    #[serde(default)]
    restart: Option<StandingRestartPolicy>,
    #[serde(default)]
    stop_grace_secs: Option<u64>,
    #[serde(default)]
    stores: Map<String, Value>,
    #[serde(default)]
    config: Map<String, Value>,
}

fn validate_non_empty_cwd(path: &str, raw: &str) -> Result<String, ConfigError> {
    let t = raw.trim();
    if t.is_empty() || t.contains('\0') {
        return Err(ConfigError::new(
            path,
            "must be a non-empty path without NUL bytes",
        ));
    }
    Ok(t.to_string())
}

fn parse_workspace_mode(path: &str, raw: &str) -> Result<&'static str, ConfigError> {
    match raw {
        "none" => Ok("none"),
        "inherit" => Ok("inherit"),
        "isolated" => Err(ConfigError::new(
            path,
            "standing peer-runtime deployments do not support workspace = 'isolated'; set cwd, workspace.source_cwd, or [agents.<id>].isolation",
        )),
        other => Err(ConfigError::new(
            path,
            format!("unknown workspace mode '{other}' (expected 'none' or 'inherit')"),
        )),
    }
}

fn parse_one_standing_deploy(
    name: &str,
    runtime: &str,
    val: &Value,
) -> Result<StandingDeployConfig, ConfigError> {
    let label = format!("deploy.{name}");
    validate_type_id_slug(name, false).map_err(|e| ConfigError::new(&label, e))?;
    let raw: RawPeerDeploy =
        serde_json::from_value(val.clone()).map_err(|e| ConfigError::new(&label, e.to_string()))?;
    let agent_id = validate_identifier_slug("agent_id", &raw.agent_type)
        .map_err(|e| ConfigError::new(format!("{label}.type"), e))?;
    let lifecycle = raw.lifecycle.as_deref().unwrap_or("scoped");
    if lifecycle != "standing" {
        return Err(ConfigError::new(
            format!("{label}.lifecycle"),
            format!(
                "peer-runtime agent '{agent_id}' (runtime = '{runtime}') requires lifecycle = 'standing' (got '{lifecycle}')"
            ),
        ));
    }
    let binding = raw.binding.as_deref().unwrap_or("role");
    if binding != "role" {
        return Err(ConfigError::new(
            format!("{label}.binding"),
            format!("standing peer-runtime deployments only support binding = 'role' (got '{binding}')"),
        ));
    }
    let scope = raw.scope.as_deref().unwrap_or("task");
    if scope != "task" {
        return Err(ConfigError::new(
            format!("{label}.scope"),
            format!("standing peer-runtime deployments cannot set scope = '{scope}'"),
        ));
    }
    if raw.on_status.is_some() {
        return Err(ConfigError::new(
            format!("{label}.on_status"),
            "not supported on standing peer-runtime deployments",
        ));
    }
    if let Some(ref target) = raw.target {
        let t = target.trim();
        if t.is_empty() {
            return Err(ConfigError::new(
                format!("{label}.target"),
                "must be non-empty when set",
            ));
        }
        let scheme = t.split_once("://").map_or(t, |(s, _)| s).to_ascii_lowercase();
        if scheme == "inproc" {
            return Err(ConfigError::new(
                format!("{label}.target"),
                format!("peer-runtime agent '{agent_id}' (runtime = '{runtime}') cannot use target = 'inproc://'"),
            ));
        }
        if scheme != "proc" {
            return Err(ConfigError::new(
                format!("{label}.target"),
                format!("only omitted target or target = 'proc://' is supported (got '{scheme}://')"),
            ));
        }
    }
    if raw.max_forks > 0 {
        return Err(ConfigError::new(
            format!("{label}.max_forks"),
            format!("peer-runtime deployments do not support max_forks > 0 (got {})", raw.max_forks),
        ));
    }
    if raw.supports_fork {
        return Err(ConfigError::new(
            format!("{label}.supports_fork"),
            "peer-runtime deployments do not support supports_fork = true",
        ));
    }
    if let Some(mc) = raw.max_concurrent {
        if mc != 1 {
            return Err(ConfigError::new(
                format!("{label}.max_concurrent"),
                format!("standing peer-runtime deployments require max_concurrent = 1 (got {mc})"),
            ));
        }
    }
    if raw.max_consecutive_failures == Some(0) {
        return Err(ConfigError::new(
            format!("{label}.max_consecutive_failures"),
            "must be >= 1",
        ));
    }
    if !raw.config.is_empty() {
        return Err(ConfigError::new(
            format!("{label}.config"),
            "inline imp config overrides are only supported for runtime = 'imp'",
        ));
    }
    if !raw.stores.is_empty() {
        return Err(ConfigError::new(
            format!("{label}.stores"),
            "not supported on standing peer-runtime deployments",
        ));
    }
    if !raw.model_by_tag.is_empty() {
        return Err(ConfigError::new(
            format!("{label}.model_by_tag"),
            "not supported on standing peer-runtime deployments",
        ));
    }
    if raw.id_prefix.is_some() {
        return Err(ConfigError::new(
            format!("{label}.id_prefix"),
            "not supported on standing peer-runtime deployments",
        ));
    }
    if raw.sandbox.is_some() || raw.read_only {
        return Err(ConfigError::new(
            &label,
            format!("configure isolation and tool_policy on [agents.{agent_id}] instead of sandbox/read_only"),
        ));
    }
    let wm = raw
        .workspace_mode
        .as_deref()
        .map(|m| parse_workspace_mode(&format!("{label}.workspace_mode"), m))
        .transpose()?;
    let ws_cwd = match raw.workspace {
        Some(RawDeployWorkspace::Mode(ref m)) => {
            let parsed = parse_workspace_mode(&format!("{label}.workspace"), m)?;
            if let Some(prev) = wm {
                if prev != parsed {
                    return Err(ConfigError::new(
                        &label,
                        format!("conflicting workspace_mode ('{prev}') and workspace ('{parsed}')"),
                    ));
                }
            }
            None
        }
        Some(RawDeployWorkspace::Spec(spec)) => {
            if spec.backend.is_some()
                || spec.name.is_some()
                || spec.base_rev.is_some()
                || spec.branch.is_some()
                || spec.fork
            {
                return Err(ConfigError::new(
                    format!("{label}.workspace"),
                    "standing peer-runtime deployments only support 'source_cwd'",
                ));
            }
            spec.source_cwd
                .as_deref()
                .map(|p| validate_non_empty_cwd(&format!("{label}.workspace.source_cwd"), p))
                .transpose()?
        }
        None => None,
    };
    let explicit_cwd = raw
        .cwd
        .as_deref()
        .map(|p| validate_non_empty_cwd(&format!("{label}.cwd"), p))
        .transpose()?;
    let cwd = match (explicit_cwd, ws_cwd) {
        (Some(a), Some(b)) if a != b => {
            return Err(ConfigError::new(
                &label,
                format!("conflicting cwd ('{a}') and workspace.source_cwd ('{b}')"),
            ));
        }
        (Some(a), _) | (None, Some(a)) => Some(a),
        (None, None) => None,
    };
    let restart = raw.restart.unwrap_or_default();
    if restart.max_backoff_ms < restart.min_backoff_ms {
        return Err(ConfigError::new(
            format!("{label}.restart.max_backoff_ms"),
            format!(
                "({}) must be >= min_backoff_ms ({})",
                restart.max_backoff_ms, restart.min_backoff_ms
            ),
        ));
    }
    let principal = normalize_agent_principal(raw.principal.as_deref().unwrap_or(name))
        .map_err(|e| ConfigError::new(format!("{label}.principal"), e))?;
    let mut handles = Vec::new();
    let mut seen_h = BTreeSet::new();
    for (i, h) in raw.handles.iter().enumerate() {
        let norm = normalize_standing_handle(h, &principal)
            .map_err(|e| ConfigError::new(format!("{label}.handles[{i}]"), e))?;
        if seen_h.insert(norm.clone()) {
            handles.push(norm);
        }
    }
    let mut leads = Vec::new();
    let mut seen_l = BTreeSet::new();
    for (i, ch) in raw.leads.into_iter().flatten().enumerate() {
        let scope = normalize_channel_scope(&ch)
            .map_err(|e| ConfigError::new(format!("{label}.leads[{i}]"), e))?;
        if seen_l.insert(scope.clone()) {
            leads.push(scope);
        }
    }
    Ok(StandingDeployConfig {
        name: name.to_string(),
        agent_id,
        principal,
        handles,
        leads,
        cwd,
        restart,
        stop_grace_secs: raw.stop_grace_secs,
        max_consecutive_failures: raw.max_consecutive_failures,
    })
}

fn parse_standing_deployments(
    dv: &Value,
    peer_agents: &BTreeMap<String, AgentProfileConfig>,
) -> Result<BTreeMap<String, StandingDeployConfig>, ConfigError> {
    let dmap = dv
        .as_object()
        .ok_or_else(|| ConfigError::new("deploy", "expected object"))?;
    let mut out = BTreeMap::new();
    let mut peer_principals: BTreeMap<String, String> = BTreeMap::new();
    let mut native_standing: BTreeMap<String, String> = BTreeMap::new();
    for (name, val) in dmap {
        let map = val
            .as_object()
            .ok_or_else(|| ConfigError::new(format!("deploy.{name}"), "expected object"))?;
        let ty = map.get("type").and_then(Value::as_str).map(str::trim);
        if let Some(prof) = ty.and_then(|t| peer_agents.get(t)) {
            let spec = parse_one_standing_deploy(name, &prof.runtime, val)?;
            if let Some(prev) = peer_principals.insert(spec.principal.clone(), name.clone()) {
                return Err(ConfigError::new(
                    format!("deploy.{name}.principal"),
                    format!(
                        "duplicate standing principal 'agent:{}' (already claimed by [deploy.{prev}])",
                        spec.principal
                    ),
                ));
            }
            out.insert(name.clone(), spec);
        } else if map.get("lifecycle").and_then(Value::as_str) == Some("standing") {
            let raw_p = map
                .get("principal")
                .and_then(Value::as_str)
                .unwrap_or(name)
                .trim();
            let bare = raw_p
                .strip_prefix("agent:")
                .unwrap_or(raw_p)
                .to_ascii_lowercase();
            native_standing.entry(bare).or_insert_with(|| name.clone());
        }
    }
    for (principal, peer_name) in &peer_principals {
        if let Some(native_name) = native_standing.get(principal) {
            return Err(ConfigError::new(
                format!("deploy.{peer_name}.principal"),
                format!(
                    "duplicate standing principal 'agent:{principal}' (already claimed by [deploy.{native_name}])"
                ),
            ));
        }
    }
    Ok(out)
}
