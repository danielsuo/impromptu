use super::policy_resources::{ResourceScopeRule, ToolResourceAccess};
use impromptu_core::agent::{ToolCall, TurnState as State};
pub use impromptu_core::tool::{allows_tool_patterns, glob_match};
use impromptu_core::tool::DoorClass;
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

pub(crate) const ANTI_CIRCUMVENTION_PREFIX: &str = "[tool_policy] action blocked (";
pub(crate) const ANTI_CIRCUMVENTION_SUFFIX: &str = "): do NOT attempt to circumvent this restriction via shell wrappers, alternative paths, symlinks, or indirect tools; proceed within your granted scope or call request_tool_access.";
const ANTI_CIRCUMVENTION_HARD_SUFFIX: &str = "): do NOT attempt to circumvent this restriction via shell wrappers, alternative paths, symlinks, or indirect tools, and do NOT re-request the same denied target without new human instruction; adapt within your granted scope or report the blocker.";

pub fn anti_circumvention_denial(reason: &str) -> String {
    format!("{ANTI_CIRCUMVENTION_PREFIX}{reason}{ANTI_CIRCUMVENTION_SUFFIX}")
}

/// Non-self-referential anti-circumvention denial for refused `request_tool_access` escalations
/// (human deny, explicit `Deny` grant, `deny_resources`, tainted turn, or Tier-3 refusal).
pub fn anti_circumvention_hard_denial(reason: &str) -> String {
    if reason.starts_with(ANTI_CIRCUMVENTION_PREFIX)
        && reason.ends_with(ANTI_CIRCUMVENTION_HARD_SUFFIX)
    {
        return reason.to_string();
    }
    let inner = reason
        .strip_prefix(ANTI_CIRCUMVENTION_PREFIX)
        .and_then(|s| s.strip_suffix(ANTI_CIRCUMVENTION_SUFFIX))
        .unwrap_or(reason);
    format!("{ANTI_CIRCUMVENTION_PREFIX}{inner}{ANTI_CIRCUMVENTION_HARD_SUFFIX}")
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

/// Prefix-stable secondary tools deferred out of top-level model `tool_specs` whenever
/// `codemode` (`tool_search` + `tool_execute`) is active and authorized, cutting default
/// schema payload from ~74 tools down to ~15-18 core tools without mid-session prefix drift.
pub const DEFAULT_DEFERRED_TOOL_PATTERNS: &[&str] = &[
    "fs_watch",
    "fs_unwatch",
    "fs_list_watches",
    "shell_dry_run",
    "cron_trigger_*",
    "automation.*",
    "mcp_*",
    "workspace_*",
    "feedback_*",
    "flywheel_*",
    "knowledge_*",
    "*_discover",
    "discover_*",
    "*_virtual_models",
    "virtual_models",
    "elevation_*",
    "task_link",
    "task_decide",
    "task_organize",
    "task_readiness",
    "event_emit",
    "events_since",
    "node_delete",
    "node_tag",
    "node_untag",
    "tags_*",
    "edge_*",
    "commit",
    "node_readiness",
    "store_fork",
    "store_branch_lineage",
    "store_react",
    "node_merge",
    "channel_subscribe",
    "channel_unsubscribe",
    "agent_upsert",
    "agent_list",
    "set_working_on",
];

/// Declarative `[roles.<name>.tool_policy]` config ceiling loaded from `config.toml`.
///
/// Unknown keys and invalid `max_door` values fail closed during deserialization.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_mode: Option<super::auto_mode::AutoModeConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defer_tools: Option<Vec<String>>,
}

impl RoleToolPolicyConfig {
    /// Returns `true` for the four legacy built-in roles that carry standard baseline ceilings
    /// (`chat`, `reviewer`, `worker`, `lead`) during the M0.1 -> M0.2 config cutover.
    pub fn is_standard_role(role: &str) -> bool {
        matches!(
            role.trim().to_ascii_lowercase().as_str(),
            "chat" | "reviewer" | "worker" | "lead"
        )
    }

    /// Fail-closed fallback ceiling for custom/unknown agent types that omit an explicit
    /// `[tool_policy]` (`specs/agent-types.md` §2.3).
    pub fn fail_closed_default() -> Self {
        Self {
            max_door: Some(DoorClass::Read),
            deny: vec!["run_shell_command".to_string()],
            require_one_way_confirmation: Some(true),
            ..Self::default()
        }
    }

