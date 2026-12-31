//! L1 `session.*` `agent_command` handlers (`session.start`, `session.stop`, `session.restart`,
//! `session.pause`, `session.resume`, `session.status`, `session.send_message`,
//! `session.turn_cancel`).
//!
//! Reuses [`AgentCoordinator`], [`StandingSupervisor`], [`set_standing_manually_stopped`], and
//! [`validate_identifier_slug`] with zero session/runtime duplication.

use impromptu_core::state::{
    AgentCommandError, AgentCommandNode, AgentCommandResult, CommandContext, CommandHandler,
    CommandHandlerRegistry, E_APPROVAL_REQUIRED, E_CANCELLED, E_HANDLER_FAILED, E_INVALID_COMMAND,
};
use impromptu_core::RefFut;
use crate::config::normalize_agent_principal;
use crate::coordinator::{
    AgentCoordinator, AgentSessionRecord, CreateSessionRequest, ForkSessionRequest,
    ResumeSessionRequest,
};
use crate::queued_inputs::{
    abort_turn_atomically, scope_id_for_session, AbortTurnCommitOutcome, AbortTurnParams,
    AbortedPartialOutput,
};
use crate::standing::{
    is_missing_native_session_error, request_standing_turn_cancel, set_standing_manually_stopped,
    StandingSupervisor,
};
use crate::wire::{
    validate_identifier_slug, CancelReason, ContentBlock, McpMountSpec, SessionStatus, SteerInput,
    TurnInput,
};
use crate::generate_random_uid as generate_store_uid;
use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_core::state::{
    is_human_principal, resolve_command_backend, sha256_hex_json, Caller, EventFilter, EventQuery,
    StoreBackend, StoreBackendExt, StoreEvent, StoreEventKind,
};
use impromptu_core::tool::DoorClass;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub const OP_SESSION_START: &str = "session.start";
pub const OP_SESSION_STOP: &str = "session.stop";
pub const OP_SESSION_RESTART: &str = "session.restart";
pub const OP_SESSION_PAUSE: &str = "session.pause";
pub const OP_SESSION_RESUME: &str = "session.resume";
pub const OP_SESSION_STATUS: &str = "session.status";
pub const OP_SESSION_SEND_MESSAGE: &str = "session.send_message";
pub const OP_SESSION_TURN_CANCEL: &str = "session.turn_cancel";

const MAX_SESSION_ID_LEN: usize = 128;
const MAX_PROMPT_BYTES: usize = 256 * 1024;
const MAX_TAPE_TAIL_LIMIT: usize = 50;

/// Shared runtime dependencies injected into `session.*` [`CommandHandler`]s.
#[derive(Clone)]
pub struct SessionCommandDeps {
    pub coordinator: Arc<AgentCoordinator>,
    pub standing: Option<StandingSupervisor>,
}

impl SessionCommandDeps {
    pub fn new(coordinator: Arc<AgentCoordinator>, standing: Option<StandingSupervisor>) -> Self {
        Self {
            coordinator,
            standing,
        }
    }
}

fn validate_caller_principal(ctx: &CommandContext) -> Result<(), AgentCommandError> {
    let raw = ctx.agent_principal.trim();
    Caller::agent(raw).map(|_| ()).map_err(|e| {
        AgentCommandError::new(
            E_INVALID_COMMAND,
            format!("invalid executor agent_principal '{}': {e}", ctx.agent_principal),
        )
    })
}

fn validate_session_id(raw: &str) -> Result<String, AgentCommandError> {
    let s = raw.trim();
    if s.is_empty()
        || s.len() > MAX_SESSION_ID_LEN
        || s.contains("..")
        || !s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')
        })
    {
        return Err(AgentCommandError::new(
            E_INVALID_COMMAND,
            format!("invalid session_id '{raw}'"),
        ));
    }
    Ok(s.to_string())
}

fn validate_opt_session_id(raw: Option<&str>) -> Result<Option<String>, AgentCommandError> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_session_id)
        .transpose()
}

fn validate_agent_id(raw: &str) -> Result<String, AgentCommandError> {
    validate_identifier_slug("agent_id", raw)
        .map_err(|e| AgentCommandError::new(E_INVALID_COMMAND, e))
}

fn validate_opt_agent_id(raw: Option<&str>) -> Result<Option<String>, AgentCommandError> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_agent_id)
        .transpose()
}

fn validate_opt_principal(raw: Option<&str>) -> Result<Option<String>, AgentCommandError> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            normalize_agent_principal(s)
                .map_err(|e| AgentCommandError::new(E_INVALID_COMMAND, e))
        })
        .transpose()
}

fn validate_cwd(raw: &str) -> Result<String, AgentCommandError> {
    let s = raw.trim();
    if s.is_empty() || s.starts_with('-') || s.chars().any(char::is_control) {
        return Err(AgentCommandError::new(
            E_INVALID_COMMAND,
            "invalid cwd",
        ));
    }
    Ok(s.to_string())
}

fn validate_opt_cwd(raw: Option<&str>) -> Result<Option<String>, AgentCommandError> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_cwd)
        .transpose()
}

fn parse_params<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, AgentCommandError> {
    let normalized = if params.is_null() { json!({}) } else { params };
    serde_json::from_value(normalized)
        .map_err(|e| AgentCommandError::new(E_INVALID_COMMAND, format!("invalid params: {e}")))
}

async fn cmd_store_blocking<T, F>(f: F) -> Result<T, AgentCommandError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, AgentCommandError> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| {
            AgentCommandError::new(
                E_HANDLER_FAILED,
                format!("session command store task failed: {e}"),
            )
        })?
}

async fn set_standing_stopped_with_code(
    store: &Arc<dyn StoreBackend>,
    principal: &str,
    stopped: bool,
    code: &'static str,
) -> Result<(), AgentCommandError> {
    let st = Arc::clone(store);
    let p = principal.to_string();
    cmd_store_blocking(move || {
        set_standing_manually_stopped(st.as_ref(), &p, stopped)
            .map_err(|e| AgentCommandError::new(code, redact_secrets(&e)))
    })
    .await
}

