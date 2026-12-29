//! Dynamic shared-decision skill projection, multi-axis turn matching, and deterministic
//! `tool.call` / `tool.done` boundary enforcement hooks (`packages/skills/`).

use crate::contract::{SkillsStatePatch as StatePatch, SkillsTurnState as State};
use crate::handlers::{ctx_plugin_state_insert, ctx_turn_state_snapshot, overlay_state_keys};
use crate::{LoadedSkill, Skill, SkillsState};
use impromptu_core::tool::OutputTurnExt;
use impromptu_core::{Context, Func, Output};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

fn default_true() -> bool {
    true
}

/// A shared architectural decision or operational rule projected dynamically into turn-scoped
/// `Skill` injection and deterministic tool-boundary enforcement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SharedDecision {
    pub id: String,
    pub title: String,
    pub description: String,
    pub body: String,
    pub roles: Vec<String>,
    pub paths: Vec<String>,
    pub tags: Vec<String>,
    pub tasks: Vec<String>,
    pub allowed_tools: Vec<String>,
    pub deny_tools: Vec<String>,
    pub deny_arg_patterns: Vec<String>,
    pub verifiers: Vec<String>,
    pub require_verifiers_for: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for SharedDecision {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            description: String::new(),
            body: String::new(),
            roles: Vec::new(),
            paths: Vec::new(),
            tags: Vec::new(),
            tasks: Vec::new(),
            allowed_tools: Vec::new(),
            deny_tools: Vec::new(),
            deny_arg_patterns: Vec::new(),
            verifiers: Vec::new(),
            require_verifiers_for: Vec::new(),
            enabled: true,
        }
    }
}

/// Typed `plugin_state["skills.decisions"]` container holding active shared decisions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SharedDecisions {
    pub decisions: Vec<SharedDecision>,
}

impl SharedDecisions {
    pub const KEY: &'static str = "skills.decisions";
}

/// Turn-scoped matching context (`role`, referenced/changed `paths`, `task_id`, `user_input`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnMatchContext {
    pub user_input: String,
    pub role: Option<String>,
    pub paths: Vec<String>,
    pub task_id: Option<String>,
}

impl TurnMatchContext {
    pub fn from_payload(user_input: &str, role: Option<&str>, payload: &Value) -> Self {
        let mut paths = Vec::new();
        for key in ["paths", "changed_files", "files"] {
            if let Some(arr) = payload.get(key).and_then(Value::as_array) {
                for v in arr {
                    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        paths.push(s.to_string());
                    }
                }
            }
        }
        if let Some(p) = payload.get("path").and_then(Value::as_str).map(str::trim) {
            if !p.is_empty() {
                paths.push(p.to_string());
            }
        }
        for tok in user_input.split_whitespace() {
            let cleaned = tok.trim_matches(|c: char| {
                matches!(c, '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']')
            });
            if cleaned.contains('/')
                || (cleaned.contains('.')
                    && [
                        ".rs", ".ts", ".js", ".py", ".toml", ".md", ".json", ".bzl", ".sh",
                    ]
                    .iter()
                    .any(|ext| cleaned.ends_with(ext)))
            {
                paths.push(cleaned.to_string());
            }
        }

        let task_id = payload
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| extract_task_token(user_input));

        Self {
            user_input: user_input.to_string(),
            role: role.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
            paths,
            task_id,
        }
    }
}

fn extract_task_token(input: &str) -> Option<String> {
    let lower = input.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for (idx, _) in lower.match_indices("task-") {
        if idx > 0 && (bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_') {
            continue;
        }
        let rest = &lower[idx + 5..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return Some(format!("task-{digits}"));
        }
    }
    None
}

pub(crate) fn sanitize_decision_skill_name(raw_id: &str) -> String {
    let clean: String = raw_id
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let clean = clean.trim_matches(|c| c == '.' || c == '-');
    let base = if clean.is_empty() { "shared" } else { clean };
    if base.starts_with("decision-") {
        base.to_string()
    } else {
        format!("decision-{base}")
    }
}

