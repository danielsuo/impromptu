//! Programmatic, resource-scoped, taint-aware, and skill-aware [`ToolPolicy`] enforcement.

#[path = "../policy_resources.rs"]
mod policy_resources;
pub(crate) use policy_resources::{extract_shell_command_hosts, extract_tool_resource_accesses};
pub use policy_resources::{
    any_rule_denies_access, extract_tool_resource_access,
    has_unquoted_redirection_or_unclosed_quote, net_deny_matches_target, net_grant_covers_target,
    normalize_net_grant_target, rules_allow_access, scrub_url_userinfo, ResourceAction,
    ResourceScopeRule, ResourceTarget, ToolResourceAccess,
};

pub mod auto_mode;
mod config;
mod plugin;
#[cfg(test)]
mod tests;

pub use auto_mode::{
    build_auto_mode_envelope, canonicalize_tool_args, classify_auto_mode_ineligible,
    ensure_policy_audit_table, evaluate_auto_mode, load_auto_mode_config_from_path,
    load_auto_mode_config_opt_from_path, model_to_auto_mode_judge, parse_auto_mode_verdict,
    usage_from_reply, AutoModeConfig, AutoModeEnvelope, AutoModeJudgeFn, AutoModeJudgeInput,
    AutoModeJudgeOutput, AutoModeJudgeUsage, AutoModeTaintFlags, AutoModeTelemetryEvent,
    AutoModeTelemetryFn, AutoModeVerdict, PolicyAuditRecord, AUTO_MODE_AUDIT_EVENT,
    AUTO_MODE_AUDIT_TABLE,
};
pub use config::{
    allows_tool_patterns, anti_circumvention_denial, anti_circumvention_hard_denial,
    env_string_list, glob_match, parse_door_class_strict, DoorConfirmFn, RoleToolPolicyConfig,
    RuntimeAllowFn, RuntimeGrantQuery, ToolPolicyConfig, DEFAULT_DEFERRED_TOOL_PATTERNS,
    STATE_ELEV_NODES_GLOB, STATE_POLICY_TAINT, TOOL_POLICY_EVENTS, TOOL_POLICY_NAME,
};

use config::CheckFn;
use crate::local_io::config::{
    load_config_json, resolve_config_path, resolve_path, try_load_config, try_load_config_section,
};
use crate::local_io::stack::{canonical_root_check, parse_stack_entries, resolve_stack_config};
use impromptu_core::pkg::runtime::{match_role_iter, opt_trimmed};
use impromptu_core::agent::model::ensure_tool_call_auth_gate;
use impromptu_core::agent::{
    Model, ToolCall, TurnDirective, TurnState as State, TurnToolAuthorizer as ToolAuthorizer,
};
use impromptu_core::tool::{DoorClass, RolePolicyHook, RoleToolFilter};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Enforces `allow`/`deny`/`exempt`/custom checks, `DoorClass`, and active skill `allowed_patterns`.
#[derive(Clone)]
pub struct ToolPolicy {
    pub enabled: bool,
    pub allow: Vec<String>,
    /// Additional allow-list ceilings applied monotonically via [`ToolPolicy::clamp_with`].
    /// Every non-empty list in `allow_ceilings` must also match a tool name for it to be allowed.
    pub allow_ceilings: Vec<Vec<String>>,
    pub deny: Vec<String>,
    pub allow_resources: Vec<ResourceScopeRule>,
    /// Additional `(action, target)` resource ceilings applied monotonically via [`ToolPolicy::clamp_with`].
    pub allow_resource_ceilings: Vec<Vec<ResourceScopeRule>>,
    pub deny_resources: Vec<ResourceScopeRule>,
    pub exempt: Vec<String>,
    pub respect_skills: bool,
    pub max_door: Option<DoorClass>,
    pub one_way_allow: Vec<String>,
    /// Additional `one_way_allow` ceilings applied monotonically via [`ToolPolicy::clamp_with`].
    pub one_way_allow_ceilings: Vec<Vec<String>>,
    pub require_one_way_confirmation: bool,
    pub confirm_one_way: Option<DoorConfirmFn>,
    pub check: Option<CheckFn>,
    /// Optional runtime dynamic-grant checker (`ToolGrant` lookup outside `core/`).
    pub runtime_allow: Option<RuntimeAllowFn>,
    /// Opt-in taint-isolated model-as-authorizer behind `confirm_one_way` (disabled by default).
    pub auto_mode: AutoModeConfig,
    /// Tracks whether `auto_mode` was explicitly set by a role/operator/programmatic layer.
    #[doc(hidden)]
    pub auto_mode_configured: bool,
    /// Single-shot tool-less judge callback invoked only when `auto_mode.enabled == true`.
    pub auto_mode_judge: Option<AutoModeJudgeFn>,
    /// Optional telemetry attribution sink invoked after every `auto_mode` judge evaluation.
    pub auto_mode_telemetry: Option<AutoModeTelemetryFn>,
    /// Optional explicit override for tools deferred from top-level model `tool_specs` when
    /// `codemode` (`tool_search` + `tool_execute`) is authorized. `None` defers
    /// [`DEFAULT_DEFERRED_TOOL_PATTERNS`] when `codemode` is authorized; `Some(vec![])` exposes all.
    pub defer_tools: Option<Vec<String>>,
}

impl Default for ToolPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            allow: vec![],
            allow_ceilings: vec![],
            deny: vec![],
            allow_resources: vec![],
            allow_resource_ceilings: vec![],
            deny_resources: vec![],
            exempt: vec!["return_output".into()],
            respect_skills: true,
            max_door: None,
            one_way_allow: vec![],
            one_way_allow_ceilings: vec![],
            require_one_way_confirmation: false,
            confirm_one_way: None,
            check: None,
            runtime_allow: None,
            auto_mode: AutoModeConfig::default(),
            auto_mode_configured: false,
            auto_mode_judge: None,
            auto_mode_telemetry: None,
            defer_tools: None,
        }
    }
}

impl ToolPolicy {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Loads operator `[plugins.tool_policy]` overrides from `config_path` and applies them on
    /// top of `self` (including operator-only `enabled = false`).
    pub fn apply_config_path(
        mut self,
        config_path: Option<&std::path::Path>,
    ) -> Result<Self, String> {
        let Some(p) = config_path else {
            return Ok(self);
        };
        let cfg = try_load_config_section::<ToolPolicyConfig>(
            p,
            "plugins.tool_policy",
        )?;
        let auto_mode = load_auto_mode_config_opt_from_path(Some(p))?;
        if !cfg.enabled {
            self.enabled = false;
            return Ok(self);
        }
        let ov = cfg.into_role_override();
        if ov != RoleToolPolicyConfig::default() {
            self = self.clamp_with(&Self::from_role_config(&ov));
        }
        if let Some(op_am) = auto_mode {
            if self.auto_mode_configured {
                self.auto_mode = op_am.clamp_with(&self.auto_mode);
            } else {
                self.auto_mode = op_am;
                self.auto_mode_configured = true;
            }
        }
        Ok(self)
    }

