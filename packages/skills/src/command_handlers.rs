//! `agent_command` handlers for `packages/skills` (`skills.add`, `skills.remove`, `skills.list`)
//! with strict path and skill-name validation.

use crate::discovery::validate_and_discover_skill_path;
use crate::store::{
    add_skill_path, list_skill_paths, list_skill_paths_json, list_skills_snapshot_json,
    remove_skill_path, Skill,
};
use crate::watch::validate_skill_name;
use impromptu_core::state::{
    is_human_principal, is_multi_user_backend, redact_uri_passwords_in_text,
    resolve_command_backend, resolve_store_members_caller_auth, AgentCommandError,
    AgentCommandNode, AgentCommandResult, Caller, CommandContext, CommandHandler,
    CommandHandlerRegistry, CommitPrivilege, CommitProvenance, DefaultCommandHandlerRegistry,
    EventFilter, EventQuery, Node, StoreBackend, StoreBackendExt, StoreEvent, StoreEventKind,
    DEFAULT_HUMAN_PRINCIPAL, E_APPROVAL_REQUIRED, E_HANDLER_FAILED, E_INVALID_COMMAND,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::RefFut;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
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

const PROVENANCE_PAGE_LIMIT: usize = 500;
const PROVENANCE_MAX_PAGES: usize = 20;
const REVOKED_PRINCIPAL_TAGS: &[&str] = &[
    "status:suspended",
    "role:revoked",
    "rbac:denied",
    "disabled",
];

fn is_mutating_node_event(ev: &StoreEvent) -> bool {
    ev.kind == StoreEventKind::NodePut.as_str()
        || ev.kind == StoreEventKind::NodeDeleted.as_str()
        || ev.kind == StoreEventKind::NodeTagsAdded.as_str()
        || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
}

fn node_is_revoked(node: &Node) -> bool {
    !node.deleted
        && node.tags.iter().any(|tag| {
            let clean = tag.trim();
            REVOKED_PRINCIPAL_TAGS
                .iter()
                .any(|rev| clean.eq_ignore_ascii_case(rev))
        })
}

fn query_target_events_bounded(
    store: &dyn StoreBackend,
    target_id: &str,
) -> Result<Vec<StoreEvent>, AgentCommandError> {
    let mut out = Vec::new();
    let mut since_seq = 0u64;
    for _ in 0..PROVENANCE_MAX_PAGES {
        let batch = store
            .events_query(EventQuery {
                since_seq,
                any_of: vec![EventFilter {
                    targets: vec![target_id.to_string()],
                    ..Default::default()
                }],
                limit: Some(PROVENANCE_PAGE_LIMIT),
                ..Default::default()
            })
            .map_err(|e| err_approval(format!("command provenance query failed: {e}")))?;
        let count = batch.len();
        if let Some(last) = batch.last() {
            if last.seq <= since_seq {
                return Err(err_approval(format!(
                    "event history for '{target_id}' did not advance seq ({} <= {since_seq})",
                    last.seq
                )));
            }
            since_seq = last.seq;
        }
        out.extend(batch);
        if count < PROVENANCE_PAGE_LIMIT {
            return Ok(out);
        }
    }
    Err(err_approval(format!(
        "event history for '{target_id}' exceeded maximum bounded pages"
    )))
}

fn verify_active_human_owner(
    store: &dyn StoreBackend,
    principal: &str,
) -> Result<(), AgentCommandError> {
    let p = principal.trim();
    if !is_human_principal(p) {
        return Err(err_approval(format!(
            "principal '{p}' is not a canonical human:* principal"
        )));
    }
    let actor_node = store
        .node_get(p)
        .map_err(|e| err_approval(format!("actor lookup failed: {e}")))?
        .filter(|n| !n.deleted);
    if actor_node.as_ref().is_some_and(node_is_revoked) {
        return Err(err_approval(format!(
            "human principal '{p}' is disabled/revoked"
        )));
    }
    if let Some(auth) = resolve_store_members_caller_auth(store, p)
        .map_err(|e| err_approval(format!("owner authorization failed: {e}")))?
    {
        if p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Err(err_approval(
                "multi-user Store forbids implicit human:owner principal",
            ));
        }
        let ok = auth.multi_user
            && auth.privilege == CommitPrivilege::Owner
            && auth.provenance == Some(CommitProvenance::Directive);
        if !ok {
            return Err(err_approval(format!(
                "human principal '{p}' is not an active Store Owner"
            )));
        }
        return Ok(());
    }
    if is_multi_user_backend(store)
        .map_err(|e| err_approval(format!("tenancy lookup failed: {e}")))?
    {
        if p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Err(err_approval(
                "multi-user Store forbids implicit human:owner principal",
            ));
        }
        if !actor_node.is_some_and(|n| n.has_tag("role:owner")) {
            return Err(err_approval(format!(
                "human principal '{p}' is not an active Store Owner"
            )));
        }
    }
    Ok(())
}