/// Projects a [`SharedDecision`] into a [`LoadedSkill`] (`origin = "decision"`).
pub fn decision_to_loaded_skill(d: &SharedDecision) -> LoadedSkill {
    let name = sanitize_decision_skill_name(&d.id);
    let description = if !d.description.trim().is_empty() {
        d.description.trim().to_string()
    } else if !d.title.trim().is_empty() {
        d.title.trim().to_string()
    } else {
        format!("Shared decision {}", d.id)
    };
    let body = if !d.body.trim().is_empty() {
        d.body.clone()
    } else if !d.title.trim().is_empty() && !d.description.trim().is_empty() {
        format!("# {}\n\n{}", d.title.trim(), d.description.trim())
    } else {
        description.clone()
    };
    let mut tags = d.tags.clone();
    for r in &d.roles {
        tags.push(format!("role:{r}"));
    }
    for t in &d.tasks {
        tags.push(format!("task:{t}"));
    }
    LoadedSkill {
        skill: Skill {
            name,
            path: PathBuf::new(),
            description,
            allowed_tools: d.allowed_tools.clone(),
            deny_tools: d.deny_tools.clone(),
            deny_arg_patterns: d.deny_arg_patterns.clone(),
            roles: d.roles.clone(),
            paths: d.paths.clone(),
            tasks: d.tasks.clone(),
            verifiers: d.verifiers.clone(),
            require_verifiers_for: d.require_verifiers_for.clone(),
            tags,
            body: Some(body),
            ..Default::default()
        },
        origin: "decision".into(),
        via: Some(format!("decision:{}", d.id)),
        content_hash: None,
    }
}

pub(crate) fn glob_matches(pattern: &str, candidate: &str) -> bool {
    let pat = pattern.trim().trim_matches(['"', '\'']);
    !pat.is_empty() && impromptu_core::tool::glob_match(pat, candidate)
}

fn word_token_matches(haystack_lower: &str, needle: &str) -> bool {
    let t = needle.trim().to_ascii_lowercase();
    if t.is_empty() {
        return false;
    }
    let b = haystack_lower.as_bytes();
    let is_id = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'-';
    haystack_lower.match_indices(&t).any(|(i, _)| {
        (i == 0 || !is_id(b[i - 1])) && (i + t.len() == b.len() || !is_id(b[i + t.len()]))
    })
}

/// Multi-axis skill/decision matcher.
///
/// Any declared `roles`, `tasks`, or `paths` act as conjunction scoping gates: if non-empty, each
/// declared axis MUST match [`TurnMatchContext`] before the skill/decision can trigger.
pub fn match_skill_for_context(
    s: &Skill,
    origin: &str,
    ctx: &TurnMatchContext,
) -> Option<(&'static str, String)> {
    let inp = ctx.user_input.trim().to_ascii_lowercase();
    let n = s.name.to_ascii_lowercase();

    let mut declared_roles: Vec<&str> = s.roles.iter().map(String::as_str).collect();
    let mut declared_tasks: Vec<&str> = s.tasks.iter().map(String::as_str).collect();
    let mut plain_tags: Vec<&str> = Vec::new();
    for tag in &s.tags {
        let t = tag.trim();
        if let Some(r) = t.strip_prefix("role:") {
            let r = r.trim();
            if !r.is_empty() {
                declared_roles.push(r);
            }
        } else if let Some(tk) = t.strip_prefix("task:") {
            let tk = tk.trim();
            if !tk.is_empty() {
                declared_tasks.push(tk);
            }
        } else if t.len() >= 2 {
            plain_tags.push(t);
        }
    }

    let matched_role = if declared_roles.is_empty() {
        None
    } else {
        let role = ctx.role.as_deref()?;
        if !declared_roles.iter().any(|r| r.trim().eq_ignore_ascii_case(role)) {
            return None;
        }
        Some(role.to_string())
    };

    let matched_task = if declared_tasks.is_empty() {
        None
    } else {
        let tid = ctx.task_id.as_deref()?;
        if !declared_tasks.iter().any(|t| t.trim().eq_ignore_ascii_case(tid)) {
            return None;
        }
        Some(tid.to_string())
    };

    let matched_path = if s.paths.is_empty() {
        None
    } else {
        let hit = ctx
            .paths
            .iter()
            .find(|p| s.paths.iter().any(|pat| glob_matches(pat, p)))?;
        Some(hit.clone())
    };

    if !inp.is_empty() && s.is_user_invocable() && !n.is_empty() {
        let slash = format!("/{n}");
        if word_token_matches(&inp, &slash) {
            return Some(("user_slash", slash));
        }
        let dollar = format!("${n}");
        if word_token_matches(&inp, &dollar) {
            return Some(("user_dollar", dollar));
        }
    }

    if !s.is_model_invocable() {
        return None;
    }

    if let Some(tid) = matched_task {
        return Some(("auto_task", tid));
    }
    if let Some(p) = matched_path {
        return Some(("auto_path", p));
    }
    if let Some(r) = matched_role {
        return Some(("auto_role", r));
    }

    if !inp.is_empty() {
        if word_token_matches(&inp, &n) {
            return Some(("auto_name", n));
        }
        for t in &plain_tags {
            if word_token_matches(&inp, t) {
                return Some(("auto_tag", (*t).to_string()));
            }
        }
    }

    if origin == "decision" && plain_tags.is_empty() {
        return Some(("auto_decision", s.name.clone()));
    }

    None
}