    pub fn allow<I: IntoIterator<Item = S>, S: Into<String>>(mut self, p: I) -> Self {
        self.allow.extend(p.into_iter().map(Into::into));
        self
    }
    pub fn deny<I: IntoIterator<Item = S>, S: Into<String>>(mut self, p: I) -> Self {
        self.deny.extend(p.into_iter().map(Into::into));
        self
    }
    pub fn with_max_door(mut self, max_door: DoorClass) -> Self {
        self.max_door = Some(max_door);
        self
    }
    pub fn allow_one_way<I: IntoIterator<Item = S>, S: Into<String>>(mut self, p: I) -> Self {
        self.one_way_allow.extend(p.into_iter().map(Into::into));
        self
    }
    pub fn with_one_way_confirmation(mut self, require: bool) -> Self {
        self.require_one_way_confirmation = require;
        self
    }
    pub fn with_door_confirm(mut self, f: DoorConfirmFn) -> Self {
        self.confirm_one_way = Some(f);
        self
    }
    pub fn with_allow_resources<I: IntoIterator<Item = ResourceScopeRule>>(mut self, rules: I) -> Self {
        self.allow_resources.extend(rules);
        self
    }
    pub fn with_deny_resources<I: IntoIterator<Item = ResourceScopeRule>>(mut self, rules: I) -> Self {
        self.deny_resources.extend(rules);
        self
    }
    pub fn with_runtime_allow(mut self, f: RuntimeAllowFn) -> Self {
        self.runtime_allow = Some(f);
        self
    }
    pub fn with_auto_mode(mut self, cfg: AutoModeConfig) -> Self {
        self.auto_mode = cfg;
        self.auto_mode_configured = true;
        self
    }
    pub fn with_auto_mode_judge(mut self, judge: AutoModeJudgeFn) -> Self {
        self.auto_mode_judge = Some(judge);
        self
    }
    pub fn with_auto_mode_model(mut self, model: Arc<dyn Model>) -> Self {
        self.auto_mode_judge = Some(model_to_auto_mode_judge(model));
        self
    }
    pub fn with_auto_mode_telemetry(mut self, telemetry: AutoModeTelemetryFn) -> Self {
        self.auto_mode_telemetry = Some(telemetry);
        self
    }
    pub fn effective_max_door(&self, app: &State) -> Option<DoorClass> {
        if !self.enabled {
            return None;
        }
        if is_effectively_tainted(app) {
            Some(DoorClass::Read)
        } else {
            self.max_door
        }
    }
    pub fn is_tool_denied(&self, name: &str) -> bool {
        if !self.enabled {
            return false;
        }
        !self.deny.is_empty() && allows_tool_patterns(&self.deny, name)
    }

