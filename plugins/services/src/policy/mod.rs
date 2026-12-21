//! Programmatic, resource-scoped, taint-aware, and skill-aware [`ToolPolicy`] enforcement.

#[path = "../policy_resources.rs"]
mod policy_resources;
pub use policy_resources::{
    any_rule_denies_access, extract_tool_resource_access,
    has_unquoted_redirection_or_unclosed_quote, rules_allow_access, ResourceAction,
    ResourceScopeRule, ResourceTarget, ToolResourceAccess,
};

mod config;
mod plugin;
#[cfg(test)]
mod tests;

pub use config::{
    allows_tool_patterns, anti_circumvention_denial, env_string_list, glob_match,
    parse_door_class_strict, DoorConfirmFn, RoleToolPolicyConfig, RuntimeAllowFn,
    RuntimeGrantQuery, ToolPolicyConfig, STATE_ELEV_NODES_GLOB, STATE_POLICY_TAINT,
    TOOL_POLICY_EVENTS, TOOL_POLICY_NAME,
};

use config::CheckFn;
use impromptu_core::config::{match_role_iter, opt_trimmed, resolve_config_path, try_load_config};
use impromptu_turn::{
    DoorClass,
    RolePolicyHook,
    RoleToolFilter,
    ToolAuthorizer,
    ToolCall,
    TurnState as State,
};
use serde::Deserialize;
use std::collections::BTreeMap;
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
        let cfg = impromptu_core::config::try_load_config_section::<ToolPolicyConfig>(
            p,
            "plugins.tool_policy",
        )?;
        if !cfg.enabled {
            self.enabled = false;
            return Ok(self);
        }
        let ov = cfg.into_role_override();
        if ov != RoleToolPolicyConfig::default() {
            self = self.clamp_with(&Self::from_role_config(&ov));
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
    pub fn effective_max_door(&self, app: &State) -> Option<DoorClass> {
        if !self.enabled {
            return None;
        }
        if app.tainted {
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
        out
    }

    /// Resolves a role policy from optional `[roles.<name>.tool_policy]` config and built-in role
    /// defaults (`chat`, `reviewer`, `worker`, `lead`).
    pub fn resolve_for_role(
        role: Option<&str>,
        configured: Option<&RoleToolPolicyConfig>,
        apply_role_defaults: bool,
    ) -> Self {
        let baseline = if apply_role_defaults {
            role.and_then(RoleToolPolicyConfig::default_for_role)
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
        let role_policy = Self::resolve_for_role(role, configured, apply_role_defaults);
        let env_policy = Self::from_env();
        if configured.is_none() && !apply_role_defaults {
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
            && !app.tainted
        {
            return None;
        }
        Some(
            app.tool_specs
                .iter()
                .filter_map(|t| t["name"].as_str())
                .filter(|n| {
                    let door = doors.get(*n).copied().unwrap_or_default();
                    check_allowed(self, sk.as_ref(), n).is_ok()
                        && check_max_door(self, app, n, door).is_ok()
                })
                .map(str::to_string)
                .collect(),
        )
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
        if !self.enabled {
            return Ok(());
        }
        let resource = extract_tool_resource_access(tc);
        // Hard non-escalatable blocks: taint clamp, explicit tool deny, and explicit resource deny.
        if app.tainted && door != DoorClass::Read && tc.name != "return_output" {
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
        if let Some(acc) = resource.as_ref() {
            if any_rule_denies_access(&self.deny_resources, &tc.name, acc) {
                return Err(anti_circumvention_denial(&format!(
                    "tool '{}' target '{}' blocked by deny_resources",
                    tc.name, acc.raw_target
                )));
            }
        }

        // Escalatable checks: allowlists, max_door, and allow_resources.
        let sk = active_skill_allowance(self, app);
        let soft_res = check_allowed(self, sk.as_ref(), &tc.name)
            .and_then(|()| check_max_door(self, app, &tc.name, door))
            .and_then(|()| check_allow_resources(self, &tc.name, resource.as_ref()));
        let mut granted_by_runtime = false;
        if let Err(reason) = soft_res {
            let q = RuntimeGrantQuery { app, call: tc, door, resource: resource.as_ref() };
            if self.runtime_allow.as_ref().is_some_and(|f| f(&q)) {
                granted_by_runtime = true;
            } else {
                return Err(anti_circumvention_denial(&reason));
            }
        } else if self.runtime_allow.is_some()
            && door == DoorClass::OneWay
            && !is_exempt
            && !is_one_way_allowed(self, &tc.name)
        {
            let q = RuntimeGrantQuery { app, call: tc, door, resource: resource.as_ref() };
            granted_by_runtime = self.runtime_allow.as_ref().is_some_and(|f| f(&q));
        }

        self.check.as_ref().map_or(Ok(()), |f| f(tc))?;
        if door == DoorClass::OneWay
            && !is_exempt
            && !is_one_way_allowed(self, &tc.name)
            && !granted_by_runtime
        {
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

fn check_max_door(p: &ToolPolicy, app: &State, name: &str, door: DoorClass) -> Result<(), String> {
    if name == "return_output" {
        return Ok(());
    }
    if app.tainted && door != DoorClass::Read {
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
        impromptu_turn::install_host_hooks(self);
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

/// Loads `[roles.<name>.tool_policy]` for `role` (case-insensitive via shared role lookup).
///
/// Fails closed with a descriptive error if `[roles.<name>.tool_policy]` is malformed or contains
/// unknown keys / invalid `max_door` values.
pub fn load_role_tool_policy(
    root: &serde_json::Value,
    path: &std::path::Path,
    role: Option<&str>,
) -> Result<Option<RoleToolPolicyConfig>, String> {
    let Some(r) = role.and_then(|s| opt_trimmed(Some(s))) else {
        return Ok(None);
    };
    let Some(entry) = root
        .get("roles")
        .and_then(serde_json::Value::as_object)
        .and_then(|roles| match_role_iter(roles.iter(), Some(&r)))
    else {
        return Ok(None);
    };
    let Some(tp_val) = entry.get("tool_policy") else {
        return Ok(None);
    };
    if !tp_val.is_object() {
        return Err(format!(
            "invalid [roles.{r}.tool_policy] in {}: expected a table",
            path.display()
        ));
    }
    serde_json::from_value::<RoleToolPolicyConfig>(tp_val.clone())
        .map(Some)
        .map_err(|e| format!("invalid [roles.{r}.tool_policy] in {}: {e}", path.display()))
}

/// Resolves `config.toml` and loads `[roles.<name>.tool_policy]` if present.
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
        let Some(rp) = load_role_tool_policy_from_path(config_path, role)? else {
            return Ok(None);
        };
        let filter = RoleToolFilter { allow: rp.allow.clone(), deny: rp.deny.clone() };
        child_ctx.funcs.retain(|f| f.name != TOOL_POLICY_NAME);
        let child_policy =
            ToolPolicy::from_role_and_env(role, Some(&rp), false).apply_config_path(config_path)?;
        child_ctx.install(&child_policy)?;
        Ok(Some(filter))
    }
}