/// Deterministic boundary enforcement rule extracted from a matched skill or shared decision.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillGuardRule {
    pub source_skill: String,
    pub allowed_tools: Vec<String>,
    pub deny_tools: Vec<String>,
    pub deny_arg_patterns: Vec<String>,
    pub verifiers: Vec<String>,
    pub require_verifiers_for: Vec<String>,
}

impl SkillGuardRule {
    pub fn has_enforcement(&self) -> bool {
        !self.allowed_tools.is_empty()
            || !self.deny_tools.is_empty()
            || !self.deny_arg_patterns.is_empty()
            || !self.verifiers.is_empty()
    }
}

/// Typed `plugin_state["skills.guard"]` tracking active turn boundary rules and verifier state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillGuardState {
    pub rules: Vec<SkillGuardRule>,
    pub completed_verifiers: Vec<String>,
}

impl SkillGuardState {
    pub const KEY: &'static str = "skills.guard";
}

pub const SKILL_GUARDS_NAME: &str = "skill_guards";
pub const STATE_SKILLS_LOADED: &str = "skills.loaded";
pub const STATE_SKILLS_GUARD: &str = SkillGuardState::KEY;
pub const SKILL_GUARDS_EVENTS: &[&str] = &["turn.start", "tool.call", "tool.done"];

/// Standalone `SkillGuards` policy plugin (`name() == "skill_guards"`, Agent scope) enforcing
/// per-skill `allowed_tools`, `deny_tools`, `deny_arg_patterns`, and `require_verifiers_for`
/// rules derived from `skills.loaded`, cleanly decoupled from the `Skills` discovery/load
/// capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SkillGuards {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub enforce_allowed_tools: bool,
    #[serde(default = "default_true")]
    pub enforce_deny_tools: bool,
    #[serde(default = "default_true")]
    pub enforce_deny_arg_patterns: bool,
    #[serde(default = "default_true")]
    pub enforce_verifiers: bool,
}

impl Default for SkillGuards {
    fn default() -> Self {
        Self {
            enabled: true,
            enforce_allowed_tools: true,
            enforce_deny_tools: true,
            enforce_deny_arg_patterns: true,
            enforce_verifiers: true,
        }
    }
}

impl SkillGuards {
    pub fn from_config_value(val: &Value) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        if let Some(obj) = val.as_object() {
            if obj.is_empty() {
                return Ok(Self::default());
            }
        }
        serde_json::from_value(val.clone())
            .map_err(|e| format!("invalid skill_guards config: {e}"))
    }

    pub fn from_config_path(config_path: Option<&std::path::Path>) -> Result<Option<Self>, String> {
        let cfg = match config_path
            .map(PathBuf::from)
            .or_else(|| impromptu_core::pkg::runtime::config_path(&std::collections::BTreeMap::new()))
        {
            Some(p) => crate::local_io::try_load_config_section::<Self>(
                &p,
                "plugins.skill_guards",
            )?,
            None => Self::default(),
        };
        Ok(cfg.enabled.then_some(cfg))
    }
}

/// Snapshot published by `Skills` under `state["skills.loaded"]` so `SkillGuards` can derive and
/// enforce active skill/decision boundary rules without coupling capability discovery to policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoadedSkillsSnapshot {
    pub enforce_allowed: bool,
    pub allowed_patterns: Vec<String>,
    pub loaded: Vec<String>,
    pub matched: Vec<String>,
    pub rules: Vec<SkillGuardRule>,
}

