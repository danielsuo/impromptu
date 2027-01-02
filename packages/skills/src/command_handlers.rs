//! `agent_command` handlers for `packages/skills` (`skills.add`, `skills.remove`, `skills.list`)
//! with strict path and skill-name validation.

use crate::discovery::validate_and_discover_skill_path;
use crate::store::{
    add_skill_path, list_skill_paths, list_skill_paths_json, list_skills_snapshot_json,
    remove_skill_path, Skill,
};
use crate::watch::validate_skill_name;
use impromptu_core::state::{
    is_human_principal, load_and_verify_command_provenance, redact_uri_passwords_in_text,
    resolve_command_backend, verify_active_human_owner, AgentCommandError, AgentCommandResult,
    Caller, CommandContext, CommandHandler, CommandHandlerRegistry, DefaultCommandHandlerRegistry,
    StoreBackend, StoreBackendExt, E_APPROVAL_REQUIRED, E_HANDLER_FAILED, E_INVALID_COMMAND,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::RefFut;
use serde_json::{json, Map, Value};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

pub const OP_SKILLS_ADD: &str = "skills.add";
pub const OP_SKILLS_REMOVE: &str = "skills.remove";
pub const OP_SKILLS_LIST: &str = "skills.list";

/// Host configuration supplied to `skills.*` [`CommandHandler`]s.
#[derive(Debug, Clone, Default)]
pub struct SkillsCommandRuntime {
    pub config_path: Option<PathBuf>,
}

impl SkillsCommandRuntime {
    pub fn with_config_path(mut self, path: Option<PathBuf>) -> Self {
        self.config_path = path;
        self
    }
}

fn err_invalid(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_INVALID_COMMAND, msg)
}

fn err_failed(msg: impl Into<String>) -> AgentCommandError {
    let raw = msg.into();
    AgentCommandError::new(E_HANDLER_FAILED, redact_uri_passwords_in_text(&raw))
}

fn err_approval(msg: impl Into<String>) -> AgentCommandError {
    let raw = msg.into();
    AgentCommandError::new(E_APPROVAL_REQUIRED, redact_uri_passwords_in_text(&raw))
}

async fn run_command_blocking<T, F>(op: F) -> Result<T, AgentCommandError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, AgentCommandError> + Send + 'static,
{
    tokio::task::spawn_blocking(op)
        .await
        .map_err(|e| err_failed(format!("skills command worker join error: {e}")))?
}

fn verify_human_admin_command_provenance(
    store: &dyn StoreBackend,
    ctx: &CommandContext,
    op: &str,
    expected_params: &Value,
) -> Result<String, AgentCommandError> {
    let cmd = load_and_verify_command_provenance(store, ctx, op, expected_params)
        .map_err(|e| err_approval(e.message))?;
    let owner = cmd.owner.trim().to_string();
    if !is_human_principal(&owner) {
        return Err(err_approval(format!(
            "mutating command '{}' ({op}) owned by '{owner}' requires human:* authorization",
            ctx.command_id
        )));
    }
    verify_active_human_owner(store, &owner).map_err(|e| err_approval(e.message))?;
    Ok(owner)
}

fn parse_params_object(params: &Value) -> Result<&Map<String, Value>, AgentCommandError> {
    params
        .as_object()
        .ok_or_else(|| err_invalid("command params must be a JSON object"))
}

fn validate_raw_path_no_traversal(raw: &str) -> Result<&str, AgentCommandError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(err_invalid("skill path must be a non-empty valid path"));
    }
    if Path::new(trimmed)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(err_invalid(format!(
            "skill path '{trimmed}' must not contain '..' traversal segments"
        )));
    }
    Ok(trimmed)
}

/// `skills.add` (`DoorClass::TwoWay`).
pub struct SkillsAddHandler {
    runtime: Arc<SkillsCommandRuntime>,
}

impl CommandHandler for SkillsAddHandler {
    fn op(&self) -> &str {
        OP_SKILLS_ADD
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            // Resolve any thread-local hooked command backend before hopping to the blocking pool.
            let ctx_store = resolve_command_backend(&ctx.store);
            let cmd_ctx = ctx.clone();
            let cfg_path = self.runtime.config_path.clone();
            run_command_blocking(move || {
                let human_actor = verify_human_admin_command_provenance(
                    ctx_store.as_ref(),
                    &cmd_ctx,
                    OP_SKILLS_ADD,
                    &params,
                )?;
                let obj = parse_params_object(&params)?;
                let raw_path = obj
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| err_invalid("skills.add requires string 'path'"))?;
                let clean_path = validate_raw_path_no_traversal(raw_path)?;
                if let Some(name_hint) = obj.get("name").and_then(Value::as_str) {
                    validate_skill_name(name_hint).map_err(err_invalid)?;
                }
                let source = obj
                    .get("source")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("agent");

                let (canon, skills) =
                    validate_and_discover_skill_path(clean_path, cfg_path.as_deref())
                        .map_err(err_invalid)?;
                for s in &skills {
                    validate_skill_name(&s.name).map_err(err_invalid)?;
                }
                let discovered_names: Vec<String> = skills.iter().map(|s| s.name.clone()).collect();
                let caller = Caller::new(&human_actor);
                let row = add_skill_path(ctx_store.as_ref(), &caller, &canon, &skills, source)
                    .map_err(err_failed)?;
                Ok(json!({
                    "ok": true,
                    "skill_path": row,
                    "skills": discovered_names,
                }))
            })
            .await
        })
    }
}