async fn set_standing_stopped_async(
    store: &Arc<dyn StoreBackend>,
    principal: &str,
    stopped: bool,
) -> Result<(), AgentCommandError> {
    set_standing_stopped_with_code(store, principal, stopped, E_HANDLER_FAILED).await
}

async fn get_session_async(
    coord: &Arc<AgentCoordinator>,
    sid: &str,
) -> Result<Option<AgentSessionRecord>, AgentCommandError> {
    let c = Arc::clone(coord);
    let s = sid.to_string();
    cmd_store_blocking(move || {
        c.get_session(&s)
            .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e)))
    })
    .await
}

fn require_session_sync(
    coord: &AgentCoordinator,
    sid: &str,
    expected_agent_id: Option<&str>,
) -> Result<AgentSessionRecord, AgentCommandError> {
    let rec = coord
        .get_session(sid)
        .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e)))?
        .ok_or_else(|| {
            AgentCommandError::new(E_INVALID_COMMAND, format!("unknown agent_session '{sid}'"))
        })?;
    if let Some(aid) = expected_agent_id {
        if rec.agent_id != aid {
            return Err(AgentCommandError::new(
                E_INVALID_COMMAND,
                format!(
                    "agent_session '{sid}' belongs to agent '{}', not '{aid}'",
                    rec.agent_id
                ),
            ));
        }
    }
    Ok(rec)
}

async fn require_session(
    coord: &Arc<AgentCoordinator>,
    sid: &str,
    expected_agent_id: Option<&str>,
) -> Result<AgentSessionRecord, AgentCommandError> {
    let c = Arc::clone(coord);
    let s = sid.to_string();
    let aid = expected_agent_id.map(str::to_string);
    cmd_store_blocking(move || require_session_sync(&c, &s, aid.as_deref())).await
}

/// Verifies server-stamped provenance and owner authorization for mutating `session.*` commands:
/// requires a live Store `cmd:*` node owned by a `human:*` principal or the executing
/// `ctx.agent_principal` itself, with zero third-party `agent:*` mutations in its event log.
async fn verify_mutating_session_caller(
    store: &Arc<dyn StoreBackend>,
    ctx: &CommandContext,
    op: &'static str,
) -> Result<(), AgentCommandError> {
    let st = Arc::clone(store);
    let command_id = ctx.command_id.clone();
    let agent_principal = ctx.agent_principal.clone();
    cmd_store_blocking(move || {
        verify_mutating_session_caller_sync(st.as_ref(), &command_id, &agent_principal, op)
    })
    .await
}

fn verify_mutating_session_caller_sync(
    store: &dyn StoreBackend,
    command_id: &str,
    agent_principal: &str,
    op: &str,
) -> Result<(), AgentCommandError> {
    let node = store
        .node_get(command_id)
        .map_err(|e| AgentCommandError::new(E_APPROVAL_REQUIRED, e))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| {
            AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!("mutating command '{command_id}' ({op}) missing Store command node"),
            )
        })?;
    if !is_human_principal(&node.owner) && node.owner != agent_principal {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!(
                "mutating command '{command_id}' ({op}) owned by '{}' cannot mutate '{agent_principal}' (requires human:* or self)",
                node.owner
            ),
        ));
    }

    let events = store
        .events_query(EventQuery {
            since_seq: 0,
            any_of: vec![EventFilter {
                targets: vec![command_id.to_string()],
                ..Default::default()
            }],
            limit: Some(500),
            ..Default::default()
        })
        .map_err(|e| AgentCommandError::new(E_APPROVAL_REQUIRED, e))?;
    let mutating: Vec<&StoreEvent> = events
        .iter()
        .filter(|ev| {
            ev.kind == StoreEventKind::NodePut.as_str()
                || ev.kind == StoreEventKind::NodeDeleted.as_str()
                || ev.kind == StoreEventKind::NodeTagsAdded.as_str()
                || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
        })
        .collect();
    if mutating.is_empty() {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!("mutating command '{command_id}' ({op}) lacks server-stamped commit provenance"),
        ));
    }
    if mutating.iter().any(|ev| {
        ev.actor != node.owner && ev.actor != agent_principal && !is_human_principal(&ev.actor)
    }) {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!(
                "mutating command '{command_id}' ({op}) was modified by third-party agent before claim"
            ),
        ));
    }
    if is_human_principal(&node.owner) {
        let has_owner_put = mutating.iter().any(|ev| {
            ev.kind == StoreEventKind::NodePut.as_str()
                && ev.actor == node.owner
                && ev.payload.get("version").and_then(Value::as_u64) == Some(1)
        });
        if !has_owner_put {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!(
                    "human-owned command '{command_id}' ({op}) lacks version-1 NodePut by '{}'",
                    node.owner
                ),
            ));
        }
    }
    Ok(())
}

/// Resolves and validates `session_id` + `agent_id` + optional `principal` consistency BEFORE any
/// Store mutation (such as `set_standing_manually_stopped`).
async fn resolve_validated_session_with_principal(
    coord: &Arc<AgentCoordinator>,
    sid_opt: Option<&str>,
    agent_id_opt: Option<&str>,
    principal_opt: Option<&str>,
) -> Result<Option<AgentSessionRecord>, AgentCommandError> {
    let Some(sid) = sid_opt else {
        return Ok(None);
    };
    let rec = require_session(coord, sid, agent_id_opt).await?;
    if let Some(req_p) = principal_opt {
        if rec.principal.as_deref() != Some(req_p) {
            return Err(AgentCommandError::new(
                E_INVALID_COMMAND,
                format!(
                    "agent_session '{sid}' belongs to principal '{:?}', not '{req_p}'",
                    rec.principal
                ),
            ));
        }
    }
    Ok(Some(rec))
}

/// Verifies fail-closed `OneWay` door enforcement and `op` + `params_sha256` pinning against the
/// Store `cmd:*` node and its referenced `approval:*` / `inbox:*` node.
async fn verify_session_one_way_pinning(
    store: &Arc<dyn StoreBackend>,
    ctx: &CommandContext,
    expected_op: &'static str,
    raw_params: &Value,
) -> Result<(), AgentCommandError> {
    if ctx.door != DoorClass::OneWay {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!(
                "command '{}' ({expected_op}) requires DoorClass::OneWay approval",
                ctx.command_id
            ),
        ));
    }
    let st = Arc::clone(store);
    let command_id = ctx.command_id.clone();
    let raw = raw_params.clone();
    cmd_store_blocking(move || {
        verify_session_one_way_pinning_sync(st.as_ref(), &command_id, expected_op, &raw)
    })
    .await
}

