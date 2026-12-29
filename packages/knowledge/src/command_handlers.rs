//! Store `agent_command` handler for offline Dreaming consolidation
//! (`knowledge.dream_consolidate`), keeping `packages/knowledge` the sole owner of `kb:*` artifact
//! and `kn-kb-index` synthesis when triggered asynchronously by `SpareQuota` or human operators
//! (`specs/packages.md` §6.4).
//!
//! Security & boundary invariants:
//! - Verifies server-stamped `StoreEvent` commit provenance on the command node before executing
//!   (`store` or `human:*` version-1 origin and latest unclaimed `status:queued` `NodePut`, plus
//!   strictly `ctx.agent_principal`-authored claim/running transitions preserving `(op, door,
//!   params)`).
//! - Commits strictly as the executing session's `ctx.agent_principal` (never `Caller::store()` or
//!   a foreign `human:*` principal), compatible with principal-bound `RpcStoreBackend` /
//!   `HttpStoreBackend` sessions, and writes only `packages/knowledge`-owned `artifact` /
//!   `artifact_version` nodes. Caller watermarks (e.g. `SpareQuota`) are settled by the caller
//!   from the command's `Succeeded` result.

use crate::dream::{plan_dream_consolidation, DreamConsolidateReq};
use crate::index::ARTIFACT_NODE_KIND;
use crate::validate_dream_observations_for_primary;
use impromptu_core::state::{
    is_human_principal, resolve_command_backend, AgentCommandError, AgentCommandResult,
    AgentCommandStatus, Caller, CommandContext, CommandHandler, CommandHandlerRegistry,
    CommitError, DefaultCommandHandlerRegistry, EventFilter, EventQuery, Node, NodeQuery,
    StoreBackend, StoreBackendExt, StoreEvent, StoreEventKind, AGENT_COMMAND_KIND,
    E_APPROVAL_REQUIRED, E_HANDLER_FAILED, E_INVALID_COMMAND, STORE_PRINCIPAL,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::RefFut;
use serde_json::{json, Value};
use std::sync::Arc;

/// Canonical `agent_command` operation name consolidating Dream observations into `kb:*` nodes.
pub const OP_KNOWLEDGE_DREAM_CONSOLIDATE: &str = "knowledge.dream_consolidate";

/// Number of node versions emitted by `CommandExecutor`'s two pre-execute transitions
/// (`Queued -> Claimed` and `Claimed -> Running`, each `RemoveTags` + `AddTags` + `PatchNode`).
const EXECUTOR_CLAIM_AND_RUN_VERSION_DELTA: u64 = 6;

fn err_invalid(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_INVALID_COMMAND, msg)
}

fn err_denied(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_APPROVAL_REQUIRED, msg)
}

fn err_failed(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_HANDLER_FAILED, msg)
}

fn is_mutating_node_event(ev: &StoreEvent) -> bool {
    ev.kind == StoreEventKind::NodePut.as_str()
        || ev.kind == StoreEventKind::NodeDeleted.as_str()
        || ev.kind == StoreEventKind::NodeTagsAdded.as_str()
        || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
}

fn query_all_command_events(
    store: &dyn StoreBackend,
    command_id: &str,
) -> Result<Vec<StoreEvent>, AgentCommandError> {
    const PAGE_LIMIT: usize = 500;
    const MAX_PAGES: usize = 20;
    let mut out = Vec::new();
    let mut since_seq = 0u64;
    for _ in 0..MAX_PAGES {
        let batch = store
            .events_query(EventQuery {
                since_seq,
                any_of: vec![EventFilter {
                    targets: vec![command_id.to_string()],
                    ..Default::default()
                }],
                limit: Some(PAGE_LIMIT),
                ..Default::default()
            })
            .map_err(|e| err_denied(format!("command provenance lookup failed: {e}")))?;
        let count = batch.len();
        if let Some(last) = batch.last() {
            since_seq = last.seq;
        }
        out.extend(batch);
        if count < PAGE_LIMIT {
            return Ok(out);
        }
    }
    Err(err_denied(format!(
        "command provenance history for '{command_id}' exceeded maximum bounded pages"
    )))
}

fn body_matches_expected_command(body: &Value, expected_params: &Value) -> bool {
    let op_ok = body.get("op").and_then(Value::as_str) == Some(OP_KNOWLEDGE_DREAM_CONSOLIDATE);
    let door_ok = body
        .get("door")
        .and_then(|v| serde_json::from_value::<DoorClass>(v.clone()).ok())
        == Some(DoorClass::TwoWay);
    let body_params = body.get("params").cloned().unwrap_or_else(|| json!({}));
    op_ok && door_ok && &body_params == expected_params
}