    /// Parses `IMP_TOOL_POLICY_MAX_DOOR` fail-closed: unknown non-empty values log a warning and
    /// restrict tools to [`DoorClass::Read`].
    pub fn parse_max_door_value(raw: &str) -> Option<DoorClass> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        match parse_door_class_strict(trimmed) {
            Ok(door) => Some(door),
            Err(_) => {
                eprintln!(
                    "[tool_policy] unknown IMP_TOOL_POLICY_MAX_DOOR='{trimmed}'; failing closed to 'read'"
                );
                Some(DoorClass::Read)
            }
        }
    }

    /// Builds a [`ToolPolicy`] from a declarative [`RoleToolPolicyConfig`].
    pub fn from_role_config(cfg: &RoleToolPolicyConfig) -> Self {
        let defaults = Self::default();
        Self {
            allow: cfg.allow.clone(),
            deny: cfg.deny.clone(),
            allow_resources: cfg.allow_resources.clone(),
            deny_resources: cfg.deny_resources.clone(),
            exempt: if cfg.exempt.is_empty() { defaults.exempt } else { cfg.exempt.clone() },
            respect_skills: cfg.respect_skills.unwrap_or(defaults.respect_skills),
            max_door: cfg.max_door,
            one_way_allow: cfg.one_way_allow.clone(),
            require_one_way_confirmation: cfg
                .require_one_way_confirmation
                .unwrap_or(defaults.require_one_way_confirmation),
            auto_mode: cfg.auto_mode.clone().unwrap_or_default(),
            auto_mode_configured: cfg.auto_mode.is_some(),
            defer_tools: cfg.defer_tools.clone(),
            ..defaults
        }
    }

    /// Monotonically clamps `self` with `clamp` — the returned policy is strictly at least as
    /// restrictive as both `self` and `clamp` (a clamp can never loosen `max_door`, remove a
    /// `deny`, widen `allow`, or disable `require_one_way_confirmation`).
    pub fn clamp_with(&self, clamp: &ToolPolicy) -> Self {
        let mut out = self.clone();
        out.enabled = self.enabled || clamp.enabled;
        out.max_door = match (self.max_door, clamp.max_door) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        for pat in &clamp.deny {
            if !out.deny.iter().any(|existing| existing == pat) {
                out.deny.push(pat.clone());
            }
        }
        if !clamp.deny.is_empty() {
            out.exempt.retain(|tool| !allows_tool_patterns(&clamp.deny, tool));
        }
        if !clamp.allow.is_empty() {
            out.exempt.retain(|tool| {
                clamp.exempt.iter().any(|e| e == tool) || allows_tool_patterns(&clamp.allow, tool)
            });
            if out.allow.is_empty() {
                out.allow = clamp.allow.clone();
            } else {
                out.allow_ceilings.push(clamp.allow.clone());
            }
        }
        for ceiling in &clamp.allow_ceilings {
            if !ceiling.is_empty() {
                out.exempt.retain(|tool| {
                    clamp.exempt.iter().any(|e| e == tool) || allows_tool_patterns(ceiling, tool)
                });
                out.allow_ceilings.push(ceiling.clone());
            }
        }
        if clamp.require_one_way_confirmation && clamp.one_way_allow.is_empty() {
            // `clamp` requires confirmation for every OneWay tool; clear all bypass allowlists.
            out.one_way_allow.clear();
            out.one_way_allow_ceilings.clear();
        } else if !clamp.one_way_allow.is_empty() {
            if out.one_way_allow.is_empty() && !self.require_one_way_confirmation {
                out.one_way_allow = clamp.one_way_allow.clone();
            } else if !out.one_way_allow.is_empty() {
                out.one_way_allow_ceilings.push(clamp.one_way_allow.clone());
            }
        }
        if !out.one_way_allow.is_empty() {
            for ceiling in &clamp.one_way_allow_ceilings {
                if !ceiling.is_empty() {
                    out.one_way_allow_ceilings.push(ceiling.clone());
                }
            }
        }
        out.require_one_way_confirmation =
            self.require_one_way_confirmation || clamp.require_one_way_confirmation;
        out.respect_skills = self.respect_skills || clamp.respect_skills;
        for rule in &clamp.deny_resources {
            if !out.deny_resources.iter().any(|existing| existing == rule) {
                out.deny_resources.push(rule.clone());
            }
        }
        if !clamp.allow_resources.is_empty() {
            if out.allow_resources.is_empty() {
                out.allow_resources = clamp.allow_resources.clone();
            } else {
                out.allow_resource_ceilings.push(clamp.allow_resources.clone());
            }
        }
        for ceiling in &clamp.allow_resource_ceilings {
            if !ceiling.is_empty() {
                out.allow_resource_ceilings.push(ceiling.clone());
            }
        }
        if out.confirm_one_way.is_none() {
            out.confirm_one_way = clamp.confirm_one_way.clone();
        }
        if out.check.is_none() {
            out.check = clamp.check.clone();
        }
        if out.runtime_allow.is_none() {
            out.runtime_allow = clamp.runtime_allow.clone();
        }
        if clamp.auto_mode_configured || clamp.auto_mode != AutoModeConfig::default() {
            out.auto_mode = self.auto_mode.clamp_with(&clamp.auto_mode);
            out.auto_mode_configured = self.auto_mode_configured || clamp.auto_mode_configured;
        }
        if out.auto_mode_judge.is_none() {
            out.auto_mode_judge = clamp.auto_mode_judge.clone();
        }
        if out.auto_mode_telemetry.is_none() {
            out.auto_mode_telemetry = clamp.auto_mode_telemetry.clone();
        }
        out.defer_tools = match (&self.defer_tools, &clamp.defer_tools) {
            (Some(a), Some(b)) => {
                let mut merged = a.clone();
                for pat in b {
                    if !merged.iter().any(|x| x == pat) {
                        merged.push(pat.clone());
                    }
                }
                Some(merged)
            }
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        out
    }

    /// Resolves a role policy from optional `[roles.<name>.tool_policy]` / `[tool_policy]` config
    /// and built-in role defaults (`chat`, `reviewer`, `worker`, `lead`).
    ///
    /// Custom/unknown agent types without an explicit `[tool_policy]` always fail closed to
    /// [`RoleToolPolicyConfig::fail_closed_default`] (`max_door = "read"`,
    /// `deny = ["run_shell_command"]`), even when `apply_role_defaults` is `false`, so a newly
    /// added agent type never silently inherits an unrestricted ceiling. When a custom agent type
    /// declares an explicit `[tool_policy]`, that table is applied directly.
    pub fn resolve_for_role(
        role: Option<&str>,
        configured: Option<&RoleToolPolicyConfig>,
        apply_role_defaults: bool,
    ) -> Self {
        let clean_role = role.map(str::trim).filter(|r| !r.is_empty());
        let is_custom = clean_role.is_some_and(|r| !RoleToolPolicyConfig::is_standard_role(r));
        if is_custom {
            return match configured {
                Some(ov) => Self::from_role_config(ov),
                None => Self::from_role_config(&RoleToolPolicyConfig::fail_closed_default()),
            };
        }
        let baseline = if apply_role_defaults {
            clean_role.map(RoleToolPolicyConfig::default_for_role)
        } else {
            None
        };
        match (baseline, configured) {
            (Some(base), Some(ov)) => Self::from_role_config(&base.merge_override(ov)),
            (Some(base), None) => Self::from_role_config(&base),
            (None, Some(ov)) => Self::from_role_config(ov),
            (None, None) => Self::default(),
        }
    }

    /// Resolves a role ceiling and monotonically clamps it with `IMP_TOOL_POLICY_*` env vars.
    pub fn from_role_and_env(
        role: Option<&str>,
        configured: Option<&RoleToolPolicyConfig>,
        apply_role_defaults: bool,
    ) -> Self {
        let is_custom = role
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .is_some_and(|r| !RoleToolPolicyConfig::is_standard_role(r));
        let role_policy = Self::resolve_for_role(role, configured, apply_role_defaults);
        let env_policy = Self::from_env();
        if configured.is_none() && !apply_role_defaults && !is_custom {
            return env_policy;
        }
        role_policy.clamp_with(&env_policy)
    }

    pub fn from_env() -> Self {
        let mut policy = Self::default();
        if let Some(allow) = env_string_list("IMP_TOOL_POLICY_ALLOW") {
            policy.allow = allow;
        }
        if let Some(deny) = env_string_list("IMP_TOOL_POLICY_DENY") {
            policy.deny = deny;
        }
        if let Some(exempt) = env_string_list("IMP_TOOL_POLICY_EXEMPT") {
            policy.exempt = exempt;
        }
        if let Ok(v) = std::env::var("IMP_TOOL_RESPECT_SKILLS") {
            policy.respect_skills = !matches!(v.trim(), "0" | "false" | "FALSE");
        }
        if let Ok(v) = std::env::var("IMP_TOOL_POLICY_MAX_DOOR") {
            policy.max_door = Self::parse_max_door_value(&v);
        }
        if let Some(ow) = env_string_list("IMP_TOOL_POLICY_ONE_WAY_ALLOW") {
            policy.one_way_allow = ow;
        }
        if let Ok(v) = std::env::var("IMP_TOOL_CONFIRM_ONE_WAY") {
            policy.require_one_way_confirmation = matches!(v.trim(), "1" | "true" | "TRUE");
        }
        policy
    }

    pub fn with_defer_tools<I: IntoIterator<Item = S>, S: Into<String>>(mut self, p: I) -> Self {
        self.defer_tools = Some(p.into_iter().map(Into::into).collect());
        self
    }

    pub fn filter_tool_names(&self, app: &State) -> Option<Vec<String>> {
        self.filter_tool_names_with_doors(app, &BTreeMap::new())
    }

    pub fn filter_tool_names_with_doors(
        &self,
        app: &State,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        if !self.enabled {
            return None;
        }
        let sk = active_skill_allowance(self, app);
        if self.allow.is_empty()
            && self.allow_ceilings.is_empty()
            && self.deny.is_empty()
            && sk.is_none()
            && self.max_door.is_none()
            && !is_effectively_tainted(app)
        {
            return None;
        }
        let candidates: BTreeSet<String> = if doors.is_empty() {
            app.tool_specs
                .iter()
                .filter_map(|t| t["name"].as_str())
                .map(str::to_string)
                .collect()
        } else {
            doors.keys().cloned().collect()
        };
        Some(
            candidates
                .into_iter()
                .filter(|n| {
                    let door = doors.get(n).copied().unwrap_or_default();
                    check_allowed(self, sk.as_ref(), n).is_ok()
                        && check_max_door(self, app, n, door).is_ok()
                })
                .collect(),
        )
    }

    /// Returns the prefix-stable subset of authorized tools exposed directly in top-level model
    /// `tool_specs`, deferring secondary tools when `defer_tools` is configured or when
    /// `codemode` (`tool_search` + `tool_execute`) is authorized.
    pub fn filter_visible_tool_names_with_doors(
        &self,
        app: &State,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        let authorized = self.filter_tool_names_with_doors(app, doors);
        let candidates: BTreeSet<String> = match &authorized {
            Some(list) => list.iter().cloned().collect(),
            None if !doors.is_empty() => doors.keys().cloned().collect(),
            None => app
                .tool_specs
                .iter()
                .filter_map(|t| t["name"].as_str())
                .map(str::to_string)
                .collect(),
        };
        let has_codemode =
            candidates.contains("tool_search") && candidates.contains("tool_execute");
        let defer_patterns: Vec<&str> = match &self.defer_tools {
            Some(explicit) if explicit.is_empty() || !has_codemode => return authorized,
            Some(explicit) => explicit.iter().map(String::as_str).collect(),
            None if has_codemode => DEFAULT_DEFERRED_TOOL_PATTERNS.to_vec(),
            None => return authorized,
        };
        let should_keep = |name: &str| -> bool {
            if matches!(name, "return_output" | "tool_search" | "tool_execute") {
                return true;
            }
            !defer_patterns.iter().any(|pat| glob_match(pat, name))
        };
        Some(candidates.into_iter().filter(|n| should_keep(n)).collect())
    }

    pub fn check_call(&self, app: &State, tc: &ToolCall) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        check_allowed(self, active_skill_allowance(self, app).as_ref(), &tc.name)
            .map_err(|r| anti_circumvention_denial(&r))?;
        self.check.as_ref().map_or(Ok(()), |f| f(tc))
    }

    pub async fn check_call_with_door(
        &self,
        app: &State,
        tc: &ToolCall,
        door: DoorClass,
    ) -> Result<(), String> {
        self.check_call_with_door_and_runtime(app, tc, door, None).await
    }

    pub async fn check_call_with_door_and_runtime(
        &self,
        app: &State,
        tc: &ToolCall,
        door: DoorClass,
        runtime: Option<&crate::tool_access::ToolAccessRuntime>,
    ) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let resources = extract_tool_resource_accesses(tc);
        // Hard non-escalatable blocks: taint clamp, explicit tool deny, and explicit resource deny.
        if is_effectively_tainted(app) && door != DoorClass::Read && tc.name != "return_output" {
            return Err(anti_circumvention_denial(&format!(
                "tainted turn restricts '{}' ({}) to read-only tools",
                tc.name,
                door.as_str()
            )));
        }
        let is_exempt = self.exempt.iter().any(|e| e == &tc.name);
        if !is_exempt && !self.deny.is_empty() && allows_tool_patterns(&self.deny, &tc.name) {
            return Err(anti_circumvention_denial(&format!(
                "tool '{}' blocked by policy deny list",
                tc.name
            )));
        }
        for acc in &resources {
            if any_rule_denies_access(&self.deny_resources, &tc.name, acc) {
                return Err(anti_circumvention_denial(&format!(
                    "tool '{}' target '{}' blocked by deny_resources",
                    tc.name, acc.raw_target
                )));
            }
        }

        // Escalatable checks: allowlists, max_door, and allow_resources.
        let sk = active_skill_allowance(self, app);
        let base_res = check_allowed(self, sk.as_ref(), &tc.name)
            .and_then(|()| check_max_door(self, app, &tc.name, door));
        let failing_resources: Vec<(&ToolResourceAccess, String)> = resources
            .iter()
            .filter_map(|acc| {
                check_allow_resources(self, &tc.name, Some(acc))
                    .err()
                    .map(|reason| (acc, reason))
            })
            .collect();
        let mut grant_queries: Vec<(Option<&ToolResourceAccess>, &str)> = Vec::new();
        if let Err(ref base_reason) = base_res {
            if resources.is_empty() {
                grant_queries.push((None, base_reason.as_str()));
            } else {
                // Check failing targets first so a grant for an allowed target
                // cannot authorize (or be consumed ahead of) a disallowed one.
                for (acc, _) in &failing_resources {
                    grant_queries.push((Some(*acc), base_reason.as_str()));
                }
                for acc in &resources {
                    if !failing_resources.iter().any(|(f, _)| *f == acc) {
                        grant_queries.push((Some(acc), base_reason.as_str()));
                    }
                }
            }
        } else {
            for (acc, reason) in &failing_resources {
                grant_queries.push((Some(*acc), reason.as_str()));
            }
        }
        let needs_one_way =
            door == DoorClass::OneWay && !is_exempt && !is_one_way_allowed(self, &tc.name);
        let mut granted_by_runtime = false;
        if !grant_queries.is_empty() {
            let Some(allow_fn) = self.runtime_allow.as_ref() else {
                return Err(anti_circumvention_denial(grant_queries[0].1));
            };
            for &(resource, reason) in &grant_queries {
                let q = RuntimeGrantQuery { app, call: tc, door, resource };
                if !allow_fn(&q) {
                    return Err(anti_circumvention_denial(reason));
                }
            }
            granted_by_runtime = !needs_one_way
                || resources
                    .iter()
                    .filter(|acc| !grant_queries.iter().any(|(r, _)| *r == Some(*acc)))
                    .all(|acc| {
                        allow_fn(&RuntimeGrantQuery { app, call: tc, door, resource: Some(acc) })
                    });
        } else if needs_one_way {
            if let Some(allow_fn) = self.runtime_allow.as_ref() {
                granted_by_runtime = if resources.is_empty() {
                    allow_fn(&RuntimeGrantQuery { app, call: tc, door, resource: None })
                } else {
                    resources.iter().all(|acc| {
                        allow_fn(&RuntimeGrantQuery { app, call: tc, door, resource: Some(acc) })
                    })
                };
            }
        }

        self.check.as_ref().map_or(Ok(()), |f| f(tc))?;
        if door == DoorClass::OneWay
            && !is_exempt
            && !is_one_way_allowed(self, &tc.name)
            && !granted_by_runtime
        {
            if self.auto_mode.enabled {
                return evaluate_auto_mode(self, app, tc, door, runtime).await;
            }
            if let Some(confirm) = &self.confirm_one_way {
                confirm(tc, door).await.map_err(|e| {
                    anti_circumvention_denial(&format!(
                        "one-way door confirmation refused/failed for '{}': {e}",
                        tc.name
                    ))
                })?;
            } else if self.require_one_way_confirmation {
                return Err(anti_circumvention_denial(&format!(
                    "one-way door tool '{}' requires explicit confirmation or policy allow",
                    tc.name
                )));
            }
        }
        Ok(())
    }
}