fn pinned_command_fields(body: &Value) -> (Value, Value, Value, Value) {
    (
        body.get("op").cloned().unwrap_or(Value::Null),
        body.get("door").cloned().unwrap_or(Value::Null),
        body.get("params").cloned().unwrap_or(Value::Null),
        body.get("approval").cloned().unwrap_or(Value::Null),
    )
}

fn required_put_body<'a>(
    ev: &'a StoreEvent,
    cmd_id: &str,
) -> Result<&'a Value, AgentCommandError> {
    if ev.payload.get("body_omitted").and_then(Value::as_bool) == Some(true) {
        return Err(err_approval(format!(
            "command '{cmd_id}' NodePut event has body_omitted=true"
        )));
    }
    ev.payload
        .get("body")
        .filter(|b| b.is_object())
        .ok_or_else(|| err_approval(format!("command '{cmd_id}' NodePut event missing body")))
}

fn body_claimed_by(body: &Value) -> Result<Option<&str>, &'static str> {
    match body.get("claimed_by") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim()).filter(|t| !t.is_empty())),
        Some(_) => Err("claimed_by must be a string or null"),
    }
}

fn non_status_tags_from_slice(tags: &[String]) -> BTreeSet<String> {
    tags.iter()
        .filter(|t| !t.starts_with("status:"))
        .cloned()
        .collect()
}

fn required_event_non_status_tags(
    ev: &StoreEvent,
    cmd_id: &str,
) -> Result<BTreeSet<String>, AgentCommandError> {
    let arr = ev
        .payload
        .get("tags")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            err_approval(format!(
                "command '{cmd_id}' event '{}' missing tags array",
                ev.kind
            ))
        })?;
    let mut out = BTreeSet::new();
    for item in arr {
        let tag = item.as_str().ok_or_else(|| {
            err_approval(format!(
                "command '{cmd_id}' event '{}' has non-string tag",
                ev.kind
            ))
        })?;
        if !tag.starts_with("status:") {
            out.insert(tag.to_string());
        }
    }
    Ok(out)
}

fn is_status_only_tag_delta(ev: &StoreEvent) -> bool {
    let Some(arr) = ev.payload.get("delta").and_then(Value::as_array) else {
        return false;
    };
    !arr.is_empty()
        && arr
            .iter()
            .all(|item| item.as_str().is_some_and(|t| t.starts_with("status:")))
}