fn verify_session_one_way_pinning_sync(
    store: &dyn StoreBackend,
    command_id: &str,
    expected_op: &str,
    raw_params: &Value,
) -> Result<(), AgentCommandError> {
    let node = store
        .node_get(command_id)
        .map_err(|e| AgentCommandError::new(E_APPROVAL_REQUIRED, e))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| {
            AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!(
                    "one_way command '{command_id}' ({expected_op}) missing Store command node",
                ),
            )
        })?;
    let edges = store
        .edge_list_kind(Some(command_id), None, Some("assigned_to"))
        .map_err(|e| AgentCommandError::new(E_APPROVAL_REQUIRED, e))?;
    let cmd = AgentCommandNode::from_node_and_edges(&node, &edges)
        .map_err(|e| AgentCommandError::new(E_APPROVAL_REQUIRED, e))?;
    let Some(ref appr) = cmd.approval else {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!("one_way command '{command_id}' missing approval metadata"),
        ));
    };
    let approved_by = appr.approved_by.trim();
    if !is_human_principal(approved_by) {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!(
                "one_way command '{command_id}' approved_by '{approved_by}' must be human:*",
            ),
        ));
    }
    let ref_id = appr.approval_ref.trim();
    let ref_is_store_node = ref_id.starts_with("inbox:")
        || ref_id.starts_with("approval:")
        || ref_id.starts_with("node:");
    let lookup_id = ref_id.strip_prefix("node:").unwrap_or(ref_id);
    let anode = store
        .node_get(lookup_id)
        .map_err(|e| AgentCommandError::new(E_APPROVAL_REQUIRED, e))?
        .filter(|n| !n.deleted);
    let Some(anode) = anode else {
        if ref_is_store_node || !is_human_principal(&cmd.owner) || cmd.owner != approved_by {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!(
                    "one_way command '{command_id}' missing referenced approval node '{lookup_id}'",
                ),
            ));
        }
        return Ok(());
    };
    let pinned_op = anode
        .body
        .get("op")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!("approval node '{lookup_id}' must pin 'op' for '{expected_op}'"),
            )
        })?;
    if pinned_op != expected_op {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!("approval node '{lookup_id}' op '{pinned_op}' != '{expected_op}'"),
        ));
    }
    let pinned_sha = anode
        .body
        .get("params_sha256")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!("approval node '{lookup_id}' must pin 'params_sha256' for '{expected_op}'"),
            )
        })?;
    let actual_sha = sha256_hex_json(raw_params);
    if !pinned_sha.eq_ignore_ascii_case(&actual_sha) {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!("approval node '{lookup_id}' params_sha256 mismatch"),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// session.start (TwoWay)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SessionStartParams {
    pub agent_id: Option<String>,
    pub cwd: Option<String>,
    pub session_id: Option<String>,
    pub mode: Option<String>,
    pub parent_session_id: Option<String>,
    pub at_turn: Option<u64>,
    pub principal: Option<String>,
    pub model_override: Option<String>,
    pub effort_override: Option<String>,
    pub task_id: Option<String>,
    pub thread_id: Option<String>,
    pub assignee: Option<String>,
    pub enable_mcp_bridge: Option<bool>,
    pub enable_hook_bridge: Option<bool>,
    pub mcp_mounts: Vec<McpMountSpec>,
    pub subscribed_hooks: Vec<String>,
    pub spawn_depth: u32,
}

pub struct SessionStartHandler {
    deps: SessionCommandDeps,
}