fn is_one_way_allowed(p: &ToolPolicy, name: &str) -> bool {
    !p.one_way_allow.is_empty()
        && allows_tool_patterns(&p.one_way_allow, name)
        && p.one_way_allow_ceilings
            .iter()
            .all(|ceiling| !ceiling.is_empty() && allows_tool_patterns(ceiling, name))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SkillAllowanceSlice {
    enforce_allowed: bool,
    allowed_patterns: Vec<String>,
}

fn active_skill_allowance(p: &ToolPolicy, app: &State) -> Option<SkillAllowanceSlice> {
    p.respect_skills
        .then(|| {
            app.plugin_state
                .get("skills")
                .and_then(|v| serde_json::from_value::<SkillAllowanceSlice>(v.clone()).ok())
                .unwrap_or_default()
        })
        .filter(|s| s.enforce_allowed && !s.allowed_patterns.is_empty())
}

/// Defense-in-depth taint check treating a committed `computer.taint_pending`
/// observation flag as tainted even before `tool.done` / `step.start` flips
/// `TurnState.tainted` (`specs/computer-use.md` §1.1).
pub(crate) fn is_effectively_tainted(app: &State) -> bool {
    app.tainted
        || app
            .plugin_state
            .get("computer.taint_pending")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
}

fn check_max_door(p: &ToolPolicy, app: &State, name: &str, door: DoorClass) -> Result<(), String> {
    if name == "return_output" {
        return Ok(());
    }
    if is_effectively_tainted(app) && door != DoorClass::Read {
        return Err(format!(
            "tainted turn restricts '{name}' ({}) to read-only tools",
            door.as_str()
        ));
    }
    if p.exempt.iter().any(|e| e == name) {
        return Ok(());
    }
    if let Some(max_door) = p.effective_max_door(app) {
        if door > max_door {
            return Err(format!(
                "tool '{name}' ({}) blocked by max_door policy ({})",
                door.as_str(),
                max_door.as_str()
            ));
        }
    }
    Ok(())
}

fn check_allow_resources(
    p: &ToolPolicy,
    name: &str,
    access: Option<&ToolResourceAccess>,
) -> Result<(), String> {
    let Some(acc) = access else {
        return Ok(());
    };
    if !p.allow_resources.is_empty() && !rules_allow_access(&p.allow_resources, name, acc) {
        return Err(format!(
            "tool '{name}' ({} target '{}') is outside allow_resources scope",
            acc.action.as_str(),
            acc.raw_target
        ));
    }
    for ceiling in &p.allow_resource_ceilings {
        if !ceiling.is_empty() && !rules_allow_access(ceiling, name, acc) {
            return Err(format!(
                "tool '{name}' ({} target '{}') is outside allow_resources ceiling",
                acc.action.as_str(),
                acc.raw_target
            ));
        }
    }
    Ok(())
}

fn check_allowed(
    p: &ToolPolicy,
    sk: Option<&SkillAllowanceSlice>,
    name: &str,
) -> Result<(), String> {
    if p.exempt.iter().any(|e| e == name) {
        return Ok(());
    }
    if !p.deny.is_empty() && allows_tool_patterns(&p.deny, name) {
        return Err(format!("tool '{name}' blocked by policy deny list"));
    }
    let m = |pats: &[String]| format!("tool '{name}' blocked by {pats:?}");
    if !allows_tool_patterns(&p.allow, name) {
        return Err(m(&p.allow));
    }
    for ceiling in &p.allow_ceilings {
        if !allows_tool_patterns(ceiling, name) {
            return Err(m(ceiling));
        }
    }
    if let Some(s) = sk {
        if !allows_tool_patterns(&s.allowed_patterns, name) {
            return Err(m(&s.allowed_patterns));
        }
    }
    Ok(())
}

impl ToolAuthorizer for ToolPolicy {
    fn filter_tool_names(
        &self,
        state: &State,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        self.filter_tool_names_with_doors(state, doors)
    }

    fn filter_visible_tool_names(
        &self,
        state: &State,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        self.filter_visible_tool_names_with_doors(state, doors)
    }

    fn check_call<'a>(
        &'a self,
        state: &'a State,
        call: &'a ToolCall,
        door: DoorClass,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(self.check_call_with_door(state, call, door))
    }

    fn check_call_dry_run<'a>(
        &'a self,
        state: &'a State,
        call: &'a ToolCall,
        door: DoorClass,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let mut dry = self.clone();
            dry.confirm_one_way = None;
            dry.check_call_with_door(state, call, door).await
        })
    }
}