    /// Safe least-privilege baseline ceilings per standard role (`specs/tool-access.md` §3),
    /// failing closed to [`Self::fail_closed_default`] (`max_door = "read"`,
    /// `deny = ["run_shell_command"]`) for any custom or unknown agent type.
    pub fn default_for_role(role: &str) -> Self {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        match role.trim().to_ascii_lowercase().as_str() {
            "chat" => Self {
                max_door: Some(DoorClass::TwoWay),
                deny: s(&["run_shell_command", "node_delete", "edge_delete", "store_migrate"]),
                require_one_way_confirmation: Some(true),
                ..Self::default()
            },
            "reviewer" => Self {
                max_door: Some(DoorClass::Read),
                deny: s(&["edit_file", "run_shell_command", "node_delete", "edge_delete"]),
                exempt: s(&[
                    "return_output",
                    "node_put",
                    "edge_put",
                    "store_reply",
                    "set_waiting_on",
                ]),
                require_one_way_confirmation: Some(true),
                ..Self::default()
            },
            "worker" => Self {
                max_door: Some(DoorClass::TwoWay),
                require_one_way_confirmation: Some(true),
                ..Self::default()
            },
            "lead" => Self {
                max_door: Some(DoorClass::TwoWay),
                deny: s(&["edit_file", "run_shell_command"]),
                require_one_way_confirmation: Some(true),
                ..Self::default()
            },
            _ => Self::fail_closed_default(),
        }
    }

    /// Returns `true` when no policy field is configured.
    pub fn is_empty(&self) -> bool {
        self.max_door.is_none()
            && self.allow.is_empty()
            && self.deny.is_empty()
            && self.exempt.is_empty()
            && self.one_way_allow.is_empty()
            && self.allow_resources.is_empty()
            && self.deny_resources.is_empty()
            && self.require_one_way_confirmation.is_none()
            && self.respect_skills.is_none()
            && self.auto_mode.is_none()
            && self.defer_tools.is_none()
    }