impl CommandHandler for SessionStartHandler {
    fn op(&self) -> &str {
        OP_SESSION_START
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
            if ctx.cancellation.is_cancelled() {
                return Err(AgentCommandError::new(E_CANCELLED, "session.start cancelled"));
            }
            validate_caller_principal(ctx)?;
            verify_mutating_session_caller(&ctx_store, ctx, OP_SESSION_START).await?;
            let raw_params = params.clone();
            let req: SessionStartParams = parse_params(params)?;
            if !req.mcp_mounts.is_empty() {
                verify_session_one_way_pinning(&ctx_store, ctx, OP_SESSION_START, &raw_params).await?;
            }
            let mode = req
                .mode
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .unwrap_or_else(|| "open".to_string());
            let agent_id = validate_opt_agent_id(req.agent_id.as_deref())?;
            let principal = validate_opt_principal(req.principal.as_deref())?;
            let cwd_opt = validate_opt_cwd(req.cwd.as_deref())?;

            match mode.as_str() {
                "open" | "create" => {
                    let aid = agent_id.ok_or_else(|| {
                        AgentCommandError::new(E_INVALID_COMMAND, "session.start requires 'agent_id'")
                    })?;
                    if self.deps.coordinator.registry().profile(&aid).is_none() {
                        return Err(AgentCommandError::new(
                            E_INVALID_COMMAND,
                            format!("unknown agent profile '{aid}'"),
                        ));
                    }
                    let cwd = cwd_opt.ok_or_else(|| {
                        AgentCommandError::new(E_INVALID_COMMAND, "session.start requires non-empty 'cwd'")
                    })?;
                    let mut create_req = CreateSessionRequest::new(aid, cwd);
                    create_req.principal = principal;
                    create_req.model_override = req.model_override;
                    create_req.effort_override = req.effort_override;
                    create_req.task_id = req.task_id;
                    create_req.thread_id = req.thread_id;
                    create_req.assignee = req.assignee;
                    create_req.enable_mcp_bridge = req.enable_mcp_bridge;
                    create_req.enable_hook_bridge = req.enable_hook_bridge;
                    create_req.mcp_mounts = req.mcp_mounts;
                    create_req.subscribed_hooks = req.subscribed_hooks;
                    create_req.spawn_depth = req.spawn_depth;
                    let session = self
                        .deps
                        .coordinator
                        .create_session(create_req)
                        .await
                        .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e)))?;
                    Ok(json!({ "ok": true, "mode": "open", "session": session }))
                }
                "resume" => {
                    let sid = validate_opt_session_id(req.session_id.as_deref())?.ok_or_else(|| {
                        AgentCommandError::new(
                            E_INVALID_COMMAND,
                            "session.start mode='resume' requires 'session_id'",
                        )
                    })?;
                    let existing = require_session(&self.deps.coordinator, &sid, agent_id.as_deref()).await?;
                    if existing.standing_deploy.is_some() {
                        if let Some(ref p) = existing.principal {
                            set_standing_stopped_async(&ctx_store, p, false).await?;
                        }
                    }
                    let mut resume_req = ResumeSessionRequest::new(sid);
                    resume_req.cwd_override = cwd_opt;
                    resume_req.enable_mcp_bridge = req.enable_mcp_bridge;
                    resume_req.enable_hook_bridge = req.enable_hook_bridge;
                    resume_req.mcp_mounts = req.mcp_mounts;
                    resume_req.subscribed_hooks = req.subscribed_hooks;
                    let session = self
                        .deps
                        .coordinator
                        .resume_session(resume_req)
                        .await
                        .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e)))?;
                    Ok(json!({ "ok": true, "mode": "resume", "session": session }))
                }
                "fork" => {
                    let psid = match validate_opt_session_id(req.parent_session_id.as_deref())? {
                        Some(psid) => psid,
                        None => validate_opt_session_id(req.session_id.as_deref())?.ok_or_else(|| {
                            AgentCommandError::new(
                                E_INVALID_COMMAND,
                                "session.start mode='fork' requires 'parent_session_id'",
                            )
                        })?,
                    };
                    let _parent = require_session(&self.deps.coordinator, &psid, None).await?;
                    let mut fork_req = ForkSessionRequest::new(psid);
                    fork_req.at_turn = req.at_turn;
                    fork_req.agent_id_override = agent_id;
                    fork_req.cwd_override = cwd_opt;
                    fork_req.task_id = req.task_id;
                    fork_req.thread_id = req.thread_id;
                    fork_req.enable_mcp_bridge = req.enable_mcp_bridge;
                    fork_req.enable_hook_bridge = req.enable_hook_bridge;
                    let session = self
                        .deps
                        .coordinator
                        .fork_session(fork_req)
                        .await
                        .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e)))?;
                    Ok(json!({ "ok": true, "mode": "fork", "session": session }))
                }
                other => Err(AgentCommandError::new(
                    E_INVALID_COMMAND,
                    format!("invalid session.start mode '{other}' (expected open|resume|fork)"),
                )),
            }
        })
    }
}

// ---------------------------------------------------------------------------
// session.stop (OneWay)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SessionStopParams {
    pub session_id: Option<String>,
    pub agent_id: Option<String>,
    pub principal: Option<String>,
    pub reason: Option<String>,
    pub cancel_active_turn: Option<bool>,
    pub scope_id: Option<String>,
    pub partial_text: Option<String>,
    pub last_trace_seq: Option<u64>,
    pub thread_id: Option<String>,
    pub channel: Option<String>,
    pub author: Option<String>,
}

fn resolve_command_actor(store: &dyn StoreBackend, command_id: &str, agent_principal: &str) -> String {
    store
        .node_get(command_id)
        .ok()
        .flatten()
        .filter(|n| !n.deleted)
        .map(|n| n.owner)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| agent_principal.to_string())
}

struct SessionAbortInputs {
    turn_id: String,
    abort_reason: String,
    scope_id: Option<String>,
    partial_text: Option<String>,
    last_trace_seq: Option<u64>,
    thread_id: Option<String>,
    channel: Option<String>,
    author: Option<String>,
}

async fn abort_session_turn_queued_inputs(
    store: &Arc<dyn StoreBackend>,
    ctx: &CommandContext,
    rec: &AgentSessionRecord,
    input: SessionAbortInputs,
) -> Result<AbortTurnCommitOutcome, AgentCommandError> {
    let st = Arc::clone(store);
    let command_id = ctx.command_id.clone();
    let agent_principal = ctx.agent_principal.clone();
    let now_ms = ctx.now_ms;
    let rec = rec.clone();
    cmd_store_blocking(move || {
        abort_session_turn_queued_inputs_sync(
            st.as_ref(),
            &command_id,
            &agent_principal,
            now_ms,
            &rec,
            input,
        )
    })
    .await
}

fn abort_session_turn_queued_inputs_sync(
    store: &dyn StoreBackend,
    command_id: &str,
    agent_principal: &str,
    now_ms: i64,
    rec: &AgentSessionRecord,
    input: SessionAbortInputs,
) -> Result<AbortTurnCommitOutcome, AgentCommandError> {
    let scope_id = input
        .scope_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            scope_id_for_session(
                &rec.session_id,
                input.thread_id.as_deref().or(rec.thread_id.as_deref()),
            )
        });
    let aborted_by = resolve_command_actor(store, command_id, agent_principal);
    let target_agent = Caller::agent(rec.effective_principal())
        .map(|c| c.principal)
        .unwrap_or_else(|_| agent_principal.to_string());
    let _ = &input.author;
    let partial = input.partial_text.and_then(|text| {
        let seq = input.last_trace_seq.unwrap_or(0);
        (seq > 0 && !text.is_empty()).then(|| AbortedPartialOutput {
            message_id: None,
            text,
            last_trace_seq: seq,
            thread_id: input.thread_id.or_else(|| rec.thread_id.clone()),
            channel: input.channel,
            author: Some(target_agent.clone()),
        })
    });
    abort_turn_atomically(
        store,
        agent_principal,
        AbortTurnParams {
            turn_id: input.turn_id,
            scope_id,
            target_agent: Some(target_agent),
            aborted_by,
            abort_reason: input.abort_reason,
            partial,
            lease_precondition: None,
            update_turn_checkpoint: true,
            now_ms: Some(now_ms),
        },
    )
    .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e.to_string())))
}

pub struct SessionStopHandler {
    deps: SessionCommandDeps,
}