/// Extension trait attaching [`ToolPolicy`] onto [`impromptu_core::Context`] via
/// [`impromptu_core::Context::extensions`] and [`ToolAuthorizer`].
pub trait ContextPolicyExt {
    fn tool_policy(&self) -> ToolPolicy;
    fn set_tool_policy(&mut self, policy: ToolPolicy) -> &mut Self;
    fn with_tool_policy(self, policy: ToolPolicy) -> Self;
}

impl ContextPolicyExt for impromptu_core::Context {
    fn tool_policy(&self) -> ToolPolicy {
        self.extensions.get::<ToolPolicy>().map(|p| (*p).clone()).unwrap_or_default()
    }

    fn set_tool_policy(&mut self, policy: ToolPolicy) -> &mut Self {
        self.register_ext_merger::<TurnDirective>(TurnDirective::merge);
        ensure_tool_call_auth_gate(self);
        let role_hook: Arc<dyn RolePolicyHook> = Arc::new(ServicesRolePolicyHook);
        self.extensions.insert(role_hook);
        self.extensions.insert(policy);
        if let Some(shared) = self.extensions.get::<ToolPolicy>() {
            let auth: Arc<dyn ToolAuthorizer> = shared;
            self.extensions.insert(auth);
        }
        self
    }

    fn with_tool_policy(mut self, policy: ToolPolicy) -> Self {
        self.set_tool_policy(policy);
        self
    }
}

const MAX_AGENT_POLICY_EXTENDS_DEPTH: usize = 8;

/// Strictly parses a declarative `[tool_policy]` JSON table into [`RoleToolPolicyConfig`].
pub fn parse_role_tool_policy_value(
    val: &serde_json::Value,
    label: &str,
) -> Result<RoleToolPolicyConfig, String> {
    if !val.is_object() {
        return Err(format!("invalid {label}: expected a table"));
    }
    serde_json::from_value::<RoleToolPolicyConfig>(val.clone())
        .map_err(|e| format!("invalid {label}: {e}"))
}

/// Parses and monotonically narrows an ordered bottom-to-top list of `(label, tool_policy_value)`
/// layers into a single [`RoleToolPolicyConfig`], failing closed on malformed tables or widening.
pub fn narrow_role_tool_policy_layers(
    layers: &[(String, serde_json::Value)],
) -> Result<Option<RoleToolPolicyConfig>, String> {
    let mut acc: Option<(String, RoleToolPolicyConfig)> = None;
    for (label, val) in layers {
        let parsed = parse_role_tool_policy_value(val, label)?;
        acc = Some(match acc {
            None => (label.clone(), parsed),
            Some((prev_label, prev_cfg)) => {
                let narrowed = prev_cfg.narrow_with(&parsed, &prev_label, label)?;
                let next_label = if narrowed != prev_cfg { label.clone() } else { prev_label };
                (next_label, narrowed)
            }
        });
    }
    Ok(acc.map(|(_, cfg)| cfg))
}

fn validate_agent_type_id_slug(raw: &str) -> Result<(), String> {
    if raw.is_empty() || raw.len() > 123 {
        return Err(format!("invalid agent type id '{raw}'"));
    }
    let mut depth = 0usize;
    for seg in raw.split('/') {
        depth += 1;
        if depth > 8 || seg.is_empty() || seg.len() > 64 {
            return Err(format!("invalid agent type id '{raw}': invalid segment '{seg}'"));
        }
        let b = seg.as_bytes();
        if !b[0].is_ascii_lowercase()
            || !b[1..]
                .iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
        {
            return Err(format!("invalid agent type id '{raw}': invalid segment '{seg}'"));
        }
    }
    if matches!(raw, "owner" | "admin" | "editor" | "revoked") {
        return Err(format!("agent type id '{raw}' is reserved"));
    }
    Ok(())
}

fn resolve_policy_dir(
    raw: &str,
    base_dir: Option<&std::path::Path>,
    confine_root: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(format!("invalid path '{trimmed}'"));
    }
    if let Some(root) = confine_root {
        let p = std::path::Path::new(trimmed);
        if p.is_absolute()
            || trimmed.starts_with('~')
            || p.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            return Err(format!(
                "path '{trimmed}' escapes confined bundle root '{}'",
                root.display()
            ));
        }
        let full = base_dir.unwrap_or(root).join(p);
        if std::fs::symlink_metadata(&full).is_ok() {
            canonical_root_check(&full, root)?;
        }
        return Ok(full);
    }
    let expanded =
        resolve_path(trimmed).ok_or_else(|| format!("invalid path '{trimmed}'"))?;
    Ok(if expanded.is_relative() {
        base_dir.map_or_else(|| expanded.clone(), |b| b.join(&expanded))
    } else {
        expanded
    })
}