/// `skills.remove` (`DoorClass::TwoWay`).
pub struct SkillsRemoveHandler;

impl CommandHandler for SkillsRemoveHandler {
    fn op(&self) -> &str {
        OP_SKILLS_REMOVE
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            let cmd_ctx = ctx.clone();
            run_command_blocking(move || {
                let human_actor = verify_human_admin_command_provenance(
                    ctx_store.as_ref(),
                    &cmd_ctx,
                    OP_SKILLS_REMOVE,
                    &params,
                )?;
                let obj = parse_params_object(&params)?;
                let caller = Caller::new(&human_actor);

                if let Some(raw_target) = obj
                    .get("id")
                    .or_else(|| obj.get("path"))
                    .and_then(Value::as_str)
                {
                    let target = validate_raw_path_no_traversal(raw_target)?;
                    if remove_skill_path(ctx_store.as_ref(), &caller, target).map_err(err_failed)? {
                        return Ok(json!({ "ok": true, "removed": target }));
                    }
                    if let Ok(canon) = std::fs::canonicalize(target) {
                        let cstr = canon.display().to_string();
                        if remove_skill_path(ctx_store.as_ref(), &caller, &cstr)
                            .map_err(err_failed)?
                        {
                            return Ok(json!({ "ok": true, "removed": cstr }));
                        }
                    }
                    return Err(err_invalid(format!("skill path '{target}' not found")));
                }

                if let Some(raw_name) = obj.get("name").and_then(Value::as_str) {
                    validate_skill_name(raw_name).map_err(err_invalid)?;
                    let name = raw_name.trim();
                    let skill = ctx_store
                        .table_get::<Skill>(name)
                        .map_err(err_failed)?
                        .ok_or_else(|| err_invalid(format!("skill '{name}' not found")))?;
                    if skill.path.trim().is_empty() {
                        return Err(err_invalid(format!(
                            "skill '{name}' is not backed by a removable skill path"
                        )));
                    }
                    let registered_paths =
                        list_skill_paths(ctx_store.as_ref()).map_err(err_failed)?;
                    let skill_path = Path::new(&skill.path);
                    let matched_id = registered_paths
                        .into_iter()
                        .find(|sp| {
                            skill_path == Path::new(&sp.path) || skill_path.starts_with(&sp.path)
                        })
                        .map(|sp| sp.record.id)
                        .ok_or_else(|| err_invalid(format!("skill path for '{name}' not found")))?;
                    if !remove_skill_path(ctx_store.as_ref(), &caller, &matched_id)
                        .map_err(err_failed)?
                    {
                        return Err(err_invalid(format!("skill path '{matched_id}' not found")));
                    }
                    return Ok(json!({
                        "ok": true,
                        "removed": matched_id,
                        "skill": name,
                    }));
                }

                Err(err_invalid(
                    "skills.remove requires string 'id', 'path', or 'name'",
                ))
            })
            .await
        })
    }
}

/// `skills.list` (`DoorClass::Read`).
pub struct SkillsListHandler {
    _runtime: Arc<SkillsCommandRuntime>,
}

impl CommandHandler for SkillsListHandler {
    fn op(&self) -> &str {
        OP_SKILLS_LIST
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::Read
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let _ = parse_params_object(&params)?;
            let ctx_store = resolve_command_backend(&ctx.store);
            run_command_blocking(move || {
                let skill_paths = list_skill_paths_json(ctx_store.as_ref()).map_err(err_failed)?;
                let (skills, role_skills, agent_skills) =
                    list_skills_snapshot_json(ctx_store.as_ref()).map_err(err_failed)?;
                Ok(json!({
                    "ok": true,
                    "skill_paths": skill_paths,
                    "skills": skills,
                    "role_skills": role_skills,
                    "agent_skills": agent_skills,
                }))
            })
            .await
        })
    }
}

/// Registers all `skills.*` `CommandHandler`s (`skills.add`, `skills.remove`, `skills.list`)
/// on `registry`.
pub fn register_skills_command_handlers(
    registry: &mut DefaultCommandHandlerRegistry,
    runtime: Arc<SkillsCommandRuntime>,
) -> Result<(), String> {
    registry.register(Arc::new(SkillsAddHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(SkillsRemoveHandler))?;
    registry.register(Arc::new(SkillsListHandler { _runtime: runtime }))?;
    Ok(())
}