fn is_unclaimed_queued_put(ev: &StoreEvent) -> bool {
    if ev.kind != StoreEventKind::NodePut.as_str() {
        return false;
    }
    let tags_queued = ev
        .payload
        .get("tags")
        .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
        .is_some_and(|tags| {
            tags.iter().any(|t| t == AGENT_COMMAND_KIND)
                && AgentCommandStatus::from_tags(&tags) == Ok(AgentCommandStatus::Queued)
        });
    if !tags_queued {
        return false;
    }
    match ev.payload.get("body") {
        Some(body) => body.get("claimed_by").is_none_or(Value::is_null),
        None => ev.payload.get("body_omitted").and_then(Value::as_bool) == Some(true),
    }
}

fn verify_dream_command_provenance(
    store: &dyn StoreBackend,
    cmd_node: &Node,
    command_id: &str,
    agent_principal: &str,
    expected_params: &Value,
) -> Result<(), AgentCommandError> {
    let owner = cmd_node.owner.trim();
    if owner != STORE_PRINCIPAL && !is_human_principal(owner) {
        return Err(err_denied(format!(
            "permission denied: '{OP_KNOWLEDGE_DREAM_CONSOLIDATE}' requires '{STORE_PRINCIPAL}' or 'human:*' command owner, got '{owner}'"
        )));
    }
    if !body_matches_expected_command(&cmd_node.body, expected_params) {
        return Err(err_denied(format!(
            "permission denied: command '{command_id}' body does not match executed envelope",
        )));
    }

    let events = query_all_command_events(store, command_id)?;
    let mut mutating: Vec<(&StoreEvent, u64)> = Vec::new();
    for ev in &events {
        if !is_mutating_node_event(ev) {
            continue;
        }
        let Some(ver) = ev.payload.get("version").and_then(Value::as_u64) else {
            return Err(err_denied(format!(
                "permission denied: command '{command_id}' has unversioned '{}' mutation",
                ev.kind
            )));
        };
        if ver <= cmd_node.version {
            mutating.push((ev, ver));
        }
    }
    if mutating.is_empty() || mutating.last().map(|(_, v)| *v) != Some(cmd_node.version) {
        return Err(err_denied(format!(
            "permission denied: command '{command_id}' lacks complete server-stamped provenance through v{}",
            cmd_node.version
        )));
    }

    let (first_ev, first_ver) = mutating[0];
    if first_ver != 1
        || first_ev.kind != StoreEventKind::NodePut.as_str()
        || first_ev.actor != owner
        || first_ev.payload.get("owner").and_then(Value::as_str) != Some(owner)
    {
        return Err(err_denied(format!(
            "permission denied: command '{command_id}' version-1 NodePut was not authored by '{owner}'",
        )));
    }

    let Some(enqueue_idx) = mutating.iter().rposition(|(ev, _)| is_unclaimed_queued_put(ev)) else {
        return Err(err_denied(format!(
            "permission denied: command '{command_id}' lacks an unclaimed queued NodePut",
        )));
    };
    let (enqueue_ev, enqueue_ver) = mutating[enqueue_idx];
    if enqueue_ev.actor != owner
        || enqueue_ev.payload.get("owner").and_then(Value::as_str) != Some(owner)
    {
        return Err(err_denied(format!(
            "permission denied: command '{command_id}' queued NodePut at v{enqueue_ver} was authored by '{}', expected '{owner}'",
            enqueue_ev.actor
        )));
    }

    let mut saw_omitted_body = false;
    match enqueue_ev.payload.get("body") {
        Some(body) => {
            if !body_matches_expected_command(body, expected_params) {
                return Err(err_denied(format!(
                    "permission denied: command '{command_id}' payload was modified after enqueue at v{enqueue_ver}",
                )));
            }
        }
        None if enqueue_ev.payload.get("body_omitted").and_then(Value::as_bool) == Some(true) => {
            saw_omitted_body = true;
        }
        None => {
            return Err(err_denied(format!(
                "permission denied: command '{command_id}' enqueue event at v{enqueue_ver} missing body",
            )));
        }
    }

    let post_enqueue = &mutating[enqueue_idx + 1..];
    for &(ev, ver) in post_enqueue {
        if ev.kind == StoreEventKind::NodeDeleted.as_str() {
            return Err(err_denied(format!(
                "permission denied: command '{command_id}' was deleted at v{ver} after enqueue",
            )));
        }
        if ev.actor != agent_principal {
            return Err(err_denied(format!(
                "permission denied: command '{command_id}' was mutated at v{ver} by '{}', expected executor '{agent_principal}'",
                ev.actor
            )));
        }
        if ev.kind == StoreEventKind::NodePut.as_str() {
            if ev.payload.get("owner").and_then(Value::as_str) != Some(owner) {
                return Err(err_denied(format!(
                    "permission denied: command '{command_id}' owner changed at v{ver}",
                )));
            }
            let status = ev.payload.get("status").and_then(Value::as_str);
            if !matches!(status, Some("claimed" | "running")) {
                return Err(err_denied(format!(
                    "permission denied: command '{command_id}' had unexpected post-enqueue NodePut status {:?} at v{ver}",
                    status
                )));
            }
            match ev.payload.get("body") {
                Some(body) => {
                    if !body_matches_expected_command(body, expected_params)
                        || body.get("claimed_by").and_then(Value::as_str)
                            != Some(agent_principal)
                    {
                        return Err(err_denied(format!(
                            "permission denied: command '{command_id}' body tampered during claim transition at v{ver}",
                        )));
                    }
                }
                None if ev.payload.get("body_omitted").and_then(Value::as_bool) == Some(true) => {
                    saw_omitted_body = true;
                }
                None => {
                    return Err(err_denied(format!(
                        "permission denied: command '{command_id}' transition at v{ver} missing body",
                    )));
                }
            }
        }
    }

    if saw_omitted_body {
        let put_versions: Vec<u64> = post_enqueue
            .iter()
            .filter(|(ev, _)| ev.kind == StoreEventKind::NodePut.as_str())
            .map(|(_, v)| *v)
            .collect();
        let expected_puts = [enqueue_ver.saturating_add(3), enqueue_ver.saturating_add(6)];
        if post_enqueue.len() != EXECUTOR_CLAIM_AND_RUN_VERSION_DELTA as usize
            || cmd_node.version != enqueue_ver.saturating_add(EXECUTOR_CLAIM_AND_RUN_VERSION_DELTA)
            || put_versions.as_slice() != expected_puts
        {
            return Err(err_denied(format!(
                "permission denied: large command '{command_id}' has unexpected post-enqueue mutations",
            )));
        }
    }

    Ok(())
}