struct LocatedAgentEntry {
    table: Option<serde_json::Map<String, serde_json::Value>>,
    base_dir: Option<std::path::PathBuf>,
    confine_root: Option<std::path::PathBuf>,
    discovered_bundle: Option<std::path::PathBuf>,
    is_legacy_role: bool,
}

fn locate_agent_entry(
    agents: &serde_json::Map<String, serde_json::Value>,
    roles: Option<&serde_json::Map<String, serde_json::Value>>,
    root_dir: Option<&std::path::Path>,
    path: &std::path::Path,
    id: &str,
) -> Result<Option<LocatedAgentEntry>, String> {
    validate_agent_type_id_slug(id)?;
    let root_table = match agents.get(id) {
        Some(v) => Some(
            v.as_object()
                .cloned()
                .ok_or_else(|| format!("invalid [agents.{id}] in {}: expected table", path.display()))?,
        ),
        None => None,
    };
    let mut discovered_bundle = None;
    let mut local_table = None;
    let mut local_base = None;
    let mut local_confine = None;
    if let Some((parent_id, leaf)) = id.rsplit_once('/') {
        if let Some(parent) = locate_agent_entry(agents, roles, root_dir, path, parent_id)? {
            let parent_bundle = match parent
                .table
                .as_ref()
                .and_then(|t| t.get("bundle"))
                .and_then(serde_json::Value::as_str)
            {
                Some(b) => Some(resolve_policy_dir(
                    b,
                    parent.base_dir.as_deref(),
                    parent.confine_root.as_deref(),
                )?),
                None => parent.discovered_bundle.clone(),
            };
            if let Some(pdir) = parent_bundle.filter(|d| d.is_dir()) {
                let nested_root = pdir.join("agents");
                let child_dir = nested_root.join(leaf);
                if std::fs::symlink_metadata(&child_dir).is_ok() {
                    canonical_root_check(&nested_root, &pdir)?;
                    let canon = canonical_root_check(&child_dir, &nested_root)?;
                    if canon.is_dir() {
                        discovered_bundle = Some(child_dir);
                        local_confine = Some(pdir.clone());
                    }
                }
                let pcfg_path = pdir.join("config.toml");
                if pcfg_path.is_file() {
                    let pcfg = load_config_json(&pcfg_path)?;
                    if let Some(raw_child) = pcfg.get("agents").and_then(|a| a.get(leaf)) {
                        let obj = raw_child.as_object().cloned().ok_or_else(|| {
                            format!(
                                "invalid [agents.{leaf}] in {}: expected table",
                                pcfg_path.display()
                            )
                        })?;
                        local_table = Some(obj);
                        local_base = Some(pdir.clone());
                        local_confine = Some(pdir);
                    }
                }
            }
        }
    }
    if let Some(tbl) = root_table {
        return Ok(Some(LocatedAgentEntry {
            table: Some(tbl),
            base_dir: root_dir.map(std::path::Path::to_path_buf),
            confine_root: None,
            discovered_bundle,
            is_legacy_role: false,
        }));
    }
    if local_table.is_some() || discovered_bundle.is_some() {
        return Ok(Some(LocatedAgentEntry {
            table: local_table,
            base_dir: local_base.or_else(|| discovered_bundle.clone()),
            confine_root: local_confine,
            discovered_bundle,
            is_legacy_role: false,
        }));
    }
    if let Some(rmap) = roles {
        if let Some(rv) = match_role_iter(rmap.iter(), Some(id)) {
            let obj = rv.as_object().cloned().ok_or_else(|| {
                format!("invalid [roles.{id}] in {}: expected table", path.display())
            })?;
            return Ok(Some(LocatedAgentEntry {
                table: Some(obj),
                base_dir: root_dir.map(std::path::Path::to_path_buf),
                confine_root: None,
                discovered_bundle: None,
                is_legacy_role: true,
            }));
        }
    }
    Ok(None)
}

#[derive(Clone, Copy)]
struct AgentLookupCtx<'a> {
    agents: &'a serde_json::Map<String, serde_json::Value>,
    roles: Option<&'a serde_json::Map<String, serde_json::Value>>,
    root_dir: Option<&'a std::path::Path>,
    path: &'a std::path::Path,
}