pub(crate) fn build_guard_state_for_matched(
    matched: &[(&LoadedSkill, &'static str, String)],
) -> SkillGuardState {
    let mut rules = Vec::new();
    for (ls, _, _) in matched {
        let s = &ls.skill;
        let rule = SkillGuardRule {
            source_skill: s.name.clone(),
            allowed_tools: s.allowed_tools.clone(),
            deny_tools: s.deny_tools.clone(),
            deny_arg_patterns: s.deny_arg_patterns.clone(),
            verifiers: s.verifiers.clone(),
            require_verifiers_for: s.require_verifiers_for.clone(),
        };
        if rule.has_enforcement() {
            rules.push(rule);
        }
    }
    SkillGuardState { rules, ..Default::default() }
}

fn collect_arg_leaves(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => out.push(s.clone()),
        Value::Array(arr) => {
            for v in arr {
                collect_arg_leaves(v, out);
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                collect_arg_leaves(v, out);
            }
        }
        _ => {}
    }
}

fn arg_pattern_matches(pat: &str, args: &Value, serialized_args: &str, leaves: &[String]) -> bool {
    let p = pat.trim();
    if p.is_empty() {
        return false;
    }
    if let Some(glob_pat) = p.strip_prefix("glob:") {
        return leaves.iter().any(|leaf| glob_matches(glob_pat, leaf));
    }
    let _ = args;
    serialized_args.contains(p) || leaves.iter().any(|leaf| leaf.contains(p))
}

/// Blocking `tool.call` guard (`core/src/kernel.rs:328`).
///
/// Only restricts (never relaxes `core` `ToolPolicy` / `DoorClass`):
/// 1. `deny_tools` globs ALWAYS win over `allowed_tools`.
/// 2. `deny_arg_patterns` blocks matching tool arguments.
/// 3. Non-empty `allowed_tools` on active matched skills/decisions restricts tool calls.
/// 4. `require_verifiers_for` blocks guarded tools until declared `verifiers` complete.
pub fn handle_tool_call(app: &State, payload: &Value) -> Result<StatePatch, String> {
    handle_tool_call_with_policy(app, payload, &SkillGuards::default())
}

pub fn handle_tool_call_with_policy(
    app: &State,
    payload: &Value,
    policy: &SkillGuards,
) -> Result<StatePatch, String> {
    if !policy.enabled {
        return Ok(StatePatch::default());
    }
    let mut guards: SkillGuardState = crate::read_plugin_state(app, SkillGuardState::KEY)?;
    let loaded_snap: LoadedSkillsSnapshot = crate::read_plugin_state(app, STATE_SKILLS_LOADED)?;
    if guards.rules.is_empty() && !loaded_snap.rules.is_empty() {
        guards.rules = loaded_snap.rules.clone();
    }
    let skills_state: SkillsState = crate::read_plugin_state(app, SkillsState::KEY)?;
    let eff_enforce_allowed = skills_state.enforce_allowed || loaded_snap.enforce_allowed;
    let eff_allowed_patterns: &[String] = if !skills_state.allowed_patterns.is_empty() {
        &skills_state.allowed_patterns
    } else {
        &loaded_snap.allowed_patterns
    };

    if guards.rules.is_empty() && (!eff_enforce_allowed || eff_allowed_patterns.is_empty()) {
        return Ok(StatePatch::default());
    }

    let tool_name = payload
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "tool.call payload missing 'name'".to_string())?;
    let args = payload.get("args").unwrap_or(&Value::Null);
    let serialized_args = args.to_string();
    let mut leaves = Vec::new();
    collect_arg_leaves(args, &mut leaves);

    // 1. `deny_tools` ALWAYS beats `allowed_tools`.
    if policy.enforce_deny_tools {
        for rule in &guards.rules {
            if rule.deny_tools.iter().any(|p| glob_matches(p, tool_name)) {
                return Err(format!(
                    "tool '{tool_name}' blocked by '{}' deny_tools policy",
                    rule.source_skill
                ));
            }
        }
    }

    // 2. `deny_arg_patterns` boundary check.
    if policy.enforce_deny_arg_patterns {
        for rule in &guards.rules {
            if let Some(pat) = rule
                .deny_arg_patterns
                .iter()
                .find(|p| arg_pattern_matches(p, args, &serialized_args, &leaves))
            {
                return Err(format!(
                    "tool '{tool_name}' arguments blocked by '{}' deny_arg_patterns ('{pat}')",
                    rule.source_skill
                ));
            }
        }
    }

    // 3. `allowed_tools` restriction (session-locked or rule-scoped; can only restrict).
    if policy.enforce_allowed_tools {
        if eff_enforce_allowed
            && !eff_allowed_patterns.is_empty()
            && !eff_allowed_patterns
                .iter()
                .any(|p| glob_matches(p, tool_name))
        {
            return Err(format!(
                "tool '{tool_name}' is outside session allowed_tools allowlist"
            ));
        }
        for rule in &guards.rules {
            if !rule.allowed_tools.is_empty()
                && !rule.allowed_tools.iter().any(|p| glob_matches(p, tool_name))
            {
                return Err(format!(
                    "tool '{tool_name}' is not in allowed_tools for active skill/decision '{}'",
                    rule.source_skill
                ));
            }
        }
    }

    // 4. `require_verifiers_for` gate.
    if policy.enforce_verifiers {
        let completed: BTreeSet<&str> =
            guards.completed_verifiers.iter().map(String::as_str).collect();
        for rule in &guards.rules {
            if !rule.verifiers.is_empty()
                && rule
                    .require_verifiers_for
                    .iter()
                    .any(|p| glob_matches(p, tool_name))
            {
                let missing: Vec<&str> = rule
                    .verifiers
                    .iter()
                    .map(String::as_str)
                    .filter(|v| !completed.contains(*v))
                    .collect();
                if !missing.is_empty() {
                    return Err(format!(
                        "tool '{tool_name}' blocked by '{}' until verifier(s) pass: [{}]",
                        rule.source_skill,
                        missing.join(", ")
                    ));
                }
            }
        }
    }

    Ok(StatePatch::default())
}