impl CommandHandler for SessionStopHandler {
    fn op(&self) -> &str {
        OP_SESSION_STOP
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::OneWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            if ctx.cancellation.is_cancelled() {
                return Err(AgentCommandError::new(E_CANCELLED, "session.stop cancelled"));
            }
            validate_caller_principal(ctx)?;
            verify_session_one_way_pinning(&ctx_store, ctx, OP_SESSION_STOP, &params).await?;

            let req: SessionStopParams = parse_params(params)?;
            let sid_opt = validate_opt_session_id(req.session_id.as_deref())?;
            let agent_id_opt = validate_opt_agent_id(req.agent_id.as_deref())?;
            let principal_opt = validate_opt_principal(req.principal.as_deref())?;
            if sid_opt.is_none() && principal_opt.is_none() {
                return Err(AgentCommandError::new(
                    E_INVALID_COMMAND,
                    "session.stop requires 'session_id' or 'principal'",
                ));
            }

            let rec_opt = resolve_validated_session_with_principal(
                &self.deps.coordinator,
                sid_opt.as_deref(),
                agent_id_opt.as_deref(),
                principal_opt.as_deref(),
            ).await?;

            let mut standing_stopped = false;
            if let Some(ref p) = principal_opt {
                set_standing_stopped_with_code(&ctx_store, p, true, E_INVALID_COMMAND).await?;
                standing_stopped = true;
            }

            let session = if let (Some(ref sid), Some(rec)) = (&sid_opt, rec_opt) {
                if rec.standing_deploy.is_some() {
                    if let Some(ref p) = rec.principal {
                        if !standing_stopped {
                            set_standing_stopped_async(&ctx_store, p, true).await?;
                            standing_stopped = true;
                        }
                    }
                }
                if rec.status.is_turn_active() && req.cancel_active_turn.unwrap_or(true) {
                    let _ = self
                        .deps
                        .coordinator
                        .cancel_turn(sid, CancelReason::UserRequested)
                        .await;
                    if let Some(ref tid) = rec.active_turn_id {
                        let _ = abort_session_turn_queued_inputs(
                            &ctx_store,
                            ctx,
                            &rec,
                            SessionAbortInputs {
                                turn_id: tid.clone(),
                                abort_reason: req
                                    .reason
                                    .as_deref()
                                    .unwrap_or("user_requested")
                                    .to_string(),
                                scope_id: req.scope_id.clone(),
                                partial_text: req.partial_text.clone(),
                                last_trace_seq: req.last_trace_seq,
                                thread_id: req.thread_id.clone(),
                                channel: req.channel.clone(),
                                author: req.author.clone(),
                            },
                        ).await?;
                    }
                }
                if rec.status == SessionStatus::Closed {
                    Some(rec)
                } else {
                    match self.deps.coordinator.close_session(sid).await {
                        Ok(closed) => Some(closed),
                        Err(err) if standing_stopped && err.contains("[invalid_session_state]") => {
                            get_session_async(&self.deps.coordinator, sid).await?
                        }
                        Err(err) => {
                            return Err(AgentCommandError::new(
                                E_HANDLER_FAILED,
                                redact_secrets(&err),
                            ));
                        }
                    }
                }
            } else {
                None
            };

            Ok(json!({
                "ok": true,
                "session_id": sid_opt,
                "principal": principal_opt,
                "standing_stopped": standing_stopped,
                "reason": req.reason,
                "session": session,
            }))
        })
    }
}

// ---------------------------------------------------------------------------
// session.restart (TwoWay)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SessionRestartParams {
    pub session_id: String,
    pub agent_id: Option<String>,
    pub cwd_override: Option<String>,
    pub fresh: bool,
    pub enable_mcp_bridge: Option<bool>,
    pub enable_hook_bridge: Option<bool>,
}

pub struct SessionRestartHandler {
    deps: SessionCommandDeps,
}

impl CommandHandler for SessionRestartHandler {
    fn op(&self) -> &str {
        OP_SESSION_RESTART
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
            if ctx.cancellation.is_cancelled() {
                return Err(AgentCommandError::new(E_CANCELLED, "session.restart cancelled"));
            }
            validate_caller_principal(ctx)?;
            verify_mutating_session_caller(&ctx_store, ctx, OP_SESSION_RESTART).await?;
            let req: SessionRestartParams = parse_params(params)?;
            let sid = validate_session_id(&req.session_id)?;
            let agent_id_opt = validate_opt_agent_id(req.agent_id.as_deref())?;
            let cwd_override = validate_opt_cwd(req.cwd_override.as_deref())?;

            let rec = require_session(&self.deps.coordinator, &sid, agent_id_opt.as_deref()).await?;
            if rec.status.is_turn_active() {
                self.deps
                    .coordinator
                    .cancel_turn(&sid, CancelReason::UserRequested)
                    .await
                    .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e)))?;
            }
            if rec.standing_deploy.is_some() {
                if let Some(ref p) = rec.principal {
                    set_standing_stopped_async(&ctx_store, p, false).await?;
                }
            }

            let can_resume = !req.fresh
                && rec.runtime_session_id.is_some()
                && self
                    .deps
                    .coordinator
                    .registry()
                    .runtime(&rec.runtime_id)
                    .is_some_and(|rt| rt.descriptor().capabilities.resume);

            if can_resume {
                let mut rreq = ResumeSessionRequest::new(sid.clone());
                rreq.cwd_override = cwd_override.clone();
                rreq.enable_mcp_bridge = req.enable_mcp_bridge;
                rreq.enable_hook_bridge = req.enable_hook_bridge;
                match self.deps.coordinator.resume_session(rreq).await {
                    Ok(session) => {
                        return Ok(json!({
                            "ok": true,
                            "restarted": true,
                            "replaced": false,
                            "previous_session_id": sid,
                            "session": session,
                        }));
                    }
                    Err(err) if is_missing_native_session_error(&err) => {}
                    Err(err) => {
                        return Err(AgentCommandError::new(
                            E_HANDLER_FAILED,
                            redact_secrets(&err),
                        ));
                    }
                }
            }

            if rec.status != SessionStatus::Closed {
                let _ = self.deps.coordinator.close_session(&sid).await;
            }
            let mut create_req =
                CreateSessionRequest::new(rec.agent_id.clone(), cwd_override.unwrap_or(rec.cwd));
            create_req.principal = rec.principal;
            create_req.model_override = rec.model;
            create_req.effort_override = rec.effort;
            create_req.task_id = rec.task_id;
            create_req.thread_id = rec.thread_id;
            create_req.assignee = rec.assignee;
            create_req.subscribed_hooks = rec.subscribed_hooks;
            create_req.enable_mcp_bridge = req.enable_mcp_bridge.or(Some(rec.mcp_bridge_enabled));
            create_req.enable_hook_bridge = req.enable_hook_bridge.or(Some(rec.hook_bridge_enabled));
            create_req.spawn_depth = rec.spawn_depth;

            let session = self
                .deps
                .coordinator
                .create_session(create_req)
                .await
                .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e)))?;

            Ok(json!({
                "ok": true,
                "restarted": true,
                "replaced": true,
                "previous_session_id": sid,
                "session": session,
            }))
        })
    }
}