    /// Monotonically narrows `self` (a lower/parent ceiling) with `child` (an upper `extends`,
    /// overlay, inline `[agents.<id>]`, or `[deploy.<name>.config]` layer).
    ///
    /// Rejects any attempt by `child` to widen `max_door`, expand a non-empty `allow` or
    /// `allow_resources` list, explicitly allow a denied tool, add `exempt` / `one_way_allow`
    /// entries outside `self`, or disable `require_one_way_confirmation` / `respect_skills`.
    /// `deny` and `deny_resources` are unioned so parent denials can never be dropped.
    pub fn narrow_with(
        &self,
        child: &Self,
        parent_label: &str,
        child_label: &str,
    ) -> Result<Self, String> {
        if self.is_empty() {
            return Ok(child.clone());
        }
        let door_rank = |d: DoorClass| -> u8 {
            match d {
                DoorClass::Read => 0,
                DoorClass::TwoWay => 1,
                DoorClass::OneWay => 2,
            }
        };
        let door_name = |d: DoorClass| -> &'static str {
            match d {
                DoorClass::Read => "read",
                DoorClass::TwoWay => "two_way",
                DoorClass::OneWay => "one_way",
            }
        };
        let mut out = self.clone();
        if let Some(cd) = child.max_door {
            if let Some(pd) = self.max_door {
                if door_rank(cd) > door_rank(pd) {
                    return Err(format!(
                        "{child_label} cannot widen tool_policy.max_door from '{}' (set by {parent_label}) to '{}'",
                        door_name(pd),
                        door_name(cd)
                    ));
                }
            }
            out.max_door = Some(cd);
        }
        if self.require_one_way_confirmation == Some(true)
            && child.require_one_way_confirmation == Some(false)
        {
            return Err(format!(
                "{child_label} cannot disable tool_policy.require_one_way_confirmation pinned by {parent_label}"
            ));
        }
        if child.require_one_way_confirmation.is_some() {
            out.require_one_way_confirmation = Some(
                self.require_one_way_confirmation == Some(true)
                    || child.require_one_way_confirmation == Some(true),
            );
        }
        if self.respect_skills == Some(true) && child.respect_skills == Some(false) {
            return Err(format!(
                "{child_label} cannot disable tool_policy.respect_skills pinned by {parent_label}"
            ));
        }
        if child.respect_skills.is_some() {
            out.respect_skills =
                Some(self.respect_skills == Some(true) || child.respect_skills == Some(true));
        }
        let subsumes = |parent_pat: &str, child_pat: &str| -> bool {
            if parent_pat == "*" || parent_pat == child_pat {
                return true;
            }
            if child_pat.contains('*') || child_pat.contains('?') {
                if let Some(prefix) = parent_pat.strip_suffix('*') {
                    if !prefix.contains('*') && !prefix.contains('?') {
                        return child_pat.starts_with(prefix);
                    }
                }
                return false;
            }
            glob_match(parent_pat, child_pat)
        };
        if !child.allow.is_empty() {
            for pat in &child.allow {
                if !self.allow.is_empty() && !self.allow.iter().any(|p| subsumes(p, pat)) {
                    return Err(format!(
                        "{child_label} cannot widen tool_policy.allow with '{pat}' outside {parent_label}"
                    ));
                }
                if !pat.contains('*')
                    && !pat.contains('?')
                    && self.deny.iter().any(|d| glob_match(d, pat))
                {
                    return Err(format!(
                        "{child_label} cannot allow '{pat}' denied by {parent_label}"
                    ));
                }
            }
            out.allow = child.allow.clone();
        }
        for d in &child.deny {
            if !out.deny.contains(d) {
                out.deny.push(d.clone());
            }
        }
        if !child.exempt.is_empty() {
            for ex in &child.exempt {
                let covered = if self.exempt.is_empty() {
                    ex == "return_output" && !self.deny.iter().any(|d| glob_match(d, ex))
                } else {
                    self.exempt.iter().any(|p| subsumes(p, ex))
                };
                if !covered {
                    return Err(format!(
                        "{child_label} cannot widen tool_policy.exempt with '{ex}' outside {parent_label}"
                    ));
                }
            }
            out.exempt = child.exempt.clone();
        }
        if !child.one_way_allow.is_empty() {
            for pat in &child.one_way_allow {
                if !self.one_way_allow.iter().any(|p| subsumes(p, pat)) {
                    return Err(format!(
                        "{child_label} cannot widen tool_policy.one_way_allow with '{pat}' outside {parent_label}"
                    ));
                }
            }
            out.one_way_allow = child.one_way_allow.clone();
        }
        if !child.allow_resources.is_empty() {
            if !self.allow_resources.is_empty() {
                for rule in &child.allow_resources {
                    if !self.allow_resources.contains(rule) {
                        return Err(format!(
                            "{child_label} cannot widen tool_policy.allow_resources outside {parent_label}"
                        ));
                    }
                }
            }
            out.allow_resources = child.allow_resources.clone();
        }
        for rule in &child.deny_resources {
            if !out.deny_resources.contains(rule) {
                out.deny_resources.push(rule.clone());
            }
        }
        if let Some(ref ca) = child.auto_mode {
            ca.validate().map_err(|e| format!("{child_label}: {e}"))?;
            let pa = self.auto_mode.clone().unwrap_or_default();
            if !pa.enabled && ca.enabled {
                return Err(format!(
                    "{child_label} cannot enable tool_policy.auto_mode.enabled over {parent_label}"
                ));
            }
            if ca.timeout_ms > pa.timeout_ms {
                return Err(format!(
                    "{child_label} cannot widen tool_policy.auto_mode.timeout_ms from {} to {}",
                    pa.timeout_ms, ca.timeout_ms
                ));
            }
            if ca.max_output_tokens > pa.max_output_tokens {
                return Err(format!(
                    "{child_label} cannot widen tool_policy.auto_mode.max_output_tokens from {} to {}",
                    pa.max_output_tokens, ca.max_output_tokens
                ));
            }
            if ca.min_confidence < pa.min_confidence {
                return Err(format!(
                    "{child_label} cannot lower tool_policy.auto_mode.min_confidence from {} to {}",
                    pa.min_confidence, ca.min_confidence
                ));
            }
            if ca.tainted_min_confidence < pa.tainted_min_confidence {
                return Err(format!(
                    "{child_label} cannot lower tool_policy.auto_mode.tainted_min_confidence from {} to {}",
                    pa.tainted_min_confidence, ca.tainted_min_confidence
                ));
            }
            if pa.judge_model.is_some()
                && ca.judge_model.is_some()
                && ca.judge_model != pa.judge_model
            {
                return Err(format!(
                    "{child_label} cannot override pinned tool_policy.auto_mode.judge_model from {parent_label}"
                ));
            }
            out.auto_mode = Some(pa.clamp_with(ca));
        }
        if let Some(ref child_defer) = child.defer_tools {
            out.defer_tools = match &out.defer_tools {
                Some(parent_defer) => {
                    let mut merged = parent_defer.clone();
                    for pat in child_defer {
                        if !merged.iter().any(|x| x == pat) {
                            merged.push(pat.clone());
                        }
                    }
                    Some(merged)
                }
                None => Some(child_defer.clone()),
            };
        }
        Ok(out)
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
        if let Some(ref am) = ov.auto_mode {
            out.auto_mode = Some(am.clone());
        }
        if ov.defer_tools.is_some() {
            out.defer_tools = ov.defer_tools.clone();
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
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
    #[serde(default)]
    pub auto_mode: super::auto_mode::AutoModeConfig,
    pub defer_tools: Option<Vec<String>>,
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
            auto_mode: super::auto_mode::AutoModeConfig::default(),
            defer_tools: None,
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
            auto_mode: None,
            defer_tools: self.defer_tools.clone(),
        }
    }
}

pub use impromptu_core::env_string_list;