fn verifier_satisfied_by_call(verifier: &str, tool_name: &str, args: &Value) -> bool {
    let v = verifier.trim();
    if v.is_empty() {
        return false;
    }
    let cmd_str = args
        .get("command")
        .or_else(|| args.get("cmd"))
        .and_then(Value::as_str);
    if let Some((tool_pat, cmd_pat)) = v.split_once(':') {
        let tool_pat = tool_pat.trim();
        let cmd_pat = cmd_pat.trim();
        if !glob_matches(tool_pat, tool_name) {
            return false;
        }
        return cmd_pat.is_empty() || cmd_str.is_some_and(|c| c.contains(cmd_pat));
    }
    glob_matches(v, tool_name) || cmd_str.is_some_and(|c| c.contains(v))
}

/// Blocking `tool.done` hook (`core/src/kernel.rs:370`) recording satisfied `verifiers`
/// when a matching tool or command invocation succeeds (`ok == true`).
pub fn handle_tool_done(app: &State, payload: &Value) -> Result<StatePatch, String> {
    handle_tool_done_with_policy(app, payload, &SkillGuards::default())
}

pub fn handle_tool_done_with_policy(
    app: &State,
    payload: &Value,
    policy: &SkillGuards,
) -> Result<StatePatch, String> {
    if !policy.enabled || !policy.enforce_verifiers {
        return Ok(StatePatch::default());
    }
    let mut guards: SkillGuardState = crate::read_plugin_state(app, SkillGuardState::KEY)?;
    if guards.rules.is_empty() {
        let loaded_snap: LoadedSkillsSnapshot = crate::read_plugin_state(app, STATE_SKILLS_LOADED)?;
        guards.rules = loaded_snap.rules;
    }
    if guards.rules.is_empty() || payload.get("ok").and_then(Value::as_bool) != Some(true) {
        return Ok(StatePatch::default());
    }
    let call = &payload["call"];
    let tool_name = call.get("name").and_then(Value::as_str).unwrap_or("");
    let args = call.get("args").unwrap_or(&Value::Null);

    let mut changed = false;
    let verifiers: Vec<String> = guards
        .rules
        .iter()
        .flat_map(|r| r.verifiers.iter().cloned())
        .collect();
    for v in verifiers {
        if guards.completed_verifiers.contains(&v) {
            continue;
        }
        if verifier_satisfied_by_call(&v, tool_name, args) {
            guards.completed_verifiers.push(v);
            changed = true;
        }
    }
    if !changed {
        return Ok(StatePatch::default());
    }
    let mut patch = StatePatch::default();
    let val = serde_json::to_value(&guards)
        .map_err(|e| format!("encode {}: {e}", SkillGuardState::KEY))?;
    patch
        .plugin_state_patch
        .insert(SkillGuardState::KEY.into(), val);
    Ok(patch)
}