// ---------------------------------------------------------------------------
// session.pause (TwoWay)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SessionPauseParams {
    pub session_id: Option<String>,
    pub agent_id: Option<String>,
    pub principal: Option<String>,
    pub reason: Option<String>,
}

pub struct SessionPauseHandler {
    deps: SessionCommandDeps,
}

impl CommandHandler for SessionPauseHandler {
    fn op(&self) -> &str {
        OP_SESSION_PAUSE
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
            if ctx.cancellation.is_cancelled() {
                return Err(AgentCommandError::new(E_CANCELLED, "session.pause cancelled"));
            }
            validate_caller_principal(ctx)?;
            verify_mutating_session_caller(&ctx_store, ctx, OP_SESSION_PAUSE).await?;
            let req: SessionPauseParams = parse_params(params)?;
            let sid_opt = validate_opt_session_id(req.session_id.as_deref())?;
            let agent_id_opt = validate_opt_agent_id(req.agent_id.as_deref())?;
            let principal_opt = validate_opt_principal(req.principal.as_deref())?;
            if sid_opt.is_none() && principal_opt.is_none() {
                return Err(AgentCommandError::new(
                    E_INVALID_COMMAND,
                    "session.pause requires 'session_id' or 'principal'",
                ));
            }

            let rec_opt = resolve_validated_session_with_principal(
                &self.deps.coordinator,
                sid_opt.as_deref(),
                agent_id_opt.as_deref(),
                principal_opt.as_deref(),
            ).await?;

            let mut manually_stopped = false;
            if let Some(ref p) = principal_opt {
                set_standing_stopped_with_code(&ctx_store, p, true, E_INVALID_COMMAND).await?;
                manually_stopped = true;
            }

            let session = if let (Some(ref sid), Some(rec)) = (&sid_opt, rec_opt) {
                if rec.standing_deploy.is_some() {
                    if let Some(ref p) = rec.principal {
                        if !manually_stopped {
                            set_standing_stopped_async(&ctx_store, p, true).await?;
                            manually_stopped = true;
                        }
                    }
                }
                if rec.status.is_turn_active() {
                    Some(
                        self.deps
                            .coordinator
                            .cancel_turn(sid, CancelReason::UserRequested)
                            .await
                            .map_err(|e| {
                                AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e))
                            })?,
                    )
                } else {
                    Some(rec)
                }
            } else {
                None
            };

            Ok(json!({
                "ok": true,
                "paused": true,
                "session_id": sid_opt,
                "principal": principal_opt,
                "manually_stopped": manually_stopped,
                "reason": req.reason,
                "session": session,
            }))
        })
    }
}

// ---------------------------------------------------------------------------
// session.resume (TwoWay)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SessionResumeParams {
    pub session_id: Option<String>,
    pub agent_id: Option<String>,
    pub principal: Option<String>,
    pub cwd_override: Option<String>,
    pub enable_mcp_bridge: Option<bool>,
    pub enable_hook_bridge: Option<bool>,
}

pub struct SessionResumeHandler {
    deps: SessionCommandDeps,
}

impl CommandHandler for SessionResumeHandler {
    fn op(&self) -> &str {
        OP_SESSION_RESUME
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
            if ctx.cancellation.is_cancelled() {
                return Err(AgentCommandError::new(E_CANCELLED, "session.resume cancelled"));
            }
            validate_caller_principal(ctx)?;
            verify_mutating_session_caller(&ctx_store, ctx, OP_SESSION_RESUME).await?;
            let req: SessionResumeParams = parse_params(params)?;
            let sid_opt = validate_opt_session_id(req.session_id.as_deref())?;
            let agent_id_opt = validate_opt_agent_id(req.agent_id.as_deref())?;
            let principal_opt = validate_opt_principal(req.principal.as_deref())?;
            let cwd_override = validate_opt_cwd(req.cwd_override.as_deref())?;
            if sid_opt.is_none() && principal_opt.is_none() {
                return Err(AgentCommandError::new(
                    E_INVALID_COMMAND,
                    "session.resume requires 'session_id' or 'principal'",
                ));
            }

            let rec_opt = resolve_validated_session_with_principal(
                &self.deps.coordinator,
                sid_opt.as_deref(),
                agent_id_opt.as_deref(),
                principal_opt.as_deref(),
            ).await?;

            let mut manually_stopped_cleared = false;
            if let Some(ref p) = principal_opt {
                set_standing_stopped_with_code(&ctx_store, p, false, E_INVALID_COMMAND).await?;
                manually_stopped_cleared = true;
            }

            let session = if let (Some(ref sid), Some(rec)) = (&sid_opt, rec_opt) {
                if rec.standing_deploy.is_some() {
                    if let Some(ref p) = rec.principal {
                        if !manually_stopped_cleared {
                            set_standing_stopped_async(&ctx_store, p, false).await?;
                            manually_stopped_cleared = true;
                        }
                    }
                }
                let mut rreq = ResumeSessionRequest::new(sid.clone());
                rreq.cwd_override = cwd_override;
                rreq.enable_mcp_bridge = req.enable_mcp_bridge;
                rreq.enable_hook_bridge = req.enable_hook_bridge;
                Some(
                    self.deps
                        .coordinator
                        .resume_session(rreq)
                        .await
                        .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e)))?,
                )
            } else {
                None
            };

            Ok(json!({
                "ok": true,
                "resumed": true,
                "session_id": sid_opt,
                "principal": principal_opt,
                "manually_stopped_cleared": manually_stopped_cleared,
                "session": session,
            }))
        })
    }
}