fn collect_agent_extends_order(
    ctx: AgentLookupCtx<'_>,
    cur: &str,
    visiting: &mut Vec<String>,
    visited: &mut std::collections::BTreeSet<String>,
    out: &mut Vec<(String, LocatedAgentEntry)>,
) -> Result<(), String> {
    let AgentLookupCtx { agents, roles, root_dir, path } = ctx;
    if let Some(pos) = visiting.iter().position(|x| x == cur) {
        let cycle = visiting[pos..]
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(cur))
            .collect::<Vec<_>>()
            .join(" -> ");
        return Err(format!("agent type extends cycle detected: {cycle}"));
    }
    if visited.contains(cur) {
        return Ok(());
    }
    if visiting.len() > MAX_AGENT_POLICY_EXTENDS_DEPTH {
        return Err(format!(
            "agent type extends depth exceeds maximum of {MAX_AGENT_POLICY_EXTENDS_DEPTH}"
        ));
    }
    let Some(entry) = locate_agent_entry(agents, roles, root_dir, path, cur)? else {
        return Err(format!("unknown agent type '{cur}' in {}", path.display()));
    };
    visiting.push(cur.to_string());
    if !entry.is_legacy_role {
        if let Some(ext) = entry
            .table
            .as_ref()
            .and_then(|t| t.get("extends"))
            .filter(|v| !v.is_null())
        {
            let parents: Vec<&str> = match ext {
                serde_json::Value::String(s) => vec![s.as_str()],
                serde_json::Value::Array(arr) => arr
                    .iter()
                    .map(|v| {
                        v.as_str().ok_or_else(|| {
                            format!("invalid [agents.{cur}].extends in {}: expected string", path.display())
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                _ => {
                    return Err(format!(
                        "invalid [agents.{cur}].extends in {}: expected string or array",
                        path.display()
                    ));
                }
            };
            for raw_p in parents {
                validate_agent_type_id_slug(raw_p).map_err(|e| {
                    format!("agent type '{cur}' has invalid extends target '{raw_p}': {e}")
                })?;
                let mut target = raw_p.to_string();
                if !raw_p.contains('/') {
                    if let Some((scope, _)) = cur.rsplit_once('/') {
                        let scoped = format!("{scope}/{raw_p}");
                        if locate_agent_entry(agents, roles, root_dir, path, &scoped)?.is_some() {
                            target = scoped;
                        }
                    }
                }
                if locate_agent_entry(agents, roles, root_dir, path, &target)?.is_none() {
                    let chain = visiting
                        .iter()
                        .map(String::as_str)
                        .chain(std::iter::once(raw_p))
                        .collect::<Vec<_>>()
                        .join(" -> ");
                    return Err(format!(
                        "agent type '{cur}' extends unknown base type '{raw_p}' (path: {chain})"
                    ));
                }
                collect_agent_extends_order(ctx, &target, visiting, visited, out)?;
            }
        }
    }
    visiting.pop();
    visited.insert(cur.to_string());
    out.push((cur.to_string(), entry));
    Ok(())
}

fn check_agent_role_conflicts(
    agents: &serde_json::Map<String, serde_json::Value>,
    roles: Option<&serde_json::Map<String, serde_json::Value>>,
    path: &std::path::Path,
) -> Result<(), String> {
    if let Some(rmap) = roles {
        for raw_key in rmap.keys() {
            let folded = raw_key.trim().to_ascii_lowercase();
            if agents.contains_key(&folded) {
                return Err(format!(
                    "conflicting agent definition in {}: both [roles.{raw_key}] and [agents.{folded}] are defined; remove legacy [roles.{raw_key}]",
                    path.display()
                ));
            }
        }
    }
    Ok(())
}

fn push_bundle_dir_tool_policy(
    dir: &std::path::Path,
    layers: &mut Vec<(String, serde_json::Value)>,
) -> Result<(), String> {
    let cfg_file = dir.join("config.toml");
    if !cfg_file.is_file() {
        return Ok(());
    }
    let cfg = load_config_json(&cfg_file)?;
    if let Some(tp) = cfg.get("tool_policy").filter(|v| !v.is_null()) {
        layers.push((format!("{} [tool_policy]", cfg_file.display()), tp.clone()));
    }
    Ok(())
}

fn resolve_agent_tool_policy_inner(
    root: &serde_json::Value,
    agents: &serde_json::Map<String, serde_json::Value>,
    roles: Option<&serde_json::Map<String, serde_json::Value>>,
    path: &std::path::Path,
    id: &str,
) -> Result<Option<RoleToolPolicyConfig>, String> {
    let root_dir = path.parent().filter(|p| !p.as_os_str().is_empty());
    let mut visiting = Vec::new();
    let mut visited = std::collections::BTreeSet::new();
    let mut order = Vec::new();
    let lookup = AgentLookupCtx { agents, roles, root_dir, path };
    collect_agent_extends_order(lookup, id, &mut visiting, &mut visited, &mut order)?;

    let mut layers: Vec<(String, serde_json::Value)> = Vec::new();
    let base_entries = parse_stack_entries(root, root_dir)?;
    if !base_entries.is_empty() {
        let stack_cfg = resolve_stack_config(&base_entries)?;
        if let Some(tp) = stack_cfg.get("tool_policy").filter(|v| !v.is_null()) {
            layers.push(("base.[tool_policy]".into(), tp.clone()));
        }
    }

    let mut implicit_parent_ceiling: Option<(String, RoleToolPolicyConfig)> = None;
    let is_legacy_target = order.last().is_some_and(|(_, e)| e.is_legacy_role);
    if !is_legacy_target {
        if let Some((parent_id, _)) = id.rsplit_once('/') {
            if !order.iter().any(|(aid, _)| aid == parent_id)
                && locate_agent_entry(agents, roles, root_dir, path, parent_id)?.is_some()
            {
                let mut pv = Vec::new();
                let mut ps = std::collections::BTreeSet::new();
                let mut po = Vec::new();
                collect_agent_extends_order(lookup, parent_id, &mut pv, &mut ps, &mut po)?;
                if !po.iter().any(|(aid, _)| aid == id) {
                    if let Some(ptp) =
                        resolve_agent_tool_policy_inner(root, agents, roles, path, parent_id)?
                    {
                        let val = serde_json::to_value(&ptp).map_err(|e| {
                            format!("serialize [agents.{parent_id}].tool_policy: {e}")
                        })?;
                        layers.push((format!("[agents.{parent_id}].tool_policy"), val));
                    } else if !RoleToolPolicyConfig::is_standard_role(parent_id) {
                        implicit_parent_ceiling = Some((
                            format!("[agents.{parent_id}] fail-closed default"),
                            RoleToolPolicyConfig::fail_closed_default(),
                        ));
                    }
                }
            }
        }
    }

    for (aid, entry) in &order {
        if entry.is_legacy_role {
            if let Some(tp) = entry
                .table
                .as_ref()
                .and_then(|t| t.get("tool_policy"))
                .filter(|v| !v.is_null())
            {
                layers.push((
                    format!("[roles.{aid}.tool_policy] in {}", path.display()),
                    tp.clone(),
                ));
            }
            continue;
        }
        let explicit_bundle = match entry
            .table
            .as_ref()
            .and_then(|t| t.get("bundle"))
            .filter(|v| !v.is_null())
        {
            Some(v) => {
                let s = v.as_str().ok_or_else(|| {
                    format!("invalid [agents.{aid}].bundle in {}: expected string", path.display())
                })?;
                let d =
                    resolve_policy_dir(s, entry.base_dir.as_deref(), entry.confine_root.as_deref())?;
                if !d.is_dir() {
                    return Err(format!(
                        "agent type '{aid}' bundle directory '{}' does not exist",
                        d.display()
                    ));
                }
                Some(d)
            }
            None => None,
        };
        if let Some(ref disc) = entry.discovered_bundle {
            if explicit_bundle.as_ref() != Some(disc) && disc.is_dir() {
                push_bundle_dir_tool_policy(disc, &mut layers)?;
            }
        }
        if let Some(ref bdir) = explicit_bundle {
            push_bundle_dir_tool_policy(bdir, &mut layers)?;
        }
        if let Some(raw_layers) = entry
            .table
            .as_ref()
            .and_then(|t| t.get("layers"))
            .filter(|v| !v.is_null())
        {
            let arr = raw_layers.as_array().ok_or_else(|| {
                format!("invalid [agents.{aid}].layers in {}: expected array", path.display())
            })?;
            for (i, item) in arr.iter().enumerate() {
                let s = item.as_str().ok_or_else(|| {
                    format!(
                        "invalid [agents.{aid}].layers[{i}] in {}: expected string",
                        path.display()
                    )
                })?;
                let d =
                    resolve_policy_dir(s, entry.base_dir.as_deref(), entry.confine_root.as_deref())?;
                if !d.is_dir() {
                    return Err(format!(
                        "agent type '{aid}' layer directory '{}' does not exist",
                        d.display()
                    ));
                }
                push_bundle_dir_tool_policy(&d, &mut layers)?;
            }
        }
        if let Some(ref tbl) = entry.table {
            let cfg_tp = tbl
                .get("config")
                .and_then(|c| c.get("tool_policy"))
                .filter(|v| !v.is_null());
            let short_tp = tbl.get("tool_policy").filter(|v| !v.is_null());
            if cfg_tp.is_some() && short_tp.is_some() {
                return Err(format!(
                    "invalid [agents.{aid}] in {}: cannot specify both tool_policy and config.tool_policy",
                    path.display()
                ));
            }
            if let Some(tp) = cfg_tp {
                layers.push((
                    format!("[agents.{aid}.config.tool_policy] in {}", path.display()),
                    tp.clone(),
                ));
            }
            if let Some(tp) = short_tp {
                layers.push((
                    format!("[agents.{aid}.tool_policy] in {}", path.display()),
                    tp.clone(),
                ));
            }
        }
    }

    let resolved = narrow_role_tool_policy_layers(&layers)?;
    match (implicit_parent_ceiling, resolved) {
        (Some((ceil_lbl, ceil_cfg)), Some(child_cfg)) => ceil_cfg
            .narrow_with(&child_cfg, &ceil_lbl, &format!("[agents.{id}].tool_policy"))
            .map(Some),
        (_, other) => Ok(other),
    }
}

/// Resolves an agent type's configured `model` from `[agents.<id>]` (including `extends` and
/// bundle `config.toml`) when `[agents]` is present, returning `Ok(None)` if unconfigured.
pub(crate) fn resolve_agent_model_from_root(
    root: &serde_json::Value,
    path: &std::path::Path,
    role: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(raw_agents) = root.get("agents").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let agents = raw_agents
        .as_object()
        .ok_or_else(|| format!("invalid [agents] in {}: expected table", path.display()))?;
    let roles = match root.get("roles").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(
            v.as_object()
                .ok_or_else(|| format!("invalid [roles] in {}: expected table", path.display()))?,
        ),
    };
    check_agent_role_conflicts(agents, roles, path)?;
    let Some(r) = role.and_then(|s| opt_trimmed(Some(s))) else {
        return Ok(None);
    };
    if validate_agent_type_id_slug(&r).is_err() {
        return Ok(None);
    }
    let root_dir = path.parent().filter(|p| !p.as_os_str().is_empty());
    let Some(found) = locate_agent_entry(agents, roles, root_dir, path, &r)? else {
        return Ok(None);
    };
    if found.is_legacy_role {
        return Ok(None);
    }
    let mut visiting = Vec::new();
    let mut visited = std::collections::BTreeSet::new();
    let mut order = Vec::new();
    let lookup = AgentLookupCtx { agents, roles, root_dir, path };
    collect_agent_extends_order(lookup, &r, &mut visiting, &mut visited, &mut order)?;
    let mut model = None;
    let read_model = |val: Option<&serde_json::Value>, label: &str| -> Result<Option<String>, String> {
        let Some(v) = val.filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        let s = v.as_str().ok_or_else(|| format!("invalid {label}: expected string"))?;
        let clean = s.trim();
        if clean.is_empty() {
            return Err(format!("invalid {label}: must not be empty"));
        }
        Ok(Some(clean.to_string()))
    };
    for (aid, entry) in &order {
        if entry.is_legacy_role {
            if let Some(m) = read_model(
                entry.table.as_ref().and_then(|t| t.get("model")),
                &format!("[roles.{aid}].model in {}", path.display()),
            )? {
                model = Some(m);
            }
            continue;
        }
        let bdir = match entry
            .table
            .as_ref()
            .and_then(|t| t.get("bundle"))
            .and_then(serde_json::Value::as_str)
        {
            Some(s) => Some(resolve_policy_dir(
                s,
                entry.base_dir.as_deref(),
                entry.confine_root.as_deref(),
            )?),
            None => entry.discovered_bundle.clone(),
        };
        if let Some(d) = bdir {
            let cf = d.join("config.toml");
            if cf.is_file() {
                let c = load_config_json(&cf)?;
                if let Some(m) = read_model(c.get("model"), &format!("{} model", cf.display()))? {
                    model = Some(m);
                }
            }
        }
        if let Some(m) = read_model(
            entry
                .table
                .as_ref()
                .and_then(|t| t.get("config"))
                .and_then(|c| c.get("model")),
            &format!("[agents.{aid}.config].model in {}", path.display()),
        )? {
            model = Some(m);
        }
    }
    Ok(model)
}

/// Loads the effective declarative `tool_policy` for `role` (resolved `AgentTypeId`), checking
/// `[agents.<id>]` (including `extends`, bundle/layer top-level `[tool_policy]`, nested
/// `agents/<parent>/agents/<child>/`, `[agents.<id>.config.tool_policy]`, and
/// `[agents.<id>.tool_policy]`) with monotonic narrowing, and falling back to legacy
/// `[roles.<name>.tool_policy]` (case-insensitive via shared role lookup).
///
/// Rejects conflicting same-ID `[roles.<id>]` + `[agents.<id>]` definitions, `extends` cycles,
/// policy widening, and malformed tables / unknown keys / invalid `max_door` values.
/// Returns `Ok(None)` when omitted so callers preserve fail-closed defaults for custom types via
/// [`ToolPolicy::resolve_for_role`].
pub fn load_role_tool_policy(
    root: &serde_json::Value,
    path: &std::path::Path,
    role: Option<&str>,
) -> Result<Option<RoleToolPolicyConfig>, String> {
    let roles_obj = match root.get("roles").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(
            v.as_object()
                .ok_or_else(|| format!("invalid [roles] in {}: expected table", path.display()))?,
        ),
    };
    let agents_obj = match root.get("agents").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(
            v.as_object()
                .ok_or_else(|| format!("invalid [agents] in {}: expected table", path.display()))?,
        ),
    };
    if let Some(agents) = agents_obj {
        check_agent_role_conflicts(agents, roles_obj, path)?;
    }
    let Some(r) = role.and_then(|s| opt_trimmed(Some(s))) else {
        return Ok(None);
    };
    if let Some(agents) = agents_obj {
        if validate_agent_type_id_slug(&r).is_ok() {
            let root_dir = path.parent().filter(|p| !p.as_os_str().is_empty());
            if let Some(found) = locate_agent_entry(agents, roles_obj, root_dir, path, &r)? {
                if !found.is_legacy_role {
                    return resolve_agent_tool_policy_inner(root, agents, roles_obj, path, &r);
                }
            }
        }
    }
    let Some(entry) = roles_obj.and_then(|roles| match_role_iter(roles.iter(), Some(&r))) else {
        return Ok(None);
    };
    let Some(tp_val) = entry.get("tool_policy") else {
        return Ok(None);
    };
    parse_role_tool_policy_value(tp_val, &format!("[roles.{r}.tool_policy] in {}", path.display()))
        .map(Some)
}

