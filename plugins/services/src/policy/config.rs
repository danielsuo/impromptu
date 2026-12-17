use super::policy_resources::{ResourceScopeRule, ToolResourceAccess};
pub use impromptu_host::{allows_tool_patterns, glob_match};
use impromptu_host::{DoorClass, ToolCall, TurnState as State};
use serde::{Deserialize, Deserializer, Serialize};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub(super) type CheckFn = Arc<dyn Fn(&ToolCall) -> Result<(), String> + Send + Sync>;
type BoxDoorFut = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;
pub type DoorConfirmFn = Arc<dyn Fn(&ToolCall, DoorClass) -> BoxDoorFut + Send + Sync>;

/// Context passed to a runtime dynamic-grant checker (`ToolGrant` lookup outside `core/`).
#[derive(Debug, Clone, Copy)]
pub struct RuntimeGrantQuery<'a> {
    pub app: &'a State,
    pub call: &'a ToolCall,
    pub door: DoorClass,
    pub resource: Option<&'a ToolResourceAccess>,
}

/// Callback returning `true` when an active human-approved runtime grant permits the tool call.
pub type RuntimeAllowFn = Arc<dyn Fn(&RuntimeGrantQuery<'_>) -> bool + Send + Sync>;

pub fn anti_circumvention_denial(reason: &str) -> String {
    format!(
        "[tool_policy] action blocked ({reason}): do NOT attempt to circumvent this restriction via shell wrappers, alternative paths, symlinks, or indirect tools; proceed within your granted scope or call request_tool_access."
    )
}

/// Strictly parses a [`DoorClass`] name (`read`, `two_way`/`twoway`, `one_way`/`oneway`,
/// case-insensitive). Returns `Err` on unknown values so callers can fail closed.
pub fn parse_door_class_strict(raw: &str) -> Result<DoorClass, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "read" => Ok(DoorClass::Read),
        "two_way" | "twoway" => Ok(DoorClass::TwoWay),
        "one_way" | "oneway" => Ok(DoorClass::OneWay),
        other => Err(format!(
            "invalid door class '{other}': expected one of 'read', 'two_way', 'one_way'"
        )),
    }
}

fn deserialize_opt_door_class<'de, D>(de: D) -> Result<Option<DoorClass>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(de)?;
    match raw {
        None => Ok(None),
        Some(s) if s.trim().is_empty() => Ok(None),
        Some(s) => parse_door_class_strict(&s).map(Some).map_err(serde::de::Error::custom),
    }
}

/// Declarative `[roles.<name>.tool_policy]` config ceiling loaded from `config.toml`.
///
/// Unknown keys and invalid `max_door` values fail closed during deserialization.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoleToolPolicyConfig {
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_door_class")]
    pub max_door: Option<DoorClass>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exempt: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub one_way_allow: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_resources: Vec<ResourceScopeRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_resources: Vec<ResourceScopeRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_one_way_confirmation: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub respect_skills: Option<bool>,
}

impl RoleToolPolicyConfig {
    /// Safe least-privilege baseline ceilings per standard role (`docs/TOOL_ACCESS.md` §3).
    pub fn default_for_role(role: &str) -> Option<Self> {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        match role.trim().to_ascii_lowercase().as_str() {
            "chat" => Some(Self {
                max_door: Some(DoorClass::TwoWay),
                deny: s(&["run_shell_command", "node_delete", "edge_delete"]),
                require_one_way_confirmation: Some(true),
                ..Self::default()
            }),
            "reviewer" => Some(Self {
                max_door: Some(DoorClass::Read),
                deny: s(&["edit_file", "run_shell_command", "node_delete", "edge_delete"]),
                exempt: s(&["return_output", "node_put", "edge_put", "store_reply"]),
                require_one_way_confirmation: Some(true),
                ..Self::default()
            }),
            "worker" => Some(Self {
                max_door: Some(DoorClass::TwoWay),
                require_one_way_confirmation: Some(true),
                ..Self::default()
            }),
            "lead" => Some(Self {
                max_door: Some(DoorClass::TwoWay),
                deny: s(&["edit_file", "run_shell_command"]),
                require_one_way_confirmation: Some(true),
                ..Self::default()
            }),
            _ => None,
        }
    }

    /// Layers an explicit config table override onto a baseline role config.
    pub fn merge_override(&self, ov: &Self) -> Self {
        let mut out = self.clone();
        if ov.max_door.is_some() {
            out.max_door = ov.max_door;
        }
        if !ov.allow.is_empty() {
            out.allow = ov.allow.clone();
        }
        if !ov.deny.is_empty() {
            out.deny = ov.deny.clone();
        }
        if !ov.exempt.is_empty() {
            out.exempt = ov.exempt.clone();
        }
        if !ov.one_way_allow.is_empty() {
            out.one_way_allow = ov.one_way_allow.clone();
        }
        if !ov.allow_resources.is_empty() {
            out.allow_resources = ov.allow_resources.clone();
        }
        if !ov.deny_resources.is_empty() {
            out.deny_resources = ov.deny_resources.clone();
        }
        if ov.require_one_way_confirmation.is_some() {
            out.require_one_way_confirmation = ov.require_one_way_confirmation;
        }
        if ov.respect_skills.is_some() {
            out.respect_skills = ov.respect_skills;
        }
        out
    }
}

pub const TOOL_POLICY_NAME: &str = "tool_policy";
pub const STATE_POLICY_TAINT: &str = "policy.taint";
pub const STATE_ELEV_NODES_GLOB: &str = "node:elev:*";
pub const TOOL_POLICY_EVENTS: &[&str] = &["turn.start", "tool.call", "tool.done"];

fn default_policy_enabled() -> bool {
    true
}

/// Declarative `[plugins.tool_policy]` operator configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ToolPolicyConfig {
    #[serde(default = "default_policy_enabled")]
    pub enabled: bool,
    #[serde(default, deserialize_with = "deserialize_opt_door_class")]
    #[schemars(with = "Option<String>")]
    pub max_door: Option<DoorClass>,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub allow_resources: Vec<ResourceScopeRule>,
    pub deny_resources: Vec<ResourceScopeRule>,
    pub one_way_allow: Vec<String>,
    pub require_one_way_confirmation: Option<bool>,
}

impl Default for ToolPolicyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_door: None,
            allow: Vec::new(),
            deny: Vec::new(),
            allow_resources: Vec::new(),
            deny_resources: Vec::new(),
            one_way_allow: Vec::new(),
            require_one_way_confirmation: None,
        }
    }
}

impl ToolPolicyConfig {
    pub fn into_role_override(&self) -> RoleToolPolicyConfig {
        RoleToolPolicyConfig {
            max_door: self.max_door,
            allow: self.allow.clone(),
            deny: self.deny.clone(),
            allow_resources: self.allow_resources.clone(),
            deny_resources: self.deny_resources.clone(),
            one_way_allow: self.one_way_allow.clone(),
            require_one_way_confirmation: self.require_one_way_confirmation,
            exempt: Vec::new(),
            respect_skills: None,
        }
    }
}

pub use impromptu_host::env_string_list;