/// [`CommandHandler`] for [`OP_KNOWLEDGE_DREAM_CONSOLIDATE`].
#[derive(Debug, Default, Clone, Copy)]
pub struct KnowledgeDreamConsolidateHandler;

impl CommandHandler for KnowledgeDreamConsolidateHandler {
    fn op(&self) -> &str {
        OP_KNOWLEDGE_DREAM_CONSOLIDATE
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
            let req: DreamConsolidateReq =
                serde_json::from_value(params.clone()).map_err(|e| {
                    err_invalid(format!("invalid {OP_KNOWLEDGE_DREAM_CONSOLIDATE} params: {e}"))
                })?;

            let commit_caller = Caller::from_external(&ctx.agent_principal).map_err(|e| {
                err_invalid(format!("invalid executor principal '{}': {e}", ctx.agent_principal))
            })?;

            let store = resolve_command_backend(&ctx.store);
            let command_id = ctx.command_id.clone();
            let agent_principal = ctx.agent_principal.clone();
            let store_id = ctx.store_id.clone();
            let now_ms = ctx.now_ms;

            tokio::task::spawn_blocking(move || {
                let cmd_node = store
                    .node_get(&command_id)
                    .map_err(|e| err_failed(format!("load command '{command_id}': {e}")))?
                    .filter(|n| !n.deleted && n.has_tag(AGENT_COMMAND_KIND))
                    .ok_or_else(|| {
                        err_invalid(format!("missing agent_command node '{command_id}'"))
                    })?;

                verify_dream_command_provenance(
                    store.as_ref(),
                    &cmd_node,
                    &command_id,
                    &agent_principal,
                    &params,
                )?;
                validate_dream_observations_for_primary(&req, &store_id).map_err(err_denied)?;

                let existing = store
                    .node_query(NodeQuery {
                        tags: vec![ARTIFACT_NODE_KIND.to_string()],
                        ..Default::default()
                    })
                    .map_err(|e| err_failed(format!("list artifact nodes: {e}")))?;
                let (pre, ops, report) = plan_dream_consolidation(
                    &existing,
                    now_ms,
                    &commit_caller.principal,
                    &req,
                )
                .map_err(err_invalid)?;

                if !ops.is_empty() {
                    store.commit_as(&commit_caller, &pre, &ops).map_err(|e| match e {
                        CommitError::PreconditionFailed(msg) => {
                            err_failed(format!("dream consolidation CAS conflict: {msg}"))
                                .with_retryable(true)
                        }
                        other => err_failed(format!("dream consolidation commit: {other}")),
                    })?;
                }

                serde_json::to_value(&report).map_err(|e| err_failed(e.to_string()))
            })
            .await
            .map_err(|e| err_failed(format!("dream consolidation worker join: {e}")))?
        })
    }
}

/// Registers `packages/knowledge` `CommandHandler`s ([`OP_KNOWLEDGE_DREAM_CONSOLIDATE`]) on
/// `registry`.
pub fn register_knowledge_command_handlers(
    registry: &mut DefaultCommandHandlerRegistry,
) -> Result<(), String> {
    registry.register(Arc::new(KnowledgeDreamConsolidateHandler))?;
    Ok(())
}