/// Closure seam for injecting [`SharedDecisions`] into `plugin_state["skills.decisions"]`
/// without requiring `impromptu_store` (`--no-default-features` safe).
pub fn attach_decisions<RF, RFut>(
    ctx: &mut Context,
    initial_decisions: Option<Value>,
    read_decisions: RF,
) where
    RF: Fn() -> RFut + Send + Sync + 'static,
    RFut: std::future::Future<Output = Option<Value>> + Send + 'static,
{
    if let Some(v) = initial_decisions {
        ctx_plugin_state_insert(ctx, SharedDecisions::KEY, v);
    }
    let read_decisions = Arc::new(read_decisions);
    ctx.func(
        Func::on(SharedDecisions::KEY, ["turn.start"], move |_, _| {
            let r = Arc::clone(&read_decisions);
            async move {
                Ok(match r().await {
                    Some(v) => Output::default().with_plugin_state(SharedDecisions::KEY, &v),
                    None => Output::default(),
                })
            }
        })
        .with_priority(-10),
    );
}

/// Synchronizes `state["skills.guard"]` from `state["skills.loaded"]` on `turn.start`.
pub fn handle_guard_turn_start(app: &State, policy: &SkillGuards) -> Result<StatePatch, String> {
    if !policy.enabled {
        return Ok(StatePatch::default());
    }
    if !app.plugin_state.contains_key(STATE_SKILLS_LOADED) {
        return Ok(StatePatch::default());
    }
    let loaded: LoadedSkillsSnapshot = crate::read_plugin_state(app, STATE_SKILLS_LOADED)?;
    let next = SkillGuardState {
        rules: loaded.rules,
        completed_verifiers: Vec::new(),
    };
    let mut patch = StatePatch::default();
    let val = serde_json::to_value(&next)
        .map_err(|e| format!("encode {}: {e}", SkillGuardState::KEY))?;
    patch
        .plugin_state_patch
        .insert(SkillGuardState::KEY.into(), val);
    Ok(patch)
}

impl impromptu_core::Plugin for SkillGuards {
    fn name(&self) -> &str {
        SKILL_GUARDS_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let policy = self.clone();
        let func = impromptu_core::annotate_contract(
            Func::on(
                "skill_guards.policy",
                SKILL_GUARDS_EVENTS.iter().copied(),
                move |inp, state| {
                    let policy = policy.clone();
                    async move {
                        let base = inp.ctx().map(ctx_turn_state_snapshot).unwrap_or_default();
                        let app = overlay_state_keys(
                            &base,
                            &state,
                            [
                                STATE_SKILLS_LOADED,
                                SkillGuardState::KEY,
                                SkillsState::KEY,
                                SharedDecisions::KEY,
                            ],
                        )
                        .await;
                        let patch = match inp.event.kind.as_str() {
                            "turn.start" => handle_guard_turn_start(&app, &policy)?,
                            "tool.call" => {
                                handle_tool_call_with_policy(&app, &inp.event.payload, &policy)?
                            }
                            "tool.done" => {
                                handle_tool_done_with_policy(&app, &inp.event.payload, &policy)?
                            }
                            _ => StatePatch::default(),
                        };
                        if patch.plugin_state_patch.is_empty() {
                            return Ok(Output::default());
                        }
                        let mut out = Output::default();
                        for (k, v) in patch.plugin_state_patch {
                            out.state_patch.insert(k, Some(v));
                        }
                        Ok(out)
                    }
                },
            )
            .with_priority(10),
            "Enforce per-skill allowed_tools, deny_tools, deny_arg_patterns, and required verifiers",
            &[],
            &[STATE_SKILLS_LOADED, SkillGuardState::KEY],
            &[SkillGuardState::KEY],
            &["skills", "turn"],
        )
        .with_meta_field("scope", serde_json::json!("agent"));
        ctx.func(func);
        Ok(())
    }
}

/// Attaches deterministic `turn.start` / `tool.call` / `tool.done` enforcement hooks in-process.
pub fn attach_skill_guards(ctx: &mut Context) {
    let _ = impromptu_core::Plugin::register(&SkillGuards::default(), ctx);
}