// ---------------------------------------------------------------------------
// session.status (Read)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SessionStatusParams {
    pub session_id: Option<String>,
    pub agent_id: Option<String>,
    pub include_tape_tail: Option<usize>,
    pub include_checkpoints: bool,
}

pub struct SessionStatusHandler {
    deps: SessionCommandDeps,
}

impl CommandHandler for SessionStatusHandler {
    fn op(&self) -> &str {
        OP_SESSION_STATUS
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
            if ctx.cancellation.is_cancelled() {
                return Err(AgentCommandError::new(E_CANCELLED, "session.status cancelled"));
            }
            validate_caller_principal(ctx)?;
            let req: SessionStatusParams = parse_params(params)?;
            let sid_opt = validate_opt_session_id(req.session_id.as_deref())?;
            let agent_id_opt = validate_opt_agent_id(req.agent_id.as_deref())?;

            let standing_statuses = self
                .deps
                .standing
                .as_ref()
                .map(|s| s.statuses())
                .unwrap_or_default();

            if let Some(ref sid) = sid_opt {
                let rec = require_session(&self.deps.coordinator, sid, agent_id_opt.as_deref()).await?;
                let (quota_wakes, tape_tail, file_checkpoints) = {
                    let c = Arc::clone(&self.deps.coordinator);
                    let s = sid.clone();
                    let include_tape_tail = req.include_tape_tail;
                    let include_checkpoints = req.include_checkpoints;
                    cmd_store_blocking(move || {
                        let quota_wakes = c
                            .list_quota_auto_resumes(Some(&s), false)
                            .map_err(|e| {
                                AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e))
                            })?;
                        let tape_tail = if let Some(limit) = include_tape_tail {
                            let capped = limit.min(MAX_TAPE_TAIL_LIMIT);
                            if capped == 0 {
                                Some(Vec::new())
                            } else {
                                let all = c.read_tape(&s, 0, None).map_err(|e| {
                                    AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e))
                                })?;
                                let start = all.len().saturating_sub(capped);
                                Some(all[start..].to_vec())
                            }
                        } else {
                            None
                        };
                        let file_checkpoints = if include_checkpoints {
                            Some(
                                c.list_file_checkpoints(&s).map_err(|e| {
                                    AgentCommandError::new(E_HANDLER_FAILED, e.to_string())
                                })?,
                            )
                        } else {
                            None
                        };
                        Ok((quota_wakes, tape_tail, file_checkpoints))
                    })
                    .await?
                };
                let standing = standing_statuses
                    .into_iter()
                    .find(|st| st.session_id.as_deref() == Some(sid.as_str()));
                return Ok(redact_json(&json!({
                    "ok": true,
                    "session": rec,
                    "quota_wakes": quota_wakes,
                    "standing": standing,
                    "tape_tail": tape_tail,
                    "file_checkpoints": file_checkpoints,
                })));
            }

            let mut sessions = {
                let c = Arc::clone(&self.deps.coordinator);
                cmd_store_blocking(move || {
                    c.list_sessions()
                        .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e)))
                })
                .await?
            };
            if let Some(ref aid) = agent_id_opt {
                sessions.retain(|s| s.agent_id == *aid);
            }
            let standing: Vec<_> = standing_statuses
                .into_iter()
                .filter(|st| agent_id_opt.as_deref().is_none_or(|a| st.agent_id == a))
                .collect();
            Ok(redact_json(&json!({
                "ok": true,
                "count": sessions.len(),
                "sessions": sessions,
                "standing": standing,
            })))
        })
    }
}

// ---------------------------------------------------------------------------
// session.send_message (TwoWay)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SessionSendMessageParams {
    pub session_id: String,
    pub prompt: String,
    pub agent_id: Option<String>,
    pub turn_id: Option<String>,
    pub steer: bool,
    pub model_override: Option<String>,
    pub effort_override: Option<String>,
    pub attachments: Vec<ContentBlock>,
    pub wait: bool,
    pub scope_id: Option<String>,
    pub partial_text: Option<String>,
    pub last_trace_seq: Option<u64>,
    pub thread_id: Option<String>,
    pub channel: Option<String>,
    pub author: Option<String>,
}

pub struct SessionSendMessageHandler {
    deps: SessionCommandDeps,
}