fn verify_human_admin_command_provenance(
    store: &dyn StoreBackend,
    command_id: &str,
    agent_principal: &str,
    op: &str,
    expected_params: &Value,
) -> Result<String, AgentCommandError> {
    let node = store
        .node_get(command_id)
        .map_err(|e| err_approval(format!("command lookup failed: {e}")))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| {
            err_approval(format!(
                "mutating command '{command_id}' ({op}) missing Store command node"
            ))
        })?;
    let cmd = AgentCommandNode::from_node_and_edges(&node, &[]).map_err(err_approval)?;
    let owner = cmd.owner.trim().to_string();
    if !is_human_principal(&owner) {
        return Err(err_approval(format!(
            "mutating command '{command_id}' ({op}) owned by '{owner}' requires human:* authorization"
        )));
    }
    if cmd.op != op || &cmd.params != expected_params {
        return Err(err_approval(format!(
            "command '{}' body does not match executed op/params",
            cmd.id
        )));
    }

    let events = query_target_events_bounded(store, &cmd.id)?;
    let mut mutating: Vec<(&StoreEvent, u64)> = Vec::new();
    for ev in &events {
        if !is_mutating_node_event(ev) {
            continue;
        }
        if ev.kind == StoreEventKind::NodeDeleted.as_str() {
            return Err(err_approval(format!(
                "command '{}' has NodeDeleted event in provenance history",
                cmd.id
            )));
        }
        let Some(ver) = ev.payload.get("version").and_then(Value::as_u64) else {
            return Err(err_approval(format!(
                "command '{}' has unversioned '{}' mutation event",
                cmd.id, ev.kind
            )));
        };
        if ver > cmd.version {
            return Err(err_approval(format!(
                "command '{}' has mutation event v{ver} past loaded v{}",
                cmd.id, cmd.version
            )));
        }
        mutating.push((ev, ver));
    }
    mutating.sort_by_key(|(ev, ver)| (*ver, ev.seq));
    let has_contiguous_versions = !mutating.is_empty()
        && mutating.len() as u64 == cmd.version
        && mutating
            .iter()
            .enumerate()
            .all(|(idx, (_, ver))| *ver == (idx as u64) + 1);
    if !has_contiguous_versions {
        return Err(err_approval(format!(
            "command '{}' lacks complete server-stamped commit provenance through v{}",
            cmd.id, cmd.version
        )));
    }

    let (create_ev, create_ver) = mutating[0];
    if create_ver != 1
        || create_ev.kind != StoreEventKind::NodePut.as_str()
        || create_ev.actor != owner
        || create_ev
            .payload
            .get("owner")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(owner.as_str())
    {
        return Err(err_approval(format!(
            "human-owned command '{}' ({op}) lacks version-1 NodePut by '{owner}'",
            cmd.id
        )));
    }
    let create_body = required_put_body(create_ev, &cmd.id)?;
    if body_claimed_by(create_body)
        .map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?
        .is_some()
    {
        return Err(err_approval(format!(
            "command '{}' version-1 NodePut must not be pre-claimed",
            cmd.id
        )));
    }

    let mut pre_claim_pinned = pinned_command_fields(create_body);
    let mut pre_claim_non_status_tags = required_event_non_status_tags(create_ev, &cmd.id)?;
    let executor_actor = agent_principal.trim();
    let mut in_post_claim = false;
    let mut saw_claim_put = false;

    for &(ev, _) in &mutating[1..] {
        if !in_post_claim {
            let is_put = ev.kind == StoreEventKind::NodePut.as_str();
            let is_claimed_put = if is_put {
                let body = required_put_body(ev, &cmd.id)?;
                body_claimed_by(body)
                    .map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?
                    .is_some()
            } else {
                false
            };
            let is_executor_status_tag = !is_put
                && !executor_actor.is_empty()
                && ev.actor == executor_actor
                && is_status_only_tag_delta(ev);
            let is_executor_claim_put =
                is_claimed_put && !executor_actor.is_empty() && ev.actor == executor_actor;
            if is_executor_claim_put || is_executor_status_tag {
                in_post_claim = true;
            } else if is_claimed_put {
                return Err(err_approval(format!(
                    "command '{}' claimed_by set by non-executor actor '{}'",
                    cmd.id, ev.actor
                )));
            } else {
                if ev.actor != owner {
                    return Err(err_approval(format!(
                        "human command '{}' ({op}) was mutated by non-owner actor before claim",
                        cmd.id
                    )));
                }
                if is_put {
                    if ev
                        .payload
                        .get("owner")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        != Some(owner.as_str())
                    {
                        return Err(err_approval(format!(
                            "command '{}' owner changed before claim",
                            cmd.id
                        )));
                    }
                    let body = required_put_body(ev, &cmd.id)?;
                    pre_claim_pinned = pinned_command_fields(body);
                }
                pre_claim_non_status_tags = required_event_non_status_tags(ev, &cmd.id)?;
                continue;
            }
        }

        if executor_actor.is_empty() || ev.actor != executor_actor {
            return Err(err_approval(format!(
                "command '{}' was mutated by non-executor actor '{}' during execution",
                cmd.id, ev.actor
            )));
        }
        if ev.kind == StoreEventKind::NodePut.as_str() {
            if ev
                .payload
                .get("owner")
                .and_then(Value::as_str)
                .map(str::trim)
                != Some(owner.as_str())
            {
                return Err(err_approval(format!(
                    "command '{}' owner changed during claim/run",
                    cmd.id
                )));
            }
            let body = required_put_body(ev, &cmd.id)?;
            let claimed_by = body_claimed_by(body)
                .map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?;
            if claimed_by != Some(executor_actor) {
                return Err(err_approval(format!(
                    "command '{}' executor altered claimed_by during claim/run",
                    cmd.id
                )));
            }
            if pinned_command_fields(body) != pre_claim_pinned {
                return Err(err_approval(format!(
                    "command '{}' executor altered pinned command fields during claim/run",
                    cmd.id
                )));
            }
            if required_event_non_status_tags(ev, &cmd.id)? != pre_claim_non_status_tags {
                return Err(err_approval(format!(
                    "command '{}' executor altered non-status tags during claim/run",
                    cmd.id
                )));
            }
            saw_claim_put = true;
        } else if ev.kind == StoreEventKind::NodeTagsAdded.as_str()
            || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
        {
            if !is_status_only_tag_delta(ev)
                || required_event_non_status_tags(ev, &cmd.id)? != pre_claim_non_status_tags
            {
                return Err(err_approval(format!(
                    "command '{}' executor altered non-status tags during claim/run",
                    cmd.id
                )));
            }
        } else {
            return Err(err_approval(format!(
                "command '{}' unexpected event kind '{}' during claim/run",
                cmd.id, ev.kind
            )));
        }
    }

    if in_post_claim && !saw_claim_put {
        return Err(err_approval(format!(
            "command '{}' has executor status tag mutation without claim NodePut",
            cmd.id
        )));
    }
    let live_claimed_by = body_claimed_by(&node.body)
        .map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?;
    let expected_claimed_by = in_post_claim.then_some(executor_actor);
    if live_claimed_by != expected_claimed_by {
        return Err(err_approval(format!(
            "command '{}' live claimed_by does not match provenance",
            cmd.id
        )));
    }
    if pinned_command_fields(&node.body) != pre_claim_pinned {
        return Err(err_approval(format!(
            "command '{}' live body does not match pinned pre-claim provenance",
            cmd.id
        )));
    }
    if non_status_tags_from_slice(&node.tags) != pre_claim_non_status_tags {
        return Err(err_approval(format!(
            "command '{}' live non-status tags do not match pre-claim provenance",
            cmd.id
        )));
    }

    verify_active_human_owner(store, &owner)?;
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
            let command_id = ctx.command_id.clone();
            let agent_principal = ctx.agent_principal.clone();
            let cfg_path = self.runtime.config_path.clone();
            run_command_blocking(move || {
                let human_actor = verify_human_admin_command_provenance(
                    ctx_store.as_ref(),
                    &command_id,
                    &agent_principal,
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
            let command_id = ctx.command_id.clone();
            let agent_principal = ctx.agent_principal.clone();
            run_command_blocking(move || {
                let human_actor = verify_human_admin_command_provenance(
                    ctx_store.as_ref(),
                    &command_id,
                    &agent_principal,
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
