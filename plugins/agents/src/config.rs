//! Fail-closed Plugin-vs-Agent config parsing (`[plugins.agents]`, `[plugins.<runtime_id>]`,
//! `[agents.<agent_id>]`), deep-object merge, and path-attributed `runtime_config` schema checks.

use crate::mcp_bridge::is_forbidden_mcp_capability;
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

pub const DEFAULT_INTERACTION_TIMEOUT_MS: u64 = 300_000;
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