impl CommandHandler for SessionSendMessageHandler {
    fn op(&self) -> &str {
        OP_SESSION_SEND_MESSAGE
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
            if ctx.cancellation.is_cancelled() {
                return Err(AgentCommandError::new(
                    E_CANCELLED,
                    "session.send_message cancelled",
                ));
            }
            validate_caller_principal(ctx)?;
            verify_mutating_session_caller(&ctx_store, ctx, OP_SESSION_SEND_MESSAGE).await?;
            let req: SessionSendMessageParams = parse_params(params)?;
            let sid = validate_session_id(&req.session_id)?;
            let agent_id_opt = validate_opt_agent_id(req.agent_id.as_deref())?;
            if req.prompt.trim().is_empty() || req.prompt.len() > MAX_PROMPT_BYTES {
                return Err(AgentCommandError::new(
                    E_INVALID_COMMAND,
                    "session.send_message 'prompt' must be non-empty and <= 256 KiB",
                ));
            }
            let rec = require_session(&self.deps.coordinator, &sid, agent_id_opt.as_deref()).await?;

            if req.steer {
                let tid = req
                    .turn_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| rec.active_turn_id.clone())
                    .ok_or_else(|| {
                        AgentCommandError::new(
                            E_INVALID_COMMAND,
                            format!("agent_session '{sid}' has no active turn to steer"),
                        )
                    })?;
                self.deps
                    .coordinator
                    .steer_turn(
                        &sid,
                        SteerInput {
                            turn_id: tid.clone(),
                            prompt: req.prompt,
                        },
                    )
                    .await
                    .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e)))?;
                let abort_outcome = abort_session_turn_queued_inputs(
                    &ctx_store,
                    ctx,
                    &rec,
                    SessionAbortInputs {
                        turn_id: tid.clone(),
                        abort_reason: "steer".to_string(),
                        scope_id: req.scope_id,
                        partial_text: req.partial_text,
                        last_trace_seq: req.last_trace_seq,
                        thread_id: req.thread_id,
                        channel: req.channel,
                        author: req.author,
                    },
                ).await?;
                let updated = get_session_async(&self.deps.coordinator, &sid).await?;
                return Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "turn_id": tid,
                    "steered": true,
                    "abort_outcome": abort_outcome,
                    "outcome": Value::Null,
                    "session": updated,
                }));
            }

            let turn_id = match req
                .turn_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(id) => id.to_string(),
                None => {
                    let uid = generate_store_uid()
                        .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, e))?;
                    format!("turn-{}", &uid[..12])
                }
            };
            let mut input = TurnInput::new(turn_id.clone(), req.prompt);
            input.attachments = req.attachments;
            input.model_override = req.model_override;
            input.effort_override = req.effort_override;
            let handle = self
                .deps
                .coordinator
                .start_turn(&sid, input)
                .await
                .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e)))?;

            let outcome = if req.wait {
                tokio::select! {
                    biased;
                    () = ctx.cancellation.cancelled() => {
                        return Err(AgentCommandError::new(E_CANCELLED, "session.send_message wait cancelled"));
                    }
                    res = handle.wait() => {
                        Some(res.map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e)))?)
                    }
                }
            } else {
                None
            };
            let updated = get_session_async(&self.deps.coordinator, &sid).await?;
            Ok(json!({
                "ok": true,
                "session_id": sid,
                "turn_id": turn_id,
                "steered": false,
                "outcome": outcome,
                "session": updated,
            }))
        })
    }
}

// ---------------------------------------------------------------------------
// session.turn_cancel (TwoWay)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SessionTurnCancelParams {
    pub session_id: String,
    pub agent_id: Option<String>,
    pub turn_id: Option<String>,
    pub reason: Option<CancelReason>,
    pub scope_id: Option<String>,
    pub partial_text: Option<String>,
    pub last_trace_seq: Option<u64>,
    pub thread_id: Option<String>,
    pub channel: Option<String>,
    pub author: Option<String>,
}

pub struct SessionTurnCancelHandler {
    deps: SessionCommandDeps,
}

impl CommandHandler for SessionTurnCancelHandler {
    fn op(&self) -> &str {
        OP_SESSION_TURN_CANCEL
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
            if ctx.cancellation.is_cancelled() {
                return Err(AgentCommandError::new(E_CANCELLED, "session.turn_cancel cancelled"));
            }
            validate_caller_principal(ctx)?;
            verify_mutating_session_caller(&ctx_store, ctx, OP_SESSION_TURN_CANCEL).await?;
            let req: SessionTurnCancelParams = parse_params(params)?;
            let sid = validate_session_id(&req.session_id)?;
            let agent_id_opt = validate_opt_agent_id(req.agent_id.as_deref())?;
            let rec = require_session(&self.deps.coordinator, &sid, agent_id_opt.as_deref()).await?;
            let tid = req
                .turn_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| rec.active_turn_id.clone());
            let reason = req.reason.unwrap_or(CancelReason::UserRequested);
            let (session, cancel_requested) =
                if !self.deps.coordinator.is_session_live(&sid) && rec.standing_deploy.is_some() {
                    let st = Arc::clone(&ctx_store);
                    let principal = rec.effective_principal().to_string();
                    let target_tid = tid.clone();
                    crate::run_store_blocking(move || {
                        request_standing_turn_cancel(
                            st.as_ref(),
                            &principal,
                            target_tid.as_deref(),
                            reason,
                        )
                    })
                    .await
                    .map_err(|e| AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e)))?;
                    (rec.clone(), true)
                } else {
                    let cancelled = self
                        .deps
                        .coordinator
                        .cancel_turn(&sid, reason)
                        .await
                        .map_err(|e| {
                            AgentCommandError::new(E_HANDLER_FAILED, redact_secrets(&e))
                        })?;
                    (cancelled, false)
                };
            let abort_outcome = if let Some(ref active_tid) = tid {
                Some(abort_session_turn_queued_inputs(
                    &ctx_store,
                    ctx,
                    &rec,
                    SessionAbortInputs {
                        turn_id: active_tid.clone(),
                        abort_reason: reason.as_str().to_string(),
                        scope_id: req.scope_id,
                        partial_text: req.partial_text,
                        last_trace_seq: req.last_trace_seq,
                        thread_id: req.thread_id,
                        channel: req.channel,
                        author: req.author,
                    },
                ).await?)
            } else {
                None
            };
            Ok(json!({
                "ok": true,
                "session_id": sid,
                "turn_id": tid,
                "cancel_requested": cancel_requested,
                "abort_outcome": abort_outcome,
                "session": session,
            }))
        })
    }
}

/// Registers all `session.*` [`CommandHandler`]s (`session.{start,stop,restart,pause,resume,status,send_message,turn_cancel}`)
/// into `registry`.
pub fn register_session_command_handlers(
    registry: &mut dyn CommandHandlerRegistry,
    coordinator: Arc<AgentCoordinator>,
    standing: Option<StandingSupervisor>,
) -> Result<(), String> {
    let deps = SessionCommandDeps::new(coordinator, standing);
    registry.register(Arc::new(SessionStartHandler { deps: deps.clone() }))?;
    registry.register(Arc::new(SessionStopHandler { deps: deps.clone() }))?;
    registry.register(Arc::new(SessionRestartHandler { deps: deps.clone() }))?;
    registry.register(Arc::new(SessionPauseHandler { deps: deps.clone() }))?;
    registry.register(Arc::new(SessionResumeHandler { deps: deps.clone() }))?;
    registry.register(Arc::new(SessionStatusHandler { deps: deps.clone() }))?;
    registry.register(Arc::new(SessionSendMessageHandler { deps: deps.clone() }))?;
    registry.register(Arc::new(SessionTurnCancelHandler { deps }))?;
    Ok(())
}