/// Resolves `config.toml` and loads the effective `tool_policy` for `role` (`[agents.<id>]` /
/// bundle `[tool_policy]`, falling back to legacy `[roles.<name>.tool_policy]`) if present.
pub fn load_role_tool_policy_from_path(
    cfg_path: Option<&std::path::Path>,
    role: Option<&str>,
) -> Result<Option<RoleToolPolicyConfig>, String> {
    let Some(p) = resolve_config_path(cfg_path) else {
        return Ok(None);
    };
    let Some(root) = try_load_config(&p)? else {
        return Ok(None);
    };
    load_role_tool_policy(&root, &p, role)
}

/// [`RolePolicyHook`] implementation installing [`ToolPolicy`] for spawned in-process subagents.
pub struct ServicesRolePolicyHook;

impl RolePolicyHook for ServicesRolePolicyHook {
    fn load_and_install_role_policy(
        &self,
        child_ctx: &mut impromptu_core::Context,
        config_path: Option<&std::path::Path>,
        role: Option<&str>,
    ) -> Result<Option<RoleToolFilter>, String> {
        let is_custom = role
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .is_some_and(|r| !RoleToolPolicyConfig::is_standard_role(r));
        let configured = match config_path {
            Some(cp) => load_role_tool_policy_from_path(Some(cp), role)?,
            None => None,
        };
        let rp = match configured {
            Some(rp) => rp,
            None if is_custom => RoleToolPolicyConfig::fail_closed_default(),
            None => return Ok(None),
        };
        let filter = RoleToolFilter { allow: rp.allow.clone(), deny: rp.deny.clone() };
        child_ctx.funcs.retain(|f| f.name != TOOL_POLICY_NAME);
        let child_policy =
            ToolPolicy::from_role_and_env(role, Some(&rp), false).apply_config_path(config_path)?;
        child_ctx.install(&child_policy)?;
        Ok(Some(filter))
    }
}
